//! A live HTML page that an agent shows in the conversation. Every running page is a browser
//! process, so a page only runs while the user can see it and shows its last picture otherwise.

use std::{
    path::PathBuf,
    sync::{Arc, LazyLock},
    time::{Duration, Instant, SystemTime},
};

use acp_thread::{ToolCall, ToolCallStatus};
use agent_mods::{ShowVisualizationInput, VisualizationLibrary};
use anyhow::{Context as _, Result};
use browser_view::{BrowserView, BrowserViewEvent, Embedding, InlineWindow};
use gpui::{
    Bounds, Context, Corners, Entity, EventEmitter, Focusable as _, Hsla, Pixels, RenderImage,
    Subscription, Task, WeakEntity, Window, canvas, ease_out_quint, px, size,
};
use regex::Regex;
use settings::Settings as _;
use theme::Appearance;
use theme_settings::ThemeSettings;
use ui::{Tooltip, prelude::*};
use url::Url;
use util::ResultExt as _;
use workspace::{Workspace, notifications::DetachAndPromptErr as _};

const D3: &str = include_str!("visualization/d3.min.js");
const CHART_JS: &str = include_str!("visualization/chart.min.js");
const CHART_JS_COLORS: &str = "{
  const style = getComputedStyle(document.documentElement);
  Chart.defaults.color = style.getPropertyValue('--muted');
  Chart.defaults.borderColor = style.getPropertyValue('--border');
  Chart.defaults.font.family = style.getPropertyValue('--font');
}";
const HEIGHT_SCRIPT: &str = include_str!("visualization/height.js");

const INITIAL_HEIGHT: Pixels = px(320.);
const MIN_HEIGHT: Pixels = px(40.);
const MAX_HEIGHT: Pixels = px(1200.);
const RESIZE_DURATION: Duration = Duration::from_millis(180);
/// How long a page must stay in view before it starts, so scrolling past it costs nothing.
const START_DELAY: Duration = Duration::from_millis(250);
const VISIBILITY_INTERVAL: Duration = Duration::from_millis(1500);
/// How long a redraw can take to reach a visible page.
const PROBE_TIME: Duration = Duration::from_millis(500);
/// How long a page out of view keeps its process, and with it what the user did in it.
const KEEP_HIDDEN: Duration = Duration::from_secs(120);
const KEEP_PAGE_FILES: Duration = Duration::from_secs(24 * 60 * 60);

/// Whether a page asks how tall its window is. Such a page needs a window of the height it shows
/// at, while any other page can have a taller one that never changes.
fn depends_on_window_height(html: &str) -> bool {
    static WINDOW_HEIGHT: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(
            r"(?i-u)\d[dsl]?v(h|b|min|max)\b|\binnerHeight\b|\bdocumentElement\.clientHeight\b",
        )
        .log_err()
    });
    WINDOW_HEIGHT
        .as_ref()
        .is_some_and(|window_height| window_height.is_match(html))
}

pub(crate) fn is_visualization(tool_call: &ToolCall) -> bool {
    matches!(tool_call.status(), ToolCallStatus::Completed)
        && agent_mods::is_visualization_call(
            tool_call.tool_name.as_deref(),
            tool_call.raw_input.as_ref(),
        )
}

/// Tests must not start browsers by themselves, so there the host has to be named.
fn can_run_pages() -> bool {
    browser_view::is_available()
        && (!cfg!(test) || std::env::var_os("GRAFT_BROWSER_HOST").is_some())
}

