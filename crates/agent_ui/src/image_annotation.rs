use std::{fmt::Write as _, io::Cursor, sync::Arc};

use anyhow::{Context as _, Result};
use gpui::{
    Bounds, DevicePixels, Hsla, PathBuilder, Pixels, Point, SharedString, Size, SvgRenderer,
    SvgSize, TextRun, Window, fill, font, point, px, rgb, rgba, size,
};
use image::ImageDecoder as _;

/// The SVG renderer always has this font, so the copied text looks like the text on screen.
pub(crate) const TEXT_FONT: &str = "IBM Plex Sans";
/// The ascent and the full line height of `TEXT_FONT`, relative to its size. SVG places text by
/// its baseline and GPUI by its top, so the ascent converts one to the other.
const TEXT_ASCENT: f32 = 1.025;
pub(crate) const TEXT_LINE_HEIGHT: f32 = 1.3;

const HIGHLIGHT_ALPHA: u8 = 0x66;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum InkColor {
    Red,
    Orange,
    Yellow,
    Green,
    Blue,
    Black,
    White,
}

impl InkColor {
    pub(crate) const ALL: [Self; 7] = [
        Self::Red,
        Self::Orange,
        Self::Yellow,
        Self::Green,
        Self::Blue,
        Self::Black,
        Self::White,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Red => "Red",
            Self::Orange => "Orange",
            Self::Yellow => "Yellow",
            Self::Green => "Green",
            Self::Blue => "Blue",
            Self::Black => "Black",
            Self::White => "White",
        }
    }

    fn hex(self) -> u32 {
        match self {
            Self::Red => 0xff3b30,
            Self::Orange => 0xff9500,
            Self::Yellow => 0xffd60a,
            Self::Green => 0x34c759,
            Self::Blue => 0x0a84ff,
            Self::Black => 0x000000,
            Self::White => 0xffffff,
        }
    }

    pub(crate) fn hsla(self) -> Hsla {
        rgb(self.hex()).into()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Shape {
    Rectangle,
    Ellipse,
    Arrow,
    Highlight,
}

/// Something the user drew on an image, in the image's own pixels.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Annotation {
    Shape {
        shape: Shape,
        start: Point<f32>,
        end: Point<f32>,
        thickness: f32,
        color: InkColor,
    },
    Text {
        origin: Point<f32>,
        font_size: f32,
        text: SharedString,
        color: InkColor,
    },
}

struct ArrowOutline {
    shaft_end: Point<f32>,
    head: [Point<f32>; 3],
}

fn arrow_outline(start: Point<f32>, end: Point<f32>, thickness: f32) -> Option<ArrowOutline> {
    let delta = end - start;
    let length = delta.x.hypot(delta.y);
    if length <= f32::EPSILON {
        return None;
    }
    let direction = point(delta.x / length, delta.y / length);
    let head_length = (thickness * 4.).min(length);
    let half_width = head_length * 0.5;
    let base = point(
        end.x - direction.x * head_length,
        end.y - direction.y * head_length,
    );
    Some(ArrowOutline {
        shaft_end: base,
        head: [
            end,
            point(
                base.x - direction.y * half_width,
                base.y + direction.x * half_width,
            ),
            point(
                base.x + direction.y * half_width,
                base.y - direction.x * half_width,
            ),
        ],
    })
}

fn corners(start: Point<f32>, end: Point<f32>) -> Bounds<f32> {
    let origin = point(start.x.min(end.x), start.y.min(end.y));
    Bounds {
        origin,
        size: size((start.x - end.x).abs(), (start.y - end.y).abs()),
    }
}

