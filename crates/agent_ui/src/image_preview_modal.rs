use std::{cell::Cell, path::PathBuf, rc::Rc, sync::Arc};

use anyhow::{Context as _, Result};
use editor::{Editor, EditorElement, EditorStyle};
use gpui::{
    App, Bounds, ClickEvent, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    ImageSource, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    Point, Resource, ScrollDelta, ScrollEvent, SharedString, Size, TextStyle, Window, canvas, img,
    point, px, relative, size,
};
use ui::{CopyButton, Divider, Tooltip, prelude::*};
use workspace::ModalView;

use crate::image_annotation::{self, Annotation, InkColor, Shape, TEXT_FONT, TEXT_LINE_HEIGHT};

const MIN_ZOOM: f32 = 0.25;
const MAX_ZOOM: f32 = 8.;
const ZOOM_STEP: f32 = 1.25;
/// The dialog takes this share of the window in each direction.
const WINDOW_SHARE: f32 = 0.85;
const HEADER_HEIGHT: f32 = 40.;
const CANVAS_PADDING: f32 = 16.;
const SCROLL_LINE_PIXELS: f32 = 20.;
/// Line widths, in pixels of the image at the size that fits the dialog.
const THICKNESSES: [f32; 8] = [2., 3., 4., 6., 8., 12., 16., 24.];
const DEFAULT_THICKNESS: usize = 2;
/// A drag shorter than this on screen is a click, not a shape.
const MIN_SHAPE_SIZE: f32 = 3.;
/// How close to a line, on screen, the hand can grab it.
const GRAB_TOLERANCE: f32 = 4.;
const MIN_TEXT_INPUT_WIDTH: f32 = 120.;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Tool {
    /// Drags what the user drew.
    Hand,
    Shape(Shape),
    Text,
}

/// A drawing the user drags with the hand.
struct AnnotationDrag {
    index: usize,
    from: Point<f32>,
    moved: bool,
}

