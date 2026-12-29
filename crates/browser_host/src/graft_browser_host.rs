//! `graft-browser-host`: renders one web page with CEF in offscreen mode for a
//! Graft browser tab. Graft starts one host per tab and talks to it with the
//! messages in `browser_view::protocol`. The same executable also serves as
//! Chromium's renderer, GPU and utility subprocesses.

mod platform;

use anyhow::{Context as _, Result, anyhow};
use browser_view::{
    frame_file,
    protocol::{self, Command, Event},
};
use cef::{args::Args, *};
use std::{
    cell::RefCell,
    fs::File,
    io::{BufRead as _, Write as _},
    path::Path,
    process::ExitCode,
    rc::Rc,
    sync::mpsc,
    time::{Duration, Instant},
};

/// How long a page has to paint after its height changed before it's asked to.
const REPAINT_DELAY: Duration = Duration::from_millis(100);

struct HostState {
    width: u32,
    height: u32,
    scale_factor: f32,
    fit_content: bool,
    content_height: Option<u32>,
    /// When the content's height changed, until the page paints.
    height_changed_at: Option<Instant>,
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

    /// How many rows of a frame Graft shows, or none if that isn't known yet.
    fn visible_rows(&self, rows: u32) -> Option<u32> {
        if !self.fit_content {
            return Some(rows);
        }
        let content_rows = (self.content_height? as f32 * self.scale_factor).round() as u32;
        Some(content_rows.clamp(1, rows))
    }