/// The annotation to pick up at `position`, which is the last one drawn there. An outline is empty
/// inside, so what shows through it goes first. `tolerance` is how far from a line still counts.
pub(crate) fn annotation_at(
    annotations: &[Annotation],
    position: Point<f32>,
    tolerance: f32,
    window: &Window,
) -> Option<usize> {
    let topmost = |matches: &dyn Fn(&Annotation) -> bool| annotations.iter().rposition(matches);
    // On screen, text is always above the shapes.
    topmost(&|annotation| annotation.text_contains(position, window))
        .or_else(|| topmost(&|annotation| annotation.ink_contains(position, tolerance)))
        .or_else(|| topmost(&|annotation| annotation.outline_surrounds(position)))
}

fn distance_to_line(position: Point<f32>, start: Point<f32>, end: Point<f32>) -> f32 {
    let line = end - start;
    let offset = position - start;
    let length_squared = line.x * line.x + line.y * line.y;
    let along = if length_squared > 0. {
        ((offset.x * line.x + offset.y * line.y) / length_squared).clamp(0., 1.)
    } else {
        0.
    };
    (offset.x - line.x * along).hypot(offset.y - line.y * along)
}

fn ellipse_contains(bounds: Bounds<f32>, position: Point<f32>, grow: f32) -> bool {
    let radii = (
        bounds.size.width / 2. + grow,
        bounds.size.height / 2. + grow,
    );
    if radii.0 <= 0. || radii.1 <= 0. {
        return false;
    }
    let x = (position.x - bounds.origin.x - bounds.size.width / 2.) / radii.0;
    let y = (position.y - bounds.origin.y - bounds.size.height / 2.) / radii.1;
    x * x + y * y <= 1.
}

impl Annotation {
    pub(crate) fn translate(&mut self, delta: Point<f32>) {
        match self {
            Self::Shape { start, end, .. } => {
                *start = *start + delta;
                *end = *end + delta;
            }
            Self::Text { origin, .. } => *origin = *origin + delta,
        }
    }

