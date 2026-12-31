use anyhow::{Context as _, Result, anyhow, bail, ensure};
use base64::Engine as _;
use image::{ExtendedColorType, ImageEncoder as _, RgbImage, codecs::png::PngEncoder};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};
use util::ResultExt as _;
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Variant::VT_I8;
use windows::core::{GUID, HSTRING, Interface as _};

pub const VIEW_VIDEO_TOOL_NAME: &str = "view_video";

/// Every frame costs the agent context, so one call can't flood it.
const MAX_FRAMES: usize = 30;
const OVERVIEW_FRAMES: usize = 12;
const DEFAULT_WIDTH: u32 = 640;
const MAX_WIDTH: u32 = 1920;

/// Media Foundation times are in 100-nanosecond units.
const UNITS_PER_SECOND: f64 = 10_000_000.0;
/// Decoding forward from a keyframe is cheaper than seeking for short gaps, and seeking is
/// cheaper for long ones.
const SEEK_DISTANCE: i64 = 2 * 10_000_000;
/// Absorbs rounding between a requested time and a frame's timestamp.
const TIMESTAMP_TOLERANCE: i64 = 10_000;

const VIDEO_STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

/// Looks at a video file on this computer, such as a screen recording the user shares or
/// attaches. Returns the video's length, size, frame rate and whether it has audio, then still
/// frames from it, each labeled with its time. Without start, end and fps it spreads 12 frames
/// over the whole video: use that first. To see something brief, such as what happens right after
/// a click, call it again with a short window and a high fps. It returns at most 30 frames per
/// call, and no audio. The video is decoded on this computer and never uploaded.
#[derive(Deserialize, JsonSchema)]
pub struct ViewVideoInput {
    /// The video file's absolute path.
    pub path: PathBuf,
    /// Where the frames start, in seconds. Defaults to the start of the video.
    #[serde(default)]
    pub start: Option<f64>,
    /// Where the frames end, in seconds. Defaults to the end of the video.
    #[serde(default)]
    pub end: Option<f64>,
    /// How many frames to take per second of the window. Without it, 12 frames are spread over
    /// the window.
    #[serde(default)]
    pub fps: Option<f64>,
    /// The width of each frame in pixels; the height keeps the video's proportions. Defaults to
    /// 640, at most 1920. Use more to read small text.
    #[serde(default)]
    pub width: Option<u32>,
}

/// Returns the content blocks of a `view_video` result: a summary, then each frame's time and
/// image.
pub fn view_video(arguments: Value) -> Result<Vec<Value>> {
    let input = serde_json::from_value::<ViewVideoInput>(arguments)
        .context("the arguments don't match the tool's input schema")?;
    let path = &input.path;
    ensure!(
        path.is_absolute(),
        "path must be absolute, not {}",
        path.display()
    );
    ensure!(path.is_file(), "there's no file at {}", path.display());

    let _media_foundation = MediaFoundation::start()?;
    let mut video = Video::open(path)?;
    let times = frame_times(video.duration, &input)?;
    let width = input
        .width
        .unwrap_or(DEFAULT_WIDTH)
        .clamp(16, MAX_WIDTH)
        .min(video.format.visible.width);

    let mut frames = Vec::new();
    let mut last_timestamp = None;
    for &time in &times {
        let Some((timestamp, sample)) = video.frame_at(time)? else {
            break;
        };
        // Asking for more frames per second than the video has lands on the same frame twice.
        if last_timestamp == Some(timestamp) {
            continue;
        }
        last_timestamp = Some(timestamp);
        let image = video.image(&sample)?;
        frames.push((timestamp, encode_png(&image, width)?));
    }
    ensure!(
        !frames.is_empty(),
        "no frames could be decoded between {:.2} and {:.2} s",
        times.first().copied().unwrap_or_default(),
        times.last().copied().unwrap_or_default()
    );

    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    let frame_rate = video
        .frames_per_second
        .map(|fps| {
            if (fps - fps.round()).abs() < 0.001 {
                format!(", {fps:.0} fps")
            } else {
                format!(", {fps:.2} fps")
            }
        })
        .unwrap_or_default();
    let audio = if video.has_audio {
        "has audio, which this tool doesn't return"
    } else {
        "no audio"
    };
    let (frame_width, frame_height) = frames
        .first()
        .map(|(_, frame)| (frame.width, frame.height))
        .unwrap_or_default();
    let mut summary = format!(
        "{file_name}: {:.2} s long, {}×{}{frame_rate}, {audio}. {} frame(s) between {:.2} and \
         {:.2} s, each {frame_width}×{frame_height}:",
        video.duration,
        video.format.visible.width,
        video.format.visible.height,
        frames.len(),
        times.first().copied().unwrap_or_default(),
        times.last().copied().unwrap_or_default(),
    );
    if frames.len() < times.len() {
        summary.push_str(&format!(
            " {} requested time(s) fell on a frame already shown or past the end.",
            times.len() - frames.len()
        ));
    }

    let mut content = vec![json!({ "type": "text", "text": summary })];
    for (timestamp, frame) in frames {
        content.push(json!({
            "type": "text",
            "text": format!("Frame at {:.3} s", timestamp as f64 / UNITS_PER_SECOND),
        }));
        content.push(json!({ "type": "image", "data": frame.base64, "mimeType": "image/png" }));
    }
    Ok(content)
}

