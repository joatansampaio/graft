use crate::{SlotContent, SlotItem, SlotName, Tone, parse_icon};
use component::{Component, ComponentScope, example_group_with_title, single_example};
use gpui::{AnyElement, App, ElementId, Hsla, SharedString, Window, px};
use std::rc::Rc;
use ui::{
    Button, ButtonStyle, Chip, Color, Divider, Icon, IconName, IconSize, Label, LabelSize,
    ProgressBar, Tooltip, prelude::*,
};

type OnPrompt = Rc<dyn Fn(&str, &mut Window, &mut App)>;

/// Draws the content a mod put in a slot.
#[derive(IntoElement)]
pub struct SlotView {
    id: SharedString,
    mod_name: SharedString,
    slot: SlotName,
    content: SlotContent,
    on_prompt: Option<OnPrompt>,
}

impl SlotView {
    pub fn new(
        id: impl Into<SharedString>,
        mod_name: impl Into<SharedString>,
        slot: SlotName,
        content: SlotContent,
    ) -> Self {
        Self {
            id: id.into(),
            mod_name: mod_name.into(),
            slot,
            content,
            on_prompt: None,
        }
    }

    /// Called when the user clicks a button item, with that button's prompt.
    pub fn on_prompt(mut self, on_prompt: impl Fn(&str, &mut Window, &mut App) + 'static) -> Self {
        self.on_prompt = Some(Rc::new(on_prompt));
        self
    }

    fn element_id(&self, suffix: &str) -> ElementId {
        ElementId::Name(format!("{}-{}", self.id, suffix).into())
    }

    fn render_heading(&self) -> Option<AnyElement> {
        let icon = self
            .content
            .icon
            .as_deref()
            .and_then(|name| parse_icon(name).ok());
        let title = self.content.title.clone()?;
        let heading = match self.content.url.clone() {
            Some(url) => Button::new(self.element_id("title"), title)
                .style(ButtonStyle::Transparent)
                .label_size(LabelSize::Small)
                .when_some(icon, |button, icon| {
                    button.start_icon(Icon::new(icon).size(IconSize::Small).color(Color::Muted))
                })
                .on_click(move |_, _, cx| cx.open_url(&url))
                .into_any_element(),
            None => h_flex()
                .gap_1()
                .when_some(icon, |this, icon| {
                    this.child(Icon::new(icon).size(IconSize::Small).color(Color::Muted))
                })
                .child(Label::new(title).size(LabelSize::Small))
                .into_any_element(),
        };
        Some(heading)
    }

    fn render_items(&self, items: &[SlotItem], path: &str, cx: &App) -> Vec<AnyElement> {
        items
            .iter()
            .enumerate()
            .map(|(index, item)| self.render_item(item, &format!("{path}-{index}"), cx))
            .collect()
    }

