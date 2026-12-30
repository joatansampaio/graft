use crate::{
    Action, ActionStyle, AskData, Card, CardStatus, CardsBlock, ChecklistItem, FieldData,
    InputData, Layout, ListRow, MenuEntry, MenuEntryKind, OpenFile, PillData, QuestionData,
    SelectData, SelectStyle, SlotContent, SlotItem, SlotName, Step, StepState, Tab, TextStyle,
    Tone, cards_progress, expand_answer, expand_card_prompt, expand_cards_prompt,
    expand_input_placeholders, expand_list_prompt, expand_row_prompt, parse_color, parse_icon,
    row_key,
};
use crate::{
    Align, BorderSpec, BoxData, Fill, Justify, Size, Space, StyleData, TRANSPARENT, TextData,
    Weight, Width, expand_item_actions, parse_fill,
};
use collections::{BTreeSet, HashMap};
use component::{Component, ComponentScope, example_group_with_title, single_example};
use gpui::prelude::FluentBuilder;
use gpui::{
    Animation, AnimationExt as _, AnyElement, App, AppContext as _, ClickEvent, Context,
    DismissEvent, ElementId, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, Hsla,
    Pixels, Point, SharedString, Subscription, WeakEntity, Window, anchored, deferred, ease_in_out,
    linear_color_stop, linear_gradient, pulsating_between, px, relative, rems,
};
use std::{cell::RefCell, rc::Rc, time::Duration};
use ui::{
    Button, ButtonLike, ButtonStyle, Checkbox, Chip, Color, ContextMenu, ContextMenuItem,
    Disclosure, Divider, Icon, IconName, IconSize, Label, LabelSize, PopoverMenu, ProgressBar,
    TintColor, ToggleState, Tooltip, prelude::*,
};
use ui_input::InputField;

/// Something the user did in a slot. Graft handles `Prompt` and `OpenUrl`; the rest only change
/// how the slot looks, and go to [`ModUiState::apply`].
#[derive(Clone, Debug, PartialEq)]
pub enum ModEvent {
    Prompt(String),
    /// Opens a file of the project, relative to its folder or absolute, at a line (from 1).
    OpenFile {
        path: String,
        line: Option<u32>,
    },
    /// Opens the project's uncommitted changes.
    OpenDiff,
    /// Opens the view of the conversation's subagent with this title.
    OpenSubagent(String),
    /// A prompt for another conversation: the one that coordinates `run`, or a new one. Without a
    /// prompt, it opens the run's conversation.
    Route {
        prompt: Option<String>,
        run: Option<String>,
        new_conversation: bool,
    },
    OpenUrl(String),
    /// Runs one of the mod's commands, with the button's input (placeholders filled in).
    RunCommand {
        command: String,
        input: Option<String>,
    },
    SelectTab {
        key: String,
        index: usize,
    },
    SetCollapsed {
        key: String,
        collapsed: bool,
    },
    ToggleCard {
        key: String,
        card_id: String,
    },
    SetSelectedCards {
        key: String,
        card_ids: Vec<String>,
    },
    SetSelect {
        key: String,
        values: Vec<String>,
    },
    /// The user answered a question. `prompt` is the message that carries the answer to the
    /// agent; it should reach the agent even while it's busy, without touching the user's draft.
    Answer {
        key: String,
        answer: String,
        prompt: String,
    },
}

/// How the user has arranged a conversation's slots: selected tabs, folded groups, ticked cards,
/// and the side panel. Keys come from the mod, the slot and the item's id or position, so they
/// survive the agent updating the content.
#[derive(Clone, Debug, Default)]
pub struct ModUiState {
    selected_tabs: HashMap<String, usize>,
    collapsed: HashMap<String, bool>,
    selected_cards: HashMap<String, BTreeSet<String>>,
    selects: HashMap<String, Vec<String>>,
    answers: HashMap<String, String>,
    pub panel_collapsed: bool,
    pub panel_mod: Option<String>,
}

impl ModUiState {
    pub fn apply(&mut self, event: &ModEvent) {
        match event {
            ModEvent::Prompt(_)
            | ModEvent::OpenFile { .. }
            | ModEvent::OpenDiff
            | ModEvent::OpenSubagent(_)
            | ModEvent::Route { .. }
            | ModEvent::OpenUrl(_)
            | ModEvent::RunCommand { .. } => {}
            ModEvent::SelectTab { key, index } => {
                self.selected_tabs.insert(key.clone(), *index);
            }
            ModEvent::SetCollapsed { key, collapsed } => {
                self.collapsed.insert(key.clone(), *collapsed);
            }
            ModEvent::ToggleCard { key, card_id } => {
                let selected = self.selected_cards.entry(key.clone()).or_default();
                if !selected.remove(card_id) {
                    selected.insert(card_id.clone());
                }
            }
            ModEvent::SetSelectedCards { key, card_ids } => {
                self.selected_cards
                    .insert(key.clone(), card_ids.iter().cloned().collect());
            }
            ModEvent::SetSelect { key, values } => {
                self.selects.insert(key.clone(), values.clone());
            }
            ModEvent::Answer { key, answer, .. } => {
                self.answers.insert(key.clone(), answer.clone());
            }
        }
    }

    /// The answer the user gave to the question with this key in this conversation, if any.
    pub fn answer(&self, key: &str) -> Option<&str> {
        self.answers.get(key).map(String::as_str)
    }

    fn select_values(&self, key: &str, select: &SelectData) -> Vec<String> {
        self.selects
            .get(key)
            .cloned()
            .unwrap_or_else(|| select.selected.clone())
    }

