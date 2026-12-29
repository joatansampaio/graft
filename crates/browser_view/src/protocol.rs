//! Messages between Graft and `graft-browser-host`, one JSON value per line.
//! Graft writes [`Command`]s to the host's stdin; the host writes [`Event`]s to
//! its stdout. Frame pixels don't go through the pipe: the host writes them to
//! the frame file named on its command line and announces them with
//! [`Event::Frame`].

use serde::{Deserialize, Serialize};

/// Host argument that shuts the page off from the network and from every file but its own.
pub const ISOLATED_ARGUMENT: &str = "--graft-isolated";
/// Host argument with the color behind the page, as eight hex digits (ARGB).
pub const BACKGROUND_ARGUMENT: &str = "--graft-background=";
/// A page logs this and a number of CSS pixels to the console to tell how tall its content is.
pub const CONTENT_HEIGHT_MESSAGE: &str = "graft-content-height:";

pub const MODIFIER_SHIFT: u32 = 1 << 1;
pub const MODIFIER_CONTROL: u32 = 1 << 2;
pub const MODIFIER_ALT: u32 = 1 << 3;
pub const MODIFIER_LEFT_BUTTON: u32 = 1 << 4;
pub const MODIFIER_MIDDLE_BUTTON: u32 = 1 << 5;
pub const MODIFIER_RIGHT_BUTTON: u32 = 1 << 6;
pub const MODIFIER_COMMAND: u32 = 1 << 7;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Command {
    /// The view's size in logical pixels and the window's scale factor.
    Resize {
        width: u32,
        height: u32,
        scale_factor: f32,
        /// Cut frames off below the page's content, so the page can change its height without
        /// resizing the view. Chromium stretches some frames after a resize.
        #[serde(default)]
        fit_content: bool,
    },
    MouseMove {
        x: i32,
        y: i32,
        modifiers: u32,
    },
    MouseLeave {
        x: i32,
        y: i32,
        modifiers: u32,
    },
    MouseButton {
        x: i32,
        y: i32,
        button: MouseButton,
        up: bool,
        click_count: i32,
        modifiers: u32,
    },
    Wheel {
        x: i32,
        y: i32,
        delta_x: i32,
        delta_y: i32,
        modifiers: u32,
    },
    /// A key press or release, with `key_code` being a Windows virtual key
    /// code, which is what Chromium expects from embedders on every platform.
    Key {
        key_code: i32,
        down: bool,
        modifiers: u32,
    },
    /// Text produced by a key press.
    Character {
        character: u16,
        modifiers: u32,
    },
    Focus(bool),
    /// Graft finished reading the last frame, so the host may overwrite the
    /// frame file.
    FrameConsumed,
    /// Nobody can see the page, so it needs no painting.
    Hidden(bool),
    Navigate(String),
    Reload,
    GoBack,
    GoForward,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Cursor {
    Default,
    Pointer,
    Text,
    Move,
    ResizeColumn,
    ResizeRow,
    NotAllowed,
    Crosshair,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Event {
    /// A BGRA frame of `width * height * 4` bytes is in the frame file.
    Frame {
        width: u32,
        height: u32,
    },
    Title(String),
    Address(String),
    LoadingState {
        is_loading: bool,
        can_go_back: bool,
        can_go_forward: bool,
    },
    Cursor(Cursor),
    /// The height of an embedded page's content, in CSS pixels.
    ContentHeight(u32),
}
