//! A workspace tab that shows a web page. GPUI has no web engine, so the page
//! is rendered by `graft-browser-host` (Chromium via CEF, offscreen) in a
//! separate process. The tab paints the frames it produces as images and
//! forwards mouse and keyboard input to it.

pub mod frame_file;
pub mod protocol;

use anyhow::{Context as _, Result};
use gpui::{
    App, Bounds, Context, Corners, CursorStyle, EventEmitter, FocusHandle, Focusable, Hsla,
    KeyDownEvent, KeyUpEvent, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, Pixels, Point,
    RenderImage, ScrollEvent, SharedString, Subscription, Task, Window, canvas, prelude::*, px,
    size,
};
use protocol::{Command, Event};
use smol::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};
use ui::{IconButton, IconName, Tooltip, prelude::*};
use url::Url;
use util::ResultExt as _;
use workspace::{
    Workspace,
    item::{Item, ItemEvent},
};

#[cfg(not(windows))]
const HOST_EXECUTABLE_NAME: &str = "graft-browser-host";
#[cfg(windows)]
const HOST_EXECUTABLE_NAME: &str = "graft-browser-host.exe";

/// Where `graft-browser-host` is, if it was built. A plain `cargo build` puts
/// it next to `graft`; when Graft runs from a copy installed elsewhere, it is
/// found in the directory Graft was built in. `GRAFT_BROWSER_HOST` overrides
/// both.
fn host_executable() -> Option<&'static Path> {
    static HOST: OnceLock<Option<PathBuf>> = OnceLock::new();
    HOST.get_or_init(|| {
        if let Some(path) = std::env::var_os("GRAFT_BROWSER_HOST") {
            let path = PathBuf::from(path);
            return path.is_file().then_some(path);
        }
        let next_to_graft = std::env::current_exe()
            .ok()
            .and_then(|graft| Some(graft.parent()?.join(HOST_EXECUTABLE_NAME)));
        let in_build_directory = option_env!("GRAFT_BUILD_PROFILE_DIR")
            .map(|directory| Path::new(directory).join(HOST_EXECUTABLE_NAME));
        next_to_graft
            .into_iter()
            .chain(in_build_directory)
            .find(|path| path.is_file())
    })
    .as_deref()
}

/// Whether pages can be opened in a Graft tab, which needs the separately
/// built browser host.
pub fn is_available() -> bool {
    host_executable().is_some()
}

/// Opens a page that an agent made in a tab, still shut off from the network and other files.
pub fn open_isolated(
    url: Url,
    background: Hsla,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let embedding = Embedding {
        background,
        inline: None,
    };
    let view = cx.new(|cx| BrowserView::isolated(url, embedding, window, cx));
    workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
}

pub fn open_url(
    url: Url,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let view = cx.new(|cx| BrowserView::new(url, window, cx));
    workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
}

enum Status {
    Running,
    Failed(SharedString),
    Exited,
}

pub enum BrowserViewEvent {
    TitleChanged,
    /// The height of an embedded page's content.
    ContentHeight(Pixels),
    /// The page shows its first picture, or never will.
    Ready,
    Exited,
    /// The page is as tall as any window it gets, so its content has no height of its own.
    FillsWindow,
}

/// The file the host writes frame pixels to, in the runtime directory, which is
/// usually memory-backed. The host unlinks it as soon as it has opened it, so
/// it disappears with the two processes however they exit; this handle keeps
/// it readable meanwhile.
struct FrameFile {
    path: PathBuf,
    file: Arc<std::fs::File>,
}

impl FrameFile {
    fn create() -> Result<Self> {
        static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
        let directory = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let path = directory.join(format!(
            "graft-browser-{}-{}.frame",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::SeqCst)
        ));
        let file = frame_file::create(&path)
            .with_context(|| format!("creating frame file {}", path.display()))?;
        Ok(Self {
            path,
            file: Arc::new(file),
        })
    }
}

impl Drop for FrameFile {
    fn drop(&mut self) {
        // Normally the host has already removed it.
        if let Err(error) = frame_file::release_path(&self.path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            log::error!("failed to remove {}: {error}", self.path.display());
        }
    }
}

