//! `graft-browser-host`: renders one web page with CEF in offscreen mode for a
//! Graft browser tab. Graft starts one host per tab and talks to it with the
//! messages in `browser_view::protocol`. The same executable also serves as
//! Chromium's renderer, GPU and utility subprocesses.

use anyhow::{Context as _, Result, anyhow};
use browser_view::protocol::{self, Command, Event};
use cef::{args::Args, *};
use std::{
    cell::RefCell,
    fs::File,
    io::{BufRead as _, Write as _},
    os::{fd::FromRawFd as _, unix::fs::FileExt as _},
    process::ExitCode,
    rc::Rc,
    sync::mpsc,
    time::{Duration, Instant},
};

struct HostState {
    width: u32,
    height: u32,
    scale_factor: f32,
    events: File,
    frame_file: File,
    frame_in_flight: bool,
    pending_frame: Option<(Vec<u8>, u32, u32)>,
}

impl HostState {
    /// The view's size in physical pixels. This CEF build ignores the device
    /// scale factor when painting offscreen (frames come out at 1x on HiDPI
    /// screens), so the view is laid out at its physical size and the page is
    /// zoomed by the scale factor instead, which gives sharp text and the
    /// same CSS sizes.
    fn pixel_size(&self) -> (i32, i32) {
        (
            ((self.width as f32 * self.scale_factor).round() as i32).max(1),
            ((self.height as f32 * self.scale_factor).round() as i32).max(1),
        )
    }

    fn zoom_level(&self) -> f64 {
        // Chromium zoom levels are powers of 1.2.
        (self.scale_factor as f64).ln() / 1.2f64.ln()
    }

    fn to_pixels(&self, logical: i32) -> i32 {
        (logical as f32 * self.scale_factor).round() as i32
    }

    fn send(&mut self, event: &Event) {
        let result = serde_json::to_string(event)
            .map_err(anyhow::Error::from)
            .and_then(|line| {
                writeln!(self.events, "{line}")?;
                self.events.flush()?;
                Ok(())
            });
        if let Err(error) = result {
            eprintln!("graft-browser-host: lost connection to Graft: {error:#}");
            // Graft went away, so nobody will ever see this page again.
            std::process::exit(0);
        }
    }

    fn present_frame(&mut self, pixels: &[u8], width: u32, height: u32) {
        if self.frame_in_flight {
            // Graft is still reading the previous frame from the shared file,
            // so keep only the newest frame until it says it is done.
            self.pending_frame = Some((pixels.to_vec(), width, height));
            return;
        }
        if let Err(error) = self.frame_file.write_all_at(pixels, 0) {
            eprintln!("graft-browser-host: failed to write frame: {error}");
            return;
        }
        self.frame_in_flight = true;
        self.send(&Event::Frame { width, height });
    }

    fn frame_consumed(&mut self) {
        self.frame_in_flight = false;
        if let Some((pixels, width, height)) = self.pending_frame.take() {
            self.present_frame(&pixels, width, height);
        }
    }
}

type SharedState = Rc<RefCell<HostState>>;

wrap_app! {
    struct HostApp;

    impl App {
        fn on_before_command_line_processing(
            &self,
            _process_type: Option<&CefStringUtf16>,
            command_line: Option<&mut CommandLine>,
        ) {
            let Some(command_line) = command_line else {
                return;
            };
            command_line.append_switch(Some(&"no-startup-window".into()));
            command_line.append_switch(Some(&"noerrdialogs".into()));
            command_line.append_switch(Some(&"hide-crash-restore-bubble".into()));
            command_line.append_switch(Some(&"use-mock-keychain".into()));
            command_line.append_switch(Some(&"password-store=basic".into()));
        }
    }
}

wrap_render_handler! {
    struct HostRenderHandler {
        state: SharedState,
    }

    impl RenderHandler {
        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            if let Some(rect) = rect {
                let (width, height) = self.state.borrow().pixel_size();
                rect.x = 0;
                rect.y = 0;
                rect.width = width;
                rect.height = height;
            }
        }

        fn on_paint(
            &self,
            _browser: Option<&mut Browser>,
            type_: PaintElementType,
            _dirty_rects: Option<&[Rect]>,
            buffer: *const u8,
            width: ::std::os::raw::c_int,
            height: ::std::os::raw::c_int,
        ) {
            // Popups (such as open <select> menus) are painted separately and
            // aren't composited into the view yet.
            if type_ != PaintElementType::default() || buffer.is_null() || width <= 0 || height <= 0 {
                return;
            }
            let length = width as usize * height as usize * 4;
            // SAFETY: CEF passes a BGRA buffer of width * height pixels that
            // stays valid for the duration of this call.
            let pixels = unsafe { std::slice::from_raw_parts(buffer, length) };
            self.state
                .borrow_mut()
                .present_frame(pixels, width as u32, height as u32);
        }
    }
}

