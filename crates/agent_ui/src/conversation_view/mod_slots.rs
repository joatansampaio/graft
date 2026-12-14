use super::{Conversation, ThreadView};
use acp_thread::{AcpThread, AgentThreadEntry, ToolCallStatus};
use agent_client_protocol::v2::schema as acp_v2;
use agent_mods::{
    AgentMods, CommandOutput, CommandRun, DEFAULT_COMMAND_TIMEOUT_SECONDS, ModEvent, ModSlots,
    SlotContent, SlotItem, SlotName, SlotView, TextStyle, Tone,
};
use collections::{HashMap, HashSet};
use gpui::{AnyElement, App, Context, Entity, SharedString, Task, Window, px};
use std::{path::PathBuf, time::Duration};
use ui::{
    Button, ButtonStyle, ContextMenu, Icon, IconButton, IconName, IconPosition, IconSize, Label,
    LabelSize, PopoverMenu, TintColor, Tooltip, prelude::*,
};
use util::ResultExt as _;

const PANEL_WIDTH: f32 = 340.;
const COLLAPSED_PANEL_WIDTH: f32 = 36.;
/// With more mods than this in the side panel, its picker becomes a dropdown.
const MAX_PICKER_BUTTONS: usize = 3;

type SlotKey = (String, SlotName);

/// Mod commands that buttons ran in this conversation, and what they left behind.
#[derive(Default)]
pub(crate) struct ModCommands {
    /// A command's change to a slot, shown until the agent changes that slot again.
    results: HashMap<SlotKey, CommandResult>,
    status: HashMap<SlotKey, CommandStatus>,
    /// Dropping a task stops its command, so a new run of a slot's command replaces the old one.
    tasks: HashMap<SlotKey, Task<()>>,
    startup_commands_started: HashSet<String>,
}

struct CommandResult {
    content: Option<SlotContent>,
    agent_generation: usize,
}

enum CommandStatus {
    Running(String),
    Message(String),
    Failed(String),
}

struct PanelPage {
    mod_id: String,
    name: SharedString,
    icon: IconName,
    content: SlotContent,
}

/// Whether the entry at `index` is a finished mod-slot tool call, so views that draw slots from
/// this thread (including the root view of a subagent's conversation) need to redraw.
pub(super) fn entry_changes_mod_slots(thread: &AcpThread, index: usize) -> bool {
    let Some(AgentThreadEntry::ToolCall(tool_call)) = thread.entries().get(index) else {
        return false;
    };
    matches!(tool_call.status(), ToolCallStatus::Completed)
        && agent_mods::slot_update_from_tool_call(
            tool_call.tool_name.as_deref(),
            tool_call.raw_input.as_ref(),
        )
        .is_some()
}

/// Applies a thread's slot changes in order. A subagent linked to the tool call that started it
/// gets its changes applied in that call's place; other child sessions (such as Claude Code's
/// subagents) have no such link, so theirs are applied after the thread's own.
fn collect_slot_updates(
    thread: &Entity<AcpThread>,
    conversation: &Conversation,
    slots: &mut ModSlots,
    visited: &mut HashSet<acp_v2::SessionId>,
    cx: &App,
) {
    let thread = thread.read(cx);
    if !visited.insert(thread.session_id().clone()) {
        return;
    }
    for entry in thread.entries() {
        let AgentThreadEntry::ToolCall(tool_call) = entry else {
            continue;
        };
        if matches!(tool_call.status(), ToolCallStatus::Completed)
            && let Some(update) = agent_mods::slot_update_from_tool_call(
                tool_call.tool_name.as_deref(),
                tool_call.raw_input.as_ref(),
            )
        {
            slots.apply(update);
        }
        if let Some(info) = &tool_call.subagent_session_info
            && let Some(subagent) = conversation.threads.get(&info.session_id)
        {
            collect_slot_updates(subagent, conversation, slots, visited, cx);
        }
    }
    for subagent in thread.subagents() {
        collect_slot_updates(subagent, conversation, slots, visited, cx);
    }
}