    fn present_frame(&mut self, pixels: &[u8], width: u32, height: u32) {
        if self.frame_in_flight {
            // Graft is still reading the previous frame from the shared file,
            // so keep only the newest frame until it says it is done.
            self.pending_frame = Some((pixels.to_vec(), width, height));
            return;
        }
        if let Err(error) = frame_file::write_all_at(&self.frame_file, pixels, 0) {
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

/// Whether this host shows a page that an agent made for the conversation. Such a page must not
/// reach anything outside itself.
fn is_isolated() -> bool {
    std::env::args().any(|argument| argument == protocol::ISOLATED_ARGUMENT)
}

/// What an isolated page may load: itself and data it carries.
fn may_load(page_url: &str, url: &str) -> bool {
    url == page_url || url.starts_with("data:") || url.starts_with("blob:")
}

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
            if is_isolated() {
                // The request handler sees page loads, but not what WebSockets, WebRTC and DNS
                // prefetching do. A proxy that isn't there and no name resolution stop those.
                for (switch, value) in [
                    ("proxy-server", "http://127.0.0.1:9"),
                    ("proxy-bypass-list", "<-loopback>"),
                    ("host-resolver-rules", "MAP * ~NOTFOUND"),
                    ("force-webrtc-ip-handling-policy", "disable_non_proxied_udp"),
                ] {
                    command_line.append_switch_with_value(
                        Some(&switch.into()),
                        Some(&value.into()),
                    );
                }
                command_line.append_switch(Some(&"disable-background-networking".into()));
            }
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
            let mut state = self.state.borrow_mut();
            let Some(rows) = state.visible_rows(height as u32) else {
                return;
            };
            state.height_changed_at = None;
            let pixels = &pixels[..width as usize * rows as usize * 4];
            state.present_frame(pixels, width as u32, rows);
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

        fn on_console_message(
            &self,
            _browser: Option<&mut Browser>,
            _level: LogSeverity,
            message: Option<&CefString>,
            _source: Option<&CefString>,
            _line: ::std::os::raw::c_int,
        ) -> ::std::os::raw::c_int {
            let height = message
                .map(|message| message.to_string())
                .and_then(|message| {
                    message
                        .strip_prefix(protocol::CONTENT_HEIGHT_MESSAGE)?
                        .parse()
                        .ok()
                });
            let Some(height) = height else {
                return 0;
            };
            let mut state = self.state.borrow_mut();
            state.content_height = Some(height);
            state.height_changed_at = Some(Instant::now());
            state.send(&Event::ContentHeight(height));
            1
        }

        fn on_cursor_change(
            &self,
            _browser: Option<&mut Browser>,
            _cursor: sys::cef_cursor_handle_t,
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

wrap_resource_request_handler! {
    struct IsolatedResourceHandler {
        page_url: String,
    }

    impl ResourceRequestHandler {
        fn on_before_resource_load(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _callback: Option<&mut Callback>,
        ) -> ReturnValue {
            let url = request.map(|request| CefString::from(&request.url()).to_string());
            if url.is_some_and(|url| may_load(&self.page_url, &url)) {
                sys::cef_return_value_t::RV_CONTINUE.into()
            } else {
                sys::cef_return_value_t::RV_CANCEL.into()
            }
        }
    }
}

wrap_request_handler! {
    struct IsolatedRequestHandler {
        page_url: String,
    }

    impl RequestHandler {
        fn on_before_browse(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _user_gesture: ::std::os::raw::c_int,
            _is_redirect: ::std::os::raw::c_int,
        ) -> ::std::os::raw::c_int {
            let url = request.map(|request| CefString::from(&request.url()).to_string());
            let is_the_page = url.is_some_and(|url| {
                url.split('#').next() == self.page_url.split('#').next()
            });
            (!is_the_page) as i32
        }

        fn resource_request_handler(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            _is_navigation: ::std::os::raw::c_int,
            _is_download: ::std::os::raw::c_int,
            _request_initiator: Option<&CefString>,
            _disable_default_handling: Option<&mut ::std::os::raw::c_int>,
        ) -> Option<ResourceRequestHandler> {
            Some(IsolatedResourceHandler::new(self.page_url.clone()))
        }
    }
}

wrap_life_span_handler! {
    struct IsolatedLifeSpanHandler;

    impl LifeSpanHandler {
        fn on_before_popup(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _popup_id: ::std::os::raw::c_int,
            _target_url: Option<&CefString>,
            _target_frame_name: Option<&CefString>,
            _target_disposition: WindowOpenDisposition,
            _user_gesture: ::std::os::raw::c_int,
            _popup_features: Option<&PopupFeatures>,
            _window_info: Option<&mut WindowInfo>,
            _client: Option<&mut Option<Client>>,
            _settings: Option<&mut BrowserSettings>,
            _extra_info: Option<&mut Option<DictionaryValue>>,
            _no_javascript_access: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            1
        }
    }
}

wrap_client! {
    struct HostClient {
        render_handler: RenderHandler,
        display_handler: DisplayHandler,
        load_handler: LoadHandler,
        request_handler: Option<RequestHandler>,
        life_span_handler: Option<LifeSpanHandler>,
    }

    impl Client {
        fn request_handler(&self) -> Option<RequestHandler> {
            self.request_handler.clone()
        }

        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            self.life_span_handler.clone()
        }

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
    background: Option<u32>,
}

fn parse_options() -> Result<Options> {
    let mut url = None;
    let mut frame_file = None;
    let mut background = None;
    for argument in std::env::args().skip(1) {
        if let Some(value) = argument.strip_prefix("--graft-url=") {
            url = Some(value.to_string());
        } else if let Some(value) = argument.strip_prefix("--graft-frame-file=") {
            frame_file = Some(value.to_string());
        } else if let Some(value) = argument.strip_prefix(protocol::BACKGROUND_ARGUMENT) {
            background = Some(u32::from_str_radix(value, 16).context("bad background color")?);
        }
    }
    Ok(Options {
        url: url.context("missing --graft-url")?,
        frame_file: frame_file.context("missing --graft-frame-file")?,
        background,
    })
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
            fit_content,
        } => {
            let zoom_level = {
                let mut state = state.borrow_mut();
                state.width = width;
                state.height = height;
                state.scale_factor = scale_factor;
                state.fit_content = fit_content;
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
        Command::Hidden(hidden) => host.was_hidden(hidden as i32),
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
    let events = platform::take_protocol_output()?;
    let frame_file = frame_file::open_for_host(Path::new(&options.frame_file))
        .with_context(|| format!("opening frame file {}", options.frame_file))?;
    // Graft keeps its own handle; releasing the name now means the file can't
    // outlive the two processes, even if they're killed.
    if let Err(error) = frame_file::release_path(Path::new(&options.frame_file)) {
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
    let is_isolated = is_isolated();
    // Linux can sandbox the page with user namespaces alone. Chromium refuses to start where the
    // system doesn't allow those, and then Graft offers to open the page in a browser instead. The
    // other platforms need a sandbox helper that Graft doesn't ship.
    let uses_sandbox = is_isolated && cfg!(target_os = "linux");
    let settings = Settings {
        no_sandbox: !uses_sandbox as i32,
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
        fit_content: false,
        content_height: None,
        height_changed_at: None,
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
                fit_content,
            })) => {
                let mut state = state.borrow_mut();
                state.width = width;
                state.height = height;
                state.scale_factor = scale_factor;
                state.fit_content = fit_content;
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
        // In a conversation, every frame redraws the whole window.
        windowless_frame_rate: if is_isolated { 30 } else { 60 },
        background_color: options.background.unwrap_or_default(),
        ..Default::default()
    };
    let mut client = HostClient::new(
        HostRenderHandler::new(state.clone()),
        HostDisplayHandler::new(state.clone()),
        HostLoadHandler::new(state.clone()),
        is_isolated.then(|| IsolatedRequestHandler::new(options.url.clone())),
        is_isolated.then(IsolatedLifeSpanHandler::new),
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
        // A height can change without a visible change on the page, and then nothing paints.
        let needs_repaint = {
            let mut state = state.borrow_mut();
            state.fit_content
                && state
                    .height_changed_at
                    .take_if(|changed_at| changed_at.elapsed() > REPAINT_DELAY)
                    .is_some()
        };
        if needs_repaint && let Some(host) = browser.host() {
            host.invalidate(PaintElementType::default());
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
    if let Err(error) = platform::prepare_cef_library() {
        eprintln!("graft-browser-host: {error:#}");
        return ExitCode::FAILURE;
    }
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
