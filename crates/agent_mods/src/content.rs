use anyhow::{Result, bail, ensure};
use collections::{BTreeSet, HashSet};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::str::FromStr as _;
use ui::IconName;

const MAX_NODES: usize = 800;
const MAX_DEPTH: usize = 8;
const MAX_WIDTH: u32 = 2000;
const MAX_LABEL_CHARS: usize = 300;
const MAX_TEXT_CHARS: usize = 4000;
const MAX_PROMPT_CHARS: usize = 8000;
const MAX_ID_CHARS: usize = 100;

/// What a mod shows in one slot.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SlotContent {
    /// Heading shown first, such as a ticket's name. In the side panel it heads the mod's page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Short text next to the title, such as a count or a state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    /// An http(s) URL that the title opens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Icon before the title: a Graft icon name in snake_case, such as `debug`, `check`, `book`,
    /// `sparkle`, `warning`, `list_todo`, `git_branch` or `blocks`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Buttons for the whole slot: at the end of the band, or in the side panel's header.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<Action>,
    /// Draws the slot without Graft's frame: no border, background or padding around the band,
    /// and no padding in the side panel, so the content's own boxes decide the look.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub plain: bool,
    /// Says the slot needs the user, such as `Ready to commit`. Graft badges the mod in the side
    /// panel, opens the panel on it, and notifies the user when Graft isn't focused. Unanswered
    /// questions count on their own; clear this once the user has acted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention: Option<String>,
    /// The components to show, in order.
    #[serde(default)]
    pub items: Vec<SlotItem>,
}

/// One building block of a slot. `box`, `text`, `icon` and `spacer` are the layout primitives:
/// with them a mod lays out the slot however it wants. The other items are ready-made
/// components. The band puts its top-level items in a row and shows bigger components (tabs,
/// lists, cards, tables, checklists) compactly, often as a dropdown; the side panel stacks them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SlotItem {
    /// Text. Line breaks are kept.
    Text(TextData),
    /// A container that lays out its items in a row or a column, with the spacing, alignment,
    /// size, border and background the mod chooses. Clicking it can run an action. Boxes nest.
    Box(BoxData),
    /// An icon on its own.
    Icon {
        /// A Graft icon name in snake_case.
        name: String,
        #[serde(default)]
        size: Size,
        #[serde(default)]
        tone: Tone,
        /// A color that replaces the tone's; see `TextData::color`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
    },
    /// Empty space that grows, to push the items after it to the far end of a row or column.
    Spacer,
    /// A section heading.
    Heading { text: String },
    /// A labelled value, such as `Owner: Ana`.
    Field(FieldData),
    /// A short colored status label.
    Pill(PillData),
    /// A number with a label, such as `Open: 12`, drawn large in the side panel.
    Stat {
        label: String,
        value: String,
        #[serde(default)]
        tone: Tone,
        /// Small text under the value, such as `+3 this week`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
        /// What clicking the stat does, such as running a command that filters the slot to the
        /// things it counts.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        action: Option<Action>,
        /// Colors, gradients, borders and shadows, in the side panel; see `StyleData`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        style: Option<StyleData>,
    },
    /// A link that opens an http(s) URL.
    Link {
        label: String,
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
    },
    /// A button. See `Action`.
    Button(Action),
    /// A progress bar. `value` goes from 0 to 1.
    Progress {
        value: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default)]
        tone: Tone,
        /// A color that replaces the tone's, as for a pill's `color`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
    },
    /// A thin separator.
    Divider,
    /// Stages of a process, such as Pick, Analyze, Decide, Fix, Commit and Re-review, with
    /// each one's state.
    Steps { steps: Vec<Step> },
    /// Items kept together under an optional title. With `collapsible`, the user can fold it.
    Group {
        /// Keeps the folded state stable while the content is updated.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        /// `column` stacks the items, `row` puts them side by side. The band always uses a row.
        #[serde(default)]
        layout: Layout,
        #[serde(default)]
        collapsible: bool,
        /// Whether a collapsible group starts folded.
        #[serde(default)]
        collapsed: bool,
        items: Vec<SlotItem>,
    },
    /// Tabs that the user switches between instantly, without asking the agent. Tabs can't
    /// contain tabs.
    Tabs {
        /// Keeps the selected tab stable while the content is updated.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        tabs: Vec<Tab>,
        /// The tab selected at first, counting from 0.
        #[serde(default)]
        selected: usize,
    },
    /// A button that opens a dropdown menu. Each entry opens a URL or sends a prompt.
    Menu {
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
        entries: Vec<MenuEntry>,
    },
    /// Rows such as issues or files. In the band it's a dropdown labelled with `title`. With
    /// `selectable`, the user ticks rows and the list's `actions` apply to the ticked ones.
    List {
        /// Keeps the ticked rows stable while the content is updated.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        /// Lets the user tick rows, so the list's actions apply to the ticked ones only.
        #[serde(default)]
        selectable: bool,
        /// Actions for all rows (or the ticked ones), such as "Address selected". Use the
        /// `{{rows}}`, `{{selected}}`, `{{selected_ids}}`, `{{count}}` and `{{selected_count}}`
        /// placeholders in their prompts.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        actions: Vec<Action>,
        rows: Vec<ListRow>,
        /// Shown when there are no rows.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        empty_text: Option<String>,
        /// Draws a line between the rows.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        dividers: bool,
        /// The space between rows. Give rows with their own `style` some.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gap: Option<Space>,
    },
    /// A small table. Every row needs as many cells as there are columns.
    Table {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        columns: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    /// A read-only checklist, such as release steps.
    Checklist {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        items: Vec<ChecklistItem>,
    },
    /// Cards for pieces of work, such as one card per review. Each card shows its own status,
    /// progress and actions; the block's `actions` apply to all cards (or the selected ones).
    /// Update single cards with update_mod_cards instead of resending the slot, including from
    /// subagents working on one card each.
    Cards(CardsBlock),
    /// A text box the user types in. Buttons in the same slot read what's typed with the
    /// `{{input.<id>}}` placeholder.
    Input(InputData),
    /// Options the user picks from, as buttons or a dropdown. Buttons in the same slot read the
    /// picked values with the `{{input.<id>}}` placeholder (comma-separated when `multiple`).
    Select(SelectData),
    /// A question for the user, with options as buttons and a box for any other answer. The
    /// answer is sent to the agent as a message, queued if the agent is busy, so the agent can
    /// keep working while it waits.
    Question(QuestionData),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct InputData {
    /// Names the box for `{{input.<id>}}`. Unique among the slot's inputs and selects.
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    /// Text the box starts with, such as a proposed commit message. Sending a different value
    /// later replaces what the user typed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// Lets the text span several lines.
    #[serde(default)]
    pub multiline: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TextData {
    pub text: String,
    #[serde(default)]
    pub tone: Tone,
    /// A preset: `normal`, `bold`, `italic`, `small` or `mono`. `size`, `weight`, `italic` and
    /// `mono` override it.
    #[serde(default)]
    pub style: TextStyle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<Size>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<Weight>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub italic: bool,
    /// Uses the editor's font, for code, paths and ids.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mono: bool,
    /// A color that replaces the tone's: a named color (`gray`, `brown`, `red`, `orange`,
    /// `yellow`, `green`, `teal`, `blue`, `indigo`, `purple`, `pink`) or a hex color.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Cuts the text to one line, ending in "…", instead of wrapping it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncate: bool,
}

impl TextData {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }
}

/// Spacing for a box's `gap` and `padding`: none, 2, 4, 8, 12 or 16 pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Space {
    #[default]
    None,
    Xs,
    Sm,
    Md,
    Lg,
    Xl,
}

/// The size of text and icons.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Size {
    Xs,
    #[default]
    Sm,
    Md,
    Lg,
    Xl,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Weight {
    #[default]
    Normal,
    Medium,
    Semibold,
    Bold,
}

/// Where a box puts its items across its direction: the vertical position in a row, the
/// horizontal one in a column.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Align {
    Start,
    Center,
    End,
    /// As wide (in a column) or tall (in a row) as the box.
    Stretch,
}

/// Where a box puts its items along its direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Justify {
    #[default]
    Start,
    Center,
    End,
    /// The first item at the start, the last at the end, the space shared between them.
    Between,
}