impl ThreadView {
    /// Starts from the mods' startup content. Slot content is read back from the agent's (and its subagents') completed mod tool calls,
    /// so it belongs to this conversation and comes back whenever the agent replays it.
    pub(crate) fn mod_slots(&self, cx: &App) -> ModSlots {
        if self.is_subagent() {
            return ModSlots::default();
        }
        let mut slots = AgentMods::try_global(cx)
            .map(|mods| ModSlots::with_startup(mods.visible_manifests()))
            .unwrap_or_default();
        let mut visited = HashSet::default();
        collect_slot_updates(
            &self.thread,
            self.conversation.read(cx),
            &mut slots,
            &mut visited,
            cx,
        );
        for ((mod_id, slot), result) in &self.mod_commands.results {
            if slots.generation(mod_id, *slot) == result.agent_generation {
                slots.replace(mod_id, *slot, result.content.clone());
            }
        }
        slots
    }

    /// Shows what a slot's command is doing above the slot's own items.
    fn with_command_status(
        &self,
        mod_id: &str,
        slot: SlotName,
        mut content: SlotContent,
    ) -> SlotContent {
        let status = match self.mod_commands.status.get(&(mod_id.to_string(), slot)) {
            Some(CommandStatus::Running(label)) => (label.clone(), Tone::Muted),
            Some(CommandStatus::Message(message)) => (message.clone(), Tone::Accent),
            Some(CommandStatus::Failed(error)) => (error.clone(), Tone::Error),
            None => return content,
        };
        content.items.insert(
            0,
            SlotItem::Text {
                text: status.0,
                tone: status.1,
                style: TextStyle::Small,
            },
        );
        content
    }

    /// Runs each visible mod's startup command once per conversation view, so its slots fill
    /// with live data as soon as the conversation opens.
    pub(crate) fn run_mod_startup_commands(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_subagent() {
            return;
        }
        let Some(mods) = AgentMods::try_global(cx) else {
            return;
        };
        let startup_commands = mods
            .visible_manifests()
            .filter(|manifest| {
                !self
                    .mod_commands
                    .startup_commands_started
                    .contains(&manifest.id)
            })
            .filter_map(|manifest| Some((manifest.id.clone(), manifest.startup.command.clone()?)))
            .collect::<Vec<_>>();
        for (mod_id, command) in startup_commands {
            self.mod_commands
                .startup_commands_started
                .insert(mod_id.clone());
            self.run_mod_command(&mod_id, None, &command, None, window, cx);
        }
    }

    fn project_dir(&self, cx: &App) -> Option<PathBuf> {
        let project = self.project.upgrade()?;
        let project = project.read(cx);
        let worktree = project.visible_worktrees(cx).next()?;
        Some(worktree.read(cx).abs_path().to_path_buf())
    }

    fn run_mod_command(
        &mut self,
        mod_id: &str,
        clicked_slot: Option<SlotName>,
        name: &str,
        input: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mods) = AgentMods::try_global(cx) else {
            return;
        };
        let Some(installed) = mods.find(mod_id).filter(|_| mods.is_visible(mod_id)) else {
            return;
        };
        let manifest = &installed.manifest;
        let Some(command) = manifest.commands.get(name).cloned() else {
            if let Some(slot) = clicked_slot {
                self.mod_commands.status.insert(
                    (mod_id.to_string(), slot),
                    CommandStatus::Failed(format!("The mod has no command named {name:?}.")),
                );
                cx.notify();
            }
            return;
        };
        let Some(slot) = manifest.command_slot(name, clicked_slot) else {
            log::error!("mod {mod_id}'s command {name} doesn't say which slot it changes");
            return;
        };
        let key = (mod_id.to_string(), slot);
        let slots = self.mod_slots(cx);
        let run = CommandRun {
            mods_dir: agent_mods::mods_dir(),
            mod_id: mod_id.to_string(),
            slot,
            command: command.clone(),
            input,
            project_dir: self.project_dir(cx),
            content: slots.get(mod_id, slot).cloned(),
        };
        let running_label = command
            .running_label
            .clone()
            .unwrap_or_else(|| format!("Running {name}…"));
        self.mod_commands
            .status
            .insert(key.clone(), CommandStatus::Running(running_label));

