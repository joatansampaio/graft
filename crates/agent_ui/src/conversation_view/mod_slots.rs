use super::ThreadView;
use acp_thread::{AgentThreadEntry, ToolCallStatus};
use agent_client_protocol::v2::schema as acp_v2;
use agent_mods::{AgentMods, ModSlots, SlotName, SlotView};
use gpui::{AnyElement, App, Context, Window, px};
use ui::{
    ContextMenu, IconButton, IconName, IconPosition, IconSize, PopoverMenu, Tooltip, prelude::*,
};
use util::ResultExt as _;

const PANEL_WIDTH: f32 = 280.;

impl ThreadView {
    /// Slot content is read back from the agent's completed `set_mod_slot` calls, so it belongs
    /// to this conversation and comes back whenever the agent replays the conversation.
    pub(crate) fn mod_slots(&self, cx: &App) -> ModSlots {
        let mut slots = ModSlots::default();
        if self.is_subagent() {
            return slots;
        }
        for entry in self.thread.read(cx).entries() {
            let AgentThreadEntry::ToolCall(tool_call) = entry else {
                continue;
            };
            if !matches!(tool_call.status(), ToolCallStatus::Completed) {
                continue;
            }
            if let Some(update) = agent_mods::slot_update_from_tool_call(
                tool_call.tool_name.as_deref(),
                tool_call.raw_input.as_ref(),
            ) {
                slots.apply(update);
            }
        }
        slots
    }

    fn slot_views(&self, slots: &ModSlots, slot: SlotName, cx: &Context<Self>) -> Vec<AnyElement> {
        let Some(mods) = AgentMods::try_global(cx) else {
            return Vec::new();
        };
        slots
            .in_slot(slot)
            .filter(|(mod_id, _)| mods.is_visible(mod_id))
            .filter_map(|(mod_id, content)| {
                let installed = mods.find(mod_id)?;
                let this = cx.entity().downgrade();
                Some(
                    SlotView::new(
                        format!("mod-{}-{}", mod_id, slot.label()),
                        installed.manifest.name.clone(),
                        slot,
                        content.clone(),
                    )
                    .on_prompt(move |prompt, window, cx| {
                        this.update(cx, |this, cx| this.send_mod_prompt(prompt, window, cx))
                            .log_err();
                    })
                    .into_any_element(),
                )
            })
            .collect()
    }

    pub(crate) fn render_mod_bands(
        &self,
        slots: &ModSlots,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let bands = self.slot_views(slots, SlotName::Band, cx);
        if bands.is_empty() {
            return None;
        }
        Some(
            v_flex()
                .w_full()
                .px_2()
                .pb_1()
                .gap_1()
                .children(bands)
                .into_any_element(),
        )
    }

    pub(crate) fn render_mod_panel(
        &self,
        slots: &ModSlots,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let panels = self.slot_views(slots, SlotName::Panel, cx);
        if panels.is_empty() {
            return None;
        }
        Some(
            v_flex()
                .id("mod-panel")
                .w(px(PANEL_WIDTH))
                .flex_none()
                .h_full()
                .p_2()
                .gap_2()
                .border_l_1()
                .border_color(cx.theme().colors().border)
                .overflow_y_scroll()
                .children(panels)
                .into_any_element(),
        )
    }

    /// A mod button sends its prompt right away, unless the user is writing a message: then the
    /// prompt is added to the draft instead of replacing it.
    fn send_mod_prompt(&mut self, prompt: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.message_editor.read(cx).is_empty(cx) {
            self.message_editor.update(cx, |editor, cx| {
                editor.set_message(
                    vec![acp_v2::ContentBlock::Text(acp_v2::TextContent::new(
                        prompt.to_string(),
                    ))],
                    window,
                    cx,
                );
            });
            self.send(window, cx);
        } else {
            self.message_editor.update(cx, |editor, cx| {
                editor.insert_text(&format!("\n{prompt}"), window, cx);
            });
        }
    }

    pub(crate) fn render_mods_menu(&self, _cx: &Context<Self>) -> impl IntoElement {
        PopoverMenu::new("mods-menu")
            .trigger_with_tooltip(
                IconButton::new("mods-menu-trigger", IconName::Blocks)
                    .icon_size(IconSize::Small)
                    .icon_color(Color::Muted)
                    .aria_label("Mods"),
                Tooltip::text("Mods"),
            )
            .anchor(gpui::Anchor::BottomLeft)
            .offset(gpui::point(px(0.), px(-2.)))
            .menu(move |window, cx| {
                Some(ContextMenu::build(window, cx, |menu, _window, cx| {
                    let Some(mods) = AgentMods::try_global(cx) else {
                        return menu.label("Mods aren't available.");
                    };
                    let mut menu = menu.header("Mods");
                    if mods.mods().is_empty() {
                        menu = menu.label("No mods are installed.");
                    }
                    for installed in mods.mods() {
                        let mod_id = installed.manifest.id.clone();
                        let shown = !mods.is_hidden(&mod_id);
                        let label = installed.manifest.name.clone();
                        menu = menu.toggleable_entry(
                            label,
                            shown,
                            IconPosition::Start,
                            None,
                            move |_window, cx| AgentMods::set_hidden(&mod_id, shown, cx),
                        );
                    }
                    let error_count = mods.load_errors().len();
                    if error_count > 0 {
                        menu = menu.label(if error_count == 1 {
                            "1 mod file couldn't be loaded. See the log.".to_string()
                        } else {
                            format!("{error_count} mod files couldn't be loaded. See the log.")
                        });
                    }
                    menu.label("Hidden mods are left out of new conversations.")
                        .separator()
                        .entry("Open Mods Folder", None, |_window, cx| {
                            let dir = agent_mods::mods_dir();
                            if let Err(error) = std::fs::create_dir_all(&dir) {
                                log::error!("creating {}: {error}", dir.display());
                                return;
                            }
                            cx.open_with_system(&dir);
                        })
                        .entry("Reload Mods", None, |_window, cx| AgentMods::reload(cx))
                }))
            })
    }
}