fn read_frame(file: &std::fs::File, width: u32, height: u32) -> Result<Arc<RenderImage>> {
    let length = width as usize * height as usize * 4;
    let mut pixels = vec![0; length];
    frame_file::read_exact_at(file, &mut pixels, 0)?;
    // CEF paints BGRA, which is the byte order RenderImage expects.
    let buffer = image::RgbaImage::from_raw(width, height, pixels)
        .context("frame size doesn't match its pixels")?;
    Ok(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

/// How a page that an agent made shows inside other content.
#[derive(Clone, Copy)]
pub struct Embedding {
    /// Fills the page until it paints.
    pub background: Hsla,
    /// Without a toolbar, and with the wheel left to the surrounding content until the user clicks
    /// the page.
    pub inline: Option<InlineWindow>,
}

/// The window a page inside other content is laid out in. It doesn't depend on how much of the
/// page shows, so the block around the page can change its height smoothly.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InlineWindow {
    pub height: Pixels,
    /// Show only as much of the window as the page's content fills.
    pub fit_content: bool,
}

pub struct BrowserView {
    url: Url,
    /// Only a page that an agent made has this. It can't reach the network or other files.
    embedding: Option<Embedding>,
    address: SharedString,
    title: Option<SharedString>,
    focus_handle: FocusHandle,
    status: Status,
    frame: Option<Arc<RenderImage>>,
    content_bounds: Option<Bounds<Pixels>>,
    sent_size: Option<(u32, u32, f32, bool)>,
    shown_height: Option<Pixels>,
    cursor: CursorStyle,
    is_loading: bool,
    can_go_back: bool,
    can_go_forward: bool,
    commands: Option<smol::channel::Sender<Command>>,
    _host: Option<smol::process::Child>,
    _frame_file: Option<FrameFile>,
    _tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl BrowserView {
    pub fn new(url: Url, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::with_embedding(url, None, window, cx)
    }

    /// Shows a page that an agent made, shut off from the network and from other files.
    pub fn isolated(
        url: Url,
        embedding: Embedding,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_embedding(url, Some(embedding), window, cx)
    }

    /// The last picture of the page.
    pub fn frame(&self) -> Option<&Arc<RenderImage>> {
        self.frame.as_ref()
    }

    /// Hands over the last picture of the page, which the caller must drop from the window.
    pub fn take_frame(&mut self) -> Option<Arc<RenderImage>> {
        self.frame.take()
    }

    pub fn error(&self) -> Option<SharedString> {
        match &self.status {
            Status::Running => None,
            Status::Failed(error) => Some(error.clone()),
            Status::Exited => Some("The page's browser process exited.".into()),
        }
    }

    /// Stops painting while nobody can see the page.
    pub fn set_hidden(&mut self, hidden: bool) {
        self.send(Command::Hidden(hidden));
    }

    fn is_inline(&self) -> bool {
        self.inline_window().is_some()
    }

    fn inline_window(&self) -> Option<InlineWindow> {
        self.embedding.and_then(|embedding| embedding.inline)
    }

    pub fn set_inline_window(&mut self, inline_window: InlineWindow, cx: &mut Context<Self>) {
        if let Some(embedding) = &mut self.embedding
            && embedding.inline != Some(inline_window)
        {
            embedding.inline = Some(inline_window);
            cx.notify();
        }
    }

    fn with_embedding(
        url: Url,
        embedding: Option<Embedding>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let _subscriptions = vec![
            cx.on_focus(&focus_handle, window, |this, _, _| {
                this.send(Command::Focus(true));
            }),
            cx.on_blur(&focus_handle, window, |this, _, _| {
                this.send(Command::Focus(false));
            }),
        ];
        cx.on_release_in(window, |this, window, _| {
            if let Some(frame) = this.frame.take() {
                window.drop_image(frame).log_err();
            }
        })
        .detach();
        let mut this = Self {
            address: url.to_string().into(),
            url,
            embedding,
            title: None,
            focus_handle,
            status: Status::Running,
            frame: None,
            content_bounds: None,
            sent_size: None,
            shown_height: None,
            cursor: CursorStyle::Arrow,
            is_loading: true,
            can_go_back: false,
            can_go_forward: false,
            commands: None,
            _host: None,
            _frame_file: None,
            _tasks: Vec::new(),
            _subscriptions,
        };
        if let Err(error) = this.start_host(window, cx) {
            log::error!("failed to start the browser host: {error:#}");
            this.status = Status::Failed(format!("{error:#}").into());
        }
        this
    }

    fn start_host(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Result<()> {
        let executable = host_executable().with_context(|| {
            format!(
                "{HOST_EXECUTABLE_NAME} isn't built; a plain `cargo build` (without `-p`) \
                 builds it next to `graft`"
            )
        })?;
        let frame_file = FrameFile::create()?;
        let mut command = smol::process::Command::new(executable);
        #[cfg(windows)]
        {
            // The host is a console program; without this, Windows opens a
            // console window for it.
            use smol::process::windows::CommandExt as _;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
            // By default Chromium on Windows also logs to a file in the
            // host's profile and keeps it open until the host exits, so the
            // host could never remove its profile. This must be on the real
            // command line: Chromium sets up logging before CEF lets the host
            // add switches.
            command.arg("--enable-logging=stderr");
        }
        let mut host = command
            .arg(format!("--graft-url={}", self.url))
            .arg(format!("--graft-frame-file={}", frame_file.path.display()))
            .args(self.embedding.into_iter().flat_map(|embedding| {
                let color = gpui::Rgba::from(embedding.background);
                let byte = |channel: f32| (channel.clamp(0., 1.) * 255.).round() as u8;
                [
                    protocol::ISOLATED_ARGUMENT.to_string(),
                    format!(
                        "{}ff{:02x}{:02x}{:02x}",
                        protocol::BACKGROUND_ARGUMENT,
                        byte(color.r),
                        byte(color.g),
                        byte(color.b)
                    ),
                ]
            }))
            .stdin(smol::process::Stdio::piped())
            .stdout(smol::process::Stdio::piped())
            .stderr(smol::process::Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("starting {}", executable.display()))?;
        let mut stdin = host.stdin.take().context("host has no stdin")?;
        let stdout = host.stdout.take().context("host has no stdout")?;

        let (command_sender, command_receiver) = smol::channel::unbounded::<Command>();
        let writer = cx.background_spawn(async move {
            while let Ok(command) = command_receiver.recv().await {
                let result = async {
                    let mut line = serde_json::to_string(&command)?;
                    line.push('\n');
                    stdin.write_all(line.as_bytes()).await?;
                    stdin.flush().await?;
                    anyhow::Ok(())
                }
                .await;
                if let Err(error) = result {
                    log::error!("failed to send to the browser host: {error:#}");
                    break;
                }
            }
        });

        let frame = frame_file.file.clone();
        let reader = cx.spawn_in(window, async move |this, cx| {
            let mut lines = BufReader::new(stdout).lines();
            while let Some(line) = smol::stream::StreamExt::next(&mut lines).await {
                let event = match line
                    .map_err(anyhow::Error::from)
                    .and_then(|line| Ok(serde_json::from_str::<Event>(&line)?))
                {
                    Ok(event) => event,
                    Err(error) => {
                        log::error!("bad message from the browser host: {error:#}");
                        continue;
                    }
                };
                let result = if let Event::Frame { width, height } = event {
                    let frame = frame.clone();
                    let image = cx
                        .background_spawn(async move { read_frame(&frame, width, height) })
                        .await;
                    this.update_in(cx, |this, window, cx| {
                        this.send(Command::FrameConsumed);
                        match image {
                            Ok(image) => this.show_frame(image, window, cx),
                            Err(error) => log::error!("failed to read a browser frame: {error:#}"),
                        }
                    })
                } else {
                    this.update(cx, |this, cx| this.handle_event(event, cx))
                };
                if result.is_err() {
                    return;
                }
            }
            this.update(cx, |this, cx| {
                this.status = Status::Exited;
                this.commands = None;
                cx.emit(BrowserViewEvent::Exited);
                cx.notify();
            })
            .ok();
        });

        self.commands = Some(command_sender);
        self._host = Some(host);
        self._frame_file = Some(frame_file);
        self._tasks = vec![writer, reader];
        Ok(())
    }

    fn send(&self, command: Command) {
        if let Some(commands) = &self.commands {
            commands.try_send(command).log_err();
        }
    }

    fn show_frame(&mut self, image: Arc<RenderImage>, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .inline_window()
            .is_some_and(|inline| inline.fit_content)
        {
            // The frame ends where the content does, so the height and the picture change together.
            let height = px(image.size(0).height.0 as f32 / window.scale_factor());
            if self.shown_height.replace(height) != Some(height) {
                cx.emit(BrowserViewEvent::ContentHeight(height));
            }
        }
        if let Some(previous) = self.frame.replace(image) {
            // Every frame is a new image, so release the previous one from the
            // sprite atlas instead of letting frames pile up there.
            window.drop_image(previous).log_err();
        } else {
            cx.emit(BrowserViewEvent::Ready);
        }
        cx.notify();
    }

    fn handle_event(&mut self, event: Event, cx: &mut Context<Self>) {
        match event {
            Event::Frame { .. } => {}
            Event::ContentHeight(height) => {
                let height = px(height as f32);
                match self.inline_window() {
                    Some(inline) if inline.fit_content => {
                        if height == inline.height {
                            cx.emit(BrowserViewEvent::FillsWindow);
                        }
                    }
                    _ => cx.emit(BrowserViewEvent::ContentHeight(height)),
                }
            }
            Event::Title(title) => {
                self.title = (!title.is_empty()).then(|| title.into());
                cx.emit(BrowserViewEvent::TitleChanged);
            }
            Event::Address(address) => {
                self.address = address.into();
                cx.emit(BrowserViewEvent::TitleChanged);
            }
            Event::LoadingState {
                is_loading,
                can_go_back,
                can_go_forward,
            } => {
                self.is_loading = is_loading;
                self.can_go_back = can_go_back;
                self.can_go_forward = can_go_forward;
            }
            Event::Cursor(cursor) => {
                self.cursor = match cursor {
                    protocol::Cursor::Default => CursorStyle::Arrow,
                    protocol::Cursor::Pointer => CursorStyle::PointingHand,
                    protocol::Cursor::Text => CursorStyle::IBeam,
                    protocol::Cursor::Move => CursorStyle::ClosedHand,
                    protocol::Cursor::ResizeColumn => CursorStyle::ResizeLeftRight,
                    protocol::Cursor::ResizeRow => CursorStyle::ResizeUpDown,
                    protocol::Cursor::NotAllowed => CursorStyle::OperationNotAllowed,
                    protocol::Cursor::Crosshair => CursorStyle::Crosshair,
                };
            }
        }
        cx.notify();
    }

    fn set_content_bounds(&mut self, bounds: Bounds<Pixels>, scale_factor: f32) {
        self.content_bounds = Some(bounds);
        let width = f32::from(bounds.size.width).round().max(1.) as u32;
        let inline_window = self.inline_window();
        let height = inline_window.map_or(bounds.size.height, |inline| inline.height);
        let height = f32::from(height).round().max(1.) as u32;
        let fit_content = inline_window.is_some_and(|inline| inline.fit_content);
        let new_size = (width, height, scale_factor, fit_content);
        if self.sent_size != Some(new_size) {
            self.sent_size = Some(new_size);
            self.send(Command::Resize {
                width,
                height,
                scale_factor,
                fit_content,
            });
        }
    }

    fn local_position(&self, position: Point<Pixels>) -> (i32, i32) {
        let origin = self
            .content_bounds
            .map(|bounds| bounds.origin)
            .unwrap_or_default();
        let local = position - origin;
        (
            f32::from(local.x).round() as i32,
            f32::from(local.y).round() as i32,
        )
    }

    fn mouse_button(
        &mut self,
        position: Point<Pixels>,
        button: MouseButton,
        up: bool,
        click_count: usize,
        modifiers: &Modifiers,
    ) {
        let button = match button {
            MouseButton::Left => protocol::MouseButton::Left,
            MouseButton::Middle => protocol::MouseButton::Middle,
            MouseButton::Right => protocol::MouseButton::Right,
            MouseButton::Navigate(_) => return,
        };
        let (x, y) = self.local_position(position);
        self.send(Command::MouseButton {
            x,
            y,
            button,
            up,
            click_count: click_count.max(1) as i32,
            modifiers: cef_modifiers(modifiers, None),
        });
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if self.is_inline() && keystroke.key == "escape" {
            window.blur(cx);
            cx.stop_propagation();
            return;
        }
        let modifiers = cef_modifiers(&keystroke.modifiers, None);
        if let Some(key_code) = windows_key_code(&keystroke.key) {
            self.send(Command::Key {
                key_code,
                down: true,
                modifiers,
            });
        }
        let has_shortcut_modifier =
            keystroke.modifiers.control || keystroke.modifiers.alt || keystroke.modifiers.platform;
        let text = match keystroke.key.as_str() {
            "enter" => Some("\r"),
            _ => keystroke.key_char.as_deref(),
        };
        if let (false, Some(text)) = (has_shortcut_modifier, text) {
            for character in text.encode_utf16() {
                self.send(Command::Character {
                    character,
                    modifiers,
                });
            }
        }
        // Keys with modifiers stay available to Graft's own key bindings
        // (closing the tab, switching panes, the command palette...).
        if !has_shortcut_modifier {
            cx.stop_propagation();
        }
    }

    fn key_up(&mut self, event: &KeyUpEvent) {
        if let Some(key_code) = windows_key_code(&event.keystroke.key) {
            self.send(Command::Key {
                key_code,
                down: false,
                modifiers: cef_modifiers(&event.keystroke.modifiers, None),
            });
        }
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let url = self.url.clone();
        h_flex()
            .w_full()
            .px_2()
            .py_1()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .child(
                IconButton::new("browser-back", IconName::ArrowLeft)
                    .icon_size(IconSize::Small)
                    .disabled(!self.can_go_back)
                    .tooltip(Tooltip::text("Back"))
                    .on_click(cx.listener(|this, _, _, _| this.send(Command::GoBack))),
            )
            .child(
                IconButton::new("browser-forward", IconName::ArrowRight)
                    .icon_size(IconSize::Small)
                    .disabled(!self.can_go_forward)
                    .tooltip(Tooltip::text("Forward"))
                    .on_click(cx.listener(|this, _, _, _| this.send(Command::GoForward))),
            )
            .child(
                IconButton::new("browser-reload", IconName::RotateCw)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::text("Reload"))
                    .on_click(cx.listener(|this, _, _, _| this.send(Command::Reload))),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Label::new(self.address.clone())
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .truncate(),
                ),
            )
            .child(
                IconButton::new("browser-open-externally", IconName::ArrowUpRight)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::text("Open in Browser"))
                    .on_click(move |_, _, cx| cx.open_url(url.as_str())),
            )
    }

    fn render_content(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let frame = self.frame.clone();
        let message = match &self.status {
            Status::Running => None,
            Status::Failed(error) => Some(error.clone()),
            Status::Exited => Some("The page's browser process exited.".into()),
        };
        div()
            .id("browser-content")
            .relative()
            .flex_1()
            .w_full()
            .min_h_0()
            .overflow_hidden()
            .bg(self
                .embedding
                .map_or(gpui::white(), |embedding| embedding.background))
            .cursor(self.cursor)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus_handle, cx);
                    this.mouse_button(
                        event.position,
                        event.button,
                        false,
                        event.click_count,
                        &event.modifiers,
                    );
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, _, _| {
                    this.mouse_button(
                        event.position,
                        event.button,
                        false,
                        event.click_count,
                        &event.modifiers,
                    );
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|this, event: &MouseDownEvent, _, _| {
                    this.mouse_button(
                        event.position,
                        event.button,
                        false,
                        event.click_count,
                        &event.modifiers,
                    );
                }),
            )
            .capture_any_mouse_up(cx.listener(|this, event: &MouseUpEvent, _, _| {
                this.mouse_button(
                    event.position,
                    event.button,
                    true,
                    event.click_count,
                    &event.modifiers,
                );
            }))
            .on_mouse_move(cx.listener(|this, event: &gpui::MouseMoveEvent, _, _| {
                let (x, y) = this.local_position(event.position);
                this.send(Command::MouseMove {
                    x,
                    y,
                    modifiers: cef_modifiers(&event.modifiers, event.pressed_button),
                });
            }))
            .on_hover(cx.listener(|this, hovered: &bool, window, _| {
                if !*hovered {
                    let (x, y) = this.local_position(window.mouse_position());
                    this.send(Command::MouseLeave { x, y, modifiers: 0 });
                }
            }))
            .on_scroll(cx.listener(|this, event: &ScrollEvent, window, cx| {
                if this.is_inline() && !this.focus_handle.is_focused(window) {
                    return;
                }
                let delta = event.delta.pixel_delta(px(40.));
                let (x, y) = this.local_position(event.position);
                this.send(Command::Wheel {
                    x,
                    y,
                    delta_x: f32::from(delta.x).round() as i32,
                    delta_y: f32::from(delta.y).round() as i32,
                    modifiers: cef_modifiers(&event.modifiers, None),
                });
                cx.stop_propagation();
            }))
            .child(
                canvas(
                    move |bounds, window, cx| {
                        let scale_factor = window.scale_factor();
                        this.update(cx, |this, _| this.set_content_bounds(bounds, scale_factor))
                            .ok();
                    },
                    move |bounds, _, window, _| {
                        let Some(frame) = frame else {
                            return;
                        };
                        let scale_factor = window.scale_factor();
                        let frame_size = frame.size(0);
                        let image_bounds = Bounds::new(
                            bounds.origin,
                            size(
                                px(frame_size.width.0 as f32 / scale_factor),
                                px(frame_size.height.0 as f32 / scale_factor),
                            ),
                        );
                        window
                            .paint_image(bounds, image_bounds, Corners::default(), frame, 0, false)
                            .log_err();
                    },
                )
                .size_full(),
            )
            .when_some(message, |this, message| {
                this.child(
                    v_flex()
                        .absolute()
                        .inset_0()
                        .p_4()
                        .gap_2()
                        .bg(cx.theme().colors().editor_background)
                        .child(Label::new("Can't show this page in Graft"))
                        .child(Label::new(message).color(Color::Muted)),
                )
            })
    }
}