wrap_display_handler! {
    struct HostDisplayHandler {
        state: SharedState,
    }

    impl DisplayHandler {
        fn on_address_change(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            url: Option<&CefString>,
        ) {
            let is_main_frame = frame.is_some_and(|frame| frame.is_main() == 1);
            if let (true, Some(url)) = (is_main_frame, url) {
                self.state.borrow_mut().send(&Event::Address(url.to_string()));
            }
        }

        fn on_title_change(&self, _browser: Option<&mut Browser>, title: Option<&CefString>) {
            if let Some(title) = title {
                self.state.borrow_mut().send(&Event::Title(title.to_string()));
            }
        }

        fn on_cursor_change(
            &self,
            _browser: Option<&mut Browser>,
            _cursor: ::std::os::raw::c_ulong,
            type_: CursorType,
            _custom_cursor_info: Option<&CursorInfo>,
        ) -> ::std::os::raw::c_int {
            let cursor = match type_.as_ref() {
                sys::cef_cursor_type_t::CT_HAND => protocol::Cursor::Pointer,
                sys::cef_cursor_type_t::CT_IBEAM | sys::cef_cursor_type_t::CT_VERTICALTEXT => {
                    protocol::Cursor::Text
                }
                sys::cef_cursor_type_t::CT_MOVE | sys::cef_cursor_type_t::CT_GRAB
                | sys::cef_cursor_type_t::CT_GRABBING => protocol::Cursor::Move,
                sys::cef_cursor_type_t::CT_COLUMNRESIZE
                | sys::cef_cursor_type_t::CT_EASTWESTRESIZE
                | sys::cef_cursor_type_t::CT_EASTRESIZE
                | sys::cef_cursor_type_t::CT_WESTRESIZE => protocol::Cursor::ResizeColumn,
                sys::cef_cursor_type_t::CT_ROWRESIZE
                | sys::cef_cursor_type_t::CT_NORTHSOUTHRESIZE
                | sys::cef_cursor_type_t::CT_NORTHRESIZE
                | sys::cef_cursor_type_t::CT_SOUTHRESIZE => protocol::Cursor::ResizeRow,
                sys::cef_cursor_type_t::CT_NOTALLOWED | sys::cef_cursor_type_t::CT_NODROP => {
                    protocol::Cursor::NotAllowed
                }
                sys::cef_cursor_type_t::CT_CROSS => protocol::Cursor::Crosshair,
                _ => protocol::Cursor::Default,
            };
            self.state.borrow_mut().send(&Event::Cursor(cursor));
            1
        }
    }
}

wrap_load_handler! {
    struct HostLoadHandler {
        state: SharedState,
    }

    impl LoadHandler {
        fn on_loading_state_change(
            &self,
            browser: Option<&mut Browser>,
            is_loading: ::std::os::raw::c_int,
            can_go_back: ::std::os::raw::c_int,
            can_go_forward: ::std::os::raw::c_int,
        ) {
            // Navigation can reset the zoom that stands in for the scale factor.
            if let Some(host) = browser.and_then(|browser| browser.host()) {
                host.set_zoom_level(self.state.borrow().zoom_level());
            }
            self.state.borrow_mut().send(&Event::LoadingState {
                is_loading: is_loading == 1,
                can_go_back: can_go_back == 1,
                can_go_forward: can_go_forward == 1,
            });
        }
    }
}

wrap_client! {
    struct HostClient {
        render_handler: RenderHandler,
        display_handler: DisplayHandler,
        load_handler: LoadHandler,
    }

    impl Client {
        fn render_handler(&self) -> Option<RenderHandler> {
            Some(self.render_handler.clone())
        }

        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(self.display_handler.clone())
        }

        fn load_handler(&self) -> Option<LoadHandler> {
            Some(self.load_handler.clone())
        }
    }
}

struct Options {
    url: String,
    frame_file: String,
}

fn parse_options() -> Result<Options> {
    let mut url = None;
    let mut frame_file = None;
    for argument in std::env::args().skip(1) {
        if let Some(value) = argument.strip_prefix("--graft-url=") {
            url = Some(value.to_string());
        } else if let Some(value) = argument.strip_prefix("--graft-frame-file=") {
            frame_file = Some(value.to_string());
        }
    }
    Ok(Options {
        url: url.context("missing --graft-url")?,
        frame_file: frame_file.context("missing --graft-frame-file")?,
    })
}