/// Text the user is still typing.
struct TextDraft {
    origin: Point<f32>,
    editor: Entity<Editor>,
}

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
/// that opens it in a tab. Clicking an image in the thread opens it. What the user draws on the
/// image goes along when they copy it, and is gone when the dialog closes.
pub(crate) struct ImagePreviewModal {
    image: PreviewImage,
    title: SharedString,
    natural_size: Option<Size<u32>>,
    /// Relative to the size that fits the dialog.
    zoom: f32,
    pan: Point<Pixels>,
    drag_from: Option<Point<Pixels>>,
    tool: Option<Tool>,
    /// An index into `THICKNESSES`.
    thickness: usize,
    color: InkColor,
    /// The highlight has its own color, because a good one for it is a bad one for lines.
    highlight_color: InkColor,
    palette_open: bool,
    annotations: Vec<Annotation>,
    /// The drawings before each change, for undo.
    history: Vec<Vec<Annotation>>,
    annotation_drag: Option<AnnotationDrag>,
    shape_draft: Option<Annotation>,
    text_draft: Option<TextDraft>,
    /// Where the image was last painted in the window, to turn mouse positions into image pixels.
    image_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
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
            tool: None,
            thickness: DEFAULT_THICKNESS,
            color: InkColor::Red,
            highlight_color: InkColor::Yellow,
            palette_open: false,
            annotations: Vec::new(),
            history: Vec::new(),
            annotation_drag: None,
            shape_draft: None,
            text_draft: None,
            image_bounds: Rc::default(),
            open_in_tab,
            focus_handle: cx.focus_handle(),
        }
    }

    #[cfg(test)]
    pub(crate) fn zoom(&self) -> f32 {
        self.zoom
    }

    #[cfg(test)]
    pub(crate) fn annotations(&self) -> &[Annotation] {
        &self.annotations
    }

    #[cfg(test)]
    pub(crate) fn image_bounds(&self) -> Option<Bounds<Pixels>> {
        self.image_bounds.get()
    }

    #[cfg(test)]
    pub(crate) fn pan(&self) -> Point<Pixels> {
        self.pan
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

    /// How many pixels on screen one pixel of the image takes.
    fn shown_scale(&self) -> Option<f32> {
        let bounds = self.image_bounds.get()?;
        let scale = f32::from(bounds.size.width) / self.natural_size?.width as f32;
        (scale > 0.).then_some(scale)
    }

    /// The position in the image's own pixels, moved to the closest edge if it is outside.
    fn position_in_image(&self, position: Point<Pixels>) -> Option<Point<f32>> {
        let bounds = self.image_bounds.get()?;
        let natural = self.natural_size?;
        let scale = self.shown_scale()?;
        let offset = position - bounds.origin;
        Some(point(
            (f32::from(offset.x) / scale).clamp(0., natural.width as f32),
            (f32::from(offset.y) / scale).clamp(0., natural.height as f32),
        ))
    }

    /// The thickness in the image's own pixels, so a line looks as thick on a large screenshot as
    /// on a small one.
    fn thickness_in_image(&self) -> Option<f32> {
        let thickness = THICKNESSES.get(self.thickness)?;
        Some(thickness * self.zoom / self.shown_scale()?)
    }

    fn font_size_in_image(&self) -> Option<f32> {
        let thickness = THICKNESSES.get(self.thickness)?;
        Some((10. + thickness * 3.) * self.zoom / self.shown_scale()?)
    }

    pub(crate) fn toggle_tool(&mut self, tool: Tool, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_text(window, cx);
        self.palette_open = false;
        self.tool = (self.tool != Some(tool)).then_some(tool);
        cx.notify();
    }

    fn set_thickness(&mut self, thickness: usize, cx: &mut Context<Self>) {
        self.thickness = thickness.min(THICKNESSES.len() - 1);
        cx.notify();
    }

    fn current_color(&self) -> InkColor {
        if self.tool == Some(Tool::Shape(Shape::Highlight)) {
            self.highlight_color
        } else {
            self.color
        }
    }

    pub(crate) fn set_color(&mut self, color: InkColor, cx: &mut Context<Self>) {
        if self.tool == Some(Tool::Shape(Shape::Highlight)) {
            self.highlight_color = color;
        } else {
            self.color = color;
        }
        self.palette_open = false;
        cx.notify();
    }

    fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.text_draft.is_some() {
            self.cancel_text(window, cx);
        } else {
            self.annotation_drag = None;
            if let Some(annotations) = self.history.pop() {
                self.annotations = annotations;
            }
            cx.notify();
        }
    }

    fn add_annotation(&mut self, annotation: Annotation) {
        self.history.push(self.annotations.clone());
        self.annotations.push(annotation);
    }

    fn start_annotation_drag(&mut self, position: Point<Pixels>, window: &Window) -> bool {
        let is_on_image = self
            .image_bounds
            .get()
            .is_some_and(|bounds| bounds.contains(&position));
        if !is_on_image {
            return false;
        }
        let (Some(from), Some(scale)) = (self.position_in_image(position), self.shown_scale())
        else {
            return false;
        };
        self.annotation_drag = image_annotation::annotation_at(
            &self.annotations,
            from,
            GRAB_TOLERANCE / scale,
            window,
        )
        .map(|index| AnnotationDrag {
            index,
            from,
            moved: false,
        });
        self.annotation_drag.is_some()
    }

    fn drag_annotation(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(position) = self.position_in_image(position) else {
            return;
        };
        let Some(drag) = &mut self.annotation_drag else {
            return;
        };
        if drag.from == position {
            return;
        }
        if !drag.moved {
            drag.moved = true;
            self.history.push(self.annotations.clone());
        }
        if let Some(annotation) = self.annotations.get_mut(drag.index) {
            annotation.translate(position - drag.from);
        }
        drag.from = position;
        cx.notify();
    }

    fn start_text(&mut self, origin: Point<f32>, window: &mut Window, cx: &mut Context<Self>) {
        let editor = cx.new(|cx| Editor::single_line(window, cx));
        window.focus(&editor.focus_handle(cx), cx);
        self.text_draft = Some(TextDraft { origin, editor });
        cx.notify();
    }

    fn commit_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(font_size) = self.font_size_in_image() else {
            return;
        };
        let Some(draft) = self.text_draft.take() else {
            return;
        };
        let text = draft.editor.read(cx).text(cx);
        if !text.trim().is_empty() {
            self.add_annotation(Annotation::Text {
                origin: draft.origin,
                font_size,
                text: text.into(),
                color: self.color,
            });
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn cancel_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.text_draft.take().is_some() {
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }

    fn finish_shape(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.shape_draft.take() else {
            return;
        };
        if let Annotation::Shape { start, end, .. } = &draft
            && let Some(scale) = self.shown_scale()
        {
            let delta = *end - *start;
            if delta.x.hypot(delta.y) * scale >= MIN_SHAPE_SIZE {
                self.add_annotation(draft);
            }
        }
        cx.notify();
    }

    pub(crate) fn copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_text(window, cx);
        let image = self.image.clone();
        let annotations = self.annotations.clone();
        let natural_size = self.natural_size;
        let svg_renderer = cx.svg_renderer();
        image_viewer::copy_image(
            async move {
                let image = image.load()?;
                match natural_size {
                    Some(natural_size) if !annotations.is_empty() => {
                        image_annotation::draw_on_image(
                            &image,
                            &annotations,
                            natural_size,
                            &svg_renderer,
                        )
                    }
                    _ => Ok(image),
                }
            },
            window,
            cx,
        );
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.palette_open = false;
        self.commit_text(window, cx);
        match self.tool {
            None => self.drag_from = Some(event.position),
            Some(Tool::Hand) => {
                if !self.start_annotation_drag(event.position, window) {
                    self.drag_from = Some(event.position);
                }
            }
            Some(Tool::Shape(shape)) => {
                if let Some(position) = self.position_in_image(event.position)
                    && let Some(thickness) = self.thickness_in_image()
                {
                    self.shape_draft = Some(Annotation::Shape {
                        shape,
                        start: position,
                        end: position,
                        thickness,
                        color: self.current_color(),
                    });
                }
            }
            Some(Tool::Text) => {
                if let Some(position) = self.position_in_image(event.position) {
                    self.start_text(position, window, cx);
                    // The dialog takes the focus on a click, which would leave the new input.
                    window.prevent_default();
                }
            }
        }
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.shape_draft.is_some() {
            if event.dragging() {
                self.extend_shape(event.position, cx);
            } else {
                self.finish_shape(cx);
            }
            return;
        }
        if self.annotation_drag.is_some() {
            if event.dragging() {
                self.drag_annotation(event.position, cx);
            } else {
                self.annotation_drag = None;
                cx.notify();
            }
            return;
        }
        let Some(from) = self.drag_from else {
            return;
        };
        if !event.dragging() {
            self.drag_from = None;
            return;
        }
        self.pan += event.position - from;
        self.drag_from = Some(event.position);
        cx.notify();
    }

    fn extend_shape(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let position = self.position_in_image(position);
        if let Some(Annotation::Shape { end, .. }) = &mut self.shape_draft
            && let Some(position) = position
        {
            *end = position;
            cx.notify();
        }
    }

    fn on_mouse_up(&mut self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.extend_shape(event.position, cx);
        self.finish_shape(cx);
        self.drag_annotation(event.position, cx);
        let stopped_dragging = self.annotation_drag.take().is_some();
        if self.drag_from.take().is_some() || stopped_dragging {
            cx.notify();
        }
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

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        if self.text_draft.is_some() {
            match key {
                "escape" => self.cancel_text(window, cx),
                "enter" => self.commit_text(window, cx),
                // The rest is text, also the keys that zoom.
                _ => cx.propagate(),
            }
            return;
        }
        match key {
            "z" if event.keystroke.modifiers.secondary(cx) => self.undo(window, cx),
            "escape" if self.palette_open => {
                self.palette_open = false;
                cx.notify();
            }
            "escape" => self.dismiss(cx),
            "+" | "=" => self.set_zoom(self.zoom * ZOOM_STEP, cx),
            "-" => self.set_zoom(self.zoom / ZOOM_STEP, cx),
            "0" => self.reset(cx),
            _ => cx.propagate(),
        }
    }
}