fn cef_modifiers(modifiers: &Modifiers, pressed_button: Option<MouseButton>) -> u32 {
    let mut flags = 0;
    if modifiers.shift {
        flags |= protocol::MODIFIER_SHIFT;
    }
    if modifiers.control {
        flags |= protocol::MODIFIER_CONTROL;
    }
    if modifiers.alt {
        flags |= protocol::MODIFIER_ALT;
    }
    if modifiers.platform {
        flags |= protocol::MODIFIER_COMMAND;
    }
    match pressed_button {
        Some(MouseButton::Left) => flags |= protocol::MODIFIER_LEFT_BUTTON,
        Some(MouseButton::Middle) => flags |= protocol::MODIFIER_MIDDLE_BUTTON,
        Some(MouseButton::Right) => flags |= protocol::MODIFIER_RIGHT_BUTTON,
        _ => {}
    }
    flags
}

/// Maps a GPUI key name to the Windows virtual key code Chromium expects.
fn windows_key_code(key: &str) -> Option<i32> {
    let code = match key {
        "backspace" => 0x08,
        "tab" => 0x09,
        "enter" => 0x0D,
        "shift" => 0x10,
        "control" => 0x11,
        "alt" => 0x12,
        "escape" => 0x1B,
        "space" => 0x20,
        "pageup" => 0x21,
        "pagedown" => 0x22,
        "end" => 0x23,
        "home" => 0x24,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "insert" => 0x2D,
        "delete" => 0x2E,
        "-" => 0xBD,
        "=" => 0xBB,
        "," => 0xBC,
        "." => 0xBE,
        "/" => 0xBF,
        ";" => 0xBA,
        "'" => 0xDE,
        "[" => 0xDB,
        "]" => 0xDD,
        "\\" => 0xDC,
        "`" => 0xC0,
        _ => {
            let mut characters = key.chars();
            let first = characters.next()?;
            if let Some(number) = key.strip_prefix('f').and_then(|n| n.parse::<i32>().ok()) {
                return (1..=24).contains(&number).then_some(0x70 + number - 1);
            }
            if characters.next().is_some() || !first.is_ascii_alphanumeric() {
                return None;
            }
            first.to_ascii_uppercase() as i32
        }
    };
    Some(code)
}