    fn text_contains(&self, position: Point<f32>, window: &Window) -> bool {
        let Self::Text {
            origin,
            font_size,
            text,
            color,
        } = self
        else {
            return false;
        };
        let run = TextRun {
            len: text.len(),
            font: font(TEXT_FONT),
            color: color.hsla(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let width = window
            .text_system()
            .shape_line(text.clone(), px(*font_size), &[run], None)
            .width();
        Bounds {
            origin: *origin,
            size: size(f32::from(width), font_size * TEXT_LINE_HEIGHT),
        }
        .contains(&position)
    }

    fn ink_contains(&self, position: Point<f32>, tolerance: f32) -> bool {
        let Self::Shape {
            shape,
            start,
            end,
            thickness,
            ..
        } = self
        else {
            return false;
        };
        let reach = thickness / 2. + tolerance;
        let bounds = corners(*start, *end);
        match shape {
            Shape::Highlight => bounds.contains(&position),
            Shape::Arrow => distance_to_line(position, *start, *end) <= reach,
            Shape::Ellipse => {
                ellipse_contains(bounds, position, reach)
                    && !ellipse_contains(bounds, position, -reach)
            }
            Shape::Rectangle => {
                let top_right = point(bounds.right(), bounds.top());
                let bottom_left = point(bounds.left(), bounds.bottom());
                [
                    (bounds.origin, top_right),
                    (top_right, bounds.bottom_right()),
                    (bounds.bottom_right(), bottom_left),
                    (bottom_left, bounds.origin),
                ]
                .into_iter()
                .any(|(start, end)| distance_to_line(position, start, end) <= reach)
            }
        }
    }

    fn outline_surrounds(&self, position: Point<f32>) -> bool {
        match self {
            Self::Shape {
                shape: Shape::Rectangle,
                start,
                end,
                ..
            } => corners(*start, *end).contains(&position),
            Self::Shape {
                shape: Shape::Ellipse,
                start,
                end,
                ..
            } => ellipse_contains(corners(*start, *end), position, 0.),
            _ => false,
        }
    }

    /// Paints a shape. `origin` is where the image starts in the window and `scale` is how much
    /// larger than its own pixels it shows. Text is an element of its own.
    pub(crate) fn paint(&self, origin: Point<Pixels>, scale: f32, window: &mut Window) {
        let Self::Shape {
            shape,
            start,
            end,
            thickness,
            color,
        } = self
        else {
            return;
        };
        let place = |position: Point<f32>| {
            point(
                origin.x + px(position.x * scale),
                origin.y + px(position.y * scale),
            )
        };
        let bounds = corners(*start, *end);
        let top_left = place(bounds.origin);
        let bottom_right = place(bounds.bottom_right());
        let stroke = || PathBuilder::stroke(px(thickness * scale));

        let mut paths = Vec::new();
        match shape {
            Shape::Highlight => {
                window.paint_quad(fill(
                    Bounds::from_corners(top_left, bottom_right),
                    rgba((color.hex() << 8) | u32::from(HIGHLIGHT_ALPHA)),
                ));
            }
            Shape::Rectangle => {
                let mut path = stroke();
                path.move_to(top_left);
                path.line_to(point(bottom_right.x, top_left.y));
                path.line_to(bottom_right);
                path.line_to(point(top_left.x, bottom_right.y));
                path.close();
                paths.push(path);
            }
            Shape::Ellipse => {
                let radii = point(
                    (bottom_right.x - top_left.x) / 2.,
                    (bottom_right.y - top_left.y) / 2.,
                );
                // An arc without a radius has no center to turn around.
                if radii.x < px(0.5) || radii.y < px(0.5) {
                    return;
                }
                let left = point(top_left.x, top_left.y + radii.y);
                let right = point(bottom_right.x, left.y);
                let mut path = stroke();
                path.move_to(left);
                path.arc_to(radii, px(0.), false, true, right);
                path.arc_to(radii, px(0.), false, true, left);
                path.close();
                paths.push(path);
            }
            Shape::Arrow => {
                let Some(ArrowOutline {
                    shaft_end,
                    head: [tip, left, right],
                }) = arrow_outline(*start, *end, *thickness)
                else {
                    return;
                };
                if shaft_end != *start {
                    let mut shaft = stroke();
                    shaft.move_to(place(*start));
                    shaft.line_to(place(shaft_end));
                    paths.push(shaft);
                }
                let mut head = PathBuilder::fill();
                head.move_to(place(tip));
                head.line_to(place(left));
                head.line_to(place(right));
                head.close();
                paths.push(head);
            }
        }
        for path in paths {
            match path.build() {
                Ok(path) => window.paint_path(path, color.hsla()),
                Err(error) => log::error!("drawing an image annotation: {error:#}"),
            }
        }
    }

    fn write_svg(&self, svg: &mut String) -> std::fmt::Result {
        match self {
            Self::Shape {
                shape,
                start,
                end,
                thickness,
                color,
            } => {
                let color = color.hex();
                let Bounds { origin, size } = corners(*start, *end);
                match shape {
                    Shape::Highlight => write!(
                        svg,
                        r##"<rect x="{}" y="{}" width="{}" height="{}" fill="#{color:06x}" fill-opacity="{}"/>"##,
                        origin.x,
                        origin.y,
                        size.width,
                        size.height,
                        f32::from(HIGHLIGHT_ALPHA) / 255.,
                    ),
                    Shape::Rectangle => write!(
                        svg,
                        r##"<path d="M{left} {top}H{right}V{bottom}H{left}Z" fill="none" stroke="#{color:06x}" stroke-width="{thickness}"/>"##,
                        left = origin.x,
                        top = origin.y,
                        right = origin.x + size.width,
                        bottom = origin.y + size.height,
                    ),
                    Shape::Ellipse => write!(
                        svg,
                        r##"<ellipse cx="{}" cy="{}" rx="{}" ry="{}" fill="none" stroke="#{color:06x}" stroke-width="{thickness}"/>"##,
                        origin.x + size.width / 2.,
                        origin.y + size.height / 2.,
                        size.width / 2.,
                        size.height / 2.,
                    ),
                    Shape::Arrow => {
                        let Some(ArrowOutline {
                            shaft_end,
                            head: [tip, left, right],
                        }) = arrow_outline(*start, *end, *thickness)
                        else {
                            return Ok(());
                        };
                        write!(
                            svg,
                            r##"<path d="M{} {}L{} {}" stroke="#{color:06x}" stroke-width="{thickness}"/><path d="M{} {}L{} {}L{} {}Z" fill="#{color:06x}"/>"##,
                            start.x,
                            start.y,
                            shaft_end.x,
                            shaft_end.y,
                            tip.x,
                            tip.y,
                            left.x,
                            left.y,
                            right.x,
                            right.y,
                        )
                    }
                }
            }
            Self::Text {
                origin,
                font_size,
                text,
                color,
            } => {
                let color = color.hex();
                write!(
                    svg,
                    r##"<text xml:space="preserve" x="{}" y="{}" font-family="{TEXT_FONT}" font-size="{font_size}" fill="#{color:06x}">"##,
                    origin.x,
                    origin.y + font_size * TEXT_ASCENT,
                )?;
                for character in text.chars() {
                    match character {
                        '&' => svg.push_str("&amp;"),
                        '<' => svg.push_str("&lt;"),
                        '>' => svg.push_str("&gt;"),
                        // XML has no way to write these.
                        character if character.is_control() => svg.push(' '),
                        character => svg.push(character),
                    }
                }
                svg.push_str("</text>");
                Ok(())
            }
        }
    }
}

fn annotations_svg(annotations: &[Annotation], image_size: Size<u32>) -> Result<String> {
    let mut svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}">"#,
        width = image_size.width,
        height = image_size.height,
    );
    // On screen, text is always above the shapes.
    let (shapes, texts): (Vec<_>, Vec<_>) = annotations
        .iter()
        .partition(|annotation| matches!(annotation, Annotation::Shape { .. }));
    for annotation in shapes.into_iter().chain(texts) {
        annotation.write_svg(&mut svg)?;
    }
    svg.push_str("</svg>");
    Ok(svg)
}