/// The times, in seconds, to take frames at.
fn frame_times(duration: f64, input: &ViewVideoInput) -> Result<Vec<f64>> {
    let start = input.start.unwrap_or(0.0);
    let end = input.end.unwrap_or(duration).min(duration);
    ensure!(
        start.is_finite() && start >= 0.0,
        "start must be 0 or more seconds"
    );
    ensure!(
        end.is_finite() && start < end,
        "start ({start} s) must come before end ({end} s); the video is {duration:.2} s long"
    );
    let Some(fps) = input.fps else {
        let step = (end - start) / OVERVIEW_FRAMES as f64;
        return Ok((0..OVERVIEW_FRAMES)
            .map(|index| start + step * index as f64)
            .collect());
    };
    ensure!(fps.is_finite() && fps > 0.0, "fps must be more than 0");
    let count = ((end - start) * fps).ceil().max(1.0);
    if count > MAX_FRAMES as f64 {
        bail!(
            "that's {count} frames, and one call returns at most {MAX_FRAMES}: shorten the window \
             or lower fps"
        );
    }
    Ok((0..count as usize)
        .map(|index| start + index as f64 / fps)
        .collect())
}

struct EncodedFrame {
    width: u32,
    height: u32,
    base64: String,
}

fn encode_png(image: &RgbImage, width: u32) -> Result<EncodedFrame> {
    let encode = |image: &RgbImage| -> Result<EncodedFrame> {
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(
                image.as_raw(),
                image.width(),
                image.height(),
                ExtendedColorType::Rgb8,
            )
            .context("encoding a frame as PNG")?;
        Ok(EncodedFrame {
            width: image.width(),
            height: image.height(),
            base64: base64::engine::general_purpose::STANDARD.encode(png),
        })
    };
    if width >= image.width() {
        return encode(image);
    }
    let height = (u64::from(image.height()) * u64::from(width) / u64::from(image.width())).max(1);
    let height = u32::try_from(height).context("the scaled frame is too tall")?;
    encode(&image::imageops::thumbnail(image, width, height))
}

/// Keeps COM and Media Foundation running while a video is read.
struct MediaFoundation {
    uninitialize_com: bool,
}

impl MediaFoundation {
    fn start() -> Result<Self> {
        let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        // A thread that already uses another COM mode can still use Media Foundation.
        if result.is_err() && result != RPC_E_CHANGED_MODE {
            return Err(anyhow!(windows::core::Error::from(result))).context("starting COM");
        }
        let uninitialize_com = result.is_ok();
        if let Err(error) = unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) } {
            if uninitialize_com {
                unsafe { CoUninitialize() };
            }
            return Err(anyhow!(error)).context("starting Media Foundation");
        }
        Ok(Self { uninitialize_com })
    }
}