/// A box's width: `full` (the whole width it can get), or a number of pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Width {
    Pixels(u32),
    Keyword(WidthKeyword),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WidthKeyword {
    Full,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BoxData {
    /// Keeps state such as hover stable while the content is updated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// `column` (default) stacks the items, `row` puts them side by side.
    #[serde(default)]
    pub direction: Layout,
    #[serde(default = "default_gap")]
    pub gap: Space,
    #[serde(default)]
    pub padding: Space,
    /// Defaults to `center` in a row and `stretch` in a column.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub align: Option<Align>,
    #[serde(default)]
    pub justify: Justify,
    /// Lets a row's items flow onto more lines when they don't fit.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wrap: bool,
    /// Takes the space left in the box around it, such as the middle of a row.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub grow: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<Width>,
    /// Draws a border: `true` for the theme's, or a tone or color name for a colored one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border: Option<BorderSpec>,
    /// Fills the box: `surface`, `elevated` or `editor` for the theme's backgrounds, a tone
    /// (`accent`, `success`, `warning`, `error`, `muted`) for its soft background, or a named or
    /// hex color, drawn faintly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<String>,
    /// Rounds the corners.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rounded: bool,
    /// What clicking the box does; the same shape as a button, whose `label` names it for
    /// confirmations. Buttons inside the box still do their own thing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<Action>,
    /// Shown when the pointer rests on the box.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tooltip: Option<String>,
    /// Colors, gradients, borders and shadows; see `StyleData`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<StyleData>,
    #[serde(default)]
    pub items: Vec<SlotItem>,
}

fn default_gap() -> Space {
    Space::Sm
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum BorderSpec {
    Theme(bool),
    Colored(String),
}

/// How a box, stat, list row or card is painted. Every color takes the same names as a box's
/// `background`: `surface`, `elevated`, `editor`, a tone, or a named or hex color.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StyleData {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<String>,
    /// Fills the background with a gradient instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gradient: Option<GradientData>,
    /// How strongly tones and named or hex colors fill the background or gradient, from 0 to 1.
    /// Defaults to 0.14, a faint tint that keeps text readable; 1 is the solid color.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strength: Option<f32>,
    /// Draws a border: `true` for the theme's, or a color for a colored one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border: Option<BorderSpec>,
    /// Draws a solid bar of this color along the left edge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent: Option<String>,
    /// How round the corners are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corners: Option<Space>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub padding: Option<Space>,
    /// Lifts it off the background with a soft shadow.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shadow: bool,
    /// Surrounds it with a soft light of this color, to draw the eye to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glow: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GradientData {
    /// A color as for `background`, or `transparent`.
    pub from: String,
    /// A color as for `background`, or `transparent`.
    pub to: String,
    /// The direction in degrees: 90 (the default) runs left to right, 180 top to bottom.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub angle: Option<f32>,
}

/// The gradient color that lets whatever is behind show through.
pub const TRANSPARENT: &str = "transparent";

/// A background or border color a mod named, read once its name is known to be valid.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fill {
    Surface,
    Elevated,
    Editor,
    Tone(Tone),
    Color(gpui::Hsla),
}

