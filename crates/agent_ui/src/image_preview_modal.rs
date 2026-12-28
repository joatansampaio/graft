use std::{path::PathBuf, rc::Rc, sync::Arc};

use anyhow::{Context as _, Result};
use gpui::{
    App, ClickEvent, Context, DismissEvent, EventEmitter, FocusHandle, Focusable, ImageSource,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point, Resource,
    ScrollDelta, ScrollEvent, SharedString, Size, Window, img, point, px, size,
};
use ui::{CopyButton, Tooltip, prelude::*};
use workspace::ModalView;

const MIN_ZOOM: f32 = 0.25;
const MAX_ZOOM: f32 = 8.;
const ZOOM_STEP: f32 = 1.25;
/// The dialog takes this share of the window in each direction.
const WINDOW_SHARE: f32 = 0.85;
const HEADER_HEIGHT: f32 = 40.;
const CANVAS_PADDING: f32 = 16.;
const SCROLL_LINE_PIXELS: f32 = 20.;

/// Where the image comes from: a file the agent read or wrote, or the bytes a tool returned.
#[derive(Clone)]
pub(crate) enum PreviewImage {
    File(PathBuf),
    Bytes(Arc<gpui::Image>),
}

impl PreviewImage {
    fn source(&self) -> ImageSource {
        match self {
            Self::File(path) => ImageSource::Resource(Resource::Path(Arc::from(path.as_path()))),
            Self::Bytes(image) => ImageSource::Image(image.clone()),
        }
    }

    fn load(self) -> Result<Arc<gpui::Image>> {
        match self {
            Self::Bytes(image) => Ok(image),
            Self::File(path) => {
                let bytes =
                    std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
                // SVG is text, so its bytes don't say what it is.
                let format = match image::guess_format(&bytes) {
                    Ok(format) => gpui::ImageFormat::from_mime_type(format.to_mime_type())
                        .context("this image format can't be copied")?,
                    Err(_) if path.extension().is_some_and(|extension| extension == "svg") => {
                        gpui::ImageFormat::Svg
                    }
                    Err(error) => return Err(error.into()),
                };
                Ok(Arc::new(gpui::Image::from_bytes(format, bytes)))
            }
        }
    }

    fn natural_size(&self) -> Option<Size<u32>> {
        match self {
            Self::File(path) => crate::image_file_size(path),
            Self::Bytes(image) => image::ImageReader::new(std::io::Cursor::new(image.bytes()))
                .with_guessed_format()
                .ok()?
                .into_dimensions()
                .ok()
                .map(|(width, height)| size(width, height)),
        }
        .filter(|size| size.width > 0 && size.height > 0)
    }
}

/// A dialog that shows an image from the conversation larger, with zoom and pan, and a button
/// that opens it in a tab. Clicking an image in the thread opens it.
pub(crate) struct ImagePreviewModal {
    image: PreviewImage,
    title: SharedString,
    natural_size: Option<Size<u32>>,
    /// Relative to the size that fits the dialog.
    zoom: f32,
    pan: Point<Pixels>,
    drag_from: Option<Point<Pixels>>,
    open_in_tab: Rc<dyn Fn(&mut Window, &mut App)>,
    focus_handle: FocusHandle,
}

impl ImagePreviewModal {
    pub(crate) fn new(
        image: PreviewImage,
        title: SharedString,
        open_in_tab: Rc<dyn Fn(&mut Window, &mut App)>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            natural_size: image.natural_size(),
            image,
            title,
            zoom: 1.,
            pan: Point::default(),
            drag_from: None,
            open_in_tab,
            focus_handle: cx.focus_handle(),
        }
    }

    #[cfg(test)]
    pub(crate) fn zoom(&self) -> f32 {
        self.zoom
    }

    fn set_zoom(&mut self, zoom: f32, cx: &mut Context<Self>) {
        let zoom = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        // Keep the point at the center of the view in place while zooming.
        let ratio = zoom / self.zoom;
        self.pan = point(self.pan.x * ratio, self.pan.y * ratio);
        self.zoom = zoom;
        cx.notify();
    }

    fn reset(&mut self, cx: &mut Context<Self>) {
        self.zoom = 1.;
        self.pan = Point::default();
        cx.notify();
    }

    fn dismiss(&mut self, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn open_in_tab(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        (self.open_in_tab)(window, cx);
        cx.emit(DismissEvent);
    }

    fn on_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let delta = match event.delta {
            ScrollDelta::Pixels(pixels) => pixels,
            ScrollDelta::Lines(lines) => point(
                px(lines.x * SCROLL_LINE_PIXELS),
                px(lines.y * SCROLL_LINE_PIXELS),
            ),
        };
        if event.modifiers.control || event.modifiers.platform {
            let amount = f32::from(delta.y);
            let factor = if amount > 0. {
                1. + amount.abs() * 0.01
            } else {
                1. / (1. + amount.abs() * 0.01)
            };
            self.set_zoom(self.zoom * factor, cx);
        } else {
            self.pan += delta;
            cx.notify();
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => self.dismiss(cx),
            "+" | "=" => self.set_zoom(self.zoom * ZOOM_STEP, cx),
            "-" => self.set_zoom(self.zoom / ZOOM_STEP, cx),
            "0" => self.reset(cx),
            _ => cx.propagate(),
        }
    }
}