struct PageTheme {
    is_dark: bool,
    /// CSS variables and their values.
    variables: Vec<(&'static str, String)>,
}

impl PageTheme {
    fn current(cx: &App) -> Self {
        let theme = cx.theme();
        let colors = theme.colors();
        let status = theme.status();
        let settings = ThemeSettings::get_global(cx);
        let color = |color: Hsla| {
            let color = gpui::Rgba::from(colors.editor_background.blend(color));
            let byte = |channel: f32| (channel.clamp(0., 1.) * 255.).round() as u8;
            format!(
                "#{:02x}{:02x}{:02x}",
                byte(color.r),
                byte(color.g),
                byte(color.b)
            )
        };
        let font = |family: &str, fallback: &str| {
            format!("'{}', {fallback}", family.replace(['\'', '\\', '<'], ""))
        };
        Self {
            is_dark: theme.appearance() == Appearance::Dark,
            variables: vec![
                ("background", color(colors.editor_background)),
                ("surface", color(colors.element_background)),
                ("border", color(colors.border)),
                ("text", color(colors.text)),
                ("muted", color(colors.text_muted)),
                ("accent", color(colors.text_accent)),
                ("success", color(status.success)),
                ("warning", color(status.warning)),
                ("error", color(status.error)),
                (
                    "font",
                    font(&settings.ui_font.family, "system-ui, sans-serif"),
                ),
                (
                    "font-mono",
                    font(&settings.buffer_font.family, "ui-monospace, monospace"),
                ),
            ],
        }
    }
}

/// Wraps what the agent wrote in a page with the user's theme and the libraries. The policy keeps
/// the page off the network in any browser it opens in, not only in Graft.
fn build_page(input: &ShowVisualizationInput, theme: &PageTheme, fit_content: bool) -> String {
    // The window is taller than what shows of it, so fixed elements have to go by the body.
    let fixed_elements = if fit_content {
        "<style>body { transform: translate(0); }</style>\n"
    } else {
        ""
    };
    let variables = theme
        .variables
        .iter()
        .map(|(name, value)| format!("--{name}: {value};"))
        .collect::<String>();
    let libraries = input
        .libraries
        .iter()
        .map(|library| {
            let (source, setup) = match library {
                VisualizationLibrary::D3 => (D3, ""),
                // Its default colors are for a white page.
                VisualizationLibrary::ChartJs => (CHART_JS, CHART_JS_COLORS),
            };
            format!("<script>{source}\n{setup}</script>\n")
        })
        .collect::<String>();
    let title = input
        .title
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let color_scheme = if theme.is_dark { "dark" } else { "light" };
    let html = &input.html;
    format!(
        r#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline' 'unsafe-eval' data: blob:; style-src 'unsafe-inline' data:; img-src data: blob:; font-src data:; media-src data: blob:; worker-src data: blob:; connect-src data: blob:; form-action 'none'; base-uri 'none'">
<meta name="viewport" content="width=device-width">
<title>{title}</title>
<style>
:root {{ color-scheme: {color_scheme}; {variables} }}
*, *::before, *::after {{ box-sizing: border-box; }}
body {{ margin: 0; padding: 12px; background: var(--background); color: var(--text); font: 14px/1.5 var(--font); }}
</style>
{fixed_elements}{libraries}<script>{HEIGHT_SCRIPT}</script>
</head>
<body>
{html}
</body>
</html>
"#
    )
}

/// Writes the page where a browser can open it and removes old ones.
fn write_page(page: String) -> Result<Url> {
    use std::hash::{Hash as _, Hasher as _};

    let directory = paths::temp_dir().join("visualizations");
    std::fs::create_dir_all(&directory)
        .with_context(|| format!("creating {}", directory.display()))?;
    for entry in std::fs::read_dir(&directory)? {
        let entry = entry?;
        let is_old = entry
            .metadata()?
            .modified()
            .ok()
            .and_then(|modified| SystemTime::now().duration_since(modified).ok())
            .is_some_and(|age| age > KEEP_PAGE_FILES);
        if is_old {
            std::fs::remove_file(entry.path()).log_err();
        }
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    page.hash(&mut hasher);
    let path = directory.join(format!("{:016x}.html", hasher.finish()));
    std::fs::write(&path, page).with_context(|| format!("writing {}", path.display()))?;
    Url::from_file_path(&path)
        .ok()
        .with_context(|| format!("{} is no absolute path", path.display()))
}

pub(crate) struct VisualizationView {
    input: ShowVisualizationInput,
    workspace: WeakEntity<Workspace>,
    browser: Option<Entity<BrowserView>>,
    /// The last picture of a page that doesn't run now.
    picture: Option<Arc<RenderImage>>,
    content_height: Option<Pixels>,
    /// The height the page shows at now, on its way to the height it needs.
    shown_height: Pixels,
    resize: Option<ResizeAnimation>,
    depends_on_window_height: bool,
    /// The theme the running page was made for.
    theme_id: Option<String>,
    error: Option<SharedString>,
    /// Whether the page was painted in view since the last probe.
    seen: bool,
    hidden_since: Option<Instant>,
    starting: Option<Task<()>>,
    lifecycle: Option<Task<()>>,
    browser_events: Option<Subscription>,
}

struct ResizeAnimation {
    from: Pixels,
    started_at: Instant,
}

pub(crate) enum VisualizationEvent {
    /// The page changes its height while the user works with it, so it must stay where it is.
    ResizedInUse,
}

impl EventEmitter<VisualizationEvent> for VisualizationView {}

#[cfg(test)]
#[derive(Debug, PartialEq)]
pub(crate) enum VisualizationState {
    NotStarted,
    Starting,
    Running(Pixels),
    Paused,
    Picture,
}

impl VisualizationView {
    pub(crate) fn new(
        input: ShowVisualizationInput,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.on_release_in(window, |this, window, _| {
            if let Some(picture) = this.picture.take() {
                window.drop_image(picture).log_err();
            }
        })
        .detach();
        let depends_on_window_height = depends_on_window_height(&input.html);
        let mut this = Self {
            input,
            workspace,
            browser: None,
            picture: None,
            content_height: None,
            shown_height: INITIAL_HEIGHT,
            resize: None,
            depends_on_window_height,
            theme_id: None,
            error: None,
            seen: false,
            hidden_since: None,
            starting: None,
            lifecycle: None,
            browser_events: None,
        };
        this.shown_height = this.height();
        this
    }

    #[cfg(test)]
    pub(crate) fn state(&self, cx: &App) -> VisualizationState {
        match &self.browser {
            Some(_) if self.hidden_since.is_some() => VisualizationState::Paused,
            Some(browser) if browser.read(cx).frame().is_some() => {
                VisualizationState::Running(self.height())
            }
            Some(_) => VisualizationState::Starting,
            None if self.picture.is_some() => VisualizationState::Picture,
            None => VisualizationState::NotStarted,
        }
    }

    fn height(&self) -> Pixels {
        self.input
            .height
            .map(|height| px(height as f32))
            .or(self.content_height)
            .unwrap_or(INITIAL_HEIGHT)
            .clamp(MIN_HEIGHT, MAX_HEIGHT)
    }

    #[cfg(test)]
    pub(crate) fn shown_height(&self) -> Pixels {
        self.shown_height
    }

    fn inline_window(&self) -> InlineWindow {
        let fit_content = self.input.height.is_none() && !self.depends_on_window_height;
        InlineWindow {
            height: if fit_content {
                MAX_HEIGHT
            } else {
                self.height()
            },
            fit_content,
        }
    }

    /// Moves the block to the height the page needs.
    fn resize(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let inline_window = self.inline_window();
        if let Some(browser) = &self.browser {
            browser.update(cx, |browser, cx| {
                browser.set_inline_window(inline_window, cx)
            });
        }
        if self.shown_height == self.height() {
            self.resize = None;
            return;
        }
        let is_running = self.resize.is_some();
        self.resize = Some(ResizeAnimation {
            from: self.shown_height,
            started_at: cx.background_executor().now(),
        });
        if cx.reduce_motion() {
            self.step_resize(window, cx);
        } else if !is_running {
            cx.on_next_frame(window, Self::step_resize);
        }
    }

    fn step_resize(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(resize) = &self.resize else {
            return;
        };
        let target = self.height();
        let elapsed = cx
            .background_executor()
            .now()
            .saturating_duration_since(resize.started_at);
        let progress = elapsed.as_secs_f32() / RESIZE_DURATION.as_secs_f32();
        if progress >= 1. || cx.reduce_motion() {
            self.shown_height = target;
            self.resize = None;
        } else {
            self.shown_height =
                (resize.from + (target - resize.from) * ease_out_quint()(progress)).round();
            cx.on_next_frame(window, Self::step_resize);
        }
        // The list follows its end again whenever it's there, so every step has to say this.
        if self
            .browser
            .as_ref()
            .is_some_and(|browser| browser.focus_handle(cx).is_focused(window))
        {
            cx.emit(VisualizationEvent::ResizedInUse);
        }
        cx.notify();
    }

    /// Called while painting a page that is in view.
    fn note_seen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.seen = true;
        if self.hidden_since.take().is_some()
            && let Some(browser) = &self.browser
        {
            browser.update(cx, |browser, _| browser.set_hidden(false));
        }
        if self.lifecycle.is_none() && can_run_pages() {
            self.lifecycle = Some(self.watch_visibility(window, cx));
        }
    }

    /// GPUI doesn't tell when an element goes out of view. Notifying redraws the page if it's still
    /// on screen, so a page that isn't painted after that is out of view.
    fn watch_visibility(&self, window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            let mut wait = START_DELAY;
            loop {
                cx.background_executor().timer(wait).await;
                wait = VISIBILITY_INTERVAL;
                let probe = this.update(cx, |this, cx| {
                    this.seen = false;
                    cx.notify();
                });
                if probe.is_err() {
                    return;
                }
                cx.background_executor().timer(PROBE_TIME).await;
                let keep_watching =
                    this.update_in(cx, |this, window, cx| this.update_lifecycle(window, cx));
                if !matches!(keep_watching, Ok(true)) {
                    return;
                }
            }
        })
    }

    /// Starts, pauses or ends the page's process. Returns whether to keep watching.
    fn update_lifecycle(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.seen {
            let theme_changed = self
                .theme_id
                .as_ref()
                .is_some_and(|theme_id| *theme_id != cx.theme().id);
            if self.browser.is_none() || theme_changed {
                self.start(window, cx);
            }
            return true;
        }
        let now = cx.background_executor().now();
        if let Some(browser) = &self.browser {
            let hidden_since = *self.hidden_since.get_or_insert_with(|| {
                browser.update(cx, |browser, _| browser.set_hidden(true));
                now
            });
            if now.saturating_duration_since(hidden_since) < KEEP_HIDDEN {
                return true;
            }
        }
        self.stop(window, cx);
        self.lifecycle = None;
        false
    }

    fn stop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.starting = None;
        self.browser_events = None;
        self.hidden_since = None;
        self.theme_id = None;
        if let Some(browser) = self.browser.take()
            && let Some(picture) = browser.update(cx, |browser, _| browser.take_frame())
            && let Some(previous) = self.picture.replace(picture)
        {
            window.drop_image(previous).log_err();
        }
        cx.notify();
    }

    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.starting.is_some() {
            return;
        }
        self.stop(window, cx);
        self.error = None;
        self.theme_id = Some(cx.theme().id.clone());
        let page = self.write_page(cx);
        self.starting = Some(cx.spawn_in(window, async move |this, cx| {
            let url = page.await;
            this.update_in(cx, |this, window, cx| {
                this.starting = None;
                match url {
                    Ok(url) => this.show_page(url, window, cx),
                    Err(error) => {
                        this.error = Some(format!("{error:#}").into());
                        cx.notify();
                    }
                }
            })
            .log_err();
        }));
    }

    fn show_page(&mut self, url: Url, window: &mut Window, cx: &mut Context<Self>) {
        let embedding = Embedding {
            background: cx.theme().colors().editor_background,
            inline: Some(self.inline_window()),
        };
        let browser = cx.new(|cx| BrowserView::isolated(url, embedding, window, cx));
        self.browser_events =
            Some(
                cx.subscribe_in(&browser, window, |this, _, event, window, cx| {
                    match event {
                        BrowserViewEvent::ContentHeight(height) => {
                            this.content_height = Some(*height);
                            this.resize(window, cx);
                        }
                        BrowserViewEvent::FillsWindow => {
                            this.depends_on_window_height = true;
                            this.resize(window, cx);
                        }
                        BrowserViewEvent::Ready => {
                            if let Some(picture) = this.picture.take() {
                                window.drop_image(picture).log_err();
                            }
                        }
                        BrowserViewEvent::Exited | BrowserViewEvent::TitleChanged => {}
                    }
                    cx.notify();
                }),
            );
        self.browser = Some(browser);
        cx.notify();
    }

    fn write_page(&self, cx: &App) -> Task<Result<Url>> {
        let input = self.input.clone();
        let theme = PageTheme::current(cx);
        let fit_content = self.inline_window().fit_content;
        cx.background_spawn(async move { write_page(build_page(&input, &theme, fit_content)) })
    }

    fn open_in_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let page = self.write_page(cx);
        let workspace = self.workspace.clone();
        let background = cx.theme().colors().editor_background;
        cx.spawn_in(window, async move |_, cx| {
            let url = page.await?;
            workspace.update_in(cx, |workspace, window, cx| {
                browser_view::open_isolated(url, background, workspace, window, cx)
            })
        })
        .detach_and_prompt_err("Failed to open the page", window, cx, |error, _, _| {
            Some(format!("{error:#}"))
        });
    }

    fn open_in_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let page = self.write_page(cx);
        cx.spawn_in(window, async move |_, cx| {
            let url = page.await?;
            cx.update(|_, cx| cx.open_url(url.as_str()))
        })
        .detach_and_prompt_err("Failed to open the page", window, cx, |error, _, _| {
            Some(format!("{error:#}"))
        });
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let page = build_page(&self.input, &PageTheme::current(cx), false);
        let name = self
            .input
            .title
            .chars()
            .map(|character| {
                if character.is_alphanumeric() {
                    character
                } else {
                    '-'
                }
            })
            .collect::<String>();
        let directory = self
            .workspace
            .upgrade()
            .and_then(|workspace| workspace.read(cx).root_paths(cx).first().cloned())
            .map_or_else(
                || paths::home_dir().clone(),
                |path| PathBuf::from(path.as_ref()),
            );
        let path = cx.prompt_for_new_path(&directory, Some(&format!("{name}.html")));
        cx.spawn_in(window, async move |_, cx| {
            let Some(path) = path.await?? else {
                return anyhow::Ok(());
            };
            cx.background_spawn(async move {
                std::fs::write(&path, page).with_context(|| format!("writing {}", path.display()))
            })
            .await
        })
        .detach_and_prompt_err("Failed to save the page", window, cx, |error, _, _| {
            Some(format!("{error:#}"))
        });
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let can_run = can_run_pages();
        h_flex()
            .px_2()
            .py_1()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                div().flex_1().min_w_0().child(
                    Label::new(self.input.title.clone())
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .truncate(),
                ),
            )
            .when(can_run, |this| {
                this.child(
                    IconButton::new("visualization-restart", IconName::RotateCw)
                        .icon_size(IconSize::XSmall)
                        .icon_color(Color::Muted)
                        .tooltip(Tooltip::text("Start Again"))
                        .on_click(cx.listener(|this, _, window, cx| this.start(window, cx))),
                )
                .child(
                    IconButton::new("visualization-open", IconName::Maximize)
                        .icon_size(IconSize::XSmall)
                        .icon_color(Color::Muted)
                        .tooltip(Tooltip::text("Open in Tab"))
                        .on_click(cx.listener(|this, _, window, cx| this.open_in_tab(window, cx))),
                )
            })
            .child(
                IconButton::new("visualization-open-in-browser", IconName::ArrowUpRight)
                    .icon_size(IconSize::XSmall)
                    .icon_color(Color::Muted)
                    .tooltip(Tooltip::text("Open in Browser"))
                    .on_click(cx.listener(|this, _, window, cx| this.open_in_browser(window, cx))),
            )
            .child(
                IconButton::new("visualization-save", IconName::Download)
                    .icon_size(IconSize::XSmall)
                    .icon_color(Color::Muted)
                    .tooltip(Tooltip::text("Save as HTML"))
                    .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
            )
    }

    fn render_message(&self, message: impl Into<SharedString>) -> gpui::AnyElement {
        div()
            .p_2()
            .child(
                Label::new(message)
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .into_any_element()
    }

    fn render_page(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        if !can_run_pages() {
            return self.render_message(
                "This Graft has no browser host, so the page can only open in your browser.",
            );
        }
        let error = self.error.clone().or_else(|| {
            self.browser
                .as_ref()
                .and_then(|browser| browser.read(cx).error())
        });
        if let Some(error) = error {
            return self.render_message(format!("Can't show this page here: {error}"));
        }
        let this = cx.entity().downgrade();
        let is_painted = self
            .browser
            .as_ref()
            .is_some_and(|browser| browser.read(cx).frame().is_some());
        let picture = self.picture.clone().filter(|_| !is_painted);
        div()
            .relative()
            .w_full()
            .h(self.shown_height)
            .overflow_hidden()
            .children(self.browser.clone())
            .child(
                canvas(
                    move |bounds, window, cx| {
                        let in_view = !bounds.intersect(&window.content_mask().bounds).is_empty();
                        if in_view {
                            this.update(cx, |this, cx| this.note_seen(window, cx))
                                .log_err();
                        }
                    },
                    move |bounds, _, window, _| {
                        let Some(picture) = picture else {
                            return;
                        };
                        let scale_factor = window.scale_factor();
                        let picture_size = picture.size(0);
                        let picture_bounds = Bounds::new(
                            bounds.origin,
                            size(
                                px(picture_size.width.0 as f32 / scale_factor),
                                px(picture_size.height.0 as f32 / scale_factor),
                            ),
                        );
                        window
                            .paint_image(
                                bounds,
                                picture_bounds,
                                Corners::default(),
                                picture,
                                0,
                                false,
                            )
                            .log_err();
                    },
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
            .into_any_element()
    }
}

impl Render for VisualizationView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .mx_5()
            .my_1p5()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().colors().border)
            .bg(cx.theme().colors().editor_background)
            .overflow_hidden()
            .debug_selector(|| "visualization".into())
            .child(self.render_header(cx))
            .child(self.render_page(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_has_the_theme_the_libraries_and_no_network() {
        let input = ShowVisualizationInput {
            title: "Sales </title><script>".into(),
            html: "<div id=\"chart\"></div>".into(),
            libraries: vec![VisualizationLibrary::D3],
            height: None,
        };
        let theme = PageTheme {
            is_dark: true,
            variables: vec![("background", "#101010".into())],
        };
        let page = build_page(&input, &theme, true);
        assert!(page.contains("color-scheme: dark; --background: #101010;"));
        assert!(page.contains("<title>Sales &lt;/title&gt;&lt;script&gt;</title>"));
        assert!(page.contains("https://d3js.org"));
        assert!(!page.contains("Chart.js"));
        assert!(page.contains("default-src 'none'"));
        let policy = page.find("Content-Security-Policy").expect("a policy");
        let script = page.find("<script>").expect("a script");
        assert!(policy < script, "the policy must cover every script");
    }

    #[test]
    fn a_page_that_measures_its_window_is_recognized() {
        for html in [
            "<style>main { min-height: 100vh }</style>",
            "<style>main { height: calc(50DVH - 1px) }</style>",
            "<script>canvas.height = window.innerHeight</script>",
        ] {
            assert!(depends_on_window_height(html), "{html}");
        }
        for html in [
            "<style>main { height: 100px; width: 50vw }</style>",
            "<p>5 vhs tapes</p>",
        ] {
            assert!(!depends_on_window_height(html), "{html}");
        }
    }
}