/// Returns a PNG of the image with the annotations drawn on it. `image_size` is the size the
/// annotations' positions refer to.
pub(crate) fn draw_on_image(
    image: &gpui::Image,
    annotations: &[Annotation],
    image_size: Size<u32>,
    svg_renderer: &SvgRenderer,
) -> Result<Arc<gpui::Image>> {
    let mut decoder = image::ImageReader::new(Cursor::new(image.bytes()))
        .with_guessed_format()?
        .into_decoder()
        .context("decoding the image")?;
    // GPUI shows photos the way the camera was held, so the copy must match that.
    let orientation = decoder.orientation()?;
    let mut picture = image::DynamicImage::from_decoder(decoder).context("decoding the image")?;
    picture.apply_orientation(orientation);
    let mut picture = picture.into_rgba8();
    let (width, height) = picture.dimensions();

    let svg = annotations_svg(annotations, image_size)?;
    let svg = svg_renderer
        .parse_svg(svg.as_bytes())
        .context("drawing the annotations")?;
    let drawing = svg_renderer
        .render_parsed(
            &svg,
            SvgSize::ExactSize(size(
                DevicePixels(i32::try_from(width)?),
                DevicePixels(i32::try_from(height)?),
            )),
        )
        .context("drawing the annotations")?;
    let drawing_size = drawing.size(0);
    let mut pixels = drawing
        .as_bytes(0)
        .context("the drawing has no pixels")?
        .to_vec();
    for pixel in pixels.chunks_exact_mut(4) {
        // `RenderImage` keeps blue first.
        pixel.swap(0, 2);
    }
    let mut drawing = image::RgbaImage::from_raw(
        u32::try_from(drawing_size.width.0)?,
        u32::try_from(drawing_size.height.0)?,
        pixels,
    )
    .context("the drawing has the wrong size")?;
    // The renderer caps the size of what it draws, so a very large image gets a smaller drawing.
    if drawing.dimensions() != (width, height) {
        drawing = image::imageops::resize(
            &drawing,
            width,
            height,
            image::imageops::FilterType::Triangle,
        );
    }
    image::imageops::overlay(&mut picture, &drawing, 0, 0);

    let mut png = Cursor::new(Vec::new());
    picture
        .write_to(&mut png, image::ImageFormat::Png)
        .context("converting the image to PNG")?;
    Ok(Arc::new(gpui::Image::from_bytes(
        gpui::ImageFormat::PNG,
        png.into_inner(),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn white_png(width: u32, height: u32) -> gpui::Image {
        let mut png = Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(width, height, image::Rgba([255; 4]))
            .write_to(&mut png, image::ImageFormat::Png)
            .expect("a PNG in memory");
        gpui::Image::from_bytes(gpui::ImageFormat::PNG, png.into_inner())
    }

    #[gpui::test]
    fn draws_every_shape_on_the_copy(cx: &mut gpui::TestAppContext) {
        let shape = |shape, start: (f32, f32), end: (f32, f32)| Annotation::Shape {
            shape,
            start: point(start.0, start.1),
            end: point(end.0, end.1),
            thickness: 6.,
            color: match shape {
                Shape::Highlight => InkColor::Yellow,
                Shape::Ellipse => InkColor::Blue,
                _ => InkColor::Red,
            },
        };
        let annotations = [
            shape(Shape::Rectangle, (20., 20.), (120., 100.)),
            // Dragged from the bottom right to the top left.
            shape(Shape::Ellipse, (260., 100.), (160., 20.)),
            shape(Shape::Arrow, (20., 160.), (120., 160.)),
            shape(Shape::Highlight, (160., 130.), (260., 190.)),
            Annotation::Text {
                origin: point(20., 200.),
                font_size: 30.,
                text: "a < b & \u{e7}\u{e3}o".into(),
                color: InkColor::Black,
            },
        ];
        let copy = draw_on_image(
            &white_png(300, 250),
            &annotations,
            size(300, 250),
            &SvgRenderer::new(Arc::new(()), cx.text_system().clone()),
        )
        .expect("the annotations draw");
        let copy = image::load_from_memory(copy.bytes())
            .expect("a valid PNG")
            .into_rgba8();
        let pixel = |x, y| copy.get_pixel(x, y).0;
        let red = [0xff, 0x3b, 0x30, 0xff];
        let white = [0xff; 4];

        assert_eq!(copy.dimensions(), (300, 250));
        assert_eq!(pixel(70, 20), red, "the top of the rectangle");
        assert_eq!(pixel(70, 60), white, "the rectangle is not filled");
        assert_eq!(
            pixel(160, 60),
            [0x0a, 0x84, 0xff, 0xff],
            "the left of the ellipse, in its own color"
        );
        assert_eq!(pixel(210, 60), white, "the ellipse is not filled");
        assert_eq!(pixel(40, 160), red, "the shaft of the arrow");
        assert_eq!(pixel(100, 167), red, "the head is wider than the shaft");
        let [red_part, _, blue, alpha] = pixel(210, 160);
        assert!(
            red_part == 0xff && (0x80..0xc0).contains(&blue) && alpha == 0xff,
            "the highlight lets the image through, got {:?}",
            pixel(210, 160)
        );
        assert_eq!(pixel(150, 120), white, "the rest stays as it was");
    }

    #[test]
    fn a_shape_without_length_draws_nothing() {
        let annotation = Annotation::Shape {
            shape: Shape::Arrow,
            start: point(5., 5.),
            end: point(5., 5.),
            thickness: 4.,
            color: InkColor::Red,
        };
        let mut svg = String::new();
        annotation.write_svg(&mut svg).expect("writing to a string");
        assert_eq!(svg, "");
    }
}