    fn render_item(&self, item: &SlotItem, path: &str, cx: &App) -> AnyElement {
        let is_band = self.slot == SlotName::Band;
        match item {
            SlotItem::Text { text, tone } => Label::new(text.clone())
                .size(LabelSize::Small)
                .color(tone_color(*tone))
                .into_any_element(),
            SlotItem::Field {
                label,
                value,
                tone,
                url,
            } => {
                let value = match url.clone() {
                    Some(url) => Button::new(self.element_id(path), value.clone())
                        .style(ButtonStyle::Transparent)
                        .label_size(LabelSize::Small)
                        .color(tone_color(*tone))
                        .end_icon(
                            Icon::new(IconName::ArrowUpRight)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        )
                        .on_click(move |_, _, cx| cx.open_url(&url))
                        .into_any_element(),
                    None => Label::new(value.clone())
                        .size(LabelSize::Small)
                        .color(tone_color(*tone))
                        .into_any_element(),
                };
                h_flex()
                    .gap_1()
                    .child(
                        Label::new(format!("{label}:"))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(value)
                    .into_any_element()
            }
            SlotItem::Pill { label, tone } => Chip::new(label.clone())
                .label_size(LabelSize::XSmall)
                .label_color(tone_color(*tone))
                .when_some(tone_background(*tone, cx), |chip, background| {
                    chip.bg_color(background)
                })
                .into_any_element(),
            SlotItem::Link { label, url } => {
                let url = url.clone();
                Button::new(self.element_id(path), label.clone())
                    .style(ButtonStyle::Transparent)
                    .label_size(LabelSize::Small)
                    .color(Color::Accent)
                    .end_icon(
                        Icon::new(IconName::ArrowUpRight)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .on_click(move |_, _, cx| cx.open_url(&url))
                    .into_any_element()
            }
            SlotItem::Button { label, prompt } => {
                let prompt = prompt.clone();
                let on_prompt = self.on_prompt.clone();
                Button::new(self.element_id(path), label.clone())
                    .style(ButtonStyle::Outlined)
                    .label_size(LabelSize::Small)
                    .disabled(on_prompt.is_none())
                    .on_click(move |_, window, cx| {
                        if let Some(on_prompt) = &on_prompt {
                            on_prompt(&prompt, window, cx);
                        }
                    })
                    .into_any_element()
            }
            SlotItem::Progress { value, label } => h_flex()
                .gap_1p5()
                .when(!is_band, |this| this.w_full())
                .child(
                    div()
                        .when(is_band, |this| this.w(px(80.)))
                        .when(!is_band, |this| this.flex_1())
                        .child(ProgressBar::new(self.element_id(path), *value, 1.0, cx)),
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
                .into_any_element(),
            SlotItem::Divider => {
                if is_band {
                    Divider::vertical().into_any_element()
                } else {
                    Divider::horizontal().into_any_element()
                }
            }
            SlotItem::Group { title, items } => {
                let children = self.render_items(items, path, cx);
                let title = title.clone().map(|title| {
                    Label::new(title)
                        .size(LabelSize::XSmall)
                        .color(Color::Muted)
                        .into_any_element()
                });
                if is_band {
                    h_flex()
                        .gap_1p5()
                        .children(title)
                        .children(children)
                        .into_any_element()
                } else {
                    v_flex()
                        .gap_1()
                        .children(title)
                        .children(children)
                        .into_any_element()
                }
            }
        }
    }
}

impl RenderOnce for SlotView {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let heading = self.render_heading();
        let items = self.render_items(&self.content.items, "item", cx);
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
                .into_any_element(),
            SlotName::Panel => v_flex()
                .id(self.element_id("panel"))
                .w_full()
                .p_2()
                .gap_2()
                .rounded_md()
                .border_1()
                .border_color(colors.border_variant)
                .bg(colors.elevated_surface_background)
                .child(
                    h_flex().justify_between().gap_2().children(heading).child(
                        Label::new(self.mod_name)
                            .size(LabelSize::XSmall)
                            .color(Color::Placeholder),
                    ),
                )
                .children(items)
                .into_any_element(),
        }
    }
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

/// A band for an issue from an issue tracker.
pub fn mock_issue() -> SlotContent {
    SlotContent {
        title: Some("PRJ-482 Retry failed exports".into()),
        url: Some("https://example.com/issues/PRJ-482".into()),
        icon: Some("debug".into()),
        items: vec![
            SlotItem::Pill {
                label: "In Progress".into(),
                tone: Tone::Warning,
            },
            SlotItem::Field {
                label: "Owner".into(),
                value: "Ana Ribeiro".into(),
                tone: Tone::Neutral,
                url: None,
            },
            SlotItem::Field {
                label: "Spec".into(),
                value: "Export retries".into(),
                tone: Tone::Neutral,
                url: Some("https://example.com/specs/export-retries".into()),
            },
        ],
    }
}

/// A band for a code review.
pub fn mock_code_review() -> SlotContent {
    SlotContent {
        title: Some("Review: export retries".into()),
        url: Some("https://example.com/reviews/1042".into()),
        icon: Some("check".into()),
        items: vec![
            SlotItem::Pill {
                label: "Done".into(),
                tone: Tone::Success,
            },
            SlotItem::Field {
                label: "Result".into(),
                value: "Changes requested".into(),
                tone: Tone::Warning,
                url: None,
            },
        ],
    }
}

/// A panel that uses every kind of item, for previews and docs.
pub fn mock_release_checklist() -> SlotContent {
    SlotContent {
        title: Some("Release 0.4".into()),
        url: None,
        icon: Some("book".into()),
        items: vec![
            SlotItem::Progress {
                value: 0.6,
                label: Some("3 of 5 done".into()),
            },
            SlotItem::Group {
                title: Some("Checks".into()),
                items: vec![
                    SlotItem::Field {
                        label: "CI".into(),
                        value: "Passing".into(),
                        tone: Tone::Success,
                        url: None,
                    },
                    SlotItem::Field {
                        label: "Changelog".into(),
                        value: "Missing".into(),
                        tone: Tone::Error,
                        url: None,
                    },
                ],
            },
            SlotItem::Divider,
            SlotItem::Text {
                text: "Two reviews are still open.".into(),
                tone: Tone::Muted,
            },
            SlotItem::Link {
                label: "Milestone".into(),
                url: "https://example.com/milestone".into(),
            },
            SlotItem::Button {
                label: "Write the changelog".into(),
                prompt: "Write the changelog for release 0.4.".into(),
            },
        ],
    }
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
        "Content that agent mods put around a conversation: a band above the message box and a \
         panel beside the conversation. Buttons are illustrative in these previews."
    }

    fn preview(_window: &mut Window, _cx: &mut App) -> AnyElement {
        v_flex()
            .gap_6()
            .child(example_group_with_title(
                "Band",
                vec![
                    single_example(
                        "Issue",
                        SlotView::new(
                            "preview-issue",
                            "Issue Tracker",
                            SlotName::Band,
                            mock_issue(),
                        )
                        .into_any_element(),
                    )
                    .width(px(640.)),
                    single_example(
                        "Code review",
                        SlotView::new(
                            "preview-review",
                            "Issue Tracker",
                            SlotName::Band,
                            mock_code_review(),
                        )
                        .into_any_element(),
                    )
                    .width(px(640.)),
                ],
            ))
            .child(example_group_with_title(
                "Panel",
                vec![
                    single_example(
                        "Every item type",
                        SlotView::new(
                            "preview-panel",
                            "Release Checklist",
                            SlotName::Panel,
                            mock_release_checklist(),
                        )
                        .on_prompt(|_, _, _| {})
                        .into_any_element(),
                    )
                    .width(px(280.)),
                ],
            ))
            .into_any_element()
    }
}