/// Keeps the protocol on a private copy of stdout and points fd 1 at stderr,
/// so that nothing Chromium (or its subprocesses, which inherit fd 1) prints
/// can corrupt the messages Graft reads.
fn take_protocol_output() -> Result<File> {
    // SAFETY: plain fd manipulation on fds this process owns.
    unsafe {
        let protocol_fd = libc::fcntl(libc::STDOUT_FILENO, libc::F_DUPFD_CLOEXEC, 3);
        if protocol_fd < 0 {
            return Err(std::io::Error::last_os_error()).context("duplicating stdout");
        }
        if libc::dup2(libc::STDERR_FILENO, libc::STDOUT_FILENO) < 0 {
            return Err(std::io::Error::last_os_error()).context("redirecting stdout");
        }
        Ok(File::from_raw_fd(protocol_fd))
    }
}

fn key_event(
    type_: sys::cef_key_event_type_t,
    key_code: i32,
    character: u16,
    modifiers: u32,
) -> KeyEvent {
    KeyEvent {
        type_: type_.into(),
        modifiers,
        windows_key_code: key_code,
        character,
        unmodified_character: character,
        ..Default::default()
    }
}

fn handle_command(command: Command, browser: &mut Browser, state: &SharedState) {
    let Some(host) = browser.host() else {
        return;
    };
    let mouse_event = |x: i32, y: i32, modifiers| {
        let state = state.borrow();
        MouseEvent {
            x: state.to_pixels(x),
            y: state.to_pixels(y),
            modifiers,
        }
    };
    match command {
        Command::Resize {
            width,
            height,
            scale_factor,
        } => {
            let zoom_level = {
                let mut state = state.borrow_mut();
                state.width = width;
                state.height = height;
                state.scale_factor = scale_factor;
                state.zoom_level()
            };
            host.set_zoom_level(zoom_level);
            host.was_resized();
        }
        Command::MouseMove { x, y, modifiers } => {
            host.send_mouse_move_event(Some(&mouse_event(x, y, modifiers)), 0);
        }
        Command::MouseLeave { x, y, modifiers } => {
            host.send_mouse_move_event(Some(&mouse_event(x, y, modifiers)), 1);
        }
        Command::MouseButton {
            x,
            y,
            button,
            up,
            click_count,
            modifiers,
        } => {
            let button = match button {
                protocol::MouseButton::Left => sys::cef_mouse_button_type_t::MBT_LEFT,
                protocol::MouseButton::Middle => sys::cef_mouse_button_type_t::MBT_MIDDLE,
                protocol::MouseButton::Right => sys::cef_mouse_button_type_t::MBT_RIGHT,
            };
            host.send_mouse_click_event(
                Some(&mouse_event(x, y, modifiers)),
                button.into(),
                up as i32,
                click_count,
            );
        }
        Command::Wheel {
            x,
            y,
            delta_x,
            delta_y,
            modifiers,
        } => {
            let (delta_x, delta_y) = {
                let state = state.borrow();
                (state.to_pixels(delta_x), state.to_pixels(delta_y))
            };
            host.send_mouse_wheel_event(Some(&mouse_event(x, y, modifiers)), delta_x, delta_y);
        }
        Command::Key {
            key_code,
            down,
            modifiers,
        } => {
            let type_ = if down {
                sys::cef_key_event_type_t::KEYEVENT_RAWKEYDOWN
            } else {
                sys::cef_key_event_type_t::KEYEVENT_KEYUP
            };
            host.send_key_event(Some(&key_event(type_, key_code, 0, modifiers)));
        }
        Command::Character {
            character,
            modifiers,
        } => {
            host.send_key_event(Some(&key_event(
                sys::cef_key_event_type_t::KEYEVENT_CHAR,
                character as i32,
                character,
                modifiers,
            )));
        }
        Command::Focus(focused) => host.set_focus(focused as i32),
        Command::FrameConsumed => state.borrow_mut().frame_consumed(),
        Command::Navigate(url) => {
            if let Some(frame) = browser.main_frame() {
                frame.load_url(Some(&url.as_str().into()));
            }
        }
        Command::Reload => browser.reload(),
        Command::GoBack => browser.go_back(),
        Command::GoForward => browser.go_forward(),
    }
}

fn run_browser_process(args: &Args, app: &mut cef::App) -> Result<()> {
    let options = parse_options()?;
    let events = take_protocol_output()?;
    let frame_file = File::options()
        .write(true)
        .open(&options.frame_file)
        .with_context(|| format!("opening frame file {}", options.frame_file))?;
    // Graft keeps its own handle; unlinking now means the file can't outlive
    // the two processes, even if they're killed.
    if let Err(error) = std::fs::remove_file(&options.frame_file) {
        eprintln!("graft-browser-host: failed to unlink the frame file: {error}");
    }

    let executable = std::env::current_exe().context("finding own executable")?;
    // Each tab runs its own host. Without a profile directory of its own, CEF
    // treats a second host as another window of the first one's browser
    // session and refuses to start.
    let profile_directory = std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(format!("graft-browser-host-{}", std::process::id()));
    std::fs::create_dir_all(&profile_directory)
        .with_context(|| format!("creating {}", profile_directory.display()))?;
    let result = run_browser(
        args,
        app,
        &options,
        events,
        frame_file,
        &executable,
        &profile_directory,
    );
    if let Err(error) = std::fs::remove_dir_all(&profile_directory) {
        eprintln!(
            "graft-browser-host: failed to remove {}: {error}",
            profile_directory.display()
        );
    }
    result
}

