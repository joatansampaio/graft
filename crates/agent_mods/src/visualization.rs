use anyhow::{Result, ensure};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const SHOW_VISUALIZATION_TOOL_NAME: &str = "show_visualization";
/// The page travels in the conversation and is read again whenever the conversation opens.
const MAX_HTML_BYTES: usize = 1024 * 1024;

/// Show a live HTML page right in the conversation: a chart, a diagram, an animation or something
/// the user can play with. Use it when a picture explains better than text, or when the user asks
/// for a visualization.
///
/// The page is shut off from the network and from files, so put all data, styles and scripts in
/// `html`, and list the libraries it needs in `libraries`. It fills the width of the conversation
/// (often 400 to 900 pixels, so lay it out fluidly) and is as tall as its content. Graft sets the
/// font and these CSS variables to the user's theme, so use them for a page that fits in:
/// --background, --surface, --border, --text, --muted, --accent, --success, --warning, --error,
/// --font, --font-mono. Don't add a page title or an outer card, since Graft shows `title` above
/// the page and a border around it. Animate with CSS or requestAnimationFrame. The user sees the
/// page, so don't describe it again in full.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ShowVisualizationInput {
    /// A short title that Graft shows above the page.
    pub title: String,
    /// The content of the page's body, with its <style> and <script> elements.
    pub html: String,
    /// Libraries to load before the page: `d3` (global `d3`, version 7) and `chart.js` (global
    /// `Chart`, version 4).
    #[serde(default)]
    pub libraries: Vec<VisualizationLibrary>,
    /// A fixed height in pixels, for a page without a height of its own, such as one that fills
    /// the window (100vh). Leave it out to fit the content.
    #[serde(default)]
    pub height: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum VisualizationLibrary {
    #[serde(rename = "d3")]
    D3,
    #[serde(rename = "chart.js")]
    ChartJs,
}

impl ShowVisualizationInput {
    pub(crate) fn check(&self) -> Result<()> {
        ensure!(!self.html.trim().is_empty(), "`html` is empty");
        ensure!(
            self.html.len() <= MAX_HTML_BYTES,
            "`html` has {} bytes, and at most {MAX_HTML_BYTES} fit",
            self.html.len()
        );
        Ok(())
    }
}

/// Whether a tool call shows a visualization. Agents name MCP tools in their own way, so the input
/// decides when the name doesn't.
pub fn is_visualization_call(
    tool_name: Option<&str>,
    raw_input: Option<&serde_json::Value>,
) -> bool {
    let Some(object) = raw_input.and_then(|input| input.as_object()) else {
        return false;
    };
    let has_the_shape = object.contains_key("title")
        && object.contains_key("html")
        && object
            .keys()
            .all(|key| ["title", "html", "libraries", "height"].contains(&key.as_str()));
    has_the_shape
        || tool_name.is_some_and(|name| {
            name.ends_with(SHOW_VISUALIZATION_TOOL_NAME) && object.contains_key("html")
        })
}

pub fn visualization_from_tool_call(
    tool_name: Option<&str>,
    raw_input: Option<&serde_json::Value>,
) -> Option<ShowVisualizationInput> {
    if !is_visualization_call(tool_name, raw_input) {
        return None;
    }
    let input = serde_json::from_value::<ShowVisualizationInput>(raw_input?.clone()).ok()?;
    input.check().ok()?;
    Some(input)
}