impl Drop for MediaFoundation {
    fn drop(&mut self) {
        unsafe { MFShutdown() }.log_err();
        if self.uninitialize_com {
            unsafe { CoUninitialize() };
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Rectangle {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

/// How decoded RGB32 frames are laid out in memory.
struct FrameFormat {
    buffer_width: u32,
    buffer_height: u32,
    stride: Option<i32>,
    /// Decoders pad frames to whole macroblocks; this is the part that holds the picture.
    visible: Rectangle,
}

impl FrameFormat {
    fn read(reader: &IMFSourceReader, native: &IMFMediaType) -> Result<Self> {
        let current = unsafe { reader.GetCurrentMediaType(VIDEO_STREAM) }
            .context("reading the decoded frame format")?;
        let (buffer_width, buffer_height) = split_pair(
            unsafe { current.GetUINT64(&MF_MT_FRAME_SIZE) }
                .context("reading the decoded frame size")?,
        );
        ensure!(
            buffer_width > 0 && buffer_height > 0,
            "the video's frames are empty"
        );
        let stride = unsafe { current.GetUINT32(&MF_MT_DEFAULT_STRIDE) }
            .ok()
            .map(|stride| stride as i32);
        let native_size = unsafe { native.GetUINT64(&MF_MT_FRAME_SIZE) }
            .ok()
            .map(split_pair);
        let full = Rectangle {
            x: 0,
            y: 0,
            width: buffer_width,
            height: buffer_height,
        };
        let fits = |area: &Rectangle| {
            area.x.saturating_add(area.width) <= buffer_width
                && area.y.saturating_add(area.height) <= buffer_height
        };
        // The converted type doesn't always repeat the decoder's aperture, though its frames are
        // the same size.
        let visible = display_aperture(&current)
            .or_else(|| {
                (native_size == Some((buffer_width, buffer_height)))
                    .then(|| display_aperture(native))
                    .flatten()
            })
            .filter(fits)
            .unwrap_or(full);
        Ok(Self {
            buffer_width,
            buffer_height,
            stride,
            visible,
        })
    }
}

fn display_aperture(media_type: &IMFMediaType) -> Option<Rectangle> {
    let mut bytes = [0u8; size_of::<MFVideoArea>()];
    let mut size = 0u32;
    unsafe { media_type.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut bytes, Some(&mut size)) }
        .ok()?;
    if size as usize != bytes.len() {
        return None;
    }
    let area = unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<MFVideoArea>()) };
    let (x, y) = (area.OffsetX.value, area.OffsetY.value);
    let (width, height) = (area.Area.cx, area.Area.cy);
    (x >= 0 && y >= 0 && width > 0 && height > 0).then(|| Rectangle {
        x: x as u32,
        y: y as u32,
        width: width as u32,
        height: height as u32,
    })
}

/// Media Foundation packs sizes and ratios as the high and low halves of one number.
fn split_pair(value: u64) -> (u32, u32) {
    ((value >> 32) as u32, value as u32)
}

struct Video {
    reader: IMFSourceReader,
    native_type: IMFMediaType,
    format: FrameFormat,
    duration: f64,
    frames_per_second: Option<f64>,
    has_audio: bool,
    /// The latest frame at or before the last requested time.
    current: Option<(i64, IMFSample)>,
    /// A frame already read past the last requested time.
    pending: Option<(i64, IMFSample)>,
}

impl Video {
    fn open(path: &Path) -> Result<Self> {
        let mut attributes = None;
        unsafe { MFCreateAttributes(&mut attributes, 1) }
            .context("creating the video reader's settings")?;
        let attributes = attributes.context("Media Foundation returned no settings")?;
        // Converts whatever the decoder produces to RGB.
        unsafe { attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1) }
            .context("turning on video conversion")?;
        let reader = unsafe { MFCreateSourceReaderFromURL(&HSTRING::from(path), &attributes) }
            .map_err(|error| open_error(path, error))?;

        let native_type = unsafe { reader.GetNativeMediaType(VIDEO_STREAM, 0) }
            .with_context(|| format!("{} has no video", path.display()))?;
        let has_audio = unsafe {
            reader.GetNativeMediaType(MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32, 0)
        }
        .is_ok();
        unsafe {
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            reader.SetStreamSelection(VIDEO_STREAM, true)?;
        }

        let output_type = unsafe { MFCreateMediaType() }.context("creating the frame format")?;
        unsafe {
            output_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            output_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        }
        unsafe { reader.SetCurrentMediaType(VIDEO_STREAM, None, &output_type) }
            .map_err(|error| decode_error(path, error))?;
        let format = FrameFormat::read(&reader, &native_type)?;

        let duration = unsafe {
            reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
        }
        .context("reading the video's length")?;
        // MF_PD_DURATION is always a VT_UI8.
        let duration = unsafe { duration.Anonymous.Anonymous.Anonymous.uhVal } as f64
            / UNITS_PER_SECOND;
        ensure!(duration > 0.0, "{} has no length", path.display());

        let frames_per_second = unsafe { native_type.GetUINT64(&MF_MT_FRAME_RATE) }
            .ok()
            .map(split_pair)
            .filter(|(_, denominator)| *denominator > 0)
            .map(|(numerator, denominator)| f64::from(numerator) / f64::from(denominator));