fn run_browser(
    args: &Args,
    app: &mut cef::App,
    options: &Options,
    events: File,
    frame_file: File,
    executable: &std::path::Path,
    profile_directory: &std::path::Path,
) -> Result<()> {
    let cef_dir = env!("GRAFT_CEF_DIR");
    let settings = Settings {
        no_sandbox: 1,
        windowless_rendering_enabled: 1,
        external_message_pump: 1,
        browser_subprocess_path: executable.to_string_lossy().as_ref().into(),
        resources_dir_path: cef_dir.into(),
        locales_dir_path: format!("{cef_dir}/locales").as_str().into(),
        root_cache_path: profile_directory.to_string_lossy().as_ref().into(),
        ..Default::default()
    };
    if initialize(
        Some(args.as_main_args()),
        Some(&settings),
        Some(app),
        std::ptr::null_mut(),
    ) != 1
    {
        return Err(anyhow!("CEF failed to initialize"));
    }

    let state = Rc::new(RefCell::new(HostState {
        width: 800,
        height: 600,
        scale_factor: 1.0,
        events,
        frame_file,
        frame_in_flight: false,
        pending_frame: None,
    }));

    let (command_sender, command_receiver) = mpsc::channel::<Option<Command>>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            match serde_json::from_str(&line) {
                Ok(command) => {
                    if command_sender.send(Some(command)).is_err() {
                        return;
                    }
                }
                Err(error) => eprintln!("graft-browser-host: bad command {line:?}: {error}"),
            }
        }
        command_sender.send(None).ok();
    });

    // Wait for Graft to report the view's size and scale, so the first frames
    // are painted at the right size.
    let mut early_commands = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match command_receiver.recv_timeout(remaining) {
            Ok(Some(Command::Resize {
                width,
                height,
                scale_factor,
            })) => {
                let mut state = state.borrow_mut();
                state.width = width;
                state.height = height;
                state.scale_factor = scale_factor;
                break;
            }
            Ok(Some(command)) => early_commands.push(command),
            Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            Err(mpsc::RecvTimeoutError::Timeout) => break,
        }
    }

    let window_info = WindowInfo {
        windowless_rendering_enabled: 1,
        ..Default::default()
    };
    let browser_settings = BrowserSettings {
        windowless_frame_rate: 60,
        ..Default::default()
    };
    let mut client = HostClient::new(
        HostRenderHandler::new(state.clone()),
        HostDisplayHandler::new(state.clone()),
        HostLoadHandler::new(state.clone()),
    );
    let mut browser = browser_host_create_browser_sync(
        Some(&window_info),
        Some(&mut client),
        Some(&options.url.as_str().into()),
        Some(&browser_settings),
        None,
        None,
    )
    .context("CEF failed to create the browser")?;
    if let Some(host) = browser.host() {
        host.set_zoom_level(state.borrow().zoom_level());
    }
    for command in early_commands {
        handle_command(command, &mut browser, &state);
    }

    'run: loop {
        do_message_loop_work();
        loop {
            match command_receiver.try_recv() {
                Ok(Some(command)) => handle_command(command, &mut browser, &state),
                Ok(None) | Err(mpsc::TryRecvError::Disconnected) => break 'run,
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        std::thread::sleep(Duration::from_millis(4));
    }

    if let Some(host) = browser.host() {
        host.close_browser(1);
    }
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        do_message_loop_work();
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(browser);
    shutdown();
    Ok(())
}

fn main() -> ExitCode {
    api_hash(sys::CEF_API_VERSION_LAST, 0);

    let args = Args::new();
    let Some(command_line) = args.as_cmd_line() else {
        eprintln!("graft-browser-host: failed to read the command line");
        return ExitCode::FAILURE;
    };
    let is_browser_process = command_line.has_switch(Some(&"type".into())) != 1;

    let mut app = HostApp::new();
    let exit_code = execute_process(
        Some(args.as_main_args()),
        Some(&mut app),
        std::ptr::null_mut(),
    );
    if !is_browser_process {
        return ExitCode::from(exit_code.clamp(0, 255) as u8);
    }

    match run_browser_process(&args, &mut app) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("graft-browser-host: {error:#}");
            ExitCode::FAILURE
        }
    }
}