/// Parses a box's `background` or colored `border`.
pub fn parse_fill(name: &str) -> Result<Fill> {
    Ok(match name.trim() {
        "surface" => Fill::Surface,
        "elevated" => Fill::Elevated,
        "editor" => Fill::Editor,
        "neutral" => Fill::Tone(Tone::Neutral),
        "muted" => Fill::Tone(Tone::Muted),
        "accent" => Fill::Tone(Tone::Accent),
        "success" => Fill::Tone(Tone::Success),
        "warning" => Fill::Tone(Tone::Warning),
        "error" => Fill::Tone(Tone::Error),
        other => Fill::Color(parse_color(other).map_err(|error| {
            anyhow::anyhow!(
                "{error}; a box can also use surface, elevated, editor or a tone \
                 (neutral, muted, accent, success, warning, error)"
            )
        })?),
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StepState {
    #[default]
    Pending,
    Current,
    Done,
    /// Failed or blocked.
    Error,
    Skipped,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Step {
    pub label: String,
    #[serde(default)]
    pub state: StepState,
    /// Shown when the pointer rests on the step, such as `2 of 3 reviews`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SelectStyle {
    /// A row of toggle buttons, for a few short options.
    #[default]
    Buttons,
    /// A dropdown, for many or long options.
    Dropdown,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SelectOption {
    /// What `{{input.<id>}}` gives for this option. Defaults to the label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    pub label: String,
    /// Secondary text, shown in dropdowns and tooltips.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl SelectOption {
    pub fn value(&self) -> &str {
        self.value.as_deref().unwrap_or(&self.label)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SelectData {
    /// Names the select for `{{input.<id>}}`. Unique among the slot's inputs and selects.
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub options: Vec<SelectOption>,
    /// Lets the user pick several options.
    #[serde(default)]
    pub multiple: bool,
    /// Values picked at first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected: Vec<String>,
    #[serde(default)]
    pub style: SelectStyle,
    /// Buttons for what was picked: at the end of the dropdown (after a line), or after the
    /// toggle buttons. They read the picks with `{{input.<id>}}`; one that uses it stays
    /// disabled until something is picked. A `multiple` dropdown stays open while the user
    /// picks, and closes when one of these runs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<Action>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct QuestionOption {
    pub label: String,
    /// A short note under the options when the pointer rests on this one, such as its
    /// consequence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Marks the option you recommend; it's drawn as the main button.
    #[serde(default)]
    pub recommended: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct QuestionData {
    /// Names the question in the answer message. Use a new id for every new question.
    pub id: String,
    /// What the question is about, such as `KR-714 #1 · My Commissions sort`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The question, with the context the user needs to answer it.
    pub text: String,
    /// Answers the user can pick with one click. Put the recommended one first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<QuestionOption>,
    /// Shows a box for an answer in the user's own words.
    #[serde(default = "default_true")]
    pub allow_text: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    /// The message the answer is sent as. Defaults to
    /// `Answer to question <id> (<title>): <answer>`. Can use `{{answer}}`, `{{question.id}}`
    /// and `{{question.title}}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// The answer, once you have it. An answered question shows it instead of the options.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// The code the question is about; the question gets a "Show code" button that opens it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<OpenFile>,
}

fn default_true() -> bool {
    true
}

impl QuestionData {
    /// The message that sends `answer` to the agent.
    pub fn answer_prompt(&self, answer: &str) -> String {
        match &self.prompt {
            Some(prompt) => fill_placeholders(prompt, |name| match name {
                "answer" => Some(answer.to_string()),
                "question.id" => Some(self.id.clone()),
                "question.title" => Some(self.title.clone().unwrap_or_default()),
                _ => None,
            }),
            None => match &self.title {
                Some(title) => format!("Answer to question {} ({title}): {answer}", self.id),
                None => format!("Answer to question {}: {answer}", self.id),
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Tone {
    #[default]
    Neutral,
    Muted,
    Accent,
    Success,
    Warning,
    Error,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TextStyle {
    #[default]
    Normal,
    Bold,
    Italic,
    Small,
    Mono,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Layout {
    #[default]
    Column,
    Row,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActionStyle {
    /// A bordered button.
    #[default]
    Default,
    /// A filled, accent-colored button for the main action.
    Primary,
    /// A borderless button.
    Subtle,
    /// A red button for destructive actions.
    Danger,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FieldData {
    pub label: String,
    pub value: String,
    #[serde(default)]
    pub tone: Tone,
    /// An http(s) URL the value opens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PillData {
    pub label: String,
    #[serde(default)]
    pub tone: Tone,
    /// A color that replaces the tone's: one of `gray`, `brown`, `red`, `orange`, `yellow`,
    /// `green`, `teal`, `blue`, `indigo`, `purple` or `pink`, or a hex color such as `#8b5a2b`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Entries that clicking the pill opens, such as the statuses it can change to. The same
    /// entries as a menu's; on a list row they can use `{{row.*}}` placeholders, and on a card
    /// `{{card.*}}`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub menu: Vec<MenuEntry>,
}

/// Something the user can click. Give exactly one of `prompt`, `url` or `command`.
///
/// A prompt is sent as the user's next message (or added to their draft when they're typing). A
/// command runs one of the mod's own commands (declared in its manifest) without involving the
/// agent, with `input` passed to it; its output can redraw the slot. Prompts and inputs can use
/// placeholders that Graft fills in when clicked: on a card's action
/// `{{card.id}}`, `{{card.title}}`, `{{card.status}}` and `{{card.url}}`; on a list row's action
/// `{{row.id}}`, `{{row.title}}` and `{{row.url}}`; on a cards block's action `{{cards}}` (a line
/// per card), `{{selected}}` (a line per selected card, or every card when none is selected),
/// `{{selected_ids}}` (comma-separated), `{{count}}` and `{{selected_count}}`, and the same on a
/// selectable list's action, plus `{{rows}}`. Anywhere in a slot, `{{input.<id>}}` gives what the
/// user typed in that input or picked in that select.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Action {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The name of a command in the mod's manifest `commands`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Passed to the command in the `GRAFT_INPUT` environment variable. Only with `command`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
    /// Sends the prompt to the conversation that coordinates this run instead of this one,
    /// starting that conversation (and linking it to the run) the first time. Without a prompt,
    /// the button opens the run's conversation. Can use placeholders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    /// Sends the prompt to a new conversation instead of this one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub new_conversation: bool,
    /// Opens a file of the project in the editor instead, such as the code a question is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<OpenFile>,
    /// Opens the project's uncommitted changes in the diff view instead.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub diff: bool,
    /// Opens the view of this conversation's subagent with this title instead, so the user
    /// can follow its work. An exact title (ignoring case) wins over one that contains it; among
    /// several, the latest subagent wins. Give each subagent a unique description to match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<String>,
    /// Asks the user to confirm with this question in a dialog before the action runs. Use it
    /// for actions that are hard to undo, such as committing or pushing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm: Option<String>,
    /// More text for the confirmation dialog, such as what will be pushed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_detail: Option<String>,
    /// Asks the user for text in a small floating box before the action runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<AskData>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default)]
    pub style: ActionStyle,
    /// Shown when the pointer rests on the button.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tooltip: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Tab {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// A short count or note next to the label, such as `3`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
    pub items: Vec<SlotItem>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MenuEntryKind {
    /// A clickable entry; give it a `prompt`, a `url` or a `command`.
    #[default]
    Entry,
    /// A non-clickable section title.
    Header,
    /// A line between entries.
    Separator,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MenuEntry {
    #[serde(default)]
    pub kind: MenuEntryKind,
    #[serde(default)]
    pub label: String,
    /// Secondary text on the right, such as a status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default)]
    pub tone: Tone,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The name of a command in the mod's manifest `commands`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Passed to the command in the `GRAFT_INPUT` environment variable. Only with `command`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
    /// Sends the prompt to this run's conversation; see `Action::run`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    /// Sends the prompt to a new conversation instead of this one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub new_conversation: bool,
    /// Opens a file of the project in the editor instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<OpenFile>,
    /// Opens the project's uncommitted changes in the diff view instead.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub diff: bool,
    /// Opens the view of this conversation's subagent with this title instead, so the user
    /// can follow its work. An exact title (ignoring case) wins over one that contains it; among
    /// several, the latest subagent wins. Give each subagent a unique description to match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<String>,
    /// Asks the user to confirm with this question before the entry runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm: Option<String>,
    /// More text for the confirmation dialog.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_detail: Option<String>,
    /// Asks the user for text in a small floating box before the entry runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<AskData>,
}

/// A floating text box that opens where the user clicked. What they type replaces `{{answer}}`
/// in the action's `prompt` or `input`; it's empty when they type nothing.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AskData {
    /// Says what to type, such as `Extra context (optional)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    /// Text the box starts with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// The button that runs the action. Defaults to the action's label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submit: Option<String>,
    /// Keeps the button disabled until the user types something.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub required: bool,
}

/// A file to open in the editor.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct OpenFile {
    /// Relative to the project's folder, or absolute.
    pub path: String,
    /// The line to put the cursor on, counting from 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ListRow {
    /// Used by `{{row.id}}` in prompts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pills: Vec<PillData>,
    /// What clicking the row opens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// What clicking the row sends, when it has no `url`. Can use `{{row.*}}` placeholders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// A dropdown that clicking the row opens instead, such as "Open in browser", "Work on this"
    /// and "Resolve". Its entries can use `{{row.*}}` placeholders in prompts and inputs. Don't
    /// combine it with `url` or `prompt`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub menu: Vec<MenuEntry>,
    /// Small buttons at the end of the row.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<Action>,
    /// Any items, drawn under the row's title and subtitle. Row placeholders work in their
    /// actions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<SlotItem>,
    /// Colors, gradients, borders and shadows; see `StyleData`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<StyleData>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ChecklistItem {
    pub label: String,
    #[serde(default)]
    pub done: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CardsBlock {
    /// Names the block for update_mod_cards. Unique within the slot.
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Lets the user tick cards, so the block's actions apply to the ticked ones only.
    #[serde(default)]
    pub selectable: bool,
    /// Actions for all cards (or the selected ones), such as "Approve all" or "Retry failed".
    /// Use the `{{cards}}`, `{{selected}}` and `{{selected_ids}}` placeholders in their prompts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<Action>,
    #[serde(default)]
    pub cards: Vec<Card>,
    /// Shown when there are no cards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub empty_text: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CardStatus {
    pub label: String,
    #[serde(default)]
    pub tone: Tone,
    /// A color that replaces the tone's, as for a pill's `color`. The tone still decides whether
    /// the card counts as done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Card {
    /// Unique within the block; update_mod_cards finds the card by it.
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// An http(s) URL the title opens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<CardStatus>,
    /// From 0 to 1. Leave it out when there's no measurable progress.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<f32>,
    /// True while work on the card is under way: Graft animates its progress bar and status, so
    /// the user can see that something is happening. Set it back to false when the work stops.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub busy: bool,
    /// A few lines about the current state, such as the last thing done or a finding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<FieldData>,
    /// Actions for this card only. Use `{{card.*}}` placeholders in their prompts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<Action>,
    /// Cards with the same group are drawn together under it, such as the area or files they
    /// touch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Small labels next to the title, such as `shares Ledger.cs` or `same as KR-713 #2`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pills: Vec<PillData>,
    /// Any items, drawn in the card after its body and fields, such as a box with a custom
    /// layout. Card placeholders work in their actions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<SlotItem>,
    /// Colors, gradients, borders and shadows; see `StyleData`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<StyleData>,
}

/// Changes to one card. Fields left out keep their current value. A new card without a `title`
/// uses its id as the title.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CardPatch {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<CardStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub busy: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<Vec<FieldData>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actions: Option<Vec<Action>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pills: Option<Vec<PillData>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<Vec<SlotItem>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<StyleData>,
}

impl CardPatch {
    pub fn apply(&self, card: &mut Card) {
        if let Some(title) = &self.title {
            card.title = title.clone();
        }
        if let Some(subtitle) = &self.subtitle {
            card.subtitle = Some(subtitle.clone());
        }
        if let Some(icon) = &self.icon {
            card.icon = Some(icon.clone());
        }
        if let Some(url) = &self.url {
            card.url = Some(url.clone());
        }
        if let Some(status) = &self.status {
            card.status = Some(status.clone());
        }
        if let Some(progress) = self.progress {
            card.progress = Some(progress);
        }
        if let Some(style) = &self.style {
            card.style = Some(style.clone());
        }
        if let Some(busy) = self.busy {
            card.busy = busy;
        }
        if let Some(body) = &self.body {
            card.body = Some(body.clone());
        }
        if let Some(fields) = &self.fields {
            card.fields = fields.clone();
        }
        if let Some(actions) = &self.actions {
            card.actions = actions.clone();
        }
        if let Some(group) = &self.group {
            card.group = Some(group.clone());
        }
        if let Some(pills) = &self.pills {
            card.pills = pills.clone();
        }
        if let Some(items) = &self.items {
            card.items = items.clone();
        }
    }

    pub fn to_card(&self) -> Card {
        let mut card = Card {
            id: self.id.clone(),
            title: self.id.clone(),
            ..Card::default()
        };
        self.apply(&mut card);
        card
    }
}

impl SlotContent {
    pub fn validate(&self) -> Result<()> {
        self.validated_commands().map(|_| ())
    }

    /// Validates the content and returns the names of the mod commands its buttons run, which
    /// the mod has to declare.
    pub fn validated_commands(&self) -> Result<BTreeSet<String>> {
        let mut validator = Validator::default();
        validator.optional_text("title", self.title.as_deref(), MAX_LABEL_CHARS)?;
        validator.optional_text("subtitle", self.subtitle.as_deref(), MAX_LABEL_CHARS)?;
        validator.optional_url(self.url.as_deref())?;
        validator.optional_icon(self.icon.as_deref())?;
        validator.optional_text("attention", self.attention.as_deref(), MAX_LABEL_CHARS)?;
        for action in &self.actions {
            validator.action(action)?;
        }
        validator.items(&self.items, 0, false)?;
        Ok(validator.commands)
    }

    /// Visits every cards block, including those inside groups and tabs.
    pub fn cards_blocks_mut(&mut self) -> Vec<&mut CardsBlock> {
        fn collect<'a>(items: &'a mut [SlotItem], blocks: &mut Vec<&'a mut CardsBlock>) {
            for item in items {
                match item {
                    SlotItem::Cards(block) => blocks.push(block),
                    SlotItem::Group { items, .. } => collect(items, blocks),
                    SlotItem::Box(data) => collect(&mut data.items, blocks),
                    SlotItem::Tabs { tabs, .. } => {
                        for tab in tabs {
                            collect(&mut tab.items, blocks);
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut blocks = Vec::new();
        collect(&mut self.items, &mut blocks);
        blocks
    }

    /// Applies card changes to the block named `cards_id`, adding the block at the end when the
    /// slot doesn't have it yet.
    pub fn apply_card_changes(&mut self, cards_id: &str, upsert: &[CardPatch], remove: &[String]) {
        let exists = self
            .cards_blocks_mut()
            .iter()
            .any(|block| block.id == cards_id);
        if !exists {
            self.items.push(SlotItem::Cards(CardsBlock {
                id: cards_id.to_string(),
                ..CardsBlock::default()
            }));
        }
        let Some(block) = self
            .cards_blocks_mut()
            .into_iter()
            .find(|block| block.id == cards_id)
        else {
            return;
        };
        block.cards.retain(|card| !remove.contains(&card.id));
        for patch in upsert {
            match block.cards.iter_mut().find(|card| card.id == patch.id) {
                Some(card) => patch.apply(card),
                None => block.cards.push(patch.to_card()),
            }
        }
    }
}

#[derive(Default)]
struct Validator {
    nodes: usize,
    cards_ids: HashSet<String>,
    form_ids: HashSet<String>,
    question_ids: HashSet<String>,
    commands: BTreeSet<String>,
}

impl Validator {
    fn count(&mut self) -> Result<()> {
        self.nodes += 1;
        ensure!(
            self.nodes <= MAX_NODES,
            "a slot can hold at most {MAX_NODES} items, rows, cards and entries in all"
        );
        Ok(())
    }

    fn items(&mut self, items: &[SlotItem], depth: usize, in_tabs: bool) -> Result<()> {
        ensure!(
            items.is_empty() || depth < MAX_DEPTH,
            "items are nested too deeply; at most {MAX_DEPTH} levels of boxes, groups, tabs, cards and rows"
        );
        for item in items {
            self.item(item, depth, in_tabs)?;
        }
        Ok(())
    }

    fn item(&mut self, item: &SlotItem, depth: usize, in_tabs: bool) -> Result<()> {
        self.count()?;
        match item {
            SlotItem::Text(text) => {
                text_limit("text", &text.text, MAX_TEXT_CHARS)?;
                self.optional_color(text.color.as_deref())?;
            }
            SlotItem::Box(data) => {
                self.optional_id(data.id.as_deref())?;
                if let Some(Width::Pixels(width)) = data.width {
                    ensure!(
                        (1..=MAX_WIDTH).contains(&width),
                        "a box's width must be 1 to {MAX_WIDTH} pixels, got {width}"
                    );
                }
                if let Some(BorderSpec::Colored(color)) = &data.border {
                    parse_fill(color)?;
                }
                if let Some(background) = &data.background {
                    parse_fill(background)?;
                }
                if let Some(action) = &data.action {
                    self.action(action)?;
                }
                self.style(data.style.as_ref())?;
                self.optional_text("box tooltip", data.tooltip.as_deref(), MAX_LABEL_CHARS)?;
                self.items(&data.items, depth + 1, in_tabs)?;
            }
            SlotItem::Icon { name, color, .. } => {
                parse_icon(name)?;
                self.optional_color(color.as_deref())?;
            }
            SlotItem::Spacer => {}
            SlotItem::Heading { text } => text_limit("heading", text, MAX_LABEL_CHARS)?,
            SlotItem::Field(field) => self.field(field)?,
            SlotItem::Pill(pill) => self.pill(pill)?,
            SlotItem::Stat {
                label,
                value,
                detail,
                icon,
                action,
                style,
                ..
            } => {
                if let Some(action) = action {
                    self.action(action)?;
                }
                self.style(style.as_ref())?;
                text_limit("stat label", label, MAX_LABEL_CHARS)?;
                text_limit("stat value", value, MAX_LABEL_CHARS)?;
                self.optional_text("stat detail", detail.as_deref(), MAX_LABEL_CHARS)?;
                self.optional_icon(icon.as_deref())?;
            }
            SlotItem::Link { label, url, icon } => {
                text_limit("link label", label, MAX_LABEL_CHARS)?;
                validate_url(url)?;
                self.optional_icon(icon.as_deref())?;
            }
            SlotItem::Button(action) => self.action(action)?,
            SlotItem::Progress {
                value,
                label,
                color,
                ..
            } => {
                validate_fraction(*value)?;
                self.optional_color(color.as_deref())?;
                self.optional_text("progress label", label.as_deref(), MAX_LABEL_CHARS)?;
            }
            SlotItem::Divider => {}
            SlotItem::Steps { steps } => {
                ensure!(!steps.is_empty(), "steps need at least one step");
                for step in steps {
                    self.count()?;
                    text_limit("step label", &step.label, MAX_LABEL_CHARS)?;
                    self.optional_text("step detail", step.detail.as_deref(), MAX_LABEL_CHARS)?;
                }
            }
            SlotItem::Group {
                id, title, items, ..
            } => {
                self.optional_id(id.as_deref())?;
                self.optional_text("group title", title.as_deref(), MAX_LABEL_CHARS)?;
                self.items(items, depth + 1, in_tabs)?;
            }
            SlotItem::Tabs { id, tabs, selected } => {
                ensure!(!in_tabs, "tabs can't contain tabs");
                ensure!(!tabs.is_empty(), "tabs need at least one tab");
                ensure!(
                    *selected < tabs.len(),
                    "tabs' selected index {selected} is out of range"
                );
                self.optional_id(id.as_deref())?;
                for tab in tabs {
                    self.count()?;
                    text_limit("tab label", &tab.label, MAX_LABEL_CHARS)?;
                    self.optional_text("tab badge", tab.badge.as_deref(), MAX_LABEL_CHARS)?;
                    self.optional_icon(tab.icon.as_deref())?;
                    self.items(&tab.items, depth + 1, true)?;
                }
            }
            SlotItem::Menu {
                label,
                icon,
                entries,
            } => {
                text_limit("menu label", label, MAX_LABEL_CHARS)?;
                self.optional_icon(icon.as_deref())?;
                ensure!(!entries.is_empty(), "a menu needs at least one entry");
                for entry in entries {
                    self.count()?;
                    self.menu_entry(entry)?;
                }
            }
            SlotItem::List {
                id,
                title,
                selectable: _,
                actions,
                rows,
                empty_text,
                dividers: _,
                gap: _,
            } => {
                self.optional_id(id.as_deref())?;
                for action in actions {
                    self.action(action)?;
                }
                self.optional_text("list title", title.as_deref(), MAX_LABEL_CHARS)?;
                self.optional_text("list empty text", empty_text.as_deref(), MAX_LABEL_CHARS)?;
                for row in rows {
                    self.count()?;
                    self.list_row(row, depth, in_tabs)?;
                }
            }
            SlotItem::Table {
                title,
                columns,
                rows,
            } => {
                self.optional_text("table title", title.as_deref(), MAX_LABEL_CHARS)?;
                ensure!(!columns.is_empty(), "a table needs at least one column");
                for column in columns {
                    text_limit("table column", column, MAX_LABEL_CHARS)?;
                }
                for row in rows {
                    self.count()?;
                    ensure!(
                        row.len() == columns.len(),
                        "a table row has {} cells but the table has {} columns",
                        row.len(),
                        columns.len()
                    );
                    for cell in row {
                        text_limit("table cell", cell, MAX_LABEL_CHARS)?;
                    }
                }
            }
            SlotItem::Checklist { title, items } => {
                self.optional_text("checklist title", title.as_deref(), MAX_LABEL_CHARS)?;
                for item in items {
                    self.count()?;
                    text_limit("checklist item", &item.label, MAX_LABEL_CHARS)?;
                    self.optional_text(
                        "checklist detail",
                        item.detail.as_deref(),
                        MAX_LABEL_CHARS,
                    )?;
                }
            }
            SlotItem::Cards(block) => self.cards_block(block, depth, in_tabs)?,
            SlotItem::Input(input) => {
                self.form_id(&input.id)?;
                self.optional_text("input label", input.label.as_deref(), MAX_LABEL_CHARS)?;
                self.optional_text(
                    "input placeholder",
                    input.placeholder.as_deref(),
                    MAX_LABEL_CHARS,
                )?;
                self.optional_text("input value", input.value.as_deref(), MAX_TEXT_CHARS)?;
            }
            SlotItem::Select(select) => {
                self.form_id(&select.id)?;
                self.optional_text("select label", select.label.as_deref(), MAX_LABEL_CHARS)?;
                ensure!(
                    !select.options.is_empty(),
                    "select {:?} needs at least one option",
                    select.id
                );
                let mut values = HashSet::default();
                for option in &select.options {
                    self.count()?;
                    text_limit("select option", &option.label, MAX_LABEL_CHARS)?;
                    self.optional_text("option value", option.value.as_deref(), MAX_LABEL_CHARS)?;
                    self.optional_text("option detail", option.detail.as_deref(), MAX_LABEL_CHARS)?;
                    ensure!(
                        values.insert(option.value()),
                        "two options of select {:?} have the value {:?}",
                        select.id,
                        option.value()
                    );
                }
                ensure!(
                    select.multiple || select.selected.len() <= 1,
                    "select {:?} picks several values but isn't `multiple`",
                    select.id
                );
                for value in &select.selected {
                    ensure!(
                        values.contains(value.as_str()),
                        "select {:?} picks {value:?}, which isn't one of its options",
                        select.id
                    );
                }
                for action in &select.actions {
                    self.count()?;
                    self.action(action)?;
                }
            }
            SlotItem::Question(question) => {
                validate_id(&question.id)?;
                ensure!(
                    self.question_ids.insert(question.id.clone()),
                    "two questions use the id {:?}",
                    question.id
                );
                self.optional_text("question title", question.title.as_deref(), MAX_LABEL_CHARS)?;
                ensure!(
                    !question.text.trim().is_empty(),
                    "question {:?} has no text",
                    question.id
                );
                text_limit("question text", &question.text, MAX_TEXT_CHARS)?;
                ensure!(
                    !question.options.is_empty() || question.allow_text,
                    "question {:?} has no options and no text box, so it can't be answered",
                    question.id
                );
                for option in &question.options {
                    self.count()?;
                    ensure!(
                        !option.label.trim().is_empty(),
                        "an option of question {:?} has no label",
                        question.id
                    );
                    text_limit("question option", &option.label, MAX_LABEL_CHARS)?;
                    self.optional_text("option detail", option.detail.as_deref(), MAX_LABEL_CHARS)?;
                }
                self.optional_text(
                    "question placeholder",
                    question.placeholder.as_deref(),
                    MAX_LABEL_CHARS,
                )?;
                self.optional_text(
                    "question prompt",
                    question.prompt.as_deref(),
                    MAX_PROMPT_CHARS,
                )?;
                self.optional_text(
                    "question answer",
                    question.answer.as_deref(),
                    MAX_TEXT_CHARS,
                )?;
                if let Some(location) = &question.location {
                    validate_open_file(location)?;
                }
            }
        }
        Ok(())
    }

    fn confirmation(&self, label: &str, confirm: Option<&str>, detail: Option<&str>) -> Result<()> {
        if let Some(confirm) = confirm {
            ensure!(
                !confirm.trim().is_empty(),
                "{label:?} has an empty confirmation question"
            );
            text_limit("confirmation", confirm, MAX_LABEL_CHARS)?;
        }
        ensure!(
            detail.is_none() || confirm.is_some(),
            "{label:?} has a confirm_detail but no confirm question"
        );
        self.optional_text("confirmation detail", detail, MAX_TEXT_CHARS)
    }

    fn ask(
        &self,
        label: &str,
        ask: Option<&AskData>,
        confirm: Option<&str>,
        target: &Target,
    ) -> Result<()> {
        let Some(ask) = ask else {
            return Ok(());
        };
        ensure!(
            confirm.is_none(),
            "{label:?} has both ask and confirm; give one"
        );
        ensure!(
            [target.prompt, target.input]
                .into_iter()
                .flatten()
                .any(|text| text.contains("{{answer}}")),
            "{label:?} asks for text, so its prompt or input needs {{{{answer}}}}"
        );
        self.optional_text("ask label", ask.label.as_deref(), MAX_LABEL_CHARS)?;
        self.optional_text(
            "ask placeholder",
            ask.placeholder.as_deref(),
            MAX_LABEL_CHARS,
        )?;
        self.optional_text("ask value", ask.value.as_deref(), MAX_PROMPT_CHARS)?;
        self.optional_text("ask submit", ask.submit.as_deref(), MAX_LABEL_CHARS)
    }

    fn form_id(&mut self, id: &str) -> Result<()> {
        validate_id(id)?;
        ensure!(
            self.form_ids.insert(id.to_string()),
            "two inputs or selects use the id {id:?}"
        );
        Ok(())
    }

    fn field(&mut self, field: &FieldData) -> Result<()> {
        text_limit("field label", &field.label, MAX_LABEL_CHARS)?;
        text_limit("field value", &field.value, MAX_TEXT_CHARS)?;
        self.optional_url(field.url.as_deref())?;
        self.optional_icon(field.icon.as_deref())
    }

    fn pill(&mut self, pill: &PillData) -> Result<()> {
        text_limit("pill label", &pill.label, MAX_LABEL_CHARS)?;
        self.optional_icon(pill.icon.as_deref())?;
        if let Some(color) = &pill.color {
            parse_color(color)?;
        }
        for entry in &pill.menu {
            self.count()?;
            self.menu_entry(entry)?;
        }
        Ok(())
    }

    fn card_status(&self, status: &CardStatus) -> Result<()> {
        text_limit("card status", &status.label, MAX_LABEL_CHARS)?;
        if let Some(color) = &status.color {
            parse_color(color)?;
        }
        Ok(())
    }

    fn action(&mut self, action: &Action) -> Result<()> {
        self.commands.extend(action.command.clone());
        text_limit("action label", &action.label, MAX_LABEL_CHARS)?;
        self.optional_icon(action.icon.as_deref())?;
        self.optional_text("action tooltip", action.tooltip.as_deref(), MAX_LABEL_CHARS)?;
        self.confirmation(
            &action.label,
            action.confirm.as_deref(),
            action.confirm_detail.as_deref(),
        )?;
        let target = Target {
            prompt: action.prompt.as_deref(),
            url: action.url.as_deref(),
            command: action.command.as_deref(),
            input: action.input.as_deref(),
            run: action.run.as_deref(),
            new_conversation: action.new_conversation,
            open: action.open.as_ref(),
            diff: action.diff,
            subagent: action.subagent.as_deref(),
        };
        self.ask(
            &action.label,
            action.ask.as_ref(),
            action.confirm.as_deref(),
            &target,
        )?;
        validate_target(&format!("action {:?}", action.label), target)
    }

    fn menu_entry(&mut self, entry: &MenuEntry) -> Result<()> {
        self.commands.extend(entry.command.clone());
        self.optional_icon(entry.icon.as_deref())?;
        self.optional_text(
            "menu entry detail",
            entry.detail.as_deref(),
            MAX_LABEL_CHARS,
        )?;
        match entry.kind {
            MenuEntryKind::Separator => Ok(()),
            MenuEntryKind::Header => text_limit("menu header", &entry.label, MAX_LABEL_CHARS),
            MenuEntryKind::Entry => {
                ensure!(!entry.label.trim().is_empty(), "a menu entry needs a label");
                text_limit("menu entry label", &entry.label, MAX_LABEL_CHARS)?;
                self.confirmation(
                    &entry.label,
                    entry.confirm.as_deref(),
                    entry.confirm_detail.as_deref(),
                )?;
                let target = Target {
                    prompt: entry.prompt.as_deref(),
                    url: entry.url.as_deref(),
                    command: entry.command.as_deref(),
                    input: entry.input.as_deref(),
                    run: entry.run.as_deref(),
                    new_conversation: entry.new_conversation,
                    open: entry.open.as_ref(),
                    diff: entry.diff,
                    subagent: entry.subagent.as_deref(),
                };
                self.ask(
                    &entry.label,
                    entry.ask.as_ref(),
                    entry.confirm.as_deref(),
                    &target,
                )?;
                validate_target(&format!("menu entry {:?}", entry.label), target)
            }
        }
    }

    fn list_row(&mut self, row: &ListRow, depth: usize, in_tabs: bool) -> Result<()> {
        self.optional_id(row.id.as_deref())?;
        text_limit("row title", &row.title, MAX_LABEL_CHARS)?;
        self.optional_text("row subtitle", row.subtitle.as_deref(), MAX_LABEL_CHARS)?;
        self.optional_icon(row.icon.as_deref())?;
        self.optional_url(row.url.as_deref())?;
        self.optional_text("row prompt", row.prompt.as_deref(), MAX_PROMPT_CHARS)?;
        ensure!(
            row.menu.is_empty() || (row.url.is_none() && row.prompt.is_none()),
            "row {:?} has a menu and a url or prompt; clicking it can only do one, so put them in the menu",
            row.title
        );
        for entry in &row.menu {
            self.count()?;
            self.menu_entry(entry)?;
        }
        for pill in &row.pills {
            self.pill(pill)?;
        }
        for action in &row.actions {
            self.action(action)?;
        }
        self.style(row.style.as_ref())?;
        self.items(&row.items, depth + 1, in_tabs)
    }

    fn cards_block(&mut self, block: &CardsBlock, depth: usize, in_tabs: bool) -> Result<()> {
        validate_id(&block.id)?;
        ensure!(
            self.cards_ids.insert(block.id.clone()),
            "two cards blocks use the id {:?}",
            block.id
        );
        self.optional_text("cards title", block.title.as_deref(), MAX_LABEL_CHARS)?;
        self.optional_text(
            "cards empty text",
            block.empty_text.as_deref(),
            MAX_LABEL_CHARS,
        )?;
        for action in &block.actions {
            self.action(action)?;
        }
        let mut card_ids = HashSet::default();
        for card in &block.cards {
            self.count()?;
            ensure!(
                card_ids.insert(card.id.as_str()),
                "two cards in {:?} use the id {:?}",
                block.id,
                card.id
            );
            self.card(card, depth, in_tabs)?;
        }
        Ok(())
    }

    fn card(&mut self, card: &Card, depth: usize, in_tabs: bool) -> Result<()> {
        validate_id(&card.id)?;
        text_limit("card title", &card.title, MAX_LABEL_CHARS)?;
        self.optional_text("card subtitle", card.subtitle.as_deref(), MAX_LABEL_CHARS)?;
        self.optional_icon(card.icon.as_deref())?;
        self.optional_url(card.url.as_deref())?;
        if let Some(status) = &card.status {
            self.card_status(status)?;
        }
        if let Some(progress) = card.progress {
            validate_fraction(progress)?;
        }
        self.optional_text("card body", card.body.as_deref(), MAX_TEXT_CHARS)?;
        self.optional_text("card group", card.group.as_deref(), MAX_LABEL_CHARS)?;
        for pill in &card.pills {
            self.pill(pill)?;
        }
        for field in &card.fields {
            self.field(field)?;
        }
        for action in &card.actions {
            self.action(action)?;
        }
        self.style(card.style.as_ref())?;
        self.items(&card.items, depth + 1, in_tabs)
    }

    fn style(&self, style: Option<&StyleData>) -> Result<()> {
        let Some(style) = style else {
            return Ok(());
        };
        if let Some(strength) = style.strength {
            ensure!(
                (0.0..=1.0).contains(&strength),
                "a style's strength must be between 0 and 1, got {strength}"
            );
        }
        if let Some(BorderSpec::Colored(color)) = &style.border {
            parse_fill(color)?;
        }
        for color in [&style.background, &style.accent, &style.glow]
            .into_iter()
            .flatten()
        {
            parse_fill(color)?;
        }
        if let Some(gradient) = &style.gradient {
            for color in [&gradient.from, &gradient.to] {
                if color.trim() != TRANSPARENT {
                    parse_fill(color)?;
                }
            }
            if let Some(angle) = gradient.angle {
                ensure!(
                    (-360.0..=360.0).contains(&angle),
                    "a gradient's angle must be between -360 and 360, got {angle}"
                );
            }
        }
        Ok(())
    }

    fn optional_color(&self, color: Option<&str>) -> Result<()> {
        match color {
            Some(color) => parse_color(color).map(|_| ()),
            None => Ok(()),
        }
    }

    fn optional_text(&self, what: &str, text: Option<&str>, max_chars: usize) -> Result<()> {
        match text {
            Some(text) => text_limit(what, text, max_chars),
            None => Ok(()),
        }
    }

    fn optional_url(&self, url: Option<&str>) -> Result<()> {
        match url {
            Some(url) => validate_url(url),
            None => Ok(()),
        }
    }

    fn optional_icon(&self, icon: Option<&str>) -> Result<()> {
        match icon {
            Some(icon) => parse_icon(icon).map(|_| ()),
            None => Ok(()),
        }
    }

    fn optional_id(&self, id: Option<&str>) -> Result<()> {
        match id {
            Some(id) => validate_id(id),
            None => Ok(()),
        }
    }
}

impl CardPatch {
    pub fn validate(&self) -> Result<()> {
        self.validated_commands().map(|_| ())
    }

    /// Validates the patch and returns the names of the mod commands its card's buttons run.
    pub fn validated_commands(&self) -> Result<BTreeSet<String>> {
        let validator = Validator::default();
        validate_id(&self.id)?;
        validator.optional_text("card title", self.title.as_deref(), MAX_LABEL_CHARS)?;
        validator.optional_text("card subtitle", self.subtitle.as_deref(), MAX_LABEL_CHARS)?;
        validator.optional_icon(self.icon.as_deref())?;
        validator.optional_url(self.url.as_deref())?;
        if let Some(status) = &self.status {
            validator.card_status(status)?;
        }
        if let Some(progress) = self.progress {
            validate_fraction(progress)?;
        }
        validator.optional_text("card body", self.body.as_deref(), MAX_TEXT_CHARS)?;
        validator.optional_text("card group", self.group.as_deref(), MAX_LABEL_CHARS)?;
        let mut validator = validator;
        for pill in self.pills.iter().flatten() {
            validator.pill(pill)?;
        }
        for field in self.fields.iter().flatten() {
            validator.field(field)?;
        }
        for action in self.actions.iter().flatten() {
            validator.action(action)?;
        }
        if let Some(items) = &self.items {
            validator.items(items, 1, false)?;
        }
        Ok(validator.commands)
    }
}

struct Target<'a> {
    prompt: Option<&'a str>,
    url: Option<&'a str>,
    command: Option<&'a str>,
    input: Option<&'a str>,
    run: Option<&'a str>,
    new_conversation: bool,
    open: Option<&'a OpenFile>,
    diff: bool,
    subagent: Option<&'a str>,
}

fn validate_open_file(open: &OpenFile) -> Result<()> {
    ensure!(!open.path.trim().is_empty(), "a file to open needs a path");
    text_limit("file path", &open.path, MAX_TEXT_CHARS)?;
    ensure!(
        open.line.is_none_or(|line| line >= 1),
        "lines count from 1, got 0 for {:?}",
        open.path
    );
    Ok(())
}

fn validate_target(what: &str, target: Target) -> Result<()> {
    if let Some(subagent) = target.subagent {
        ensure!(
            !subagent.trim().is_empty(),
            "{what} opens a subagent, so it needs its title"
        );
        text_limit("subagent title", subagent, MAX_LABEL_CHARS)?;
        ensure!(
            target.open.is_none()
                && !target.diff
                && target.prompt.is_none()
                && target.url.is_none()
                && target.command.is_none()
                && target.input.is_none()
                && target.run.is_none()
                && !target.new_conversation,
            "{what} opens a subagent, so it can't also open a file or the diff, or have a prompt, url, command or run"
        );
        return Ok(());
    }
    if target.open.is_some() || target.diff {
        ensure!(
            target.open.is_none() || !target.diff,
            "{what} has both open and diff; give one"
        );
        ensure!(
            target.prompt.is_none()
                && target.url.is_none()
                && target.command.is_none()
                && target.input.is_none()
                && target.run.is_none()
                && !target.new_conversation,
            "{what} opens a file or the diff, so it can't also have a prompt, url, command or run"
        );
        return match target.open {
            Some(open) => validate_open_file(open),
            None => Ok(()),
        };
    }
    if target.run.is_some() || target.new_conversation {
        ensure!(
            target.url.is_none() && target.command.is_none() && target.input.is_none(),
            "{what} goes to another conversation, so it can only have a prompt"
        );
        if let Some(run) = target.run {
            ensure!(!run.trim().is_empty(), "{what} has an empty run");
            text_limit("run", run, MAX_LABEL_CHARS)?;
        }
        return match target.prompt {
            Some(prompt) => {
                ensure!(!prompt.trim().is_empty(), "{what} has an empty prompt");
                text_limit("prompt", prompt, MAX_PROMPT_CHARS)
            }
            None => {
                ensure!(
                    target.run.is_some(),
                    "{what} starts a new conversation, so it needs a prompt"
                );
                Ok(())
            }
        };
    }
    if let Some(input) = target.input {
        ensure!(
            target.command.is_some(),
            "{what} has an input but no command; input is only for commands"
        );
        text_limit("command input", input, MAX_PROMPT_CHARS)?;
    }
    match (target.prompt, target.url, target.command) {
        (Some(prompt), None, None) => {
            ensure!(!prompt.trim().is_empty(), "{what} has an empty prompt");
            text_limit("prompt", prompt, MAX_PROMPT_CHARS)
        }
        (None, Some(url), None) => validate_url(url),
        (None, None, Some(command)) => validate_command_name(command),
        (None, None, None) => bail!("{what} needs a prompt, a url or a command"),
        _ => bail!("{what} has more than one of prompt, url and command; give one"),
    }
}

pub fn validate_command_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name.len() <= MAX_ID_CHARS
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_'),
        "command name {name:?} must be lowercase letters, digits, '-' or '_'"
    );
    Ok(())
}

/// Cuts display text that is longer than its limit, with an ellipsis, in raw slot content or card
/// changes, before they're parsed and checked. One long title or Notion summary would otherwise
/// make Graft refuse the whole slot. Ids, prompts, URLs and values that buttons send stay as they
/// are, so a long one still fails the check instead of silently changing meaning.
pub fn fit_text_limits(value: &mut serde_json::Value) {
    fit_node(value, None);
}

fn fit_node(value: &mut serde_json::Value, parent_key: Option<&str>) {
    match value {
        serde_json::Value::Array(items) => {
            for item in items {
                fit_node(item, parent_key);
            }
        }
        serde_json::Value::Object(object) => {
            let own_type = object
                .get("type")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
            let item_type = own_type.as_deref().or(match parent_key {
                Some("fields") => Some("field"),
                _ => None,
            });
            for (key, child) in object.iter_mut() {
                match child {
                    serde_json::Value::String(text) => {
                        if let Some(limit) = display_text_limit(item_type, key) {
                            cut_text(text, limit);
                        }
                    }
                    // Table rows are arrays of cell text.
                    serde_json::Value::Array(rows)
                        if item_type == Some("table") && key == "rows" =>
                    {
                        for cell in rows.iter_mut().flat_map(|row| match row {
                            serde_json::Value::Array(cells) => cells.iter_mut().collect::<Vec<_>>(),
                            _ => Vec::new(),
                        }) {
                            if let serde_json::Value::String(text) = cell {
                                cut_text(text, MAX_LABEL_CHARS);
                            }
                        }
                    }
                    _ => fit_node(child, Some(key.as_str())),
                }
            }
        }
        _ => {}
    }
}

fn display_text_limit(item_type: Option<&str>, key: &str) -> Option<usize> {
    match key {
        "title" | "subtitle" | "label" | "detail" | "badge" | "tooltip" | "empty_text"
        | "attention" | "group" | "placeholder" | "confirm" | "submit" => Some(MAX_LABEL_CHARS),
        "body" | "confirm_detail" => Some(MAX_TEXT_CHARS),
        "text" => Some(if item_type == Some("heading") {
            MAX_LABEL_CHARS
        } else {
            MAX_TEXT_CHARS
        }),
        "value" => match item_type {
            Some("stat") => Some(MAX_LABEL_CHARS),
            Some("field") => Some(MAX_TEXT_CHARS),
            _ => None,
        },
        _ => None,
    }
}

fn cut_text(text: &mut String, max_chars: usize) {
    if text.chars().count() > max_chars {
        *text = util::truncate_and_trailoff(text, max_chars.saturating_sub(1));
    }
}

fn text_limit(what: &str, text: &str, max_chars: usize) -> Result<()> {
    let chars = text.chars().count();
    ensure!(
        chars <= max_chars,
        "{what} is {chars} characters long; the limit is {max_chars}"
    );
    Ok(())
}

pub fn validate_url(url: &str) -> Result<()> {
    ensure!(
        url.starts_with("https://") || url.starts_with("http://"),
        "only http and https URLs are allowed, got {url:?}"
    );
    Ok(())
}

fn validate_fraction(value: f32) -> Result<()> {
    ensure!(
        value.is_finite() && (0.0..=1.0).contains(&value),
        "progress must be between 0 and 1, got {value}"
    );
    Ok(())
}

fn validate_id(id: &str) -> Result<()> {
    ensure!(
        !id.trim().is_empty() && id.chars().count() <= MAX_ID_CHARS,
        "ids must be 1 to {MAX_ID_CHARS} characters, got {id:?}"
    );
    Ok(())
}

/// Named pill colors as hue (degrees), saturation and lightness, picked to read on light and dark
/// themes.
const NAMED_COLORS: &[(&str, f32, f32, f32)] = &[
    ("gray", 220., 0.09, 0.55),
    ("brown", 28., 0.42, 0.48),
    ("red", 0., 0.7, 0.58),
    ("orange", 28., 0.85, 0.56),
    ("yellow", 45., 0.85, 0.5),
    ("green", 140., 0.5, 0.45),
    ("teal", 175., 0.6, 0.4),
    ("blue", 215., 0.75, 0.58),
    ("indigo", 235., 0.6, 0.62),
    ("purple", 270., 0.55, 0.62),
    ("pink", 330., 0.7, 0.62),
];

/// Parses a pill color: a name from [`NAMED_COLORS`], or `#rgb` / `#rrggbb`.
pub fn parse_color(color: &str) -> Result<gpui::Hsla> {
    let color = color.trim();
    if let Some((_, hue, saturation, lightness)) = NAMED_COLORS
        .iter()
        .find(|(name, ..)| name.eq_ignore_ascii_case(color))
    {
        return Ok(gpui::hsla(hue / 360., *saturation, *lightness, 1.));
    }
    let invalid = || {
        anyhow::anyhow!(
            "unknown color {color:?}; use one of {} or a hex color such as #8b5a2b",
            NAMED_COLORS
                .iter()
                .map(|(name, ..)| *name)
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    let hex = color.strip_prefix('#').ok_or_else(invalid)?;
    let hex = match hex.len() {
        6 => hex.to_string(),
        3 => hex.chars().flat_map(|digit| [digit, digit]).collect(),
        _ => return Err(invalid()),
    };
    let value = u32::from_str_radix(&hex, 16).map_err(|_| invalid())?;
    Ok(gpui::rgb(value).into())
}

pub fn parse_icon(name: &str) -> Result<IconName> {
    IconName::from_str(name).map_err(|_| anyhow::anyhow!("unknown icon {name:?}"))
}

fn card_line(card: &Card) -> String {
    match &card.status {
        Some(status) => format!("- {} ({}): {}", card.title, card.id, status.label),
        None => format!("- {} ({})", card.title, card.id),
    }
}

/// Replaces `{{name}}` placeholders in one pass, so values that contain placeholder-like text
/// (a card titled `{{count}}`, say) aren't expanded again. Unknown placeholders stay as they are.
fn fill_placeholders(template: &str, value_for: impl Fn(&str) -> Option<String>) -> String {
    let mut filled = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        filled.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        match after_open.find("}}") {
            Some(end) => {
                let name = &after_open[..end];
                match value_for(name) {
                    Some(value) => filled.push_str(&value),
                    None => {
                        filled.push_str("{{");
                        filled.push_str(name);
                        filled.push_str("}}");
                    }
                }
                rest = &after_open[end + 2..];
            }
            None => {
                filled.push_str(&rest[start..]);
                rest = "";
            }
        }
    }
    filled.push_str(rest);
    filled
}

/// Fills a card action's prompt.
pub fn expand_card_prompt(prompt: &str, card: &Card) -> String {
    fill_placeholders(prompt, |name| match name {
        "card.id" => Some(card.id.clone()),
        "card.title" => Some(card.title.clone()),
        "card.status" => Some(
            card.status
                .as_ref()
                .map(|status| status.label.clone())
                .unwrap_or_default(),
        ),
        "card.url" => Some(card.url.clone().unwrap_or_default()),
        _ => None,
    })
}

/// Fills a list row's prompt.
pub fn expand_row_prompt(prompt: &str, row: &ListRow) -> String {
    fill_placeholders(prompt, |name| match name {
        "row.id" => Some(row.id.clone().unwrap_or_else(|| row.title.clone())),
        "row.title" => Some(row.title.clone()),
        "row.url" => Some(row.url.clone().unwrap_or_default()),
        _ => None,
    })
}

/// Fills placeholders in every action and menu entry of `items`, such as the items inside a card
/// (with `{{card.*}}`) or a list row (with `{{row.*}}`). Placeholders it doesn't know stay for
/// later passes.
pub fn expand_item_actions(items: &mut [SlotItem], expand: &dyn Fn(&str) -> String) {
    fn action(action: &mut Action, expand: &dyn Fn(&str) -> String) {
        action.prompt = action.prompt.as_deref().map(expand);
        action.input = action.input.as_deref().map(expand);
        action.run = action.run.as_deref().map(expand);
        if let Some(open) = &mut action.open {
            open.path = expand(&open.path);
        }
    }
    fn entry(entry: &mut MenuEntry, expand: &dyn Fn(&str) -> String) {
        entry.prompt = entry.prompt.as_deref().map(expand);
        entry.input = entry.input.as_deref().map(expand);
        entry.run = entry.run.as_deref().map(expand);
        if let Some(open) = &mut entry.open {
            open.path = expand(&open.path);
        }
    }
    for item in items {
        match item {
            SlotItem::Button(button) => action(button, expand),
            SlotItem::Box(data) => {
                if let Some(box_action) = &mut data.action {
                    action(box_action, expand);
                }
                expand_item_actions(&mut data.items, expand);
            }
            SlotItem::Stat {
                action: Some(stat_action),
                ..
            } => action(stat_action, expand),
            SlotItem::Group { items, .. } => expand_item_actions(items, expand),
            SlotItem::Tabs { tabs, .. } => {
                for tab in tabs {
                    expand_item_actions(&mut tab.items, expand);
                }
            }
            SlotItem::Menu { entries, .. } => {
                for menu_entry in entries {
                    entry(menu_entry, expand);
                }
            }
            SlotItem::Pill(pill) => {
                for menu_entry in &mut pill.menu {
                    entry(menu_entry, expand);
                }
            }
            SlotItem::Select(select) => {
                for select_action in &mut select.actions {
                    action(select_action, expand);
                }
            }
            SlotItem::List { actions, rows, .. } => {
                for list_action in actions {
                    action(list_action, expand);
                }
                for row in rows {
                    for row_action in &mut row.actions {
                        action(row_action, expand);
                    }
                    for menu_entry in &mut row.menu {
                        entry(menu_entry, expand);
                    }
                }
            }
            SlotItem::Cards(block) => {
                for block_action in &mut block.actions {
                    action(block_action, expand);
                }
                for card in &mut block.cards {
                    for card_action in &mut card.actions {
                        action(card_action, expand);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Fills `{{input.<id>}}` placeholders with what the user typed or picked.
pub fn expand_answer(text: &str, answer: &str) -> String {
    fill_placeholders(text, |name| (name == "answer").then(|| answer.to_string()))
}

pub fn expand_input_placeholders(
    prompt: &str,
    value_for: impl Fn(&str) -> Option<String>,
) -> String {
    fill_placeholders(prompt, |name| value_for(name.strip_prefix("input.")?))
}

fn row_line(row: &ListRow) -> String {
    match &row.id {
        Some(id) if *id != row.title => format!("- {} ({id})", row.title),
        _ => format!("- {}", row.title),
    }
}

/// Fills a list action's prompt. When no existing row is ticked, `{{selected}}` means every row.
pub fn expand_list_prompt(prompt: &str, rows: &[ListRow], selected: &BTreeSet<String>) -> String {
    let mut chosen = rows
        .iter()
        .filter(|row| selected.contains(&row_key(row)))
        .collect::<Vec<_>>();
    if chosen.is_empty() {
        chosen = rows.iter().collect();
    }
    fill_placeholders(prompt, |name| match name {
        "rows" => Some(rows.iter().map(row_line).collect::<Vec<_>>().join("\n")),
        "selected" => Some(
            chosen
                .iter()
                .map(|row| row_line(row))
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        "selected_ids" => Some(
            chosen
                .iter()
                .map(|row| row_key(row))
                .collect::<Vec<_>>()
                .join(", "),
        ),
        "count" => Some(rows.len().to_string()),
        "selected_count" => Some(chosen.len().to_string()),
        _ => None,
    })
}

/// What identifies a row when the user ticks it: its id, or its title when it has none.
pub fn row_key(row: &ListRow) -> String {
    row.id.clone().unwrap_or_else(|| row.title.clone())
}

/// Fills a cards block action's prompt. When no existing card is selected, `{{selected}}` means
/// every card.
pub fn expand_cards_prompt(
    prompt: &str,
    block: &CardsBlock,
    selected: &BTreeSet<String>,
) -> String {
    let mut chosen = block
        .cards
        .iter()
        .filter(|card| selected.contains(&card.id))
        .collect::<Vec<_>>();
    if chosen.is_empty() {
        chosen = block.cards.iter().collect();
    }
    fill_placeholders(prompt, |name| match name {
        "cards" => Some(
            block
                .cards
                .iter()
                .map(card_line)
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        "selected" => Some(
            chosen
                .iter()
                .map(|card| card_line(card))
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        "selected_ids" => Some(
            chosen
                .iter()
                .map(|card| card.id.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        ),
        "count" => Some(block.cards.len().to_string()),
        "selected_count" => Some(chosen.len().to_string()),
        _ => None,
    })
}

/// How far the block's work is, from 0 to 1, for its overall bar: a card counts with its own
/// progress, or as finished when its status is a success, or as not started. `None` when no card
/// reports progress or success, so a block of plain cards gets no bar.
pub fn cards_progress(block: &CardsBlock) -> Option<f32> {
    let is_done = |card: &Card| {
        card.status
            .as_ref()
            .is_some_and(|status| status.tone == Tone::Success)
    };
    if !block
        .cards
        .iter()
        .any(|card| card.progress.is_some() || is_done(card))
    {
        return None;
    }
    let total = block
        .cards
        .iter()
        .map(|card| {
            card.progress
                .unwrap_or(if is_done(card) { 1.0 } else { 0.0 })
                .clamp(0.0, 1.0)
        })
        .sum::<f32>();
    Some(total / block.cards.len() as f32)
}