        Ok(Self {
            reader,
            native_type,
            format,
            duration,
            frames_per_second,
            has_audio,
            current: None,
            pending: None,
        })
    }

    /// The frame on screen at `time` seconds, with its timestamp, or `None` past the end.
    fn frame_at(&mut self, time: f64) -> Result<Option<(i64, IMFSample)>> {
        let target = (time * UNITS_PER_SECOND).round() as i64;
        let position = self
            .current
            .as_ref()
            .or(self.pending.as_ref())
            .map_or(0, |(timestamp, _)| *timestamp);
        if target < position || target - position > SEEK_DISTANCE {
            self.seek(target)?;
        }
        loop {
            let next = match self.pending.take() {
                Some(next) => next,
                None => match self.read_sample()? {
                    Some(next) => next,
                    None => break,
                },
            };
            if next.0 <= target + TIMESTAMP_TOLERANCE {
                self.current = Some(next);
            } else {
                self.pending = Some(next);
                break;
            }
        }
        // After a seek the first frame can start a little after the requested time.
        Ok(self.current.clone().or_else(|| self.pending.clone()))
    }

    fn seek(&mut self, target: i64) -> Result<()> {
        let position = PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_I8,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: PROPVARIANT_0_0_0 { hVal: target },
                }),
            },
        };
        // The null GUID asks for a position in 100-nanosecond units. The reader lands on the
        // keyframe before it, and frame_at decodes forward from there.
        unsafe { self.reader.SetCurrentPosition(&GUID::zeroed(), &position) }
            .context("seeking in the video")?;
        self.current = None;
        self.pending = None;
        Ok(())
    }

    fn read_sample(&mut self) -> Result<Option<(i64, IMFSample)>> {
        loop {
            let mut flags = 0u32;
            let mut timestamp = 0i64;
            let mut sample = None;
            unsafe {
                self.reader.ReadSample(
                    VIDEO_STREAM,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut timestamp),
                    Some(&mut sample),
                )
            }
            .context("decoding the video")?;
            if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                bail!("the video couldn't be decoded");
            }
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                self.format = FrameFormat::read(&self.reader, &self.native_type)?;
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                return Ok(None);
            }
            // A gap in the stream reports no sample; keep reading.
            if let Some(sample) = sample {
                return Ok(Some((timestamp, sample)));
            }
        }
    }

    fn image(&self, sample: &IMFSample) -> Result<RgbImage> {
        let format = &self.format;
        let buffer =
            unsafe { sample.ConvertToContiguousBuffer() }.context("reading a decoded frame")?;
        let mut image = RgbImage::new(format.visible.width, format.visible.height);

        if let Ok(buffer) = buffer.cast::<IMF2DBuffer>() {
            let mut scanline0 = std::ptr::null_mut();
            let mut pitch = 0i32;
            unsafe { buffer.Lock2D(&mut scanline0, &mut pitch) }
                .context("locking a decoded frame")?;
            // Lock2D hands out the first row and the signed distance between rows, which
            // covers both top-down and bottom-up frames.
            let copied = unsafe { copy_visible(scanline0, pitch as isize, format, &mut image) };
            unsafe { buffer.Unlock2D() }.context("unlocking a decoded frame")?;
            copied?;
            return Ok(image);
        }

        let mut data = std::ptr::null_mut();
        let mut length = 0u32;
        unsafe { buffer.Lock(&mut data, None, Some(&mut length)) }
            .context("locking a decoded frame")?;
        let row_bytes = format.buffer_width as isize * 4;
        let stride = format.stride.map_or(row_bytes, |stride| stride as isize);
        let needed = stride.unsigned_abs() * format.buffer_height as usize;
        let copied = if (length as usize) < needed {
            Err(anyhow!(
                "a decoded frame has {length} bytes, but its format needs {needed}"
            ))
        } else {
            // With a negative stride the frame is stored bottom-up, so its first row is last.
            let scanline0 = if stride < 0 {
                unsafe { data.offset(-stride * (format.buffer_height as isize - 1)) }
            } else {
                data
            };
            unsafe { copy_visible(scanline0, stride, format, &mut image) }
        };
        unsafe { buffer.Unlock() }.context("unlocking a decoded frame")?;
        copied?;
        Ok(image)
    }
}