impl EventEmitter<BrowserViewEvent> for BrowserView {}

impl Focusable for BrowserView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for BrowserView {
    type Event = BrowserViewEvent;

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(ItemEvent)) {
        match event {
            BrowserViewEvent::TitleChanged => f(ItemEvent::UpdateTab),
            BrowserViewEvent::ContentHeight(_)
            | BrowserViewEvent::FillsWindow
            | BrowserViewEvent::Ready
            | BrowserViewEvent::Exited => {}
        }
    }

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        if let Some(title) = &self.title {
            return title.clone();
        }
        self.url
            .path_segments()
            .and_then(|mut segments| segments.next_back())
            .filter(|name| !name.is_empty())
            .map(|name| SharedString::from(name.to_string()))
            .unwrap_or_else(|| self.address.clone())
    }

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::Public))
    }

    fn tab_tooltip_text(&self, _: &App) -> Option<SharedString> {
        Some(self.address.clone())
    }

    fn show_toolbar(&self) -> bool {
        false
    }
}

impl Render for BrowserView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("BrowserView")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().editor_background)
            .on_key_down(cx.listener(Self::key_down))
            .on_key_up(cx.listener(|this, event: &KeyUpEvent, _, _| this.key_up(event)))
            .when(!self.is_inline(), |this| {
                this.child(self.render_toolbar(cx))
            })
            .child(self.render_content(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_windows_key_code() {
        assert_eq!(windows_key_code("a"), Some(0x41));
        assert_eq!(windows_key_code("7"), Some(0x37));
        assert_eq!(windows_key_code("f5"), Some(0x74));
        assert_eq!(windows_key_code("enter"), Some(0x0D));
        assert_eq!(windows_key_code("é"), None);
        assert_eq!(windows_key_code("f99"), None);
    }
}
