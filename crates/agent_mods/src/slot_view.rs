use crate::{
    Action, ActionStyle, Card, CardStatus, CardsBlock, ChecklistItem, FieldData, Layout, ListRow,
    MenuEntry, MenuEntryKind, PillData, SlotContent, SlotItem, SlotName, Tab, TextStyle, Tone,
    cards_progress, expand_card_prompt, expand_cards_prompt, expand_row_prompt, parse_icon,
};
use collections::{BTreeSet, HashMap};
use component::{Component, ComponentScope, example_group_with_title, single_example};
use gpui::{AnyElement, App, ClickEvent, ElementId, FontWeight, Hsla, SharedString, Window, px};
use std::rc::Rc;
use ui::{
    Button, ButtonLike, ButtonStyle, Checkbox, Chip, Color, ContextMenu, ContextMenuItem,
    Disclosure, Divider, Icon, IconName, IconSize, Label, LabelSize, PopoverMenu, ProgressBar,
    TintColor, ToggleState, Tooltip, prelude::*,
};

/// Something the user did in a slot. Graft handles `Prompt` and `OpenUrl`; the rest only change
/// how the slot looks, and go to [`ModUiState::apply`].
#[derive(Clone, Debug, PartialEq)]
pub enum ModEvent {
    Prompt(String),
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
}

/// How the user has arranged a conversation's slots: selected tabs, folded groups, ticked cards,
/// and the side panel. Keys come from the mod, the slot and the item's id or position, so they
/// survive the agent updating the content.
#[derive(Clone, Debug, Default)]
pub struct ModUiState {
    selected_tabs: HashMap<String, usize>,
    collapsed: HashMap<String, bool>,
    selected_cards: HashMap<String, BTreeSet<String>>,
    pub panel_collapsed: bool,
    pub panel_mod: Option<String>,
}