/// Copies the visible part of a locked RGB32 frame, whose bytes are blue, green, red and unused.
///
/// # Safety
///
/// `scanline0` must point to the frame's top row, and every row `pitch` bytes apart must hold
/// `format.buffer_width` pixels.
unsafe fn copy_visible(
    scanline0: *const u8,
    pitch: isize,
    format: &FrameFormat,
    image: &mut RgbImage,
) -> Result<()> {
    let row_bytes = format.buffer_width as usize * 4;
    ensure!(
        pitch.unsigned_abs() >= row_bytes,
        "a decoded frame's rows are {} bytes apart, but each holds {row_bytes}",
        pitch.unsigned_abs()
    );
    let visible = format.visible;
    let width = visible.width as usize;
    for (row, destination) in image
        .chunks_exact_mut(width * 3)
        .take(visible.height as usize)
        .enumerate()
    {
        let y = visible.y as isize + row as isize;
        let source = unsafe {
            std::slice::from_raw_parts(
                scanline0.offset(y * pitch + visible.x as isize * 4),
                width * 4,
            )
        };
        for (rgb, bgrx) in destination.chunks_exact_mut(3).zip(source.chunks_exact(4)) {
            rgb[0] = bgrx[2];
            rgb[1] = bgrx[1];
            rgb[2] = bgrx[0];
        }
    }
    Ok(())
}

fn open_error(path: &Path, error: windows::core::Error) -> anyhow::Error {
    if error.code() == MF_E_UNSUPPORTED_BYTESTREAM_TYPE {
        anyhow!(
            "Windows can't open {}: it isn't a video format Windows knows",
            path.display()
        )
    } else {
        anyhow!(error).context(format!("opening {}", path.display()))
    }
}

fn decode_error(path: &Path, error: windows::core::Error) -> anyhow::Error {
    if error.code() == MF_E_TOPO_CODEC_NOT_FOUND || error.code() == MF_E_INVALIDMEDIATYPE {
        anyhow!(
            "Windows has no decoder for the video in {}. HEVC, VP9 and AV1 videos need the \
             matching extension from the Microsoft Store.",
            path.display()
        )
    } else {
        anyhow!(error).context(format!("preparing to decode {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(start: Option<f64>, end: Option<f64>, fps: Option<f64>) -> ViewVideoInput {
        ViewVideoInput {
            path: PathBuf::from("C:\\video.mp4"),
            start,
            end,
            fps,
            width: None,
        }
    }

    #[test]
    fn spreads_an_overview_over_the_window() {
        let times = frame_times(12.0, &input(None, None, None)).expect("times");
        assert_eq!(times.len(), OVERVIEW_FRAMES);
        assert_eq!(times.first(), Some(&0.0));
        assert_eq!(times.get(1), Some(&1.0));
        assert_eq!(times.last(), Some(&11.0));

        let times = frame_times(12.0, &input(Some(4.0), Some(8.0), None)).expect("times");
        assert_eq!(times.len(), OVERVIEW_FRAMES);
        assert!(times.iter().all(|time| (4.0..8.0).contains(time)));
    }

    #[test]
    fn samples_a_window_at_the_requested_rate() {
        let times = frame_times(11.07, &input(None, None, Some(1.0))).expect("times");
        assert_eq!(times, (0..12).map(f64::from).collect::<Vec<_>>());

        let times = frame_times(11.07, &input(Some(8.4), Some(8.5), Some(1.0))).expect("times");
        assert_eq!(times, [8.4]);

        let times = frame_times(11.07, &input(Some(2.0), Some(2.5), Some(30.0))).expect("times");
        assert_eq!(times.len(), 15);
        assert_eq!(times.first(), Some(&2.0));
    }

    #[test]
    fn rejects_bad_windows_and_too_many_frames() {
        assert!(frame_times(10.0, &input(Some(5.0), Some(5.0), None)).is_err());
        assert!(frame_times(10.0, &input(Some(-1.0), None, None)).is_err());
        assert!(frame_times(10.0, &input(Some(12.0), None, None)).is_err());
        assert!(frame_times(10.0, &input(None, None, Some(0.0))).is_err());
        let error = frame_times(10.0, &input(None, None, Some(30.0)))
            .expect_err("300 frames are too many");
        assert!(error.to_string().contains("at most 30"), "{error}");
        // An end past the video is cut to its length.
        let times = frame_times(10.0, &input(Some(9.0), Some(60.0), Some(2.0))).expect("times");
        assert_eq!(times, [9.0, 9.5]);
    }
}