    /// Ticked rows that still exist.
    fn selected_rows(&self, key: &str, rows: &[ListRow]) -> BTreeSet<String> {
        self.selected_cards
            .get(key)
            .map(|selected| {
                selected
                    .iter()
                    .filter(|id| rows.iter().any(|row| row_key(row) == **id))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    fn selected_tab(&self, key: &str, default: usize, tab_count: usize) -> usize {
        self.selected_tabs
            .get(key)
            .copied()
            .unwrap_or(default)
            .min(tab_count.saturating_sub(1))
    }

    fn is_collapsed(&self, key: &str, default: bool) -> bool {
        self.collapsed.get(key).copied().unwrap_or(default)
    }

    /// Ticked cards that still exist.
    fn selected_cards(&self, key: &str, block: &CardsBlock) -> BTreeSet<String> {
        self.selected_cards
            .get(key)
            .map(|selected| {
                selected
                    .iter()
                    .filter(|id| block.cards.iter().any(|card| &card.id == *id))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }
}

type OnEvent = Rc<dyn Fn(ModEvent, &mut Window, &mut App)>;

/// The text boxes of a conversation's slots. The host keeps it, so what the user typed survives
/// the agent updating the content, switching tabs and folding the panel.
#[derive(Default)]
pub struct ModInputs {
    fields: HashMap<String, InputSlot>,
    ask: Option<OpenAsk>,
}

/// The floating text box of the action the user clicked last, drawn by the slot it belongs to.
struct OpenAsk {
    slot_key: SharedString,
    position: Point<Pixels>,
    popover: Entity<AskPopover>,
    _subscription: Subscription,
}

struct InputSlot {
    field: Entity<InputField>,
    /// The `value` the agent last sent, so a new one replaces the text but a re-render doesn't.
    agent_value: Option<String>,
}

impl ModInputs {
    fn field(
        &mut self,
        key: &str,
        placeholder: &str,
        value: Option<&str>,
        multiline: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputField> {
        if let Some(slot) = self.fields.get_mut(key) {
            if slot.agent_value.as_deref() != value {
                slot.agent_value = value.map(str::to_string);
                let text = value.unwrap_or_default().to_string();
                slot.field
                    .update(cx, |field, cx| field.set_text(&text, window, cx));
            }
            return slot.field.clone();
        }
        let field = cx.new(|cx| {
            let field = InputField::new(window, cx, placeholder);
            if multiline {
                field.editor().set_multiline(Some(8), window, cx);
            }
            if let Some(value) = value {
                field.set_text(value, window, cx);
            }
            field
        });
        self.fields.insert(
            key.to_string(),
            InputSlot {
                field: field.clone(),
                agent_value: value.map(str::to_string),
            },
        );
        field
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn field_for_tests(&self, key: &str) -> Option<&Entity<InputField>> {
        self.fields.get(key).map(|slot| &slot.field)
    }

    pub fn value(&self, key: &str, cx: &App) -> Option<String> {
        self.fields
            .get(key)
            .map(|slot| slot.field.read(cx).text(cx))
    }

    fn open_ask(
        &mut self,
        slot_key: SharedString,
        popover: Entity<AskPopover>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let subscription = cx.subscribe_in(
            &popover,
            window,
            |this, popover, _: &DismissEvent, window, cx| {
                popover.update(cx, |popover, cx| popover.restore_focus(window, cx));
                this.ask = None;
                window.refresh();
            },
        );
        self.ask = Some(OpenAsk {
            slot_key,
            position: window.mouse_position(),
            popover: popover.clone(),
            _subscription: subscription,
        });
        window.refresh();
        // The box is drawn deferred, so it can only take the focus once it's in the dispatch
        // tree. By then a menu that opened it has closed and given the focus back.
        window.on_next_frame(move |window, _| {
            window.on_next_frame(move |window, cx| {
                popover.update(cx, |popover, cx| popover.take_focus(window, cx));
            });
        });
    }

    pub fn clear(&self, key: &str, window: &mut Window, cx: &mut App) {
        if let Some(slot) = self.fields.get(key) {
            let editor = slot.field.read(cx).editor().clone();
            editor.clear(window, cx);
        }
    }
}

/// What the user typed and picked in a slot, read when a button is clicked so `{{input.<id>}}`
/// gets the latest text.
#[derive(Clone, Default)]
struct FormValues {
    slot_key: SharedString,
    selects: Rc<HashMap<String, String>>,
    inputs: Option<Entity<ModInputs>>,
}

impl FormValues {
    fn value(&self, id: &str, cx: &App) -> Option<String> {
        if let Some(value) = self.selects.get(id) {
            return Some(value.clone());
        }
        let inputs = self.inputs.as_ref()?;
        inputs
            .read(cx)
            .value(&input_key(&self.slot_key, id), cx)
            .map(|value| value.trim().to_string())
    }

    fn fill_event(&self, event: ModEvent, cx: &App) -> ModEvent {
        fill_event_text(event, &|text| {
            expand_input_placeholders(text, |id| self.value(id, cx))
        })
    }
}

fn fill_event_text(event: ModEvent, fill: &dyn Fn(&str) -> String) -> ModEvent {
    match event {
        ModEvent::Prompt(prompt) => ModEvent::Prompt(fill(&prompt)),
        ModEvent::RunCommand { command, input } => ModEvent::RunCommand {
            command,
            input: input.map(|input| fill(&input)),
        },
        ModEvent::Route {
            prompt,
            run,
            new_conversation,
        } => ModEvent::Route {
            prompt: prompt.map(|prompt| fill(&prompt)),
            run: run.map(|run| fill(&run)),
            new_conversation,
        },
        event => event,
    }
}

fn input_key(slot_key: &str, id: &str) -> String {
    format!("{slot_key}/input#{id}")
}

fn question_key(slot_key: &str, id: &str) -> String {
    format!("{slot_key}/question#{id}")
}

/// Draws the content a mod put in a slot: in a row for the band, stacked for the side panel.
#[derive(IntoElement)]
pub struct SlotView {
    key: SharedString,
    mod_name: SharedString,
    slot: SlotName,
    content: SlotContent,
    state: ModUiState,
    on_event: Option<OnEvent>,
    show_header: bool,
    form: FormValues,
    fields: HashMap<String, Entity<InputField>>,
}

impl SlotView {
    /// `key` must be unique among the slots on screen, such as `"{mod_id}:{slot}"`.
    pub fn new(
        key: impl Into<SharedString>,
        mod_name: impl Into<SharedString>,
        slot: SlotName,
        content: SlotContent,
    ) -> Self {
        Self {
            key: key.into(),
            mod_name: mod_name.into(),
            slot,
            content,
            state: ModUiState::default(),
            on_event: None,
            show_header: true,
            form: FormValues::default(),
            fields: HashMap::default(),
        }
    }

    /// Where the slot's text boxes live. Without it, inputs and question text boxes are drawn
    /// disabled.
    pub fn inputs(mut self, inputs: Entity<ModInputs>) -> Self {
        self.form.inputs = Some(inputs);
        self
    }

    pub fn state(mut self, state: ModUiState) -> Self {
        self.state = state;
        self
    }

    /// Called for everything the user does in the slot.
    pub fn on_event(
        mut self,
        on_event: impl Fn(ModEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_event = Some(Rc::new(on_event));
        self
    }

    /// Hides the panel's title row, for hosts that show the title themselves.
    pub fn show_header(mut self, show_header: bool) -> Self {
        self.show_header = show_header;
        self
    }

    fn is_band(&self) -> bool {
        self.slot == SlotName::Band
    }

    fn element_id(&self, path: &str) -> ElementId {
        ElementId::Name(format!("{}/{}", self.key, path).into())
    }

    fn state_key(&self, path: &str) -> String {
        format!("{}/{}", self.key, path)
    }

    fn handler(&self, event: ModEvent) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        let on_event = self.on_event.clone();
        let form = self.form.clone();
        move |_, window, cx| {
            if let Some(on_event) = &on_event {
                on_event(form.fill_event(event.clone(), cx), window, cx);
            }
        }
    }

    /// Creates the text boxes this content needs and works out what each select has picked,
    /// before anything is drawn.
    fn prepare_form(&mut self, window: &mut Window, cx: &mut App) {
        let mut inputs = Vec::new();
        let mut selects = HashMap::default();
        collect_form_items(&self.content.items, &mut |item| match item {
            SlotItem::Input(input) => inputs.push((
                input_key(&self.key, &input.id),
                input.placeholder.clone().unwrap_or_default(),
                input.value.clone(),
                input.multiline,
            )),
            SlotItem::Question(question) if question.allow_text => inputs.push((
                question_key(&self.key, &question.id),
                question
                    .placeholder
                    .clone()
                    .unwrap_or_else(|| "Or tell the agent something else".to_string()),
                None,
                false,
            )),
            SlotItem::Select(select) => {
                let values = self
                    .state
                    .select_values(&self.select_key(&select.id), select);
                selects.insert(select.id.clone(), values.join(", "));
            }
            _ => {}
        });
        self.form.slot_key = self.key.clone();
        self.form.selects = Rc::new(selects);
        if let Some(store) = self.form.inputs.clone() {
            store.update(cx, |store, cx| {
                for (key, placeholder, value, multiline) in inputs {
                    let field =
                        store.field(&key, &placeholder, value.as_deref(), multiline, window, cx);
                    self.fields.insert(key, field);
                }
            });
        }
    }

    fn select_key(&self, id: &str) -> String {
        self.state_key(&format!("select#{id}"))
    }

    fn target_event(prompt: Option<String>, url: Option<String>) -> Option<ModEvent> {
        match (url, prompt) {
            (Some(url), _) => Some(ModEvent::OpenUrl(url)),
            (None, Some(prompt)) => Some(ModEvent::Prompt(prompt)),
            (None, None) => None,
        }
    }

    fn open_event(
        open: Option<&OpenFile>,
        diff: bool,
        subagent: Option<&String>,
        expand: &dyn Fn(&str) -> String,
    ) -> Option<ModEvent> {
        if let Some(subagent) = subagent {
            return Some(ModEvent::OpenSubagent(expand(subagent)));
        }
        if diff {
            return Some(ModEvent::OpenDiff);
        }
        open.map(|open| ModEvent::OpenFile {
            path: expand(&open.path),
            line: open.line,
        })
    }

    /// Like [`Self::handler`], but takes the action's first step before it runs.
    fn action_handler(
        &self,
        event: ModEvent,
        action: &Action,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        let on_event = self.on_event.clone();
        let form = self.form.clone();
        let first_step = FirstStep::for_action(action);
        move |_, window, cx| {
            if let Some(on_event) = &on_event {
                first_step.run(event.clone(), on_event.clone(), &form, window, cx);
            }
        }
    }

    fn route_event(
        prompt: Option<&String>,
        run: Option<&String>,
        new_conversation: bool,
        expand: &dyn Fn(&str) -> String,
    ) -> Option<ModEvent> {
        (run.is_some() || new_conversation).then(|| ModEvent::Route {
            prompt: prompt.map(|prompt| expand(prompt)),
            run: run.map(|run| expand(run)),
            new_conversation,
        })
    }

    fn command_event(
        command: Option<&String>,
        input: Option<&String>,
        expand: &dyn Fn(&str) -> String,
    ) -> Option<ModEvent> {
        command.map(|command| ModEvent::RunCommand {
            command: command.clone(),
            input: input.map(|input| expand(input)),
        })
    }

    fn render_heading(&self) -> Option<AnyElement> {
        let title = self.content.title.clone()?;
        let icon = icon_for(self.content.icon.as_deref());
        let title = match self.content.url.clone() {
            Some(url) => Button::new(self.element_id("title"), title)
                .style(ButtonStyle::Transparent)
                .label_size(LabelSize::Small)
                .when_some(icon, |button, icon| {
                    button.start_icon(Icon::new(icon).size(IconSize::Small).color(Color::Muted))
                })
                .on_click(self.handler(ModEvent::OpenUrl(url)))
                .into_any_element(),
            None => h_flex()
                .gap_1()
                .min_w_0()
                .when_some(icon, |this, icon| {
                    this.child(Icon::new(icon).size(IconSize::Small).color(Color::Muted))
                })
                .child(
                    Label::new(title)
                        .size(LabelSize::Small)
                        .weight(FontWeight::SEMIBOLD),
                )
                .into_any_element(),
        };
        Some(
            h_flex()
                .gap_1p5()
                .min_w_0()
                .child(title)
                .when_some(self.content.subtitle.clone(), |this, subtitle| {
                    this.child(
                        Label::new(subtitle)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                })
                .into_any_element(),
        )
    }

    /// What clicking `action` does, with its placeholders filled by `expand`.
    fn action_event(action: &Action, expand: &dyn Fn(&str) -> String) -> Option<ModEvent> {
        Self::open_event(
            action.open.as_ref(),
            action.diff,
            action.subagent.as_ref(),
            expand,
        )
        .or_else(|| {
            Self::route_event(
                action.prompt.as_ref(),
                action.run.as_ref(),
                action.new_conversation,
                expand,
            )
        })
        .or_else(|| Self::command_event(action.command.as_ref(), action.input.as_ref(), expand))
        .or_else(|| {
            Self::target_event(
                action.prompt.as_deref().map(|prompt| expand(prompt)),
                action.url.clone(),
            )
        })
    }

    fn render_action(
        &self,
        action: &Action,
        path: &str,
        expand: &dyn Fn(&str) -> String,
    ) -> AnyElement {
        let style = match action.style {
            ActionStyle::Default => ButtonStyle::Outlined,
            ActionStyle::Primary => ButtonStyle::Tinted(TintColor::Accent),
            ActionStyle::Subtle => ButtonStyle::Subtle,
            ActionStyle::Danger => ButtonStyle::Tinted(TintColor::Error),
        };
        let event = Self::action_event(action, expand);
        Button::new(self.element_id(path), action.label.clone())
            .style(style)
            .label_size(LabelSize::Small)
            .when_some(icon_for(action.icon.as_deref()), |button, icon| {
                button.start_icon(Icon::new(icon).size(IconSize::XSmall))
            })
            .when_some(action.tooltip.clone(), |button, tooltip| {
                button.tooltip(Tooltip::text(tooltip))
            })
            .disabled(self.on_event.is_none() || event.is_none())
            .when_some(event, |button, event| {
                button.on_click(self.action_handler(event, action))
            })
            .into_any_element()
    }

    fn render_actions(&self, actions: &[Action], path: &str) -> Option<AnyElement> {
        if actions.is_empty() {
            return None;
        }
        Some(
            h_flex()
                .gap_1()
                .flex_wrap()
                .children(actions.iter().enumerate().map(|(index, action)| {
                    self.render_action(action, &format!("{path}-action-{index}"), &no_placeholders)
                }))
                .into_any_element(),
        )
    }

    fn render_box(&self, data: &BoxData, path: &str, cx: &App) -> AnyElement {
        let path = data
            .id
            .as_ref()
            .map(|id| format!("box#{id}"))
            .unwrap_or_else(|| path.to_string());
        let colors = cx.theme().colors();
        let is_row = data.direction == Layout::Row;
        let event = data
            .action
            .as_ref()
            .and_then(|action| Self::action_event(action, &no_placeholders));
        let hover = colors.element_hover;
        let border = data
            .border
            .as_ref()
            .and_then(|border| border_color(border, cx));
        let is_tinted = data.style.as_ref().is_some_and(StyleData::has_fill);
        let container = div()
            .id(self.element_id(&path))
            .flex()
            .min_w_0()
            .map(|this| {
                if is_row {
                    this.flex_row()
                } else {
                    this.flex_col()
                }
            })
            .gap(space(data.gap))
            .p(space(data.padding))
            .map(|this| {
                match data.align.unwrap_or(if is_row {
                    Align::Center
                } else {
                    Align::Stretch
                }) {
                    Align::Start => this.items_start(),
                    Align::Center => this.items_center(),
                    Align::End => this.items_end(),
                    Align::Stretch => this,
                }
            })
            .map(|this| match data.justify {
                Justify::Start => this.justify_start(),
                Justify::Center => this.justify_center(),
                Justify::End => this.justify_end(),
                Justify::Between => this.justify_between(),
            })
            .when(data.wrap, |this| this.flex_wrap())
            .when(data.grow, |this| this.flex_1())
            .map(|this| match data.width {
                Some(Width::Pixels(width)) => this.flex_none().w(px(width as f32)),
                Some(Width::Keyword(_)) => this.w_full(),
                None => this,
            })
            .when(data.rounded, |this| this.rounded_md())
            .when_some(border, |this, color| this.border_1().border_color(color))
            .when_some(
                data.background
                    .as_deref()
                    .and_then(|name| fill_color(name, None, cx)),
                |this, color| this.bg(color),
            )
            .map(|this| paint(this, data.style.as_ref(), cx))
            .when_some(data.tooltip.clone(), |this, tooltip| {
                this.tooltip(Tooltip::text(tooltip))
            });
        let container = match (event, &data.action) {
            (Some(event), Some(action)) if self.on_event.is_some() => {
                let handler = self.action_handler(event, action);
                container
                    .cursor_pointer()
                    .hover(move |style| hover_style(style, is_tinted, hover))
                    .on_click(move |event, window, cx| handler(event, window, cx))
            }
            _ => container,
        };
        container
            .children(self.render_items(&data.items, &path, cx))
            .into_any_element()
    }

    fn render_items(&self, items: &[SlotItem], path: &str, cx: &App) -> Vec<AnyElement> {
        items
            .iter()
            .enumerate()
            .map(|(index, item)| self.render_item(item, &format!("{path}.{index}"), cx))
            .collect()
    }

    fn render_item(&self, item: &SlotItem, path: &str, cx: &App) -> AnyElement {
        match item {
            SlotItem::Text(text) => render_text(text, cx),
            SlotItem::Box(data) => self.render_box(data, path, cx),
            SlotItem::Icon {
                name,
                size,
                tone,
                color,
            } => match icon_for(Some(name)) {
                Some(icon) => Icon::new(icon)
                    .size(icon_size(*size))
                    .color(custom_or_tone(color.as_deref(), *tone))
                    .into_any_element(),
                None => div().into_any_element(),
            },
            SlotItem::Spacer => div().flex_1().into_any_element(),
            SlotItem::Heading { text } => Label::new(text.clone())
                .size(if self.is_band() {
                    LabelSize::Small
                } else {
                    LabelSize::Default
                })
                .weight(FontWeight::SEMIBOLD)
                .into_any_element(),
            SlotItem::Field(field) => self.render_field(field, path),
            SlotItem::Pill(pill) => self.render_pill(pill, path, &no_placeholders, cx),
            SlotItem::Stat {
                label,
                value,
                tone,
                detail,
                icon,
                action,
                style,
            } => {
                let stat = self.render_stat(
                    label,
                    value,
                    *tone,
                    detail.as_deref(),
                    icon.as_deref(),
                    style.as_ref(),
                    cx,
                );
                self.render_clickable_stat(stat, action.as_ref(), style.as_ref(), path, cx)
            }
            SlotItem::Link { label, url, icon } => {
                Button::new(self.element_id(path), label.clone())
                    .style(ButtonStyle::Transparent)
                    .label_size(LabelSize::Small)
                    .color(Color::Accent)
                    .when_some(icon_for(icon.as_deref()), |button, icon| {
                        button.start_icon(Icon::new(icon).size(IconSize::XSmall))
                    })
                    .end_icon(
                        Icon::new(IconName::ArrowUpRight)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .on_click(self.handler(ModEvent::OpenUrl(url.clone())))
                    .into_any_element()
            }
            SlotItem::Button(action) => self.render_action(action, path, &no_placeholders),
            SlotItem::Progress {
                value,
                label,
                tone,
                color,
            } => {
                let fill = color
                    .as_deref()
                    .and_then(|color| parse_color(color).ok())
                    .or_else(|| tone_foreground(*tone, cx));
                self.render_progress(*value, label, fill, path, cx)
            }
            SlotItem::Divider => {
                if self.is_band() {
                    Divider::vertical().into_any_element()
                } else {
                    Divider::horizontal().into_any_element()
                }
            }
            SlotItem::Steps { steps } => self.render_steps(steps, path),
            SlotItem::Group {
                id,
                title,
                layout,
                collapsible,
                collapsed,
                items,
            } => {
                let path = id
                    .as_ref()
                    .map(|id| format!("group#{id}"))
                    .unwrap_or_else(|| path.to_string());
                self.render_group(
                    title.as_deref(),
                    *layout,
                    *collapsible,
                    *collapsed,
                    items,
                    &path,
                    cx,
                )
            }
            SlotItem::Tabs { id, tabs, selected } => {
                let path = id
                    .as_ref()
                    .map(|id| format!("tabs#{id}"))
                    .unwrap_or_else(|| path.to_string());
                self.render_tabs(tabs, *selected, &path, cx)
            }
            SlotItem::Menu {
                label,
                icon,
                entries,
            } => self.render_menu(label, icon.as_deref(), entries, path),
            SlotItem::List {
                id,
                title,
                selectable,
                actions,
                rows,
                empty_text,
                dividers,
                gap,
            } => {
                let path = id
                    .as_ref()
                    .map(|id| format!("list#{id}"))
                    .unwrap_or_else(|| path.to_string());
                self.render_list(
                    &ListParts {
                        title: title.as_deref(),
                        selectable: *selectable,
                        actions,
                        rows,
                        empty_text: empty_text.as_deref(),
                        dividers: *dividers,
                        gap: *gap,
                    },
                    &path,
                    cx,
                )
            }
            SlotItem::Table {
                title,
                columns,
                rows,
            } => self.render_table(title.as_deref(), columns, rows, path, cx),
            SlotItem::Checklist { title, items } => {
                self.render_checklist(title.as_deref(), items, path)
            }
            SlotItem::Cards(block) => self.render_cards(block, cx),
            SlotItem::Input(input) => self.render_input(input),
            SlotItem::Select(select) => self.render_select(select, path),
            SlotItem::Question(question) => self.render_question(question, path, cx),
        }
    }

    fn render_ask(&self, cx: &App) -> Option<AnyElement> {
        let ask = self.form.inputs.as_ref()?.read(cx).ask.as_ref()?;
        (ask.slot_key == self.key).then(|| {
            deferred(
                anchored()
                    .position(ask.position)
                    .snap_to_window_with_margin(px(8.))
                    .child(ask.popover.clone()),
            )
            .with_priority(1)
            .into_any_element()
        })
    }

    fn render_input(&self, input: &InputData) -> AnyElement {
        let field = self.fields.get(&input_key(&self.key, &input.id)).cloned();
        v_flex()
            .gap_0p5()
            .when(!self.is_band(), |this| this.w_full())
            .when_some(input.label.clone(), |this, label| {
                this.child(
                    Label::new(label)
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
            })
            .child(match field {
                Some(field) => div()
                    .debug_selector(|| format!("mod-input-{}", input.id))
                    .when(self.is_band(), |this| this.w(px(220.)))
                    .child(field)
                    .into_any_element(),
                None => Label::new(
                    input
                        .value
                        .clone()
                        .or_else(|| input.placeholder.clone())
                        .unwrap_or_default(),
                )
                .size(LabelSize::Small)
                .color(Color::Muted)
                .into_any_element(),
            })
            .into_any_element()
    }

    fn render_select(&self, select: &SelectData, path: &str) -> AnyElement {
        let key = self.select_key(&select.id);
        let values = self.state.select_values(&key, select);
        let toggled = |value: &str| -> Vec<String> {
            if !select.multiple {
                return vec![value.to_string()];
            }
            let mut next = values.clone();
            match next.iter().position(|picked| picked == value) {
                Some(position) => {
                    next.remove(position);
                }
                None => next.push(value.to_string()),
            }
            select
                .options
                .iter()
                .map(|option| option.value().to_string())
                .filter(|option| next.contains(option))
                .collect()
        };
        let label = select.label.clone().map(|label| {
            Label::new(label)
                .size(LabelSize::XSmall)
                .color(Color::Muted)
                .into_any_element()
        });
        let picker = match select.style {
            SelectStyle::Buttons if !self.is_band() => h_flex()
                .gap_1()
                .flex_wrap()
                .children(select.options.iter().enumerate().map(|(index, option)| {
                    let is_picked = values.iter().any(|value| value == option.value());
                    Button::new(
                        self.element_id(&format!("{path}-option-{index}")),
                        option.label.clone(),
                    )
                    .style(ButtonStyle::Outlined)
                    .selected_style(ButtonStyle::Tinted(TintColor::Accent))
                    .toggle_state(is_picked)
                    .label_size(LabelSize::Small)
                    .when_some(option.detail.clone(), |button, detail| {
                        button.tooltip(Tooltip::text(detail))
                    })
                    .disabled(self.on_event.is_none())
                    .on_click(self.handler(ModEvent::SetSelect {
                        key: key.clone(),
                        values: toggled(option.value()),
                    }))
                }))
                .children(select.actions.iter().enumerate().map(|(index, action)| {
                    let picks = values.join(", ");
                    let id = select.id.clone();
                    self.render_action(action, &format!("{path}-action-{index}"), &|text| {
                        expand_input_placeholders(text, |input| {
                            (input == id).then(|| picks.clone())
                        })
                    })
                }))
                .into_any_element(),
            _ => self.render_select_dropdown(select, &key, values, path),
        };
        if self.is_band() {
            return picker;
        }
        v_flex()
            .gap_0p5()
            .children(label)
            .child(picker)
            .into_any_element()
    }

    /// A select's dropdown. It reads the picks from a cell it shares with its entries, so a
    /// `multiple` dropdown can stay open and show each tick right away.
    fn render_select_dropdown(
        &self,
        select: &SelectData,
        key: &str,
        values: Vec<String>,
        path: &str,
    ) -> AnyElement {
        let picked_labels = select
            .options
            .iter()
            .filter(|option| values.contains(&option.value().to_string()))
            .map(|option| option.label.clone())
            .collect::<Vec<_>>();
        let trigger_label = match (&select.label, picked_labels.as_slice()) {
            (Some(label), []) => label.clone(),
            (None, []) => "Choose…".to_string(),
            (Some(label), picks) if select.multiple => format!("{label} ({})", picks.len()),
            (_, picks) => picks.join(", "),
        };
        let picked = Rc::new(RefCell::new(values));
        let options = Rc::new(select.options.clone());
        let actions = Rc::new(select.actions.clone());
        let multiple = select.multiple;
        let select_id = select.id.clone();
        let key = key.to_string();
        let on_event = self.on_event.clone();
        let form = self.form.clone();
        let anchor = if self.is_band() {
            gpui::Anchor::BottomLeft
        } else {
            gpui::Anchor::TopLeft
        };
        PopoverMenu::new(self.element_id(&format!("{path}-menu")))
            .trigger(
                Button::new(self.element_id(&format!("{path}-trigger")), trigger_label)
                    .style(ButtonStyle::Outlined)
                    .label_size(LabelSize::Small)
                    .end_icon(
                        Icon::new(IconName::ChevronDown)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    ),
            )
            .anchor(anchor)
            .menu(move |window, cx| {
                let handle: Rc<RefCell<Option<WeakEntity<ContextMenu>>>> = Rc::default();
                let menu = ContextMenu::build(window, cx, |mut menu, _, _| {
                    menu = menu.keep_open_on_confirm(multiple);
                    for option in options.iter() {
                        let value = option.value().to_string();
                        let render_value = value.clone();
                        let render_picked = picked.clone();
                        let label = option.label.clone();
                        let detail = option.detail.clone();
                        let picked = picked.clone();
                        let options = options.clone();
                        let handle = handle.clone();
                        let on_event = on_event.clone();
                        let key = key.clone();
                        menu = menu.custom_entry(
                            move |_, _| {
                                let is_picked = render_picked.borrow().contains(&render_value);
                                render_option(&label, detail.as_deref(), is_picked)
                            },
                            move |window, cx| {
                                let values = {
                                    let mut picked = picked.borrow_mut();
                                    if multiple {
                                        if !picked.contains(&value) {
                                            picked.push(value.clone());
                                        } else {
                                            picked.retain(|picked| *picked != value);
                                        }
                                    } else {
                                        *picked = vec![value.clone()];
                                    }
                                    let ordered = options
                                        .iter()
                                        .map(|option| option.value().to_string())
                                        .filter(|option| picked.contains(option))
                                        .collect::<Vec<_>>();
                                    *picked = ordered.clone();
                                    ordered
                                };
                                if let Some(on_event) = &on_event {
                                    on_event(
                                        ModEvent::SetSelect {
                                            key: key.clone(),
                                            values,
                                        },
                                        window,
                                        cx,
                                    );
                                }
                                if let Some(menu) = handle.borrow().as_ref() {
                                    menu.update(cx, |_, cx| cx.notify()).ok();
                                }
                            },
                        );
                    }
                    if !actions.is_empty() {
                        menu = menu.separator();
                    }
                    for action in actions.iter() {
                        let placeholder = format!("{{{{input.{select_id}}}}}");
                        let needs_picks = [&action.prompt, &action.input, &action.run]
                            .into_iter()
                            .flatten()
                            .any(|text| text.contains(&placeholder));
                        let render_action = action.clone();
                        let render_picked = picked.clone();
                        let action = action.clone();
                        let picked = picked.clone();
                        let handle = handle.clone();
                        let on_event = on_event.clone();
                        let form = form.clone();
                        let select_id = select_id.clone();
                        menu = menu.custom_entry(
                            move |_, _| {
                                let enabled = !needs_picks || !render_picked.borrow().is_empty();
                                render_menu_action(&render_action, enabled)
                            },
                            move |window, cx| {
                                let picks = picked.borrow().join(", ");
                                if needs_picks && picks.is_empty() {
                                    return;
                                }
                                let Some(on_event) = &on_event else {
                                    return;
                                };
                                let Some(event) = SlotView::action_event(&action, &|text| {
                                    expand_input_placeholders(text, |input| {
                                        (input == select_id).then(|| picks.clone())
                                    })
                                }) else {
                                    return;
                                };
                                if let Some(menu) = handle.borrow().as_ref() {
                                    menu.update(cx, |_, cx| cx.emit(DismissEvent)).ok();
                                }
                                FirstStep::for_action(&action).run(
                                    event,
                                    on_event.clone(),
                                    &form,
                                    window,
                                    cx,
                                );
                            },
                        );
                    }
                    menu
                });
                *handle.borrow_mut() = Some(menu.downgrade());
                Some(menu)
            })
            .into_any_element()
    }

    fn render_question(&self, question: &QuestionData, path: &str, cx: &App) -> AnyElement {
        let key = question_key(&self.key, &question.id);
        let answer = question
            .answer
            .as_deref()
            .or_else(|| self.state.answer(&key))
            .map(str::to_string);
        let answer_event = |answer: &str| ModEvent::Answer {
            key: key.clone(),
            answer: answer.to_string(),
            prompt: question.answer_prompt(answer),
        };

        if self.is_band() {
            let title = question
                .title
                .clone()
                .unwrap_or_else(|| question.text.clone());
            let mut entries = vec![DropdownEntry {
                kind: MenuEntryKind::Header,
                label: question.text.clone(),
                ..DropdownEntry::default()
            }];
            match &answer {
                Some(answer) => entries.push(DropdownEntry {
                    kind: MenuEntryKind::Header,
                    label: format!("Answered: {answer}"),
                    ..DropdownEntry::default()
                }),
                None => entries.extend(question.options.iter().map(|option| DropdownEntry {
                    kind: MenuEntryKind::Entry,
                    label: option.label.clone(),
                    detail: option.recommended.then(|| "recommended".to_string()),
                    tone: Tone::Accent,
                    event: Some(answer_event(&option.label)),
                    ..DropdownEntry::default()
                })),
            }
            return self.render_dropdown(path, title, Some(IconName::CircleHelp), entries);
        }

        let colors = cx.theme().colors();
        let field = self.fields.get(&key).cloned();
        let send_text = {
            let on_event = self.on_event.clone();
            let inputs = self.form.inputs.clone();
            let key = key.clone();
            let question = question.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                let (Some(on_event), Some(inputs)) = (&on_event, &inputs) else {
                    return;
                };
                let text = inputs.read(cx).value(&key, cx).unwrap_or_default();
                let text = text.trim();
                if text.is_empty() {
                    return;
                }
                let event = ModEvent::Answer {
                    key: key.clone(),
                    answer: text.to_string(),
                    prompt: question.answer_prompt(text),
                };
                inputs.update(cx, |inputs, cx| inputs.clear(&key, window, cx));
                on_event(event, window, cx);
            }
        };
        v_flex()
            .w_full()
            .p_2()
            .gap_1p5()
            .rounded_md()
            .border_1()
            .border_color(if answer.is_some() {
                colors.border_variant
            } else {
                cx.theme().status().warning_border
            })
            .bg(colors.editor_background)
            .child(
                h_flex()
                    .gap_1p5()
                    .min_w_0()
                    .child(Icon::new(IconName::CircleHelp).size(IconSize::Small).color(
                        if answer.is_some() {
                            Color::Muted
                        } else {
                            Color::Warning
                        },
                    ))
                    .child(
                        Label::new(question.title.clone().unwrap_or_else(|| "Question".into()))
                            .size(LabelSize::Small)
                            .weight(FontWeight::SEMIBOLD)
                            .truncate(),
                    ),
            )
            .child(Label::new(question.text.clone()).size(LabelSize::Small))
            .when_some(question.location.clone(), |this, location| {
                this.child(
                    Button::new(self.element_id(&format!("{path}-location")), "Show code")
                        .style(ButtonStyle::Subtle)
                        .label_size(LabelSize::Small)
                        .start_icon(Icon::new(IconName::Code).size(IconSize::XSmall))
                        .tooltip(Tooltip::text(match location.line {
                            Some(line) => format!("{}:{line}", location.path),
                            None => location.path.clone(),
                        }))
                        .disabled(self.on_event.is_none())
                        .on_click(self.handler(ModEvent::OpenFile {
                            path: location.path,
                            line: location.line,
                        })),
                )
            })
            .map(|this| match &answer {
                Some(answer) => this.child(render_pill(
                    &PillData {
                        label: format!("Answered: {answer}"),
                        tone: Tone::Success,
                        icon: Some("check".to_string()),
                        ..PillData::default()
                    },
                    cx,
                )),
                None => this
                    .when(!question.options.is_empty(), |this| {
                        this.child(h_flex().gap_1().flex_wrap().children(
                            question.options.iter().enumerate().map(|(index, option)| {
                                let label = if option.recommended {
                                    format!("{} (recommended)", option.label)
                                } else {
                                    option.label.clone()
                                };
                                Button::new(
                                    self.element_id(&format!("{path}-answer-{index}")),
                                    label,
                                )
                                .style(if option.recommended {
                                    ButtonStyle::Tinted(TintColor::Accent)
                                } else {
                                    ButtonStyle::Outlined
                                })
                                .label_size(LabelSize::Small)
                                .when_some(option.detail.clone(), |button, detail| {
                                    button.tooltip(Tooltip::text(detail))
                                })
                                .disabled(self.on_event.is_none())
                                .on_click(self.handler(answer_event(&option.label)))
                            }),
                        ))
                    })
                    .when(question.allow_text, |this| {
                        this.child(
                            h_flex()
                                .gap_1()
                                .child(div().flex_1().min_w_0().children(field.clone()))
                                .child(
                                    Button::new(self.element_id(&format!("{path}-send")), "Send")
                                        .style(ButtonStyle::Outlined)
                                        .label_size(LabelSize::Small)
                                        .start_icon(
                                            Icon::new(IconName::Send).size(IconSize::XSmall),
                                        )
                                        .disabled(self.on_event.is_none() || field.is_none())
                                        .on_click(send_text),
                                ),
                        )
                    }),
            })
            .into_any_element()
    }

    fn render_steps(&self, steps: &[Step], path: &str) -> AnyElement {
        if self.is_band() {
            let current = steps
                .iter()
                .position(|step| matches!(step.state, StepState::Current | StepState::Error))
                .or_else(|| steps.iter().rposition(|step| step.state == StepState::Done));
            let label = match current.and_then(|index| Some((index, steps.get(index)?))) {
                Some((index, step)) => format!("{} {}/{}", step.label, index + 1, steps.len()),
                None => format!("0/{}", steps.len()),
            };
            let entries = steps
                .iter()
                .map(|step| {
                    let (icon, tone) = step_look(step.state);
                    DropdownEntry {
                        kind: MenuEntryKind::Entry,
                        label: step.label.clone(),
                        detail: step.detail.clone(),
                        tone,
                        icon: Some(icon),
                        ..DropdownEntry::default()
                    }
                })
                .collect();
            return self.render_dropdown(path, label, Some(IconName::ListTodo), entries);
        }
        h_flex()
            .gap_1()
            .flex_wrap()
            .children(steps.iter().enumerate().map(|(index, step)| {
                let (icon, tone) = step_look(step.state);
                h_flex()
                    .id(self.element_id(&format!("{path}-step-{index}")))
                    .gap_1()
                    .when(index > 0, |this| {
                        this.child(
                            Icon::new(IconName::ChevronRight)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        )
                    })
                    .child(
                        Icon::new(icon)
                            .size(IconSize::XSmall)
                            .color(tone_color(tone)),
                    )
                    .child(
                        Label::new(step.label.clone())
                            .size(LabelSize::Small)
                            .color(match step.state {
                                StepState::Pending | StepState::Skipped => Color::Muted,
                                _ => Color::Default,
                            })
                            .when(step.state == StepState::Current, |label| {
                                label.weight(FontWeight::SEMIBOLD)
                            }),
                    )
                    .when_some(step.detail.clone(), |this, detail| {
                        this.tooltip(Tooltip::text(detail))
                    })
            }))
            .into_any_element()
    }

    fn render_field(&self, field: &FieldData, path: &str) -> AnyElement {
        let color = tone_color(field.tone);
        let value = match field.url.clone() {
            Some(url) => Button::new(self.element_id(path), field.value.clone())
                .style(ButtonStyle::Transparent)
                .label_size(LabelSize::Small)
                .color(color)
                .end_icon(
                    Icon::new(IconName::ArrowUpRight)
                        .size(IconSize::XSmall)
                        .color(Color::Muted),
                )
                .on_click(self.handler(ModEvent::OpenUrl(url)))
                .into_any_element(),
            None => Label::new(field.value.clone())
                .size(LabelSize::Small)
                .color(color)
                .into_any_element(),
        };
        h_flex()
            .gap_1()
            .min_w_0()
            .when_some(icon_for(field.icon.as_deref()), |this, icon| {
                this.child(Icon::new(icon).size(IconSize::XSmall).color(Color::Muted))
            })
            .child(
                Label::new(format!("{}:", field.label))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(value)
            .into_any_element()
    }

    fn render_clickable_stat(
        &self,
        stat: Div,
        action: Option<&Action>,
        style: Option<&StyleData>,
        path: &str,
        cx: &App,
    ) -> AnyElement {
        let Some((action, event)) =
            action.and_then(|action| Some((action, Self::action_event(action, &no_placeholders)?)))
        else {
            return stat.into_any_element();
        };
        let handler = self.action_handler(event, action);
        let hover = cx.theme().colors().element_hover;
        let is_tinted = style.is_some_and(StyleData::has_fill);
        stat.id(self.element_id(path))
            .cursor_pointer()
            .hover(move |style| hover_style(style, is_tinted, hover))
            .tooltip(Tooltip::text(
                action
                    .tooltip
                    .clone()
                    .unwrap_or_else(|| action.label.clone()),
            ))
            .on_click(move |event, window, cx| handler(event, window, cx))
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_stat(
        &self,
        label: &str,
        value: &str,
        tone: Tone,
        detail: Option<&str>,
        icon: Option<&str>,
        style: Option<&StyleData>,
        cx: &App,
    ) -> Div {
        let icon = icon_for(icon);
        if self.is_band() {
            return h_flex()
                .gap_1()
                .when_some(icon, |this, icon| {
                    this.child(Icon::new(icon).size(IconSize::XSmall).color(Color::Muted))
                })
                .child(
                    Label::new(label.to_string())
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .child(
                    Label::new(value.to_string())
                        .size(LabelSize::Small)
                        .weight(FontWeight::SEMIBOLD)
                        .color(tone_color(tone)),
                );
        }
        v_flex()
            .flex_1()
            .min_w(px(72.))
            .p_2()
            .gap_0p5()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().colors().border_variant)
            .map(|this| paint(this, style, cx))
            .child(
                h_flex()
                    .gap_1()
                    .when_some(icon, |this, icon| {
                        this.child(Icon::new(icon).size(IconSize::XSmall).color(Color::Muted))
                    })
                    .child(
                        Label::new(label.to_string())
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    ),
            )
            .child(
                Label::new(value.to_string())
                    .size(LabelSize::Large)
                    .weight(FontWeight::SEMIBOLD)
                    .color(tone_color(tone)),
            )
            .when_some(detail, |this, detail| {
                this.child(
                    Label::new(detail.to_string())
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
            })
    }

    fn render_progress(
        &self,
        value: f32,
        label: &Option<String>,
        fill: Option<Hsla>,
        path: &str,
        cx: &App,
    ) -> AnyElement {
        let is_band = self.is_band();
        h_flex()
            .gap_1p5()
            .when(!is_band, |this| this.w_full())
            .child(
                div()
                    .when(is_band, |this| this.w(px(80.)))
                    .when(!is_band, |this| this.flex_1())
                    .child(
                        ProgressBar::new(self.element_id(path), value, 1.0, cx)
                            .when_some(fill, |bar, fill| bar.fg_color(fill)),
                    ),
            )
            .child(
                Label::new(
                    label
                        .clone()
                        .unwrap_or_else(|| format!("{:.0}%", value * 100.0)),
                )
                .size(LabelSize::XSmall)
                .color(Color::Muted),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_group(
        &self,
        title: Option<&str>,
        layout: Layout,
        collapsible: bool,
        collapsed: bool,
        items: &[SlotItem],
        path: &str,
        cx: &App,
    ) -> AnyElement {
        let key = self.state_key(path);
        let is_collapsed = collapsible && self.state.is_collapsed(&key, collapsed);
        let header = title.map(|title| {
            h_flex()
                .gap_1()
                .when(collapsible, |this| {
                    this.child(
                        Disclosure::new(
                            self.element_id(&format!("{path}-disclosure")),
                            !is_collapsed,
                        )
                        .on_click(self.handler(ModEvent::SetCollapsed {
                            key: key.clone(),
                            collapsed: !is_collapsed,
                        })),
                    )
                })
                .child(
                    Label::new(title.to_string())
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
                .into_any_element()
        });
        let children = if is_collapsed {
            Vec::new()
        } else {
            self.render_items(items, path, cx)
        };
        if self.is_band() || layout == Layout::Row {
            h_flex()
                .gap_1p5()
                .flex_wrap()
                .children(header)
                .children(children)
                .into_any_element()
        } else {
            v_flex()
                .gap_1()
                .children(header)
                .children(children)
                .into_any_element()
        }
    }

    fn render_tabs(&self, tabs: &[Tab], selected: usize, path: &str, cx: &App) -> AnyElement {
        let key = self.state_key(path);
        let selected = self.state.selected_tab(&key, selected, tabs.len());
        let buttons = h_flex()
            .gap_0p5()
            .flex_wrap()
            .children(tabs.iter().enumerate().map(|(index, tab)| {
                let label = match &tab.badge {
                    Some(badge) => format!("{} {}", tab.label, badge),
                    None => tab.label.clone(),
                };
                Button::new(self.element_id(&format!("{path}-tab-{index}")), label)
                    .style(ButtonStyle::Subtle)
                    .selected_style(ButtonStyle::Tinted(TintColor::Accent))
                    .toggle_state(index == selected)
                    .label_size(LabelSize::Small)
                    .when_some(icon_for(tab.icon.as_deref()), |button, icon| {
                        button.start_icon(Icon::new(icon).size(IconSize::XSmall))
                    })
                    .on_click(self.handler(ModEvent::SelectTab {
                        key: key.clone(),
                        index,
                    }))
            }));
        let content = tabs
            .get(selected)
            .map(|tab| self.render_items(&tab.items, &format!("{path}-tab-{selected}"), cx))
            .unwrap_or_default();
        if self.is_band() {
            h_flex()
                .gap_1p5()
                .flex_wrap()
                .child(buttons)
                .children(content)
                .into_any_element()
        } else {
            v_flex()
                .gap_2()
                .child(
                    div()
                        .pb_1()
                        .border_b_1()
                        .border_color(cx.theme().colors().border_variant)
                        .child(buttons),
                )
                .children(content)
                .into_any_element()
        }
    }

    fn render_dropdown(
        &self,
        path: &str,
        label: String,
        icon: Option<IconName>,
        entries: Vec<DropdownEntry>,
    ) -> AnyElement {
        let on_event = self.on_event.clone();
        let form = self.form.clone();
        let anchor = if self.is_band() {
            gpui::Anchor::BottomLeft
        } else {
            gpui::Anchor::TopLeft
        };
        let entries = Rc::new(entries);
        PopoverMenu::new(self.element_id(&format!("{path}-menu")))
            .trigger(
                Button::new(self.element_id(&format!("{path}-trigger")), label)
                    .style(ButtonStyle::Outlined)
                    .label_size(LabelSize::Small)
                    .when_some(icon, |button, icon| {
                        button.start_icon(Icon::new(icon).size(IconSize::XSmall))
                    })
                    .end_icon(
                        Icon::new(IconName::ChevronDown)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    ),
            )
            .anchor(anchor)
            .menu(move |window, cx| {
                Some(build_context_menu(
                    entries.clone(),
                    on_event.clone(),
                    form.clone(),
                    window,
                    cx,
                ))
            })
            .into_any_element()
    }

    fn dropdown_entries(
        entries: &[MenuEntry],
        expand: &dyn Fn(&str) -> String,
    ) -> Vec<DropdownEntry> {
        entries
            .iter()
            .map(|entry| DropdownEntry {
                kind: entry.kind,
                label: entry.label.clone(),
                detail: entry.detail.clone(),
                tone: entry.tone,
                icon: icon_for(entry.icon.as_deref()),
                first_step: FirstStep::for_entry(entry),
                event: Self::open_event(
                    entry.open.as_ref(),
                    entry.diff,
                    entry.subagent.as_ref(),
                    expand,
                )
                .or_else(|| {
                    Self::route_event(
                        entry.prompt.as_ref(),
                        entry.run.as_ref(),
                        entry.new_conversation,
                        expand,
                    )
                })
                .or_else(|| {
                    Self::command_event(entry.command.as_ref(), entry.input.as_ref(), expand)
                })
                .or_else(|| {
                    Self::target_event(
                        entry.prompt.as_deref().map(|prompt| expand(prompt)),
                        entry.url.clone(),
                    )
                }),
            })
            .collect()
    }

    fn render_menu(
        &self,
        label: &str,
        icon: Option<&str>,
        entries: &[MenuEntry],
        path: &str,
    ) -> AnyElement {
        let entries = Self::dropdown_entries(entries, &no_placeholders);
        self.render_dropdown(path, label.to_string(), icon_for(icon), entries)
    }

    fn row_event(row: &ListRow) -> Option<ModEvent> {
        Self::target_event(
            row.prompt
                .as_ref()
                .map(|prompt| expand_row_prompt(prompt, row)),
            row.url.clone(),
        )
    }

    fn render_list(&self, list: &ListParts, path: &str, cx: &App) -> AnyElement {
        let ListParts {
            title,
            selectable,
            actions,
            rows,
            empty_text,
            dividers,
            gap,
        } = *list;
        let key = self.state_key(path);
        let selected = self.state.selected_rows(&key, rows);
        let list_actions = actions
            .iter()
            .enumerate()
            .map(|(index, action)| {
                self.render_action(action, &format!("{path}-action-{index}"), &|text| {
                    expand_list_prompt(text, rows, &selected)
                })
            })
            .collect::<Vec<_>>();
        if self.is_band() {
            let label = match title {
                Some(title) => format!("{title} ({})", rows.len()),
                None => format!("{} items", rows.len()),
            };
            let mut entries = Vec::new();
            for row in rows {
                let detail = row
                    .pills
                    .first()
                    .map(|pill| pill.label.clone())
                    .or_else(|| row.subtitle.clone());
                if row.menu.is_empty() {
                    entries.push(DropdownEntry {
                        kind: MenuEntryKind::Entry,
                        label: row.title.clone(),
                        detail,
                        tone: row.pills.first().map(|pill| pill.tone).unwrap_or_default(),
                        icon: icon_for(row.icon.as_deref()),
                        event: Self::row_event(row),
                        first_step: FirstStep::None,
                    });
                } else {
                    // A dropdown can't open another, so a row's menu lists under its title.
                    let title = match detail {
                        Some(detail) => format!("{} · {detail}", row.title),
                        None => row.title.clone(),
                    };
                    entries.push(DropdownEntry {
                        kind: MenuEntryKind::Header,
                        label: title,
                        ..DropdownEntry::default()
                    });
                    entries.extend(Self::dropdown_entries(&row.menu, &|text| {
                        expand_row_prompt(text, row)
                    }));
                }
            }
            if entries.is_empty() {
                entries.push(DropdownEntry {
                    kind: MenuEntryKind::Header,
                    label: empty_text.unwrap_or("Nothing here").to_string(),
                    ..DropdownEntry::default()
                });
            }
            return h_flex()
                .gap_1()
                .child(self.render_dropdown(path, label, None, entries))
                .children(list_actions)
                .into_any_element();
        }

        let hover = cx.theme().colors().element_hover;
        let divider = cx.theme().colors().border_variant;
        let all_keys = rows.iter().map(row_key).collect::<Vec<_>>();
        let all_selected = !rows.is_empty() && selected.len() == rows.len();
        v_flex()
            .gap(gap.map_or(px(2.), space))
            .when(
                title.is_some() || (selectable && !rows.is_empty()),
                |this| {
                    this.child(
                        h_flex()
                            .gap_1p5()
                            .when_some(title, |this, title| {
                                this.child(
                                    Label::new(title.to_string())
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted),
                                )
                            })
                            .when(selectable && !rows.is_empty(), |this| {
                                this.child(
                                    Button::new(
                                        self.element_id(&format!("{path}-select-all")),
                                        if all_selected { "Clear" } else { "Select all" },
                                    )
                                    .style(ButtonStyle::Subtle)
                                    .label_size(LabelSize::XSmall)
                                    .on_click(self.handler(
                                        ModEvent::SetSelectedCards {
                                            key: key.clone(),
                                            card_ids: if all_selected {
                                                Vec::new()
                                            } else {
                                                all_keys
                                            },
                                        },
                                    )),
                                )
                            }),
                    )
                },
            )
            .when(rows.is_empty(), |this| {
                this.child(
                    Label::new(empty_text.unwrap_or("Nothing here").to_string())
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
            })
            .children(rows.iter().enumerate().map(|(index, row)| {
                let row_path = format!("{path}-row-{index}");
                let row_body = |row_body: Div| {
                    row_body
                        .when(!row.items.is_empty(), |this| this.items_start())
                        .when_some(icon_for(row.icon.as_deref()), |this, icon| {
                            this.child(Icon::new(icon).size(IconSize::Small).color(Color::Muted))
                        })
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .debug_selector(|| format!("mod-row-text-{}", row_key(row)))
                                .child(Label::new(row.title.clone()).size(LabelSize::Small))
                                .when_some(row.subtitle.clone(), |this, subtitle| {
                                    this.child(
                                        Label::new(subtitle)
                                            .size(LabelSize::XSmall)
                                            .color(Color::Muted),
                                    )
                                })
                                .when(!row.items.is_empty(), |this| {
                                    let mut items = row.items.clone();
                                    expand_item_actions(&mut items, &|text| {
                                        expand_row_prompt(text, row)
                                    });
                                    this.children(self.render_items(
                                        &items,
                                        &format!("{row_path}-items"),
                                        cx,
                                    ))
                                }),
                        )
                        // Pills with a menu sit outside the row, so clicking one doesn't also
                        // click the row.
                        .children(
                            row.pills
                                .iter()
                                .filter(|pill| pill.menu.is_empty())
                                // Without a cap, a long pill takes the row's width and squeezes
                                // the title into one character per line.
                                .map(|pill| {
                                    h_flex()
                                        .min_w_0()
                                        .max_w(relative(0.5))
                                        .child(render_pill(pill, cx))
                                }),
                        )
                };
                let row_element = if row.menu.is_empty() {
                    let event = Self::row_event(row);
                    row_body(h_flex().gap_1p5().flex_1().min_w_0())
                        .id(self.element_id(&format!("{row_path}-body")))
                        .px_1()
                        .py_0p5()
                        .rounded_sm()
                        .when_some(event, |this, event| {
                            this.cursor_pointer()
                                .hover(move |style| style.bg(hover))
                                .on_click(self.handler(event))
                        })
                        .into_any_element()
                } else {
                    self.render_row_menu(row, &row_path, row_body(h_flex().gap_1p5().w_full()))
                };
                let toggle_event = ModEvent::ToggleCard {
                    key: key.clone(),
                    card_id: row_key(row),
                };
                let on_event = self.on_event.clone();
                h_flex()
                    .id(self.element_id(&row_path))
                    .w_full()
                    .gap_1()
                    // With items under the title, the end of the row belongs beside the title.
                    .when(!row.items.is_empty(), |this| this.items_start())
                    .when(dividers && index > 0, |this| {
                        this.border_t_1().border_color(divider)
                    })
                    .map(|this| paint(this, row.style.as_ref(), cx))
                    .when(selectable, |this| {
                        this.child(
                            Checkbox::new(
                                self.element_id(&format!("{row_path}-check")),
                                ToggleState::from(selected.contains(&row_key(row))),
                            )
                            .on_click(move |_, window, cx| {
                                if let Some(on_event) = &on_event {
                                    on_event(toggle_event.clone(), window, cx);
                                }
                            }),
                        )
                    })
                    .child(row_element)
                    .children(
                        row.pills
                            .iter()
                            .enumerate()
                            .filter_map(|(pill_index, pill)| {
                                (!pill.menu.is_empty()).then(|| {
                                    self.render_pill(
                                        pill,
                                        &format!("{row_path}-pill-{pill_index}"),
                                        &|text| expand_row_prompt(text, row),
                                        cx,
                                    )
                                })
                            }),
                    )
                    .children(
                        row.actions
                            .iter()
                            .enumerate()
                            .map(|(action_index, action)| {
                                self.render_action(
                                    action,
                                    &format!("{row_path}-action-{action_index}"),
                                    &|text| expand_row_prompt(text, row),
                                )
                            }),
                    )
                    .into_any_element()
            }))
            .when(!list_actions.is_empty(), |this| {
                this.child(
                    h_flex()
                        .pt_1()
                        .gap_1()
                        .flex_wrap()
                        .when(selectable && !selected.is_empty(), |this| {
                            this.child(
                                Label::new(format!("{} selected", selected.len()))
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            )
                        })
                        .children(list_actions),
                )
            })
            .into_any_element()
    }

    /// A row that opens its menu when clicked.
    fn render_row_menu(&self, row: &ListRow, path: &str, body: Div) -> AnyElement {
        let entries = Rc::new(Self::dropdown_entries(&row.menu, &|text| {
            expand_row_prompt(text, row)
        }));
        let on_event = self.on_event.clone();
        let form = self.form.clone();
        div()
            .flex_1()
            .min_w_0()
            .child(
                PopoverMenu::new(self.element_id(&format!("{path}-menu")))
                    .full_width(true)
                    .trigger(
                        ButtonLike::new(self.element_id(&format!("{path}-trigger")))
                            .style(ButtonStyle::Subtle)
                            .full_width()
                            .auto_height()
                            .child(div().w_full().text_left().px_1().py_0p5().child(body)),
                    )
                    .anchor(gpui::Anchor::TopLeft)
                    .menu(move |window, cx| {
                        Some(build_context_menu(
                            entries.clone(),
                            on_event.clone(),
                            form.clone(),
                            window,
                            cx,
                        ))
                    }),
            )
            .into_any_element()
    }

    /// A pill; one with a `menu` opens it when clicked.
    fn render_pill(
        &self,
        pill: &PillData,
        path: &str,
        expand: &dyn Fn(&str) -> String,
        cx: &App,
    ) -> AnyElement {
        if pill.menu.is_empty() {
            return render_pill(pill, cx);
        }
        let entries = Rc::new(Self::dropdown_entries(&pill.menu, expand));
        let on_event = self.on_event.clone();
        let form = self.form.clone();
        let anchor = if self.is_band() {
            gpui::Anchor::BottomRight
        } else {
            gpui::Anchor::TopRight
        };
        PopoverMenu::new(self.element_id(&format!("{path}-menu")))
            .trigger(
                ButtonLike::new(self.element_id(&format!("{path}-trigger")))
                    .style(ButtonStyle::Subtle)
                    .child(
                        h_flex().gap_0p5().child(render_pill(pill, cx)).child(
                            Icon::new(IconName::ChevronDown)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        ),
                    ),
            )
            .anchor(anchor)
            .menu(move |window, cx| {
                Some(build_context_menu(
                    entries.clone(),
                    on_event.clone(),
                    form.clone(),
                    window,
                    cx,
                ))
            })
            .into_any_element()
    }

    fn render_table(
        &self,
        title: Option<&str>,
        columns: &[String],
        rows: &[Vec<String>],
        path: &str,
        cx: &App,
    ) -> AnyElement {
        if self.is_band() {
            let entries = rows
                .iter()
                .map(|row| DropdownEntry {
                    kind: MenuEntryKind::Entry,
                    label: row.first().cloned().unwrap_or_default(),
                    detail: Some(row.iter().skip(1).cloned().collect::<Vec<_>>().join(" · ")),
                    ..DropdownEntry::default()
                })
                .collect();
            let label = title.unwrap_or("Table").to_string();
            return self.render_dropdown(path, label, None, entries);
        }
        let cell = |text: &str, header: bool| {
            div().flex_1().min_w_0().child(
                Label::new(text.to_string())
                    .size(if header {
                        LabelSize::XSmall
                    } else {
                        LabelSize::Small
                    })
                    .color(if header { Color::Muted } else { Color::Default }),
            )
        };
        let border = cx.theme().colors().border_variant;
        v_flex()
            .gap_0p5()
            .when_some(title, |this, title| {
                this.child(
                    Label::new(title.to_string())
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
            })
            .child(
                h_flex()
                    .gap_2()
                    .pb_0p5()
                    .border_b_1()
                    .border_color(border)
                    .children(columns.iter().map(|column| cell(column, true))),
            )
            .children(rows.iter().map(|row| {
                h_flex()
                    .gap_2()
                    .children(row.iter().map(|value| cell(value, false)))
            }))
            .into_any_element()
    }

    fn render_checklist(
        &self,
        title: Option<&str>,
        items: &[ChecklistItem],
        path: &str,
    ) -> AnyElement {
        let done = items.iter().filter(|item| item.done).count();
        if self.is_band() {
            let label = format!("{} {done}/{}", title.unwrap_or("Checklist"), items.len());
            let entries = items
                .iter()
                .map(|item| DropdownEntry {
                    kind: MenuEntryKind::Entry,
                    label: item.label.clone(),
                    detail: item.detail.clone(),
                    icon: Some(if item.done {
                        IconName::Check
                    } else {
                        IconName::Circle
                    }),
                    tone: if item.done {
                        Tone::Success
                    } else {
                        Tone::Muted
                    },
                    event: None,
                    first_step: FirstStep::None,
                })
                .collect();
            return self.render_dropdown(path, label, Some(IconName::ListTodo), entries);
        }
        v_flex()
            .gap_0p5()
            .child(
                h_flex()
                    .gap_1()
                    .when_some(title, |this, title| {
                        this.child(
                            Label::new(title.to_string())
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        )
                    })
                    .child(
                        Label::new(format!("{done}/{}", items.len()))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    ),
            )
            .children(items.iter().map(|item| {
                h_flex()
                    .gap_1p5()
                    .items_start()
                    .child(
                        Icon::new(if item.done {
                            IconName::Check
                        } else {
                            IconName::Circle
                        })
                        .size(IconSize::Small)
                        .color(if item.done {
                            Color::Success
                        } else {
                            Color::Muted
                        }),
                    )
                    .child(
                        v_flex()
                            .min_w_0()
                            .child(Label::new(item.label.clone()).size(LabelSize::Small).color(
                                if item.done {
                                    Color::Muted
                                } else {
                                    Color::Default
                                },
                            ))
                            .when_some(item.detail.clone(), |this, detail| {
                                this.child(
                                    Label::new(detail)
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted),
                                )
                            }),
                    )
            }))
            .into_any_element()
    }

    fn render_cards(&self, block: &CardsBlock, cx: &App) -> AnyElement {
        let path = format!("cards#{}", block.id);
        let key = self.state_key(&path);
        let selected = self.state.selected_cards(&key, block);
        let done = block
            .cards
            .iter()
            .filter(|card| {
                card.status
                    .as_ref()
                    .is_some_and(|status| status.tone == Tone::Success)
            })
            .count();
        let title = block.title.clone().unwrap_or_else(|| "Cards".to_string());
        let overall_actions = block
            .actions
            .iter()
            .enumerate()
            .map(|(index, action)| {
                self.render_action(action, &format!("{path}-action-{index}"), &|text| {
                    expand_cards_prompt(text, block, &selected)
                })
            })
            .collect::<Vec<_>>();

        if self.is_band() {
            let entries = block
                .cards
                .iter()
                .map(|card| DropdownEntry {
                    kind: MenuEntryKind::Entry,
                    label: card.title.clone(),
                    detail: card.status.as_ref().map(|status| status.label.clone()),
                    tone: card
                        .status
                        .as_ref()
                        .map(|status| status.tone)
                        .unwrap_or_default(),
                    icon: icon_for(card.icon.as_deref()),
                    event: card.url.clone().map(ModEvent::OpenUrl),
                    first_step: FirstStep::None,
                })
                .collect();
            return h_flex()
                .gap_1()
                .child(self.render_dropdown(
                    &path,
                    format!("{title} {done}/{}", block.cards.len()),
                    Some(IconName::ListTodo),
                    entries,
                ))
                .children(overall_actions)
                .into_any_element();
        }

        let card_ids = block
            .cards
            .iter()
            .map(|card| card.id.clone())
            .collect::<Vec<_>>();
        let all_selected = !block.cards.is_empty() && selected.len() == block.cards.len();
        let overall_progress = cards_progress(block);

        v_flex()
            .gap_1p5()
            .child(
                h_flex()
                    .gap_1p5()
                    .flex_wrap()
                    .child(
                        Label::new(title)
                            .size(LabelSize::Small)
                            .weight(FontWeight::SEMIBOLD),
                    )
                    .child(
                        Label::new(format!("{done}/{} done", block.cards.len()))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .when(block.selectable && !block.cards.is_empty(), |this| {
                        this.child(
                            Button::new(
                                self.element_id(&format!("{path}-select-all")),
                                if all_selected { "Clear" } else { "Select all" },
                            )
                            .style(ButtonStyle::Subtle)
                            .label_size(LabelSize::XSmall)
                            .on_click(self.handler(
                                ModEvent::SetSelectedCards {
                                    key: key.clone(),
                                    card_ids: if all_selected { Vec::new() } else { card_ids },
                                },
                            )),
                        )
                    }),
            )
            .when_some(overall_progress, |this, progress| {
                this.child(self.render_card_progress(
                    &format!("{path}-progress"),
                    progress,
                    block.cards.iter().any(|card| card.busy),
                    None,
                    cx,
                ))
            })
            .when(!overall_actions.is_empty(), |this| {
                this.child(
                    h_flex()
                        .gap_1()
                        .flex_wrap()
                        .when(block.selectable && !selected.is_empty(), |this| {
                            this.child(
                                Label::new(format!("{} selected", selected.len()))
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            )
                        })
                        .children(overall_actions),
                )
            })
            .when(block.cards.is_empty(), |this| {
                this.child(
                    Label::new(
                        block
                            .empty_text
                            .clone()
                            .unwrap_or_else(|| "No cards yet".into()),
                    )
                    .size(LabelSize::Small)
                    .color(Color::Muted),
                )
            })
            .children(card_groups(&block.cards).into_iter().map(|(group, cards)| {
                v_flex()
                    .gap_1p5()
                    .when_some(group, |this, group| {
                        this.child(
                            h_flex()
                                .pt_1()
                                .gap_1()
                                .child(
                                    Label::new(group.to_string())
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted),
                                )
                                .child(
                                    Label::new(cards.len().to_string())
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted),
                                ),
                        )
                    })
                    .children(cards.into_iter().map(|card| {
                        self.render_card(
                            card,
                            block.selectable,
                            selected.contains(&card.id),
                            &key,
                            &path,
                            cx,
                        )
                    }))
            }))
            .into_any_element()
    }

    /// A progress bar whose filled part carries a moving sheen while `busy`, or, while busy with
    /// almost no progress, a segment that sweeps across the track.
    fn render_card_progress(
        &self,
        path: &str,
        progress: f32,
        busy: bool,
        color: Option<Hsla>,
        cx: &App,
    ) -> AnyElement {
        let colors = cx.theme().colors();
        let fill_color = color.unwrap_or(cx.theme().status().info);
        let fill_width = progress.clamp(0.0, 1.0);
        let track = div()
            .id(self.element_id(path))
            .w_full()
            .h_2()
            .p_0p5()
            .rounded_full()
            .bg(colors.background)
            .shadow(vec![gpui::BoxShadow::new(
                px(0.),
                px(1.),
                gpui::black().opacity(0.08),
            )]);
        if !busy {
            return track
                .child(
                    div()
                        .h_full()
                        .rounded_full()
                        .bg(fill_color)
                        .w(relative(fill_width.max(0.02))),
                )
                .into_any_element();
        }
        if fill_width < MIN_SHEEN_PROGRESS {
            let segment = BUSY_SEGMENT_WIDTH;
            return track
                .child(
                    div().relative().size_full().overflow_hidden().child(
                        gradient_streak(fill_color, fill_color.opacity(0.))
                            .absolute()
                            .top_0()
                            .h_full()
                            .w(relative(segment))
                            .rounded_full()
                            .with_animation(
                                self.element_id(&format!("{path}-sweep")),
                                busy_animation(Duration::from_millis(1400)),
                                move |streak, delta| {
                                    streak.left(relative(-segment + delta * (1.0 + segment)))
                                },
                            ),
                    ),
                )
                .into_any_element();
        }
        track
            .child(
                div()
                    .relative()
                    .h_full()
                    .w(relative(fill_width))
                    .rounded_full()
                    .overflow_hidden()
                    .bg(fill_color)
                    .child(
                        gradient_streak(gpui::white().opacity(0.55), gpui::white().opacity(0.))
                            .absolute()
                            .top_0()
                            .h_full()
                            .w(relative(SHEEN_WIDTH))
                            .with_animation(
                                self.element_id(&format!("{path}-sheen")),
                                busy_animation(Duration::from_millis(1800)),
                                move |sheen, delta| {
                                    sheen.left(relative(-SHEEN_WIDTH + delta * (1.0 + SHEEN_WIDTH)))
                                },
                            ),
                    ),
            )
            .into_any_element()
    }

    /// The status pill, after a dot that breathes while the card is busy.
    fn render_card_status(
        &self,
        status: &CardStatus,
        busy: bool,
        path: &str,
        cx: &App,
    ) -> AnyElement {
        let pill = render_status(status, cx);
        if !busy {
            return pill;
        }
        let dot_color = status_color(status, cx);
        h_flex()
            .gap_1()
            .child(
                div()
                    .size(px(6.))
                    .rounded_full()
                    .bg(dot_color)
                    .shadow(vec![
                        gpui::BoxShadow::new(px(0.), px(0.), dot_color.opacity(0.6))
                            .blur_radius(px(4.)),
                    ])
                    .with_animation(
                        self.element_id(&format!("{path}-pulse")),
                        Animation::new(Duration::from_millis(1600))
                            .repeat()
                            .with_max_fps(BUSY_ANIMATION_FPS)
                            .with_easing(pulsating_between(0.3, 1.0)),
                        |dot, delta| dot.opacity(delta),
                    ),
            )
            .child(pill)
            .into_any_element()
    }

    fn render_card(
        &self,
        card: &Card,
        selectable: bool,
        is_selected: bool,
        key: &str,
        block_path: &str,
        cx: &App,
    ) -> AnyElement {
        let path = format!("{block_path}-card#{}", card.id);
        let colors = cx.theme().colors();
        let accent = card
            .status
            .as_ref()
            .and_then(|status| tone_foreground(status.tone, cx))
            .unwrap_or(colors.border_variant);
        let title = match card.url.clone() {
            Some(url) => Button::new(
                self.element_id(&format!("{path}-title")),
                card.title.clone(),
            )
            .style(ButtonStyle::Transparent)
            .label_size(LabelSize::Small)
            .on_click(self.handler(ModEvent::OpenUrl(url)))
            .into_any_element(),
            None => Label::new(card.title.clone())
                .size(LabelSize::Small)
                .weight(FontWeight::SEMIBOLD)
                .into_any_element(),
        };
        let toggle_event = ModEvent::ToggleCard {
            key: key.to_string(),
            card_id: card.id.clone(),
        };
        let on_event = self.on_event.clone();
        v_flex()
            .id(self.element_id(&path))
            .w_full()
            .p_2()
            .gap_1()
            .rounded_md()
            .border_1()
            .border_color(colors.border_variant)
            // A style's own accent bar replaces the status strip.
            .when(
                card.style
                    .as_ref()
                    .is_none_or(|style| style.accent.is_none()),
                |this| this.child(div().h(px(2.)).w_full().rounded_sm().bg(accent)),
            )
            .bg(if is_selected {
                colors.element_selected
            } else {
                colors.editor_background
            })
            // The selection color has to stay visible on a styled card.
            .when(!is_selected, |this| paint(this, card.style.as_ref(), cx))
            .child(
                h_flex()
                    .gap_1p5()
                    .min_w_0()
                    .when(selectable, |this| {
                        this.child(
                            Checkbox::new(
                                self.element_id(&format!("{path}-check")),
                                ToggleState::from(is_selected),
                            )
                            .on_click(move |_, window, cx| {
                                if let Some(on_event) = &on_event {
                                    on_event(toggle_event.clone(), window, cx);
                                }
                            }),
                        )
                    })
                    .when_some(icon_for(card.icon.as_deref()), |this, icon| {
                        this.child(Icon::new(icon).size(IconSize::Small).color(Color::Muted))
                    })
                    .child(div().flex_1().min_w_0().child(title))
                    .when_some(card.status.as_ref(), |this, status| {
                        this.child(self.render_card_status(status, card.busy, &path, cx))
                    }),
            )
            .when(!card.pills.is_empty(), |this| {
                this.child(h_flex().gap_1().flex_wrap().children(
                    card.pills.iter().enumerate().map(|(pill_index, pill)| {
                        self.render_pill(
                            pill,
                            &format!("{path}-pill-{pill_index}"),
                            &|text| expand_card_prompt(text, card),
                            cx,
                        )
                    }),
                ))
            })
            .when_some(card.subtitle.clone(), |this, subtitle| {
                this.child(
                    Label::new(subtitle)
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
            })
            .when(card.progress.is_some() || card.busy, |this| {
                this.child(self.render_card_progress(
                    &format!("{path}-progress"),
                    card.progress.unwrap_or(0.0),
                    card.busy,
                    card.status.as_ref().map(|status| status_color(status, cx)),
                    cx,
                ))
            })
            .when_some(card.body.clone(), |this, body| {
                this.child(Label::new(body).size(LabelSize::Small).color(Color::Muted))
            })
            .when(!card.fields.is_empty(), |this| {
                this.child(h_flex().gap_x_3().gap_y_0p5().flex_wrap().children(
                    card.fields.iter().enumerate().map(|(index, field)| {
                        self.render_field(field, &format!("{path}-field-{index}"))
                    }),
                ))
            })
            .when(!card.items.is_empty(), |this| {
                let mut items = card.items.clone();
                expand_item_actions(&mut items, &|text| expand_card_prompt(text, card));
                this.children(self.render_items(&items, &format!("{path}-items"), cx))
            })
            .when(!card.actions.is_empty(), |this| {
                this.child(h_flex().gap_1().flex_wrap().children(
                    card.actions.iter().enumerate().map(|(index, action)| {
                        self.render_action(action, &format!("{path}-action-{index}"), &|text| {
                            expand_card_prompt(text, card)
                        })
                    }),
                ))
            })
            .into_any_element()
    }
}

impl RenderOnce for SlotView {
    fn render(mut self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        self.prepare_form(window, cx);
        let heading = self.show_header.then(|| self.render_heading()).flatten();
        let items = self.render_items(&self.content.items, "item", cx);
        let actions = self.render_actions(&self.content.actions, "slot");
        let ask = self.render_ask(cx);
        let colors = cx.theme().colors();

        match self.slot {
            SlotName::Band => h_flex()
                .id(self.element_id("band"))
                .w_full()
                .min_w_0()
                .gap_2()
                .flex_wrap()
                .when(!self.content.plain, |this| {
                    this.px_2()
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(colors.border_variant)
                        .bg(colors.elevated_surface_background)
                })
                .tooltip(Tooltip::text(self.mod_name))
                .children(heading)
                .children(items)
                .children(actions)
                .children(ask)
                .into_any_element(),
            SlotName::Panel => v_flex()
                .id(self.element_id("panel"))
                .w_full()
                .gap_2()
                .when(heading.is_some() || actions.is_some(), |this| {
                    this.child(v_flex().gap_1().children(heading).children(actions))
                })
                .children(items)
                .children(ask)
                .into_any_element(),
        }
    }
}

fn step_look(state: StepState) -> (IconName, Tone) {
    match state {
        StepState::Pending => (IconName::Circle, Tone::Muted),
        StepState::Current => (IconName::ArrowRight, Tone::Accent),
        StepState::Done => (IconName::Check, Tone::Success),
        StepState::Error => (IconName::XCircle, Tone::Error),
        StepState::Skipped => (IconName::Dash, Tone::Muted),
    }
}

/// Cards in groups, in the order each group first appears; cards without a group come first.
fn card_groups(cards: &[Card]) -> Vec<(Option<&str>, Vec<&Card>)> {
    let mut groups: Vec<(Option<&str>, Vec<&Card>)> = Vec::new();
    for card in cards {
        let group = card.group.as_deref();
        match groups.iter_mut().find(|(name, _)| *name == group) {
            Some((_, members)) => members.push(card),
            None => groups.push((group, vec![card])),
        }
    }
    groups.sort_by_key(|(group, _)| group.is_some());
    groups
}

/// How many questions in `content` the user hasn't answered yet, in the agent's content or in
/// this conversation.
pub fn pending_questions(
    content: &SlotContent,
    state: &ModUiState,
    mod_id: &str,
    slot: SlotName,
) -> usize {
    let slot_key = slot_view_key(mod_id, slot);
    let mut pending = 0;
    collect_form_items(&content.items, &mut |item| {
        if let SlotItem::Question(question) = item
            && question.answer.is_none()
            && state
                .answer(&question_key(&slot_key, &question.id))
                .is_none()
        {
            pending += 1;
        }
    });
    pending
}

/// The key a host gives the [`SlotView`] of a mod's slot.
pub fn slot_view_key(mod_id: &str, slot: SlotName) -> String {
    format!("mod:{mod_id}:{}", slot.label())
}

/// What a slot says needs the user: its `attention`, or its unanswered questions.
pub fn slot_attention(
    content: &SlotContent,
    state: &ModUiState,
    mod_id: &str,
    slot: SlotName,
) -> Option<String> {
    if let Some(attention) = &content.attention {
        return Some(attention.clone());
    }
    match pending_questions(content, state, mod_id, slot) {
        0 => None,
        1 => Some("1 question".to_string()),
        count => Some(format!("{count} questions")),
    }
}

fn render_option(label: &str, detail: Option<&str>, is_picked: bool) -> AnyElement {
    h_flex()
        .w_full()
        .min_w(px(180.))
        .gap_1p5()
        .child(div().w(px(14.)).when(is_picked, |this| {
            this.child(
                Icon::new(IconName::Check)
                    .size(IconSize::Small)
                    .color(Color::Accent),
            )
        }))
        .child(Label::new(label.to_string()))
        .when_some(detail, |this, detail| {
            this.child(div().flex_1()).child(
                Label::new(detail.to_string())
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
        })
        .into_any_element()
}

fn render_menu_action(action: &Action, enabled: bool) -> AnyElement {
    let color = if !enabled {
        Color::Disabled
    } else if action.style == ActionStyle::Primary {
        Color::Accent
    } else if action.style == ActionStyle::Danger {
        Color::Error
    } else {
        Color::Default
    };
    h_flex()
        .w_full()
        .min_w(px(180.))
        .gap_1p5()
        .child(
            div()
                .w(px(14.))
                .when_some(icon_for(action.icon.as_deref()), |this, icon| {
                    this.child(Icon::new(icon).size(IconSize::Small).color(color))
                }),
        )
        .child(Label::new(action.label.clone()).color(color))
        .into_any_element()
}

#[derive(Clone, Copy)]
struct ListParts<'a> {
    title: Option<&'a str>,
    selectable: bool,
    actions: &'a [Action],
    rows: &'a [ListRow],
    empty_text: Option<&'a str>,
    dividers: bool,
    gap: Option<Space>,
}

/// Calls `visit` on every item, including those inside groups and tabs.
fn collect_form_items(items: &[SlotItem], visit: &mut dyn FnMut(&SlotItem)) {
    for item in items {
        visit(item);
        match item {
            SlotItem::Group { items, .. } => collect_form_items(items, visit),
            SlotItem::Box(data) => collect_form_items(&data.items, visit),
            SlotItem::Tabs { tabs, .. } => {
                for tab in tabs {
                    collect_form_items(&tab.items, visit);
                }
            }
            _ => {}
        }
    }
}

/// A question the user confirms in a dialog before an action runs.
#[derive(Clone)]
struct Confirmation {
    question: String,
    detail: Option<String>,
    confirm_label: String,
}

impl Confirmation {
    fn new(label: &str, question: &Option<String>, detail: &Option<String>) -> Option<Self> {
        Some(Self {
            question: question.clone()?,
            detail: detail.clone(),
            confirm_label: label.to_string(),
        })
    }

    fn ask(&self, event: ModEvent, on_event: OnEvent, window: &mut Window, cx: &mut App) {
        let answer = window.prompt(
            gpui::PromptLevel::Info,
            &self.question,
            self.detail.as_deref(),
            &[self.confirm_label.as_str(), "Cancel"],
            cx,
        );
        window
            .spawn(cx, async move |cx| {
                if answer.await == Ok(0) {
                    cx.update(|window, cx| on_event(event, window, cx)).ok();
                }
            })
            .detach();
    }
}

/// What happens between a click on an action and the action running.
#[derive(Clone, Default)]
enum FirstStep {
    #[default]
    None,
    Confirm(Confirmation),
    Ask {
        ask: AskData,
        action_label: String,
    },
}

impl FirstStep {
    fn new(
        label: &str,
        confirm: &Option<String>,
        confirm_detail: &Option<String>,
        ask: &Option<AskData>,
    ) -> Self {
        if let Some(ask) = ask {
            return Self::Ask {
                ask: ask.clone(),
                action_label: label.to_string(),
            };
        }
        Confirmation::new(label, confirm, confirm_detail).map_or(Self::None, Self::Confirm)
    }

    fn for_action(action: &Action) -> Self {
        Self::new(
            &action.label,
            &action.confirm,
            &action.confirm_detail,
            &action.ask,
        )
    }

    fn for_entry(entry: &MenuEntry) -> Self {
        Self::new(
            &entry.label,
            &entry.confirm,
            &entry.confirm_detail,
            &entry.ask,
        )
    }

    fn run(
        &self,
        event: ModEvent,
        on_event: OnEvent,
        form: &FormValues,
        window: &mut Window,
        cx: &mut App,
    ) {
        match self {
            Self::None => on_event(form.fill_event(event, cx), window, cx),
            Self::Confirm(confirmation) => {
                confirmation.ask(form.fill_event(event, cx), on_event, window, cx)
            }
            Self::Ask { ask, action_label } => {
                let Some(inputs) = form.inputs.clone() else {
                    return;
                };
                let event = form.fill_event(event, cx);
                let popover =
                    cx.new(|cx| AskPopover::new(ask, action_label, event, on_event, window, cx));
                inputs.update(cx, |inputs, cx| {
                    inputs.open_ask(form.slot_key.clone(), popover, window, cx)
                });
            }
        }
    }
}

/// Asks for text before an action runs.
struct AskPopover {
    label: Option<SharedString>,
    submit_label: SharedString,
    required: bool,
    field: Entity<InputField>,
    event: ModEvent,
    on_event: OnEvent,
    previous_focus: Option<FocusHandle>,
    _edits: Subscription,
}

impl EventEmitter<DismissEvent> for AskPopover {}

impl Focusable for AskPopover {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.field.focus_handle(cx)
    }
}

impl AskPopover {
    fn new(
        ask: &AskData,
        action_label: &str,
        event: ModEvent,
        on_event: OnEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let field = cx.new(|cx| {
            let field = InputField::new(window, cx, ask.placeholder.as_deref().unwrap_or_default());
            field.editor().set_multiline(Some(12), window, cx);
            if let Some(value) = &ask.value {
                field.set_text(value, window, cx);
            }
            field
        });
        let editor = field.read(cx).editor().clone();
        let this = cx.weak_entity();
        let edits = editor.subscribe(
            Box::new(move |_, _, cx| {
                this.update(cx, |_, cx| cx.notify()).ok();
            }),
            window,
            cx,
        );
        Self {
            label: ask.label.clone().map(Into::into),
            submit_label: ask
                .submit
                .clone()
                .unwrap_or_else(|| action_label.to_string())
                .into(),
            required: ask.required,
            field,
            event,
            on_event,
            previous_focus: None,
            _edits: edits,
        }
    }

    fn take_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.previous_focus = window.focused(cx);
        window.focus(&self.focus_handle(cx), cx);
    }

    fn restore_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.focus_handle(cx).contains_focused(window, cx)
            && let Some(previous_focus) = self.previous_focus.take()
        {
            window.focus(&previous_focus, cx);
        }
    }

    fn can_submit(&self, cx: &App) -> bool {
        !self.required || !self.field.read(cx).is_empty(cx)
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_submit(cx) {
            return;
        }
        let answer = self.field.read(cx).text(cx);
        let event = fill_event_text(self.event.clone(), &|text| {
            expand_answer(text, answer.trim())
        });
        let on_event = self.on_event.clone();
        cx.emit(DismissEvent);
        // The host reads the slot's inputs while it handles the event, so let this update end.
        window.defer(cx, move |window, cx| on_event(event, window, cx));
    }
}

impl Render for AskPopover {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("mod-ask")
            .key_context("ModAsk")
            .occlude()
            .elevation_2(cx)
            .w(rems(24.))
            .p_2()
            .gap_2()
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| this.submit(window, cx)))
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            // A stray click must not lose what the user typed; Escape and Cancel still close it.
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                if this.field.read(cx).is_empty(cx) {
                    cx.emit(DismissEvent);
                }
            }))
            .when_some(self.label.clone(), |this, label| {
                this.child(Label::new(label).size(LabelSize::Small).color(Color::Muted))
            })
            .child(
                div()
                    .debug_selector(|| "mod-ask-field".into())
                    .child(self.field.clone()),
            )
            .child(
                h_flex()
                    .gap_1()
                    .justify_end()
                    .child(
                        Button::new("mod-ask-cancel", "Cancel")
                            .style(ButtonStyle::Subtle)
                            .label_size(LabelSize::Small)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .child(
                        Button::new("mod-ask-submit", self.submit_label.clone())
                            .style(ButtonStyle::Tinted(TintColor::Accent))
                            .label_size(LabelSize::Small)
                            .disabled(!self.can_submit(cx))
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
    }
}

#[derive(Clone, Default)]
struct DropdownEntry {
    kind: MenuEntryKind,
    label: String,
    detail: Option<String>,
    tone: Tone,
    icon: Option<IconName>,
    event: Option<ModEvent>,
    first_step: FirstStep,
}

impl DropdownEntry {
    fn render(&self) -> AnyElement {
        h_flex()
            .w_full()
            .min_w(px(180.))
            .justify_between()
            .gap_4()
            .child(
                h_flex()
                    .gap_1p5()
                    .min_w_0()
                    .when_some(self.icon, |this, icon| {
                        this.child(Icon::new(icon).size(IconSize::Small).color(Color::Muted))
                    })
                    .child(Label::new(self.label.clone())),
            )
            .when_some(self.detail.clone(), |this, detail| {
                this.child(
                    Label::new(detail)
                        .size(LabelSize::Small)
                        .color(match self.tone {
                            Tone::Neutral => Color::Muted,
                            tone => tone_color(tone),
                        }),
                )
            })
            .into_any_element()
    }
}

fn icon_for(name: Option<&str>) -> Option<IconName> {
    name.and_then(|name| parse_icon(name).ok())
}

fn render_text(text: &TextData, cx: &App) -> AnyElement {
    let size = text.size.map(label_size).unwrap_or(match text.style {
        TextStyle::Small => LabelSize::XSmall,
        _ => LabelSize::Small,
    });
    let weight = match text.weight {
        Some(Weight::Normal) | None if text.style != TextStyle::Bold => None,
        Some(Weight::Medium) => Some(FontWeight::MEDIUM),
        Some(Weight::Bold) => Some(FontWeight::BOLD),
        _ => Some(FontWeight::SEMIBOLD),
    };
    Label::new(text.text.clone())
        .size(size)
        .color(custom_or_tone(text.color.as_deref(), text.tone))
        .when_some(weight, |label, weight| label.weight(weight))
        .when(text.italic || text.style == TextStyle::Italic, |label| {
            label.italic()
        })
        .when(text.mono || text.style == TextStyle::Mono, |label| {
            label.buffer_font(cx)
        })
        .when(text.truncate, |label| label.truncate())
        .into_any_element()
}

fn label_size(size: Size) -> LabelSize {
    match size {
        Size::Xs => LabelSize::XSmall,
        Size::Sm => LabelSize::Small,
        Size::Md => LabelSize::Default,
        Size::Lg => LabelSize::Large,
        Size::Xl => LabelSize::Custom(rems(1.375)),
    }
}

fn icon_size(size: Size) -> IconSize {
    match size {
        Size::Xs => IconSize::XSmall,
        Size::Sm => IconSize::Small,
        Size::Md => IconSize::Medium,
        Size::Lg => IconSize::Custom(rems(1.25)),
        Size::Xl => IconSize::Custom(rems(1.75)),
    }
}

impl StyleData {
    fn has_fill(&self) -> bool {
        self.background.is_some() || self.gradient.is_some()
    }
}

/// Paints a style onto an element. The names were checked when the content arrived.
fn paint<E: Styled + ParentElement + FluentBuilder>(
    element: E,
    style: Option<&StyleData>,
    cx: &App,
) -> E {
    let Some(style) = style else {
        return element;
    };
    let corners = style.corners.map(space);
    let gradient = style.gradient.as_ref().and_then(|gradient| {
        let from = gradient_color(&gradient.from, &gradient.to, style.strength, cx)?;
        let to = gradient_color(&gradient.to, &gradient.from, style.strength, cx)?;
        Some(linear_gradient(
            gradient.angle.unwrap_or(90.),
            linear_color_stop(from, 0.),
            linear_color_stop(to, 1.),
        ))
    });
    let background = style
        .background
        .as_deref()
        .and_then(|name| fill_color(name, style.strength, cx));
    let accent = style
        .accent
        .as_deref()
        .and_then(|name| solid_color(name, cx));
    let glow = style.glow.as_deref().and_then(|name| solid_color(name, cx));
    let mut shadows = Vec::new();
    if style.shadow {
        shadows.push(
            gpui::BoxShadow::new(px(0.), px(2.), gpui::black().opacity(0.25)).blur_radius(px(6.)),
        );
    }
    if let Some(glow) = glow {
        shadows.push(gpui::BoxShadow::new(px(0.), px(0.), glow.opacity(0.35)).blur_radius(px(10.)));
    }
    element
        .when_some(background, |this, color| this.bg(color))
        .when_some(gradient, |this, gradient| this.bg(gradient))
        .when_some(
            style
                .border
                .as_ref()
                .and_then(|border| border_color(border, cx)),
            |this, color| this.border_1().border_color(color),
        )
        .when_some(style.padding, |this, padding| this.p(space(padding)))
        .when_some(corners, |this, corners| this.rounded(corners))
        .when(!shadows.is_empty(), |this| this.shadow(shadows))
        .when_some(accent, |this, color| {
            this.relative().child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(px(3.))
                    .rounded_l(corners.unwrap_or_default())
                    .bg(color),
            )
        })
}

/// A tinted element keeps its colors on hover and only fades a little.
fn hover_style(
    style: gpui::StyleRefinement,
    is_tinted: bool,
    hover: Hsla,
) -> gpui::StyleRefinement {
    if is_tinted {
        style.opacity(0.8)
    } else {
        style.bg(hover)
    }
}

const DEFAULT_FILL_STRENGTH: f32 = 0.14;

fn fill_color(name: &str, strength: Option<f32>, cx: &App) -> Option<Hsla> {
    let colors = cx.theme().colors();
    Some(match (parse_fill(name).ok()?, strength) {
        (Fill::Surface, _) => colors.surface_background,
        (Fill::Elevated, _) => colors.elevated_surface_background,
        (Fill::Editor, _) => colors.editor_background,
        (Fill::Tone(tone), None) => tone_background(tone, cx).unwrap_or(colors.element_background),
        (Fill::Tone(tone), Some(strength)) => tone_foreground(tone, cx)
            .unwrap_or(colors.text_muted)
            .opacity(strength),
        (Fill::Color(color), strength) => color.opacity(strength.unwrap_or(DEFAULT_FILL_STRENGTH)),
    })
}

/// A gradient's end. `transparent` takes the other end's hue, so the blend doesn't turn gray.
fn gradient_color(name: &str, other: &str, strength: Option<f32>, cx: &App) -> Option<Hsla> {
    if name.trim() != TRANSPARENT {
        return fill_color(name, strength, cx);
    }
    if other.trim() == TRANSPARENT {
        return Some(gpui::transparent_black());
    }
    Some(fill_color(other, strength, cx)?.opacity(0.))
}

fn solid_color(name: &str, cx: &App) -> Option<Hsla> {
    match parse_fill(name).ok()? {
        Fill::Tone(tone) => Some(tone_foreground(tone, cx).unwrap_or(cx.theme().colors().border)),
        Fill::Color(color) => Some(color),
        Fill::Surface | Fill::Elevated | Fill::Editor => Some(cx.theme().colors().border),
    }
}

fn border_color(border: &BorderSpec, cx: &App) -> Option<Hsla> {
    let colors = cx.theme().colors();
    match border {
        BorderSpec::Theme(false) => None,
        BorderSpec::Theme(true) => Some(colors.border_variant),
        BorderSpec::Colored(name) => Some(match parse_fill(name).ok()? {
            Fill::Tone(tone) => tone_foreground(tone, cx)
                .map(|color| color.opacity(0.6))
                .unwrap_or(colors.border),
            Fill::Color(color) => color.opacity(0.6),
            Fill::Surface | Fill::Elevated | Fill::Editor => colors.border,
        }),
    }
}

fn space(space: Space) -> gpui::Pixels {
    px(match space {
        Space::None => 0.,
        Space::Xs => 2.,
        Space::Sm => 4.,
        Space::Md => 8.,
        Space::Lg => 12.,
        Space::Xl => 16.,
    })
}

/// A named or hex color when one is given, else the tone's. Colors were checked when the
/// content arrived.
fn custom_or_tone(color: Option<&str>, tone: Tone) -> Color {
    match color.and_then(|color| parse_color(color).ok()) {
        Some(color) => Color::Custom(color),
        None => tone_color(tone),
    }
}

/// Pills longer than this get a tooltip, because a narrow row can truncate them.
const PILL_TOOLTIP_CHARS: usize = 24;

fn render_pill(pill: &PillData, cx: &App) -> AnyElement {
    let chip = Chip::new(pill.label.clone())
        .label_size(LabelSize::XSmall)
        .truncate()
        .when(pill.label.chars().count() > PILL_TOOLTIP_CHARS, |chip| {
            chip.tooltip(Tooltip::text(pill.label.clone()))
        })
        .when_some(icon_for(pill.icon.as_deref()), |chip, icon| chip.icon(icon));
    // The color was checked when the content arrived, so a parse failure can't happen here.
    match pill
        .color
        .as_deref()
        .and_then(|color| parse_color(color).ok())
    {
        Some(color) => chip
            .label_color(Color::Custom(color))
            .icon_color(Color::Custom(color))
            .bg_color(color.opacity(0.16))
            .border_color(color.opacity(0.35)),
        None => chip
            .label_color(tone_color(pill.tone))
            .when_some(tone_background(pill.tone, cx), |chip, background| {
                chip.bg_color(background)
            }),
    }
    .into_any_element()
}

/// Below this much progress a sheen over the fill is too small to see, so a busy card's bar
/// sweeps a segment across the whole track instead.
const MIN_SHEEN_PROGRESS: f32 = 0.08;
const BUSY_SEGMENT_WIDTH: f32 = 0.35;
const SHEEN_WIDTH: f32 = 0.45;
/// Each animation frame draws the whole slot again, so busy animations don't need the full frame
/// rate to look smooth at this size.
const BUSY_ANIMATION_FPS: f32 = 30.;

fn busy_animation(duration: Duration) -> Animation {
    Animation::new(duration)
        .repeat()
        .with_max_fps(BUSY_ANIMATION_FPS)
        .with_easing(ease_in_out)
}

/// A horizontal band that fades from transparent to `color` in its middle and back.
fn gradient_streak(color: Hsla, transparent: Hsla) -> gpui::Div {
    h_flex()
        .child(div().h_full().w(relative(0.5)).bg(linear_gradient(
            90.,
            linear_color_stop(transparent, 0.),
            linear_color_stop(color, 1.),
        )))
        .child(div().h_full().w(relative(0.5)).bg(linear_gradient(
            90.,
            linear_color_stop(color, 0.),
            linear_color_stop(transparent, 1.),
        )))
}

fn status_color(status: &CardStatus, cx: &App) -> Hsla {
    // The color was checked when the content arrived, so a parse failure can't happen here.
    status
        .color
        .as_deref()
        .and_then(|color| parse_color(color).ok())
        .unwrap_or_else(|| tone_color(status.tone).color(cx))
}

fn render_status(status: &CardStatus, cx: &App) -> AnyElement {
    render_pill(
        &PillData {
            label: status.label.clone(),
            tone: status.tone,
            color: status.color.clone(),
            ..PillData::default()
        },
        cx,
    )
}

fn tone_color(tone: Tone) -> Color {
    match tone {
        Tone::Neutral => Color::Default,
        Tone::Muted => Color::Muted,
        Tone::Accent => Color::Accent,
        Tone::Success => Color::Success,
        Tone::Warning => Color::Warning,
        Tone::Error => Color::Error,
    }
}

fn tone_background(tone: Tone, cx: &App) -> Option<Hsla> {
    let status = cx.theme().status();
    match tone {
        Tone::Neutral | Tone::Muted => None,
        Tone::Accent => Some(status.info_background),
        Tone::Success => Some(status.success_background),
        Tone::Warning => Some(status.warning_background),
        Tone::Error => Some(status.error_background),
    }
}

fn tone_foreground(tone: Tone, cx: &App) -> Option<Hsla> {
    let status = cx.theme().status();
    match tone {
        Tone::Neutral | Tone::Muted => None,
        Tone::Accent => Some(status.info),
        Tone::Success => Some(status.success),
        Tone::Warning => Some(status.warning),
        Tone::Error => Some(status.error),
    }
}

fn mock(value: serde_json::Value) -> SlotContent {
    match serde_json::from_value(value) {
        Ok(content) => content,
        Err(error) => {
            log::error!("invalid mock slot content: {error}");
            SlotContent::default()
        }
    }
}

/// A band for an issue from an issue tracker.
pub fn mock_issue() -> SlotContent {
    mock(serde_json::json!({
        "title": "PRJ-482 Retry failed exports",
        "url": "https://example.com/issues/PRJ-482",
        "icon": "debug",
        "items": [
            {"type": "pill", "label": "In Progress", "tone": "warning"},
            {"type": "field", "label": "Owner", "value": "Ana Ribeiro"},
            {"type": "field", "label": "Spec", "value": "Export retries",
             "url": "https://example.com/specs/export-retries"}
        ]
    }))
}

/// A band for a code review.
pub fn mock_code_review() -> SlotContent {
    mock(serde_json::json!({
        "title": "Review: export retries",
        "url": "https://example.com/reviews/1042",
        "icon": "check",
        "items": [
            {"type": "pill", "label": "Done", "tone": "success"},
            {"type": "field", "label": "Result", "value": "Changes requested", "tone": "warning"}
        ]
    }))
}

/// The user's work: tabs that switch between issues and reviews, each a list, plus a menu of
/// shortcuts.
pub fn mock_work_items() -> SlotContent {
    mock(serde_json::json!({
        "title": "My work",
        "icon": "list_todo",
        "items": [
            {"type": "tabs", "id": "work", "tabs": [
                {"label": "Issues", "badge": "3", "items": [
                    {"type": "list", "title": "Assigned to me", "rows": [
                        {"id": "PRJ-482", "title": "PRJ-482 Retry failed exports",
                         "pills": [{"label": "In Progress", "tone": "warning"}],
                         "url": "https://example.com/issues/PRJ-482"},
                        {"id": "PRJ-490", "title": "PRJ-490 Batch dropdown stays stale",
                         "pills": [{"label": "To Do", "tone": "accent"}],
                         "prompt": "Pick up {{row.id}}: read it and plan the fix.",
                         "actions": [{"label": "Start", "style": "subtle",
                                      "prompt": "Start working on {{row.id}}."}]},
                        {"id": "PRJ-501", "title": "PRJ-501 Slow import preview",
                         "pills": [{"label": "Testing", "tone": "success"}],
                         "url": "https://example.com/issues/PRJ-501"}
                    ]}
                ]},
                {"label": "Reviews", "badge": "2", "items": [
                    {"type": "list", "title": "Waiting on me", "rows": [
                        {"id": "R-38", "title": "R-38 Export retries",
                         "pills": [{"label": "Unresolved", "tone": "error"}],
                         "menu": [
                             {"label": "Open in browser", "icon": "arrow_up_right",
                              "url": "https://example.com/reviews/38"},
                             {"label": "Work on this", "icon": "sparkle",
                              "prompt": "Let's work on {{row.id}}."},
                             {"kind": "separator"},
                             {"label": "Resolve", "icon": "check", "command": "resolve",
                              "input": "{{row.id}}"}
                         ]},
                        {"id": "R-41", "title": "R-41 Import map cleanup",
                         "pills": [{"label": "Resolved", "tone": "success"}],
                         "url": "https://example.com/reviews/41"}
                    ]}
                ]}
            ]},
            {"type": "menu", "label": "Shortcuts", "icon": "sparkle", "entries": [
                {"kind": "header", "label": "Ask the agent"},
                {"label": "Refresh my work", "prompt": "Refresh my work items."},
                {"label": "Plan my day", "detail": "5 items",
                 "prompt": "Plan my day from my open work items."},
                {"kind": "separator"},
                {"label": "Open the board", "url": "https://example.com/board"}
            ]}
        ]
    }))
}

/// Cards that subagents update while they each work on one review.
pub fn mock_review_board() -> SlotContent {
    mock(serde_json::json!({
        "title": "Reviews in progress",
        "subtitle": "4 reviews, 3 subagents",
        "icon": "sparkle",
        "actions": [
            {"label": "Refresh", "icon": "rotate_cw", "style": "subtle",
             "prompt": "Refresh every review card."}
        ],
        "items": [
            {"type": "group", "layout": "row", "items": [
                {"type": "stat", "label": "Done", "value": "1", "tone": "success"},
                {"type": "stat", "label": "Running", "value": "2", "tone": "accent"},
                {"type": "stat", "label": "Blocked", "value": "1", "tone": "error"}
            ]},
            {"type": "cards", "id": "reviews", "title": "Reviews", "selectable": true,
             "actions": [
                {"label": "Approve selected", "style": "primary",
                 "prompt": "Approve these reviews:\n{{selected}}"},
                {"label": "Summarize all",
                 "prompt": "Summarize the findings of all {{count}} reviews:\n{{cards}}"}
             ],
             "cards": [
                {"id": "r-38", "title": "R-38 Export retries",
                 "url": "https://example.com/reviews/38",
                 "status": {"label": "Done", "tone": "success"}, "progress": 1.0,
                 "body": "No blocking issues. Two naming suggestions.",
                 "fields": [{"label": "Findings", "value": "2"},
                            {"label": "Agent", "value": "reviewer-1"}],
                 "actions": [{"label": "Show findings",
                              "prompt": "Show the findings for {{card.title}}."}]},
                {"id": "r-41", "title": "R-41 Import map cleanup",
                 "status": {"label": "Running", "tone": "accent"}, "progress": 0.6, "busy": true,
                 "body": "Reading the migration tests.",
                 "fields": [{"label": "Agent", "value": "reviewer-2"}]},
                {"id": "r-44", "title": "R-44 Batch dropdown", "group": "Imports",
                 "pills": [{"label": "shares ImportMap.cs", "tone": "warning"}],
                 "status": {"label": "Running", "tone": "accent"}, "progress": 0.0, "busy": true,
                 "fields": [{"label": "Agent", "value": "reviewer-3"}]},
                {"id": "r-45", "title": "R-45 Slow preview",
                 "status": {"label": "Blocked", "tone": "error"},
                 "body": "Needs access to the staging database.",
                 "actions": [{"label": "Retry", "style": "danger",
                              "prompt": "Retry the review of {{card.id}}."}]}
             ]}
        ]
    }))
}

/// A run that needs the user: a question, a selectable list and a small form.
pub fn mock_decision_inbox() -> SlotContent {
    mock(serde_json::json!({
        "title": "Run: commission reviews",
        "icon": "sparkle",
        "attention": "1 question",
        "items": [
            {"type": "steps", "steps": [
                {"label": "Pick", "state": "done"},
                {"label": "Analyze", "state": "done"},
                {"label": "Decide", "state": "current"},
                {"label": "Fix"},
                {"label": "Commit"}
            ]},
            {"type": "question", "id": "kr714-1", "title": "KR-714 #1 · My Commissions sort",
             "text": "Top table sorts by Commission; the reviewer reads the spec as GP. Admin's first level also sorts by Commission.",
             "options": [
                {"label": "Won't fix", "recommended": true},
                {"label": "Fix: sort by GP"}
             ]},
            {"type": "list", "id": "reviews", "title": "Karen reviews", "selectable": true,
             "actions": [
                {"label": "Address selected", "style": "primary",
                 "prompt": "Address these reviews:\n{{selected}}"}
             ],
             "rows": [
                {"id": "KR-715", "title": "KR-715", "subtitle": "NMO-2825 · 4 items",
                 "pills": [{"label": "Medium", "tone": "error"}]},
                {"id": "KR-714", "title": "KR-714", "subtitle": "NMO-2826 · 2 items",
                 "pills": [{"label": "Low", "tone": "muted"}]}
             ]},
            {"type": "input", "id": "msg_2825", "label": "NMO-2825 commit message",
             "value": "kr: collapse single-bracket tiered rules"},
            {"type": "select", "id": "after", "options": [
                {"value": "push", "label": "Commit and push"},
                {"value": "commit", "label": "Commit only"}
             ], "selected": ["push"]},
            {"type": "button", "label": "Approve", "style": "primary",
             "prompt": "Approve: {{input.after}} with \"{{input.msg_2825}}\"."}
        ]
    }))
}

/// A panel laid out entirely with boxes, text, icons and spacers.
pub fn mock_layout() -> SlotContent {
    mock(serde_json::json!({
        "plain": true,
        "items": [
            {"type": "box", "padding": "md", "gap": "md", "items": [
                {"type": "box", "direction": "row", "gap": "sm", "items": [
                    {"type": "icon", "name": "sparkle", "tone": "accent"},
                    {"type": "text", "text": "Run: commissions", "weight": "semibold", "size": "md"},
                    {"type": "spacer"},
                    {"type": "pill", "label": "Fixing", "tone": "accent"}
                ]},
                {"type": "box", "id": "kr-715", "direction": "row", "padding": "sm", "gap": "md",
                 "border": true, "rounded": true, "background": "editor",
                 "action": {"label": "Open KR-715", "url": "https://example.com/reviews/715"},
                 "items": [
                    {"type": "text", "text": "KR-715", "mono": true},
                    {"type": "box", "grow": true, "gap": "none", "items": [
                        {"type": "text", "text": "MyCommissionPlans.vue, TmlyApi.ts", "truncate": true},
                        {"type": "text", "text": "2 of 4 fixed", "size": "xs", "tone": "muted"}
                    ]},
                    {"type": "pill", "label": "fixing", "tone": "accent"}
                ]},
                {"type": "box", "id": "kr-716", "direction": "row", "padding": "sm", "gap": "md",
                 "border": "warning", "rounded": true, "background": "warning",
                 "items": [
                    {"type": "text", "text": "KR-716", "mono": true},
                    {"type": "text", "text": "waits: shares Ledger.cs", "grow": true, "tone": "warning"},
                    {"type": "spacer"},
                    {"type": "pill", "label": "queued", "tone": "warning"}
                ]},
                {"type": "box", "direction": "row", "justify": "end", "gap": "sm", "items": [
                    {"type": "button", "label": "View diff", "diff": true},
                    {"type": "button", "label": "Commit and push", "style": "primary",
                     "prompt": "Commit and push the run.", "confirm": "Commit and push the run?"}
                ]}
            ]}
        ]
    }))
}

/// A panel that uses most kinds of item, for previews and docs.
pub fn mock_release_checklist() -> SlotContent {
    mock(serde_json::json!({
        "title": "Release 0.4",
        "icon": "book",
        "items": [
            {"type": "progress", "value": 0.6, "label": "3 of 5 done"},
            {"type": "checklist", "title": "Steps", "items": [
                {"label": "Bump versions", "done": true},
                {"label": "Run the release tests", "done": true},
                {"label": "Write the changelog", "detail": "Two PRs are missing notes"},
                {"label": "Tag the release"}
            ]},
            {"type": "group", "id": "checks", "title": "Checks", "collapsible": true, "items": [
                {"type": "field", "label": "CI", "value": "Passing", "tone": "success"},
                {"type": "field", "label": "Changelog", "value": "Missing", "tone": "error"}
            ]},
            {"type": "table", "title": "Builds", "columns": ["Target", "Status", "Time"], "rows": [
                ["Linux", "Passed", "12m"],
                ["macOS", "Passed", "15m"],
                ["Windows", "Running", "8m"]
            ]},
            {"type": "divider"},
            {"type": "text", "text": "Two reviews are still open.", "tone": "muted"},
            {"type": "link", "label": "Milestone", "url": "https://example.com/milestone"},
            {"type": "button", "label": "Write the changelog", "style": "primary",
             "prompt": "Write the changelog for release 0.4."}
        ]
    }))
}

#[derive(RegisterComponent)]
pub struct ModSlotPreview;

impl Component for ModSlotPreview {
    fn scope() -> ComponentScope {
        ComponentScope::Agent
    }

    fn name() -> &'static str {
        "Mod Slot"
    }

    fn description() -> &'static str {
        "Content that agent mods put around a conversation: a band above the message box and \
         pages in the side panel. Buttons and menus are illustrative in these previews."
    }

    fn preview(_window: &mut Window, _cx: &mut App) -> AnyElement {
        let view = |key: &str, name: &str, slot: SlotName, content: SlotContent| {
            SlotView::new(key.to_string(), name.to_string(), slot, content)
                .on_event(|_, _, _| {})
                .into_any_element()
        };
        v_flex()
            .gap_6()
            .child(example_group_with_title(
                "Band",
                vec![
                    single_example(
                        "Issue",
                        view(
                            "preview-issue",
                            "Issue Tracker",
                            SlotName::Band,
                            mock_issue(),
                        ),
                    )
                    .width(px(640.)),
                    single_example(
                        "Code review",
                        view(
                            "preview-review",
                            "Issue Tracker",
                            SlotName::Band,
                            mock_code_review(),
                        ),
                    )
                    .width(px(640.)),
                    single_example(
                        "Tabs, lists and a menu",
                        view(
                            "preview-work-band",
                            "My Work",
                            SlotName::Band,
                            mock_work_items(),
                        ),
                    )
                    .width(px(640.)),
                    single_example(
                        "Cards",
                        view(
                            "preview-board-band",
                            "Review Board",
                            SlotName::Band,
                            mock_review_board(),
                        ),
                    )
                    .width(px(640.)),
                ],
            ))
            .child(example_group_with_title(
                "Side panel",
                vec![
                    single_example(
                        "Cards updated by subagents",
                        view(
                            "preview-board",
                            "Review Board",
                            SlotName::Panel,
                            mock_review_board(),
                        ),
                    )
                    .width(px(340.)),
                    single_example(
                        "Tabs and lists",
                        view(
                            "preview-work",
                            "My Work",
                            SlotName::Panel,
                            mock_work_items(),
                        ),
                    )
                    .width(px(340.)),
                    single_example(
                        "Laid out with boxes",
                        view(
                            "preview-layout",
                            "Review Run",
                            SlotName::Panel,
                            mock_layout(),
                        ),
                    )
                    .width(px(340.)),
                    single_example(
                        "Questions, selectable lists and forms",
                        view(
                            "preview-inbox",
                            "Review Run",
                            SlotName::Panel,
                            mock_decision_inbox(),
                        ),
                    )
                    .width(px(340.)),
                    single_example(
                        "Most item types",
                        view(
                            "preview-release",
                            "Release",
                            SlotName::Panel,
                            mock_release_checklist(),
                        ),
                    )
                    .width(px(340.)),
                ],
            ))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_cards_in_order_of_first_appearance() {
        let card = |id: &str, group: Option<&str>| Card {
            id: id.into(),
            group: group.map(str::to_string),
            ..Card::default()
        };
        let cards = [
            card("a", Some("Commissions")),
            card("b", None),
            card("c", Some("Import")),
            card("d", Some("Commissions")),
        ];
        let groups = card_groups(&cards)
            .into_iter()
            .map(|(group, cards)| {
                (
                    group,
                    cards
                        .iter()
                        .map(|card| card.id.as_str())
                        .collect::<Vec<_>>(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            groups,
            [
                (None, vec!["b"]),
                (Some("Commissions"), vec!["a", "d"]),
                (Some("Import"), vec!["c"]),
            ]
        );
    }
}

fn no_placeholders(text: &str) -> String {
    text.to_string()
}

fn build_context_menu(
    entries: Rc<Vec<DropdownEntry>>,
    on_event: Option<OnEvent>,
    form: FormValues,
    window: &mut Window,
    cx: &mut App,
) -> gpui::Entity<ContextMenu> {
    ContextMenu::build(window, cx, move |mut menu, _, _| {
        for entry in entries.iter() {
            menu = match entry.kind {
                MenuEntryKind::Header => menu.header(entry.label.clone()),
                MenuEntryKind::Separator => menu.separator(),
                MenuEntryKind::Entry => {
                    let render_entry = entry.clone();
                    let event = entry.event.clone();
                    let first_step = entry.first_step.clone();
                    let on_event = on_event.clone();
                    let form = form.clone();
                    menu.item(ContextMenuItem::custom_entry(
                        move |_, _| render_entry.render(),
                        move |window, cx| {
                            let (Some(on_event), Some(event)) = (&on_event, &event) else {
                                return;
                            };
                            first_step.run(event.clone(), on_event.clone(), &form, window, cx);
                        },
                        None,
                    ))
                }
            };
        }
        menu
    })
}