impl EventEmitter<DismissEvent> for ImagePreviewModal {}

impl Focusable for ImagePreviewModal {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ModalView for ImagePreviewModal {}

impl Render for ImagePreviewModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let dialog = size(
            viewport.width * WINDOW_SHARE,
            viewport.height * WINDOW_SHARE,
        );
        let canvas = size(
            dialog.width - px(CANVAS_PADDING * 2.),
            dialog.height - px(HEADER_HEIGHT + CANVAS_PADDING * 2.),
        );
        // The image never grows past its own size to fit; zooming in does that.
        let fitted = self.natural_size.map(|natural| {
            let width = natural.width as f32;
            let height = natural.height as f32;
            let scale = (f32::from(canvas.width) / width)
                .min(f32::from(canvas.height) / height)
                .min(1.);
            size(px(width * scale), px(height * scale))
        });
        let theme = cx.theme().colors();

        let image = match fitted {
            Some(fitted) => {
                let shown = size(fitted.width * self.zoom, fitted.height * self.zoom);
                let left = (canvas.width - shown.width) / 2. + self.pan.x;
                let top = (canvas.height - shown.height) / 2. + self.pan.y;
                img(self.image.source())
                    .absolute()
                    .left(left)
                    .top(top)
                    .w(shown.width)
                    .h(shown.height)
                    .into_any_element()
            }
            // Without its size, the image just fits the dialog.
            None => img(self.image.source())
                .size_full()
                .object_fit(gpui::ObjectFit::Contain)
                .into_any_element(),
        };

        v_flex()
            .id("image-preview")
            .key_context("ImagePreview")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .w(dialog.width)
            .h(dialog.height)
            .elevation_3(cx)
            // The usual border is close to the app's own colors, and an image can be too, so mix in
            // the text color, which stands out from the background in every theme.
            .border_color(theme.border.blend(theme.text.opacity(0.4)))
            .overflow_hidden()
            .child(
                h_flex()
                    .h(px(HEADER_HEIGHT))
                    .px_2()
                    .gap_1()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        Label::new(self.title.clone())
                            .size(LabelSize::Small)
                            .truncate()
                            .flex_1(),
                    )
                    .child(
                        IconButton::new("image-preview-zoom-out", IconName::Dash)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("Zoom Out (-)"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_zoom(this.zoom / ZOOM_STEP, cx)
                            })),
                    )
                    .child(
                        Button::new("image-preview-fit", format!("{:.0}%", self.zoom * 100.))
                            .label_size(LabelSize::Small)
                            .tooltip(Tooltip::text("Fit to the Dialog (0)"))
                            .on_click(cx.listener(|this, _, _, cx| this.reset(cx))),
                    )
                    .child(
                        IconButton::new("image-preview-zoom-in", IconName::Plus)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("Zoom In (+)"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_zoom(this.zoom * ZOOM_STEP, cx)
                            })),
                    )
                    .child(
                        CopyButton::new("image-preview-copy", "")
                            .tooltip_label("Copy Image")
                            .custom_on_click({
                                let image = self.image.clone();
                                move |window, cx| {
                                    let image = image.clone();
                                    image_viewer::copy_image(
                                        async move { image.load() },
                                        window,
                                        cx,
                                    )
                                }
                            }),
                    )
                    .child(
                        Button::new("image-preview-open-in-tab", "Open in New Tab")
                            .label_size(LabelSize::Small)
                            .start_icon(Icon::new(IconName::ArrowUpRight).size(IconSize::Small))
                            .on_click(cx.listener(Self::open_in_tab)),
                    )
                    .child(
                        IconButton::new("image-preview-close", IconName::Close)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("Close (Esc)"))
                            .on_click(cx.listener(|this, _, _, cx| this.dismiss(cx))),
                    ),
            )
            .child(
                div().flex_1().min_h_0().p(px(CANVAS_PADDING)).child(
                    div()
                        .id("image-preview-canvas")
                        .relative()
                        .size_full()
                        .overflow_hidden()
                        .cursor_grab()
                        .on_scroll(cx.listener(Self::on_scroll))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, event: &MouseDownEvent, _, cx| {
                                this.drag_from = Some(event.position);
                                cx.notify();
                            }),
                        )
                        .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                            let Some(from) = this.drag_from else {
                                return;
                            };
                            if !event.dragging() {
                                this.drag_from = None;
                                return;
                            }
                            this.pan += event.position - from;
                            this.drag_from = Some(event.position);
                            cx.notify();
                        }))
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.drag_from = None;
                                cx.notify();
                            }),
                        )
                        .child(image),
                ),
            )
    }
}