impl ImagePreviewModal {
    fn render_annotation_controls(&self, cx: &mut Context<Self>) -> AnyElement {
        // Without its size, positions in the image are unknown.
        let disabled = self.natural_size.is_none();
        let tools = [
            (
                "image-preview-hand",
                IconName::Hand,
                "Move a Drawing",
                Tool::Hand,
            ),
            (
                "image-preview-rectangle",
                IconName::Square,
                "Draw a Square",
                Tool::Shape(Shape::Rectangle),
            ),
            (
                "image-preview-ellipse",
                IconName::CircleOutline,
                "Draw a Circle",
                Tool::Shape(Shape::Ellipse),
            ),
            (
                "image-preview-arrow",
                IconName::ArrowUpRight,
                "Draw an Arrow",
                Tool::Shape(Shape::Arrow),
            ),
            (
                "image-preview-highlight",
                IconName::Highlighter,
                "Highlight an Area",
                Tool::Shape(Shape::Highlight),
            ),
            ("image-preview-text", IconName::Font, "Add Text", Tool::Text),
        ];
        h_flex()
            .gap_1()
            .children(tools.map(|(id, icon, tooltip, tool)| {
                IconButton::new(id, icon)
                    .icon_size(IconSize::Small)
                    .disabled(disabled)
                    .toggle_state(self.tool == Some(tool))
                    .tooltip(Tooltip::text(tooltip))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.toggle_tool(tool, window, cx)),
                    )
            }))
            .child(
                IconButton::new("image-preview-thinner", IconName::Dash)
                    .icon_size(IconSize::Small)
                    .disabled(disabled || self.thickness == 0)
                    .tooltip(Tooltip::text("Thinner Lines and Smaller Text"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_thickness(this.thickness.saturating_sub(1), cx)
                    })),
            )
            .child(
                // A sample of the line, in a box that keeps the buttons in place.
                h_flex().w(px(24.)).h(px(24.)).justify_center().child(
                    div()
                        .w(px(18.))
                        .h(px(THICKNESSES
                            .get(self.thickness)
                            .copied()
                            .unwrap_or_default()))
                        .bg(self.current_color().hsla()),
                ),
            )
            .child(
                IconButton::new("image-preview-thicker", IconName::Plus)
                    .icon_size(IconSize::Small)
                    .disabled(disabled || self.thickness + 1 >= THICKNESSES.len())
                    .tooltip(Tooltip::text("Thicker Lines and Larger Text"))
                    .on_click(
                        cx.listener(|this, _, _, cx| this.set_thickness(this.thickness + 1, cx)),
                    ),
            )
            .child(self.render_color_button(disabled, cx))
            .child(
                IconButton::new("image-preview-undo", IconName::Undo)
                    .icon_size(IconSize::Small)
                    .disabled(self.history.is_empty() && self.text_draft.is_none())
                    .tooltip(Tooltip::text("Undo the Last Change"))
                    .on_click(cx.listener(|this, _, window, cx| this.undo(window, cx))),
            )
            .into_any_element()
    }

    fn render_color_button(&self, disabled: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().colors();
        let border = theme.border.blend(theme.text.opacity(0.4));
        let hover = theme.element_hover;
        let selected = theme.element_selected;
        let current = self.current_color();
        let swatch = move |color: InkColor| {
            div()
                .size(px(14.))
                .rounded_full()
                .border_1()
                .border_color(border)
                .bg(color.hsla())
        };
        let button = move |id: SharedString, color: InkColor| {
            h_flex()
                .id(id)
                .size(px(24.))
                .justify_center()
                .rounded_sm()
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .child(swatch(color))
        };
        let palette = self.palette_open.then(|| {
            gpui::deferred(
                h_flex()
                    .absolute()
                    .top(px(30.))
                    .right_0()
                    .p_1()
                    .occlude()
                    .elevation_2(cx)
                    .children(InkColor::ALL.map(|color| {
                        button(
                            format!("image-preview-color-{}", color.name()).into(),
                            color,
                        )
                        .when(color == current, |this| this.bg(selected))
                        .debug_selector(|| format!("image-preview-color-{}", color.name()))
                        .tooltip(Tooltip::text(color.name()))
                        .on_click(cx.listener(move |this, _, _, cx| this.set_color(color, cx)))
                    })),
            )
        });
        div()
            .relative()
            .child(
                button("image-preview-color".into(), current)
                    .debug_selector(|| "image-preview-color".into())
                    .tooltip(Tooltip::text("Color"))
                    .when(self.palette_open, |this| this.bg(selected))
                    .when(disabled, |this| this.opacity(0.4).cursor_default())
                    .when(!disabled, |this| {
                        this.on_click(cx.listener(|this, _, _, cx| {
                            this.palette_open = !this.palette_open;
                            cx.notify();
                        }))
                    }),
            )
            .children(palette)
    }

    /// Everything drawn on the image. `image` is where the image is in the canvas.
    fn render_annotations(
        &self,
        image: Bounds<Pixels>,
        scale: f32,
        canvas_width: Pixels,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let shapes = self
            .annotations
            .iter()
            .chain(&self.shape_draft)
            .filter(|annotation| matches!(annotation, Annotation::Shape { .. }))
            .cloned()
            .collect::<Vec<_>>();
        let image_bounds = self.image_bounds.clone();
        // The copy ends at the edges of the image, so what is drawn past them must not show here.
        let mut drawings = div()
            .absolute()
            .left(image.origin.x)
            .top(image.origin.y)
            .w(image.size.width)
            .h(image.size.height)
            .overflow_hidden()
            .child(
                canvas(
                    move |bounds, _, _| image_bounds.set(Some(bounds)),
                    move |bounds, _, window, _| {
                        for shape in &shapes {
                            shape.paint(bounds.origin, scale, window);
                        }
                    },
                )
                .absolute()
                .size_full(),
            );

        let place = |origin: &Point<f32>| point(px(origin.x * scale), px(origin.y * scale));
        for annotation in &self.annotations {
            if let Annotation::Text {
                origin,
                font_size,
                text,
                color,
            } = annotation
            {
                let position = place(origin);
                drawings = drawings.child(
                    div()
                        .absolute()
                        .left(position.x)
                        .top(position.y)
                        .whitespace_nowrap()
                        .font_family(TEXT_FONT)
                        .text_size(px(font_size * scale))
                        .line_height(relative(TEXT_LINE_HEIGHT))
                        .text_color(color.hsla())
                        .child(text.clone()),
                );
            }
        }

        let mut elements = vec![drawings.into_any_element()];
        if let Some(draft) = &self.text_draft
            && let Some(font_size) = self.font_size_in_image()
        {
            let position = image.origin + place(&draft.origin);
            let text = TextStyle {
                color: self.color.hsla(),
                font_family: TEXT_FONT.into(),
                font_size: px(font_size * scale).into(),
                line_height: relative(TEXT_LINE_HEIGHT),
                ..TextStyle::default()
            };
            elements.push(
                div()
                    .absolute()
                    // The border goes around the text, so the text doesn't move when it's done.
                    .left(position.x - px(1.))
                    .top(position.y - px(1.))
                    .w((canvas_width - position.x).max(px(MIN_TEXT_INPUT_WIDTH)))
                    .border_1()
                    .border_color(self.color.hsla().opacity(0.5))
                    .cursor_text()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(EditorElement::new(
                        &draft.editor,
                        EditorStyle {
                            local_player: cx.theme().players().local(),
                            text,
                            ..EditorStyle::default()
                        },
                    ))
                    .into_any_element(),
            );
        }
        elements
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
        let canvas_size = size(
            dialog.width - px(CANVAS_PADDING * 2.),
            dialog.height - px(HEADER_HEIGHT + CANVAS_PADDING * 2.),
        );
        // The image never grows past its own size to fit; zooming in does that.
        let fitted = self.natural_size.map(|natural| {
            let width = natural.width as f32;
            let height = natural.height as f32;
            let scale = (f32::from(canvas_size.width) / width)
                .min(f32::from(canvas_size.height) / height)
                .min(1.);
            size(px(width * scale), px(height * scale))
        });

        let content = match fitted {
            Some(fitted) => {
                let shown = size(fitted.width * self.zoom, fitted.height * self.zoom);
                let left = (canvas_size.width - shown.width) / 2. + self.pan.x;
                let top = (canvas_size.height - shown.height) / 2. + self.pan.y;
                let image = img(self.image.source())
                    .absolute()
                    .left(left)
                    .top(top)
                    .w(shown.width)
                    .h(shown.height)
                    .into_any_element();
                let scale = self
                    .natural_size
                    .map_or(1., |natural| f32::from(shown.width) / natural.width as f32);
                let bounds = Bounds::new(point(left, top), shown);
                let mut content = vec![image];
                content.extend(self.render_annotations(bounds, scale, canvas_size.width, cx));
                content
            }
            // Without its size, the image just fits the dialog.
            None => vec![
                img(self.image.source())
                    .size_full()
                    .object_fit(gpui::ObjectFit::Contain)
                    .into_any_element(),
            ],
        };
        let annotation_controls = self.render_annotation_controls(cx);
        let theme = cx.theme().colors();

        v_flex()
            .id("image-preview")
            .key_context("ImagePreview")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .when(self.text_draft.is_some(), |this| {
                this.on_action(
                    cx.listener(|this, _: &menu::Confirm, window, cx| this.commit_text(window, cx)),
                )
                .on_action(
                    cx.listener(|this, _: &menu::Cancel, window, cx| this.cancel_text(window, cx)),
                )
                .on_action(cx.listener(
                    |this, _: &editor::actions::Cancel, window, cx| this.cancel_text(window, cx),
                ))
            })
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
                    // Keep the focus in the text input while the user changes its size.
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .child(
                        Label::new(self.title.clone())
                            .size(LabelSize::Small)
                            .truncate()
                            .flex_1(),
                    )
                    .child(annotation_controls)
                    .child(Divider::vertical())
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
                                let modal = cx.entity();
                                move |window, cx| modal.update(cx, |this, cx| this.copy(window, cx))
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
                        .map(|this| match self.tool {
                            _ if self.annotation_drag.is_some() => this.cursor_grabbing(),
                            None | Some(Tool::Hand) => this.cursor_grab(),
                            Some(Tool::Shape(_)) => this.cursor_crosshair(),
                            Some(Tool::Text) => this.cursor_text(),
                        })
                        .on_scroll(cx.listener(Self::on_scroll))
                        .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
                        .on_mouse_move(cx.listener(Self::on_mouse_move))
                        .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
                        .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
                        .children(content),
                ),
            )
    }
}