        let timeout = cx.background_executor().timer(Duration::from_secs(
            command
                .timeout_seconds
                .unwrap_or(DEFAULT_COMMAND_TIMEOUT_SECONDS),
        ));
        let task = cx.spawn_in(window, {
            let key = key.clone();
            async move |this, cx| {
                let stdout = cx
                    .background_spawn(async move { run.run(timeout).await })
                    .await;
                this.update_in(cx, |this, window, cx| {
                    this.finish_mod_command(key, stdout, window, cx)
                })
                .log_err();
            }
        });
        self.mod_commands.tasks.insert(key, task);
        cx.notify();
    }

    fn finish_mod_command(
        &mut self,
        key: SlotKey,
        stdout: anyhow::Result<Vec<u8>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mod_commands.tasks.remove(&key);
        let output = stdout.and_then(|stdout| {
            let mods = AgentMods::try_global(cx)
                .ok_or_else(|| anyhow::anyhow!("mods aren't available"))?;
            let installed = mods
                .find(&key.0)
                .ok_or_else(|| anyhow::anyhow!("the mod was removed while its command ran"))?;
            CommandOutput::parse(&stdout, &installed.manifest)
        });
        let output = match output {
            Ok(output) => output,
            Err(error) => {
                log::error!("mod {} command failed: {error:#}", key.0);
                self.mod_commands
                    .status
                    .insert(key, CommandStatus::Failed(format!("{error:#}")));
                cx.notify();
                return;
            }
        };

        let slots = self.mod_slots(cx);
        let (mod_id, slot) = (&key.0, key.1);
        let mut content = slots.get(mod_id, slot).cloned();
        let mut changed = false;
        if output.clear {
            content = None;
            changed = true;
        }
        if let Some(new_content) = output.content {
            content = Some(new_content);
            changed = true;
        }
        if let Some(cards) = output.cards {
            content
                .get_or_insert_with(SlotContent::default)
                .apply_card_changes(&cards.cards_id, &cards.upsert, &cards.remove);
            changed = true;
        }
        if changed {
            self.mod_commands.results.insert(
                key.clone(),
                CommandResult {
                    content,
                    agent_generation: slots.generation(mod_id, slot),
                },
            );
        }
        match output.message {
            Some(message) => {
                self.mod_commands
                    .status
                    .insert(key, CommandStatus::Message(message));
            }
            None => {
                self.mod_commands.status.remove(&key);
            }
        }
        if let Some(url) = output.url {
            cx.open_url(&url);
        }
        if let Some(prompt) = output.prompt {
            self.send_mod_prompt(&prompt, window, cx);
        }
        cx.notify();
    }

    fn handle_mod_event(
        &mut self,
        mod_id: &str,
        slot: SlotName,
        event: ModEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ModEvent::Prompt(prompt) => self.send_mod_prompt(&prompt, window, cx),
            ModEvent::OpenUrl(url) => cx.open_url(&url),
            ModEvent::RunCommand { command, input } => {
                self.run_mod_command(mod_id, Some(slot), &command, input, window, cx)
            }
            ModEvent::Answer { ref prompt, .. } => {
                let prompt = prompt.clone();
                self.mod_ui.apply(&event);
                self.deliver_mod_message(&prompt, window, cx);
                cx.notify();
            }
            event => {
                self.mod_ui.apply(&event);
                cx.notify();
            }
        }
    }

    fn slot_view(
        &self,
        mod_id: &str,
        mod_name: SharedString,
        slot: SlotName,
        content: SlotContent,
        cx: &Context<Self>,
    ) -> SlotView {
        let this = cx.entity().downgrade();
        let content = self.with_command_status(mod_id, slot, content);
        let event_mod_id = mod_id.to_string();
        SlotView::new(
            format!("mod:{mod_id}:{}", slot.label()),
            mod_name,
            slot,
            content,
        )
        .state(self.mod_ui.clone())
        .inputs(self.mod_inputs.clone())
        .on_event(move |event, window, cx| {
            this.update(cx, |this, cx| {
                this.handle_mod_event(&event_mod_id, slot, event, window, cx)
            })
            .log_err();
        })
    }

    pub(crate) fn render_mod_bands(
        &self,
        slots: &ModSlots,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let mods = AgentMods::try_global(cx)?;
        let bands = slots
            .in_slot(SlotName::Band)
            .filter(|(mod_id, _)| mods.is_visible(mod_id))
            .filter_map(|(mod_id, content)| {
                let installed = mods.find(mod_id)?;
                Some(self.slot_view(
                    mod_id,
                    installed.manifest.name.clone().into(),
                    SlotName::Band,
                    content.clone(),
                    cx,
                ))
            })
            .collect::<Vec<_>>();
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

    fn panel_pages(&self, slots: &ModSlots, cx: &App) -> Vec<PanelPage> {
        let Some(mods) = AgentMods::try_global(cx) else {
            return Vec::new();
        };
        slots
            .in_slot(SlotName::Panel)
            .filter(|(mod_id, _)| mods.is_visible(mod_id))
            .filter_map(|(mod_id, content)| {
                let installed = mods.find(mod_id)?;
                let icon = installed
                    .manifest
                    .icon
                    .as_deref()
                    .or(content.icon.as_deref())
                    .and_then(|icon| agent_mods::parse_icon(icon).ok())
                    .unwrap_or(IconName::Blocks);
                Some(PanelPage {
                    mod_id: mod_id.to_string(),
                    name: installed.manifest.name.clone().into(),
                    icon,
                    content: content.clone(),
                })
            })
            .collect()
    }

    fn set_mod_panel(&mut self, mod_id: Option<String>, collapsed: bool, cx: &mut Context<Self>) {
        if mod_id.is_some() {
            self.mod_ui.panel_mod = mod_id;
        }
        self.mod_ui.panel_collapsed = collapsed;
        cx.notify();
    }

    /// The side panel on the right of the conversation. It shows one mod's panel at a time; the
    /// user picks which from its header, or from the icons when it's collapsed.
    pub(crate) fn render_mod_panel(
        &self,
        slots: &ModSlots,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let mut pages = self.panel_pages(slots, cx);
        if pages.is_empty() {
            return None;
        }
        let selected_index = self
            .mod_ui
            .panel_mod
            .as_ref()
            .and_then(|mod_id| pages.iter().position(|page| &page.mod_id == mod_id))
            .unwrap_or(0);
        let border = cx.theme().colors().border;

        if self.mod_ui.panel_collapsed {
            return Some(
                v_flex()
                    .id("mod-panel-collapsed")
                    .w(px(COLLAPSED_PANEL_WIDTH))
                    .flex_none()
                    .h_full()
                    .py_1()
                    .gap_1()
                    .items_center()
                    .border_l_1()
                    .border_color(border)
                    .child(
                        IconButton::new("mod-panel-expand", IconName::ThreadsSidebarRightClosed)
                            .icon_size(IconSize::Small)
                            .icon_color(Color::Muted)
                            .tooltip(Tooltip::text("Show Side Panel"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_mod_panel(None, false, cx);
                            })),
                    )
                    .children(pages.iter().enumerate().map(|(index, page)| {
                        let mod_id = page.mod_id.clone();
                        IconButton::new(("mod-panel-page", index), page.icon)
                            .icon_size(IconSize::Small)
                            .toggle_state(index == selected_index)
                            .tooltip(Tooltip::text(page.name.clone()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_mod_panel(Some(mod_id.clone()), false, cx);
                            }))
                    }))
                    .into_any_element(),
            );
        }

        let header = h_flex()
            .w_full()
            .min_w_0()
            .px_1p5()
            .py_1()
            .gap_1()
            .border_b_1()
            .border_color(border)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(self.render_mod_panel_picker(&pages, selected_index, cx)),
            )
            .child(
                IconButton::new("mod-panel-collapse", IconName::ThreadsSidebarRightOpen)
                    .icon_size(IconSize::Small)
                    .icon_color(Color::Muted)
                    .tooltip(Tooltip::text("Collapse Side Panel"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_mod_panel(None, true, cx);
                    })),
            );

        let page = pages.swap_remove(selected_index.min(pages.len() - 1));
        let view = self.slot_view(&page.mod_id, page.name, SlotName::Panel, page.content, cx);
        Some(
            v_flex()
                .id("mod-panel")
                .w(px(PANEL_WIDTH))
                .flex_none()
                .h_full()
                .border_l_1()
                .border_color(border)
                .child(header)
                .child(
                    div()
                        .id("mod-panel-content")
                        .flex_1()
                        .min_h_0()
                        .p_2()
                        .overflow_y_scroll()
                        .child(view),
                )
                .into_any_element(),
        )
    }

    fn render_mod_panel_picker(
        &self,
        pages: &[PanelPage],
        selected_index: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if pages.len() == 1 {
            let page = &pages[0];
            return h_flex()
                .gap_1p5()
                .px_1()
                .min_w_0()
                .child(
                    Icon::new(page.icon)
                        .size(IconSize::Small)
                        .color(Color::Muted),
                )
                .child(
                    Label::new(page.name.clone())
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .truncate(),
                )
                .into_any_element();
        }

        if pages.len() <= MAX_PICKER_BUTTONS {
            return h_flex()
                .gap_0p5()
                .min_w_0()
                .children(pages.iter().enumerate().map(|(index, page)| {
                    let mod_id = page.mod_id.clone();
                    Button::new(("mod-panel-pick", index), page.name.clone())
                        .style(ButtonStyle::Subtle)
                        .selected_style(ButtonStyle::Tinted(TintColor::Accent))
                        .toggle_state(index == selected_index)
                        .label_size(LabelSize::Small)
                        .start_icon(Icon::new(page.icon).size(IconSize::XSmall))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_mod_panel(Some(mod_id.clone()), false, cx);
                        }))
                }))
                .into_any_element();
        }

        let selected = &pages[selected_index.min(pages.len() - 1)];
        let entries = pages
            .iter()
            .map(|page| (page.mod_id.clone(), page.name.clone()))
            .collect::<Vec<_>>();
        let selected_id = selected.mod_id.clone();
        let this = cx.entity().downgrade();
        PopoverMenu::new("mod-panel-picker")
            .trigger(
                Button::new("mod-panel-picker-trigger", selected.name.clone())
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::Small)
                    .start_icon(Icon::new(selected.icon).size(IconSize::XSmall))
                    .end_icon(
                        Icon::new(IconName::ChevronDown)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    ),
            )
            .menu(move |window, cx| {
                let entries = entries.clone();
                let selected_id = selected_id.clone();
                let this = this.clone();
                Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                    menu = menu.header("Side Panel");
                    for (mod_id, name) in &entries {
                        let this = this.clone();
                        let pick = mod_id.clone();
                        menu = menu.toggleable_entry(
                            name.clone(),
                            *mod_id == selected_id,
                            IconPosition::Start,
                            None,
                            move |_, cx| {
                                this.update(cx, |this, cx| {
                                    this.set_mod_panel(Some(pick.clone()), false, cx)
                                })
                                .log_err();
                            },
                        );
                    }
                    menu
                }))
            })
            .into_any_element()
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

    /// Sends a message to the agent without touching the user's draft: right away when the agent
    /// is idle, or queued behind its current turn, so an answer reaches an agent that's busy
    /// coordinating other work.
    pub(crate) fn deliver_mod_message(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let content = vec![acp_v2::ContentBlock::Text(acp_v2::TextContent::new(
            text.to_string(),
        ))];
        if self.thread.read(cx).status() == acp_thread::ThreadStatus::Idle {
            self.send_content(
                Task::ready(Ok(Some((content, Vec::new())))),
                false,
                window,
                cx,
            );
        } else {
            self.add_to_queue(content, Vec::new(), window, cx);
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
                        menu = menu.label("No mods yet. Ask the agent to make one.");
                    }
                    for installed in mods.mods() {
                        let mod_id = installed.manifest.id.clone();
                        let shown = !mods.is_hidden(&mod_id);
                        let slots = installed
                            .manifest
                            .slots
                            .iter()
                            .map(|slot| match slot {
                                SlotName::Band => "band",
                                SlotName::Panel => "side panel",
                            })
                            .collect::<Vec<_>>()
                            .join(", ");
                        menu = menu.toggleable_entry(
                            format!("{} ({slots})", installed.manifest.name),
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