impl ModUiState {
    pub fn apply(&mut self, event: &ModEvent) {
        match event {
            ModEvent::Prompt(_) | ModEvent::OpenUrl(_) | ModEvent::RunCommand { .. } => {}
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
        }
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
        }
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
        move |_, window, cx| {
            if let Some(on_event) = &on_event {
                on_event(event.clone(), window, cx);
            }
        }
    }

    fn target_event(prompt: Option<String>, url: Option<String>) -> Option<ModEvent> {
        match (url, prompt) {
            (Some(url), _) => Some(ModEvent::OpenUrl(url)),
            (None, Some(prompt)) => Some(ModEvent::Prompt(prompt)),
            (None, None) => None,
        }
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
        let event = Self::command_event(action.command.as_ref(), action.input.as_ref(), expand)
            .or_else(|| {
                Self::target_event(
                    action.prompt.as_deref().map(|prompt| expand(prompt)),
                    action.url.clone(),
                )
            });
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
            .when_some(event, |button, event| button.on_click(self.handler(event)))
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

    fn render_items(&self, items: &[SlotItem], path: &str, cx: &App) -> Vec<AnyElement> {
        items
            .iter()
            .enumerate()
            .map(|(index, item)| self.render_item(item, &format!("{path}.{index}"), cx))
            .collect()
    }

    fn render_item(&self, item: &SlotItem, path: &str, cx: &App) -> AnyElement {
        match item {
            SlotItem::Text { text, tone, style } => render_text(text, *tone, *style, cx),
            SlotItem::Heading { text } => Label::new(text.clone())
                .size(if self.is_band() {
                    LabelSize::Small
                } else {
                    LabelSize::Default
                })
                .weight(FontWeight::SEMIBOLD)
                .into_any_element(),
            SlotItem::Field(field) => self.render_field(field, path),
            SlotItem::Pill(pill) => render_pill(pill, cx),
            SlotItem::Stat {
                label,
                value,
                tone,
                detail,
                icon,
            } => self.render_stat(label, value, *tone, detail.as_deref(), icon.as_deref(), cx),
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
            SlotItem::Progress { value, label, .. } => {
                self.render_progress(*value, label, path, cx)
            }
            SlotItem::Divider => {
                if self.is_band() {
                    Divider::vertical().into_any_element()
                } else {
                    Divider::horizontal().into_any_element()
                }
            }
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
                title,
                rows,
                empty_text,
            } => self.render_list(title.as_deref(), rows, empty_text.as_deref(), path, cx),
            SlotItem::Table {
                title,
                columns,
                rows,
            } => self.render_table(title.as_deref(), columns, rows, path, cx),
            SlotItem::Checklist { title, items } => {
                self.render_checklist(title.as_deref(), items, path)
            }
            SlotItem::Cards(block) => self.render_cards(block, cx),
        }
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

    fn render_stat(
        &self,
        label: &str,
        value: &str,
        tone: Tone,
        detail: Option<&str>,
        icon: Option<&str>,
        cx: &App,
    ) -> AnyElement {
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
                )
                .into_any_element();
        }
        v_flex()
            .flex_1()
            .min_w(px(72.))
            .p_2()
            .gap_0p5()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().colors().border_variant)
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
            .into_any_element()
    }

    fn render_progress(
        &self,
        value: f32,
        label: &Option<String>,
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
                    .child(ProgressBar::new(self.element_id(path), value, 1.0, cx)),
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
                event: Self::command_event(entry.command.as_ref(), entry.input.as_ref(), expand)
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

    fn render_list(
        &self,
        title: Option<&str>,
        rows: &[ListRow],
        empty_text: Option<&str>,
        path: &str,
        cx: &App,
    ) -> AnyElement {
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
            return self.render_dropdown(path, label, None, entries);
        }

        let hover = cx.theme().colors().element_hover;
        v_flex()
            .gap_0p5()
            .when_some(title, |this, title| {
                this.child(
                    Label::new(title.to_string())
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
            })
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
                        .when_some(icon_for(row.icon.as_deref()), |this, icon| {
                            this.child(Icon::new(icon).size(IconSize::Small).color(Color::Muted))
                        })
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(Label::new(row.title.clone()).size(LabelSize::Small))
                                .when_some(row.subtitle.clone(), |this, subtitle| {
                                    this.child(
                                        Label::new(subtitle)
                                            .size(LabelSize::XSmall)
                                            .color(Color::Muted),
                                    )
                                }),
                        )
                        .children(row.pills.iter().map(|pill| render_pill(pill, cx)))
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
                h_flex()
                    .id(self.element_id(&row_path))
                    .w_full()
                    .gap_1()
                    .child(row_element)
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
            .into_any_element()
    }

    /// A row that opens its menu when clicked.
    fn render_row_menu(&self, row: &ListRow, path: &str, body: Div) -> AnyElement {
        let entries = Rc::new(Self::dropdown_entries(&row.menu, &|text| {
            expand_row_prompt(text, row)
        }));
        let on_event = self.on_event.clone();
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
                            window,
                            cx,
                        ))
                    }),
            )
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
                this.child(ProgressBar::new(
                    self.element_id(&format!("{path}-progress")),
                    progress,
                    1.0,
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
            .children(block.cards.iter().map(|card| {
                self.render_card(
                    card,
                    block.selectable,
                    selected.contains(&card.id),
                    &key,
                    &path,
                    cx,
                )
            }))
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
            .child(div().h(px(2.)).w_full().rounded_sm().bg(accent))
            .bg(if is_selected {
                colors.element_selected
            } else {
                colors.editor_background
            })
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
                        this.child(render_status(status, cx))
                    }),
            )
            .when_some(card.subtitle.clone(), |this, subtitle| {
                this.child(
                    Label::new(subtitle)
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
            })
            .when_some(card.progress, |this, progress| {
                this.child(ProgressBar::new(
                    self.element_id(&format!("{path}-progress")),
                    progress,
                    1.0,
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
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let heading = self.show_header.then(|| self.render_heading()).flatten();
        let items = self.render_items(&self.content.items, "item", cx);
        let actions = self.render_actions(&self.content.actions, "slot");
        let colors = cx.theme().colors();

        match self.slot {
            SlotName::Band => h_flex()
                .id(self.element_id("band"))
                .w_full()
                .min_w_0()
                .px_2()
                .py_1()
                .gap_2()
                .flex_wrap()
                .rounded_md()
                .border_1()
                .border_color(colors.border_variant)
                .bg(colors.elevated_surface_background)
                .tooltip(Tooltip::text(self.mod_name))
                .children(heading)
                .children(items)
                .children(actions)
                .into_any_element(),
            SlotName::Panel => v_flex()
                .id(self.element_id("panel"))
                .w_full()
                .gap_2()
                .when(heading.is_some() || actions.is_some(), |this| {
                    this.child(v_flex().gap_1().children(heading).children(actions))
                })
                .children(items)
                .into_any_element(),
        }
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

fn render_text(text: &str, tone: Tone, style: TextStyle, cx: &App) -> AnyElement {
    let label = Label::new(text.to_string())
        .size(if style == TextStyle::Small {
            LabelSize::XSmall
        } else {
            LabelSize::Small
        })
        .color(tone_color(tone));
    match style {
        TextStyle::Normal | TextStyle::Small => label.into_any_element(),
        TextStyle::Bold => label.weight(FontWeight::SEMIBOLD).into_any_element(),
        TextStyle::Italic => label.italic().into_any_element(),
        TextStyle::Mono => label.buffer_font(cx).into_any_element(),
    }
}

fn render_pill(pill: &PillData, cx: &App) -> AnyElement {
    Chip::new(pill.label.clone())
        .label_size(LabelSize::XSmall)
        .label_color(tone_color(pill.tone))
        .when_some(icon_for(pill.icon.as_deref()), |chip, icon| chip.icon(icon))
        .when_some(tone_background(pill.tone, cx), |chip, background| {
            chip.bg_color(background)
        })
        .into_any_element()
}

fn render_status(status: &CardStatus, cx: &App) -> AnyElement {
    render_pill(
        &PillData {
            label: status.label.clone(),
            tone: status.tone,
            icon: None,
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
                 "status": {"label": "Running", "tone": "accent"}, "progress": 0.6,
                 "body": "Reading the migration tests.",
                 "fields": [{"label": "Agent", "value": "reviewer-2"}]},
                {"id": "r-44", "title": "R-44 Batch dropdown",
                 "status": {"label": "Running", "tone": "accent"}, "progress": 0.2,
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

fn no_placeholders(text: &str) -> String {
    text.to_string()
}

fn build_context_menu(
    entries: Rc<Vec<DropdownEntry>>,
    on_event: Option<OnEvent>,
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
                    let on_event = on_event.clone();
                    menu.item(ContextMenuItem::custom_entry(
                        move |_, _| render_entry.render(),
                        move |window, cx| {
                            if let (Some(on_event), Some(event)) = (&on_event, &event) {
                                on_event(event.clone(), window, cx);
                            }
                        },
                        None,
                    ))
                }
            };
        }
        menu
    })
}
