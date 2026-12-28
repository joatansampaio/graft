use super::{Conversation, ThreadView};
use crate::system_notifications::NotificationTag;
use crate::{
    Agent, AgentInitialContent, AgentThreadSource,
    agent_panel::{AgentPanel, CreateThreadOptions},
    thread_metadata_store::{ThreadId, ThreadMetadataStore},
};
use acp_thread::{AcpThread, AgentThreadEntry, ToolCallStatus};
use agent_client_protocol::v2::schema as acp_v2;
use agent_mods::{
    AgentMods, CommandOutput, CommandRun, DEFAULT_COMMAND_TIMEOUT_SECONDS, ModEvent, ModScope,
    ModSlots, ProjectModSlots, SlotContent, SlotItem, SlotName, SlotView, TextData, TextStyle,
    Tone,
};
use collections::{HashMap, HashSet};
use db::kvp::KeyValueStore;
use futures::StreamExt as _;
use gpui::{
    AnyElement, App, Context, DragMoveEvent, Entity, Global, Pixels, SharedString, Task, Window, px,
};
use project::Project;
use serde::{Deserialize, Serialize};
use settings::Settings as _;
use std::{path::PathBuf, time::Duration};
use theme_settings::ThemeSettings;
use ui::{
    Button, ButtonStyle, ContextMenu, Icon, IconButton, IconName, IconPosition, IconSize, Label,
    LabelSize, PopoverMenu, TintColor, Tooltip, prelude::*, utils::WithRemSize,
};
use util::ResultExt as _;
use zed_actions::{DecreaseBufferFontSize, IncreaseBufferFontSize, ResetBufferFontSize};

const DEFAULT_PANEL_WIDTH: f32 = 340.;
const MIN_PANEL_WIDTH: f32 = 260.;
/// The conversation keeps at least this much room when the side panel is dragged wider.
const MIN_CONVERSATION_WIDTH: f32 = 320.;
const COLLAPSED_PANEL_WIDTH: f32 = 36.;
const RESIZE_HANDLE_WIDTH: f32 = 6.;
const LAYOUT_NAMESPACE: &str = "agent_mod_panel";
const LAYOUT_KEY: &str = "layout";
/// Dragging writes the layout after this pause, not on every frame.
const LAYOUT_SAVE_DELAY: Duration = Duration::from_millis(500);
/// Saving a file often fires several events; this groups them into one run of the command.
const MOD_WATCH_LATENCY: Duration = Duration::from_millis(250);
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
    tasks: HashMap<SlotKey, RunningCommand>,
    /// Refreshes that came due while a command the user started was running; each runs once
    /// that command finishes.
    refreshes_after_command: HashMap<SlotKey, (String, Option<String>)>,
    startup_commands_started: HashSet<String>,
    /// The command each slot last ran, and its input, for refreshing.
    last_runs: HashMap<SlotKey, (String, Option<String>)>,
    refresh_timers: HashMap<SlotKey, Task<()>>,
    /// Refreshes whose time came; they run the next time the conversation is drawn, so hidden
    /// conversations don't keep calling APIs.
    due_refreshes: HashMap<SlotKey, (String, Option<String>)>,
    /// What each mod's side panel page said needs the user, to notice when that changes.
    attention_seen: HashMap<String, String>,
    /// Mods whose commands' watched paths this conversation watches.
    watches_started: HashSet<String>,
    /// Dropping these stops watching.
    watch_tasks: Vec<Task<()>>,
}

struct RunningCommand {
    _task: Task<()>,
    /// Whether it's a refresh (from a timer, a watched file or startup) rather than a command
    /// the user started.
    quiet: bool,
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

fn attention_badge(attention: String) -> AnyElement {
    ui::Chip::new(attention)
        .label_size(LabelSize::XSmall)
        .label_color(Color::Warning)
        .into_any_element()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ModPanelSide {
    Left,
    #[default]
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
struct SavedModPanelLayout {
    width: f32,
    side: ModPanelSide,
    /// The panel's own text size, set by zooming while it has focus. Without one it follows the
    /// UI font size, never the agent panel's zoom.
    #[serde(default)]
    font_size: Option<f32>,
}

/// Where the mods side panel sits and how wide it is. Every conversation shares it, and it's kept
/// across restarts.
pub(crate) struct ModPanelLayout {
    saved: SavedModPanelLayout,
    _pending_save: Option<Task<()>>,
}

impl Global for ModPanelLayout {}

impl ModPanelLayout {
    fn get(cx: &mut App) -> SavedModPanelLayout {
        if let Some(layout) = cx.try_global::<Self>() {
            return layout.saved;
        }
        let saved = KeyValueStore::global(cx)
            .scoped(LAYOUT_NAMESPACE)
            .read(LAYOUT_KEY)
            .log_err()
            .flatten()
            .and_then(|raw| serde_json::from_str::<SavedModPanelLayout>(&raw).log_err())
            .unwrap_or(SavedModPanelLayout {
                width: DEFAULT_PANEL_WIDTH,
                side: ModPanelSide::Right,
                font_size: None,
            });
        cx.set_global(Self {
            saved,
            _pending_save: None,
        });
        saved
    }

    pub(crate) fn side(cx: &mut App) -> ModPanelSide {
        Self::get(cx).side
    }

    pub(crate) fn font_size(cx: &mut App) -> Pixels {
        match Self::get(cx).font_size {
            Some(size) => theme_settings::clamp_font_size(px(size)),
            None => ThemeSettings::get_global(cx).ui_font_size(cx),
        }
    }

    pub(crate) fn zoom(cx: &mut App, delta: Option<f32>) {
        let size = delta.map(|delta| {
            f32::from(theme_settings::clamp_font_size(
                Self::font_size(cx) + px(delta),
            ))
        });
        Self::update(cx, |layout| layout.font_size = size);
    }

    fn update(cx: &mut App, change: impl FnOnce(&mut SavedModPanelLayout)) {
        let mut saved = Self::get(cx);
        change(&mut saved);
        let kvp = KeyValueStore::global(cx);
        // Replacing the pending task cancels it, so a drag saves once, after it settles.
        let pending_save = match serde_json::to_string(&saved).log_err() {
            Some(payload) => Some(cx.spawn(async move |cx| {
                cx.background_executor().timer(LAYOUT_SAVE_DELAY).await;
                kvp.scoped(LAYOUT_NAMESPACE)
                    .write(LAYOUT_KEY.to_string(), payload)
                    .await
                    .log_err();
            })),
            None => None,
        };
        cx.set_global(Self {
            saved,
            _pending_save: pending_save,
        });
    }
}

/// The side panel's width with its handle at `pointer_x`, in a conversation that spans `left` to
/// `right`, leaving the conversation at least [`MIN_CONVERSATION_WIDTH`].
fn panel_width_for_drag(side: ModPanelSide, left: f32, right: f32, pointer_x: f32) -> f32 {
    let width = match side {
        ModPanelSide::Right => right - pointer_x,
        ModPanelSide::Left => pointer_x - left,
    };
    let max_width = (right - left - MIN_CONVERSATION_WIDTH).max(MIN_PANEL_WIDTH);
    width.clamp(MIN_PANEL_WIDTH, max_width)
}

/// What the side panel's resize handle drags.
pub(crate) struct DraggedModPanel;

impl Render for DraggedModPanel {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

/// How long a message for another conversation waits for it to open before it's dropped.
const DELIVERY_ATTEMPTS: usize = 300;
const DELIVERY_RETRY: Duration = Duration::from_millis(100);

/// Where a conversation's changes to project-scoped mod slots go.
#[derive(Clone, Debug)]
pub(crate) struct ModLink {
    project_key: String,
    thread_key: String,
}

impl ModLink {
    pub(crate) fn new(project: &Entity<Project>, thread_id: ThreadId, cx: &App) -> Option<Self> {
        Some(Self {
            project_key: project_mod_key(project, cx)?,
            thread_key: thread_id.to_key_string(),
        })
    }
}

fn project_mod_key(project: &Entity<Project>, cx: &App) -> Option<String> {
    let folders = project
        .read(cx)
        .visible_worktrees(cx)
        .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
        .collect::<Vec<_>>();
    agent_mods::project_key(folders.iter().map(PathBuf::as_path))
}

/// Shares a finished slot change with every conversation in the project, when it's for a
/// project-scoped mod.
pub(super) fn share_project_slot_update(
    link: &ModLink,
    thread: &Entity<AcpThread>,
    index: usize,
    cx: &mut App,
) {
    let (call_id, update) = {
        let thread = thread.read(cx);
        let Some(AgentThreadEntry::ToolCall(tool_call)) = thread.entries().get(index) else {
            return;
        };
        if !matches!(tool_call.status(), ToolCallStatus::Completed) {
            return;
        }
        let Some(update) = agent_mods::slot_update_from_tool_call(
            tool_call.tool_name.as_deref(),
            tool_call.raw_input.as_ref(),
        ) else {
            return;
        };
        (
            format!("{}/{}", thread.session_id(), tool_call.id.0),
            update,
        )
    };
    let (mod_id, slot) = update.target();
    let Some(mods) = AgentMods::try_global(cx) else {
        return;
    };
    let Some(installed) = mods.find(mod_id).filter(|_| mods.is_visible(mod_id)) else {
        return;
    };
    if installed.manifest.scope != ModScope::Project {
        return;
    }
    let startup = installed.manifest.startup.get(slot).cloned();
    ProjectModSlots::update(&link.project_key, cx, |slots| {
        slots.apply_call(&call_id, update, &link.thread_key, startup.as_ref())
    });
}

/// Sends `prompt` to a conversation of the agent panel once it's open.
fn deliver_when_open(
    panel: Entity<AgentPanel>,
    thread_id: ThreadId,
    prompt: String,
    window: &mut Window,
    cx: &mut App,
) {
    window
        .spawn(cx, async move |cx| {
            for _ in 0..DELIVERY_ATTEMPTS {
                let thread_view = cx
                    .update(|_, cx| {
                        panel
                            .read(cx)
                            .conversation_view_for_id(&thread_id, cx)
                            .and_then(|view| view.read(cx).root_thread_view())
                    })
                    .ok()
                    .flatten();
                if let Some(thread_view) = thread_view {
                    thread_view
                        .update_in(cx, |view, window, cx| {
                            view.deliver_mod_message(&prompt, window, cx)
                        })
                        .log_err();
                    return;
                }
                cx.background_executor().timer(DELIVERY_RETRY).await;
            }
            log::error!("a mod message wasn't delivered: its conversation didn't open");
        })
        .detach();
}

struct PanelPage {
    mod_id: String,
    name: SharedString,
    icon: IconName,
    content: SlotContent,
    attention: Option<String>,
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
            slots.show_command_result(
                mod_id,
                *slot,
                result.agent_generation,
                result.content.clone(),
            );
        }
        if let Some(mods) = AgentMods::try_global(cx) {
            let shared = self
                .mod_project_key(cx)
                .and_then(|key| ProjectModSlots::loaded(&key, cx));
            for manifest in mods
                .visible_manifests()
                .filter(|manifest| manifest.scope == ModScope::Project)
            {
                for slot in [SlotName::Band, SlotName::Panel] {
                    let content = match shared.and_then(|shared| shared.content(&manifest.id, slot))
                    {
                        Some(content) => content.cloned(),
                        None => manifest.startup.get(slot).cloned(),
                    };
                    slots.replace(&manifest.id, slot, content);
                }
            }
        }
        slots
    }

    fn mod_project_key(&self, cx: &App) -> Option<String> {
        project_mod_key(&self.project.upgrade()?, cx)
    }

    /// The project key under which a project-scoped mod's slots are shared, or `None` for a mod
    /// whose slots belong to each conversation.
    fn shared_mod_project(&self, mod_id: &str, cx: &App) -> Option<String> {
        let mods = AgentMods::try_global(cx)?;
        let installed = mods.find(mod_id)?;
        (installed.manifest.scope == ModScope::Project)
            .then(|| self.mod_project_key(cx))
            .flatten()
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
            SlotItem::Text(TextData {
                tone: status.1,
                style: TextStyle::Small,
                ..TextData::new(status.0)
            }),
        );
        content
    }

    /// Runs each visible mod's startup command once per conversation view, so its slots fill
    /// with live data as soon as the conversation opens.
    pub(crate) fn run_mod_startup_commands(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_subagent() {
            return;
        }
        if let Some(key) = self.mod_project_key(cx) {
            ProjectModSlots::get(&key, cx);
        }
        self.start_mod_watches(cx);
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
            self.run_mod_command(&mod_id, None, &command, None, false, window, cx);
        }
        let due = std::mem::take(&mut self.mod_commands.due_refreshes);
        for ((mod_id, slot), (command, input)) in due {
            self.run_mod_command(&mod_id, Some(slot), &command, input, true, window, cx);
        }
    }

    /// Starts watching the paths that visible mods' commands watch, once per mod.
    pub(crate) fn start_mod_watches(&mut self, cx: &mut Context<Self>) {
        let Some(mods) = AgentMods::try_global(cx) else {
            return;
        };
        let watched = mods
            .visible_manifests()
            .filter(|manifest| !self.mod_commands.watches_started.contains(&manifest.id))
            .map(|manifest| {
                let commands = manifest
                    .commands
                    .iter()
                    .filter(|(_, command)| !command.watch.is_empty())
                    .filter_map(|(name, command)| {
                        let slot = manifest.command_slot(name, None)?;
                        Some((name.clone(), slot, command.watch.clone()))
                    })
                    .collect::<Vec<_>>();
                (manifest.id.clone(), commands)
            })
            .collect::<Vec<_>>();
        for (mod_id, commands) in watched {
            self.mod_commands.watches_started.insert(mod_id.clone());
            for (name, slot, paths) in commands {
                for path in paths {
                    self.watch_mod_path(&mod_id, slot, &name, &path, cx);
                }
            }
        }
    }

    /// Runs a mod's command again whenever `path` changes. The run waits for the conversation's
    /// next draw, like a timed refresh, so a hidden conversation doesn't run it.
    fn watch_mod_path(
        &mut self,
        mod_id: &str,
        slot: SlotName,
        command: &str,
        path: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.project.upgrade() else {
            return;
        };
        let fs = project.read(cx).fs().clone();
        let path = agent_mods::resolve_mod_path(&agent_mods::mods_dir(), path);
        let key = (mod_id.to_string(), slot);
        let command = command.to_string();
        let task = cx.spawn(async move |this, cx| {
            let (events, _watcher) = fs.watch(&path, MOD_WATCH_LATENCY).await;
            futures::pin_mut!(events);
            while events.next().await.is_some() {
                let updated = this.update(cx, |this, cx| {
                    // A refresh that ran before keeps its input, such as the issue it shows.
                    let input = this
                        .mod_commands
                        .last_runs
                        .get(&key)
                        .filter(|(last, _)| *last == command)
                        .and_then(|(_, input)| input.clone());
                    this.mod_commands
                        .due_refreshes
                        .insert(key.clone(), (command.clone(), input));
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
        });
        self.mod_commands.watch_tasks.push(task);
    }

    fn project_dir(&self, cx: &App) -> Option<PathBuf> {
        let project = self.project.upgrade()?;
        let project = project.read(cx);
        let worktree = project.visible_worktrees(cx).next()?;
        Some(worktree.read(cx).abs_path().to_path_buf())
    }

    /// Runs a mod command. A `quiet` run (a refresh) doesn't show the command's running label.
    #[allow(clippy::too_many_arguments)]
    fn run_mod_command(
        &mut self,
        mod_id: &str,
        clicked_slot: Option<SlotName>,
        name: &str,
        input: Option<String>,
        quiet: bool,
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
        // A refresh must not stop a command the user started, such as one that creates a review
        // run, so it waits for that command to finish.
        if quiet
            && self
                .mod_commands
                .tasks
                .get(&key)
                .is_some_and(|running| !running.quiet)
        {
            self.mod_commands
                .refreshes_after_command
                .insert(key, (name.to_string(), input));
            return;
        }
        // Only a command that refreshes takes over the slot's refresh, so a one-off action (such
        // as changing a status) doesn't stop the slot from refreshing.
        if command.refresh_seconds.is_some() {
            self.mod_commands
                .last_runs
                .insert(key.clone(), (name.to_string(), input.clone()));
            self.mod_commands.refresh_timers.remove(&key);
        }
        let slots = self.mod_slots(cx);
        let run = CommandRun {
            mods_dir: agent_mods::mods_dir(),
            mod_id: mod_id.to_string(),
            slot,
            command: command.clone(),
            input,
            project_dir: self.project_dir(cx),
            session_id: Some(
                self.parent_session_id
                    .clone()
                    .unwrap_or_else(|| self.thread.read(cx).session_id().clone())
                    .to_string(),
            ),
            content: slots.get(mod_id, slot).cloned(),
        };
        if !quiet {
            let running_label = command
                .running_label
                .clone()
                .unwrap_or_else(|| format!("Running {name}…"));
            self.mod_commands
                .status
                .insert(key.clone(), CommandStatus::Running(running_label));
        }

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
        self.mod_commands
            .tasks
            .insert(key, RunningCommand { _task: task, quiet });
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
        if let Some(refresh) = self.mod_commands.refreshes_after_command.remove(&key) {
            self.mod_commands.due_refreshes.insert(key.clone(), refresh);
        }
        let output = stdout.and_then(|stdout| {
            let mods = AgentMods::try_global(cx)
                .ok_or_else(|| anyhow::anyhow!("mods aren't available"))?;
            let installed = mods
                .find(&key.0)
                .ok_or_else(|| anyhow::anyhow!("the mod was removed while its command ran"))?;
            CommandOutput::parse(&stdout, &installed.manifest)
        });
        let refresh_override = output
            .as_ref()
            .ok()
            .and_then(|output| output.refresh_seconds);
        self.schedule_mod_refresh(&key, refresh_override, cx);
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
            match self.shared_mod_project(mod_id, cx) {
                Some(project_key) => {
                    let startup = AgentMods::try_global(cx)
                        .and_then(|mods| mods.find(mod_id))
                        .and_then(|installed| installed.manifest.startup.get(slot).cloned());
                    ProjectModSlots::update(&project_key, cx, |shared| {
                        shared.replace(mod_id, slot, content, startup.as_ref());
                        true
                    });
                }
                None => {
                    self.mod_commands.results.insert(
                        key.clone(),
                        CommandResult {
                            content,
                            agent_generation: slots.generation(mod_id, slot),
                        },
                    );
                }
            }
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

    #[cfg(test)]
    pub(crate) fn note_mod_command_run(
        &mut self,
        mod_id: &str,
        slot: SlotName,
        command: &str,
        cx: &mut Context<Self>,
    ) {
        let key = (mod_id.to_string(), slot);
        self.mod_commands
            .last_runs
            .insert(key.clone(), (command.to_string(), None));
        self.schedule_mod_refresh(&key, None, cx);
    }

    #[cfg(test)]
    pub(crate) fn finish_mod_command_with_output(
        &mut self,
        mod_id: &str,
        slot: SlotName,
        stdout: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.finish_mod_command(
            (mod_id.to_string(), slot),
            Ok(stdout.as_bytes().to_vec()),
            window,
            cx,
        );
    }

    #[cfg(test)]
    pub(crate) fn pretend_mod_command_running(&mut self, mod_id: &str, slot: SlotName) {
        self.mod_commands.tasks.insert(
            (mod_id.to_string(), slot),
            RunningCommand {
                _task: Task::ready(()),
                quiet: false,
            },
        );
    }

    #[cfg(test)]
    pub(crate) fn run_mod_refresh_for_test(
        &mut self,
        mod_id: &str,
        slot: SlotName,
        command: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_mod_command(mod_id, Some(slot), command, None, true, window, cx);
    }

    #[cfg(test)]
    pub(crate) fn is_mod_command_running(&self, mod_id: &str, slot: SlotName) -> bool {
        self.mod_commands
            .tasks
            .contains_key(&(mod_id.to_string(), slot))
    }

    #[cfg(test)]
    pub(crate) fn clear_due_mod_refreshes(&mut self) {
        self.mod_commands.due_refreshes.clear();
    }

    #[cfg(test)]
    pub(crate) fn due_mod_refreshes(&self) -> Vec<(String, SlotName, String)> {
        self.mod_commands
            .due_refreshes
            .iter()
            .map(|((mod_id, slot), (command, _))| (mod_id.clone(), *slot, command.clone()))
            .collect()
    }

    /// Schedules the slot's refreshing command, after `override_seconds` when a command asked
    /// for a different pace for the next run, else after the command's own `refresh_seconds`.
    fn schedule_mod_refresh(
        &mut self,
        key: &SlotKey,
        override_seconds: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let Some((name, input)) = self.mod_commands.last_runs.get(key).cloned() else {
            return;
        };
        let Some(seconds) = AgentMods::try_global(cx)
            .and_then(|mods| mods.find(&key.0))
            .and_then(|installed| installed.manifest.commands.get(&name))
            .and_then(|command| command.refresh_seconds)
            .map(|seconds| override_seconds.unwrap_or(seconds))
        else {
            return;
        };
        let timer = cx.background_executor().timer(Duration::from_secs(seconds));
        let task = cx.spawn({
            let key = key.clone();
            async move |this, cx| {
                timer.await;
                this.update(cx, |this, cx| {
                    this.mod_commands.due_refreshes.insert(key, (name, input));
                    cx.notify();
                })
                .log_err();
            }
        });
        self.mod_commands.refresh_timers.insert(key.clone(), task);
    }

    /// When a mod's side panel page starts saying it needs the user, shows that page and, if
    /// Graft isn't focused, sends a system notification.
    pub(crate) fn reveal_mod_attention(
        &mut self,
        slots: &ModSlots,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_subagent() {
            return;
        }
        let Some(mods) = AgentMods::try_global(cx) else {
            return;
        };
        let current = slots
            .in_slot(SlotName::Panel)
            .filter(|(mod_id, _)| mods.is_visible(mod_id))
            .filter_map(|(mod_id, content)| {
                let attention =
                    agent_mods::slot_attention(content, &self.mod_ui, mod_id, SlotName::Panel)?;
                Some((mod_id.to_string(), attention))
            })
            .collect::<HashMap<_, _>>();
        let mut newly = current
            .iter()
            .filter(|(mod_id, attention)| {
                self.mod_commands.attention_seen.get(*mod_id) != Some(*attention)
            })
            .map(|(mod_id, attention)| (mod_id.clone(), attention.clone()))
            .collect::<Vec<_>>();
        newly.sort();
        self.mod_commands.attention_seen = current;
        let Some((mod_id, attention)) = newly.into_iter().next() else {
            return;
        };
        self.mod_ui.panel_mod = Some(mod_id.clone());
        self.mod_ui.panel_collapsed = false;
        if window.is_window_active() {
            return;
        }
        let name = mods
            .find(&mod_id)
            .map(|installed| installed.manifest.name.clone())
            .unwrap_or_default();
        let tag = NotificationTag::new(format!(
            "mod-attention:{}:{mod_id}",
            self.root_thread_id.to_key_string()
        ));
        let handle = window.window_handle();
        crate::system_notifications::show(cx, tag, name.into(), attention.into(), move |cx| {
            cx.activate(true);
            handle
                .update(cx, |_, window, _| window.activate_window())
                .log_err();
        });
    }

    pub(crate) fn handle_mod_event(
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
            ModEvent::OpenFile { path, line } => self.open_mod_file(&path, line, window, cx),
            ModEvent::OpenDiff => {
                window.dispatch_action(Box::new(zed_actions::git::ViewUncommittedChanges), cx)
            }
            ModEvent::OpenSubagent(title) => {
                let server_view = self.server_view.clone();
                let mod_id = mod_id.to_string();
                // Finding the subagent reads the root thread's view, which can be this one, so
                // it waits until this update is over.
                let this = cx.weak_entity();
                window.defer(cx, move |window, cx| {
                    let navigated = server_view
                        .update(cx, |server_view, cx| {
                            let session_id = server_view.find_subagent(&title, cx)?;
                            server_view.navigate_to_thread(session_id, window, cx);
                            Some(())
                        })
                        .ok()
                        .flatten()
                        .is_some();
                    if !navigated {
                        this.update(cx, |this, cx| {
                            this.set_mod_status(
                                &mod_id,
                                slot,
                                CommandStatus::Message(format!("No subagent called {title:?} yet")),
                                cx,
                            );
                        })
                        .log_err();
                    }
                });
            }
            ModEvent::RunCommand { command, input } => {
                self.run_mod_command(mod_id, Some(slot), &command, input, false, window, cx)
            }
            ModEvent::Route {
                prompt,
                run,
                new_conversation,
            } => self.route_mod_prompt(mod_id, slot, prompt, run, new_conversation, window, cx),
            ModEvent::Answer { ref prompt, .. } => {
                let prompt = prompt.clone();
                self.mod_ui.apply(&event);
                // A shared slot may have been filled by another conversation; its questions are
                // that conversation's to hear the answers to.
                let source = self.shared_mod_project(mod_id, cx).and_then(|key| {
                    ProjectModSlots::loaded(&key, cx)?
                        .source(mod_id, slot)
                        .map(str::to_string)
                });
                let delivered_elsewhere = source.is_some_and(|thread_key| {
                    self.open_mod_conversation(&thread_key, Some(prompt.clone()), false, window, cx)
                });
                if !delivered_elsewhere {
                    self.deliver_mod_message(&prompt, window, cx);
                }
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
            agent_mods::slot_view_key(mod_id, slot),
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
                    attention: agent_mods::slot_attention(
                        content,
                        &self.mod_ui,
                        mod_id,
                        SlotName::Panel,
                    ),
                })
            })
            .collect()
    }

    /// Resizes the side panel while its handle is dragged over the conversation and its panel.
    pub(crate) fn resize_mod_panel(
        &mut self,
        event: &DragMoveEvent<DraggedModPanel>,
        cx: &mut Context<Self>,
    ) {
        let bounds = event.bounds;
        // Every open conversation hears the drag; only the one under the pointer resizes.
        if !bounds.contains(&event.event.position) {
            return;
        }
        let width = panel_width_for_drag(
            ModPanelLayout::side(cx),
            f32::from(bounds.left()),
            f32::from(bounds.right()),
            f32::from(event.event.position.x),
        );
        ModPanelLayout::update(cx, |layout| layout.width = width);
        cx.notify();
    }

    fn set_mod_panel(&mut self, mod_id: Option<String>, collapsed: bool, cx: &mut Context<Self>) {
        if mod_id.is_some() {
            self.mod_ui.panel_mod = mod_id;
        }
        self.mod_ui.panel_collapsed = collapsed;
        cx.notify();
    }

    /// The side panel beside the conversation, on the right unless the user moved it. It shows one
    /// mod's panel at a time; the user picks which from its header, or from the icons when it's
    /// collapsed.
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
        let layout = ModPanelLayout::get(cx);
        let on_left = layout.side == ModPanelSide::Left;
        let (expand_icon, collapse_icon) = if on_left {
            (
                IconName::ThreadsSidebarLeftClosed,
                IconName::ThreadsSidebarLeftOpen,
            )
        } else {
            (
                IconName::ThreadsSidebarRightClosed,
                IconName::ThreadsSidebarRightOpen,
            )
        };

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
                    .map(|this| {
                        if on_left {
                            this.border_r_1()
                        } else {
                            this.border_l_1()
                        }
                    })
                    .border_color(border)
                    .child(
                        IconButton::new("mod-panel-expand", expand_icon)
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
                            .when(page.attention.is_some(), |button| {
                                button.icon_color(Color::Warning)
                            })
                            .toggle_state(index == selected_index)
                            .tooltip(Tooltip::text(match &page.attention {
                                Some(attention) => format!("{} · {attention}", page.name),
                                None => page.name.to_string(),
                            }))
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
                IconButton::new("mod-panel-move", IconName::ArrowRightLeft)
                    .icon_size(IconSize::Small)
                    .icon_color(Color::Muted)
                    .tooltip(Tooltip::text(if on_left {
                        "Move Side Panel to the Right"
                    } else {
                        "Move Side Panel to the Left"
                    }))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        ModPanelLayout::update(cx, |layout| {
                            layout.side = if on_left {
                                ModPanelSide::Right
                            } else {
                                ModPanelSide::Left
                            };
                        });
                        cx.notify();
                    })),
            )
            .child(
                IconButton::new("mod-panel-collapse", collapse_icon)
                    .icon_size(IconSize::Small)
                    .icon_color(Color::Muted)
                    .tooltip(Tooltip::text("Collapse Side Panel"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_mod_panel(None, true, cx);
                    })),
            );

        let page = pages.swap_remove(selected_index.min(pages.len() - 1));
        let plain = page.content.plain;
        let view = self.slot_view(&page.mod_id, page.name, SlotName::Panel, page.content, cx);
        let font_size = ModPanelLayout::font_size(cx);
        let focus_handle = self.mod_panel_focus_handle.clone();
        let panel = v_flex()
            .id("mod-panel")
            .relative()
            .w(px(layout.width))
            .flex_none()
            .h_full()
            // Zooming while the panel has focus sizes the panel alone, and the agent panel's
            // zoom leaves it as it is.
            .track_focus(&focus_handle)
            .on_mouse_down(gpui::MouseButton::Left, {
                let focus_handle = focus_handle.clone();
                move |_, window, cx| {
                    if !focus_handle.contains_focused(window, cx) {
                        focus_handle.focus(window, cx);
                    }
                }
            })
            .on_action(cx.listener(|_, _: &IncreaseBufferFontSize, _, cx| {
                ModPanelLayout::zoom(cx, Some(1.));
                cx.notify();
            }))
            .on_action(cx.listener(|_, _: &DecreaseBufferFontSize, _, cx| {
                ModPanelLayout::zoom(cx, Some(-1.));
                cx.notify();
            }))
            .on_action(cx.listener(|_, _: &ResetBufferFontSize, _, cx| {
                ModPanelLayout::zoom(cx, None);
                cx.notify();
            }))
            .map(|this| {
                if on_left {
                    this.border_r_1()
                } else {
                    this.border_l_1()
                }
            })
            .border_color(border)
            .child(
                div()
                    .id("mod-panel-resize-handle")
                    .absolute()
                    .top_0()
                    .map(|this| {
                        if on_left {
                            this.right(px(-RESIZE_HANDLE_WIDTH / 2.))
                        } else {
                            this.left(px(-RESIZE_HANDLE_WIDTH / 2.))
                        }
                    })
                    .w(px(RESIZE_HANDLE_WIDTH))
                    .h_full()
                    .cursor_col_resize()
                    .block_mouse_except_scroll()
                    .on_click(cx.listener(|_, event: &gpui::ClickEvent, _, cx| {
                        if event.click_count() >= 2 {
                            ModPanelLayout::update(cx, |layout| {
                                layout.width = DEFAULT_PANEL_WIDTH;
                            });
                            cx.notify();
                        }
                        cx.stop_propagation();
                    }))
                    .on_drag(DraggedModPanel, |_, _, _, cx| cx.new(|_| DraggedModPanel)),
            )
            .child(header)
            .child(
                // The scrolling content is placed absolutely so that its height never counts
                // toward the panel's: a long panel would otherwise grow the conversation past
                // the window and push the composer's toolbar out of view.
                div().flex_1().min_h_0().relative().child(
                    div()
                        .id("mod-panel-content")
                        .absolute()
                        .inset_0()
                        .when(!plain, |this| this.p_2())
                        .overflow_y_scroll()
                        .child(view),
                ),
            );
        Some(
            WithRemSize::new(font_size)
                .flex_none()
                .h_full()
                .child(panel)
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
                .children(page.attention.clone().map(attention_badge))
                .into_any_element();
        }

        if pages.len() <= MAX_PICKER_BUTTONS {
            return h_flex()
                .gap_0p5()
                .min_w_0()
                .children(pages.iter().enumerate().map(|(index, page)| {
                    let mod_id = page.mod_id.clone();
                    h_flex()
                        .gap_0p5()
                        .child(
                            Button::new(("mod-panel-pick", index), page.name.clone())
                                .style(ButtonStyle::Subtle)
                                .selected_style(ButtonStyle::Tinted(TintColor::Accent))
                                .toggle_state(index == selected_index)
                                .label_size(LabelSize::Small)
                                .start_icon(Icon::new(page.icon).size(IconSize::XSmall))
                                .when_some(page.attention.clone(), |button, attention| {
                                    button.tooltip(Tooltip::text(attention))
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.set_mod_panel(Some(mod_id.clone()), false, cx);
                                })),
                        )
                        .when(page.attention.is_some(), |this| {
                            this.child(
                                Icon::new(IconName::Circle)
                                    .size(IconSize::XSmall)
                                    .color(Color::Warning),
                            )
                        })
                }))
                .into_any_element();
        }

        let selected = &pages[selected_index.min(pages.len() - 1)];
        let entries = pages
            .iter()
            .map(|page| {
                let name = match &page.attention {
                    Some(attention) => SharedString::from(format!("{} · {attention}", page.name)),
                    None => page.name.clone(),
                };
                (page.mod_id.clone(), name)
            })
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

    /// Opens a file named by a mod, relative to the project's folder unless it's absolute.
    pub(crate) fn open_mod_file(
        &mut self,
        path: &str,
        line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = PathBuf::from(path);
        let abs_path = if path.is_absolute() {
            path
        } else {
            match self.project_dir(cx) {
                Some(project_dir) => project_dir.join(path),
                None => return,
            }
        };
        let point = line.map(|line| language::Point::new(line.saturating_sub(1), 0));
        self.workspace
            .update(cx, |workspace, cx| {
                crate::open_abs_path_at_point(workspace, abs_path, point, window, cx);
            })
            .log_err();
    }

    fn set_mod_status(
        &mut self,
        mod_id: &str,
        slot: SlotName,
        status: CommandStatus,
        cx: &mut Context<Self>,
    ) {
        self.mod_commands
            .status
            .insert((mod_id.to_string(), slot), status);
        cx.notify();
    }

    /// Sends a prompt to the conversation that coordinates `run`, or starts one: a new
    /// conversation that's then linked to the run, so later prompts and the run's own buttons
    /// reach it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn route_mod_prompt(
        &mut self,
        mod_id: &str,
        slot: SlotName,
        prompt: Option<String>,
        run: Option<String>,
        new_conversation: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project_key = self.mod_project_key(cx);
        let linked = match (&run, &project_key) {
            (Some(run), Some(key)) if !new_conversation => ProjectModSlots::get(key, cx)
                .run_conversation(run)
                .map(str::to_string),
            _ => None,
        };
        if let Some(thread_key) = linked
            && self.open_mod_conversation(&thread_key, prompt.clone(), true, window, cx)
        {
            return;
        }
        let Some(prompt) = prompt else {
            let run = run.unwrap_or_default();
            self.set_mod_status(
                mod_id,
                slot,
                CommandStatus::Failed(format!("No conversation is coordinating {run} yet.")),
                cx,
            );
            return;
        };
        let link = run.zip(project_key);
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            let Some(workspace) = workspace.upgrade() else {
                return;
            };
            let Some(panel) = workspace.read(cx).panel::<AgentPanel>(cx) else {
                return;
            };
            workspace.update(cx, |workspace, cx| {
                workspace.focus_panel::<AgentPanel>(window, cx);
            });
            let title = link
                .as_ref()
                .map(|(run, _)| SharedString::from(format!("Run {run}")));
            let thread_id = panel.update(cx, |panel, cx| {
                let agent = panel.selected_agent(cx);
                let thread_id = panel.create_thread_with_options(
                    CreateThreadOptions {
                        title,
                        initial_content: Some(AgentInitialContent::ContentBlock {
                            blocks: vec![acp_v2::ContentBlock::Text(acp_v2::TextContent::new(
                                prompt,
                            ))],
                            auto_submit: true,
                        }),
                        ..CreateThreadOptions::default()
                    },
                    AgentThreadSource::AgentPanel,
                    window,
                    cx,
                );
                panel.load_agent_thread(
                    agent,
                    thread_id,
                    None,
                    None,
                    true,
                    AgentThreadSource::AgentPanel,
                    window,
                    cx,
                );
                thread_id
            });
            if let Some((run, project_key)) = link {
                ProjectModSlots::update(&project_key, cx, |shared| {
                    shared.link_run(&run, &thread_id.to_key_string());
                    true
                });
            }
        });
    }

    /// Sends `prompt` (if any) to another conversation of this project, opening it in the agent
    /// panel when `show` is set or when it isn't loaded. Returns false when that conversation is
    /// gone.
    fn open_mod_conversation(
        &mut self,
        thread_key: &str,
        prompt: Option<String>,
        show: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(thread_id) = ThreadId::from_key_string(thread_key) else {
            return false;
        };
        if thread_id == self.root_thread_id {
            if let Some(prompt) = prompt {
                self.deliver_mod_message(&prompt, window, cx);
            }
            return true;
        }
        let Some(agent) = ThreadMetadataStore::try_global(cx).and_then(|store| {
            store
                .read(cx)
                .entry(thread_id)
                .filter(|metadata| !metadata.archived)
                .map(|metadata| Agent::from(metadata.agent_id.clone()))
        }) else {
            return false;
        };
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            let Some(workspace) = workspace.upgrade() else {
                return;
            };
            let Some(panel) = workspace.read(cx).panel::<AgentPanel>(cx) else {
                return;
            };
            let is_open = panel
                .read(cx)
                .conversation_view_for_id(&thread_id, cx)
                .is_some();
            if show {
                workspace.update(cx, |workspace, cx| {
                    workspace.focus_panel::<AgentPanel>(window, cx);
                });
            }
            if show || !is_open {
                panel.update(cx, |panel, cx| {
                    panel.load_agent_thread(
                        agent,
                        thread_id,
                        None,
                        None,
                        show,
                        AgentThreadSource::AgentPanel,
                        window,
                        cx,
                    );
                });
            }
            if let Some(prompt) = prompt {
                deliver_when_open(panel, thread_id, prompt, window, cx);
            }
        });
        true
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_width_follows_the_handle_within_limits() {
        // A conversation from x = 100 to x = 1100.
        assert_eq!(
            panel_width_for_drag(ModPanelSide::Right, 100., 1100., 700.),
            400.
        );
        assert_eq!(
            panel_width_for_drag(ModPanelSide::Left, 100., 1100., 500.),
            400.
        );
        assert_eq!(
            panel_width_for_drag(ModPanelSide::Right, 100., 1100., 1050.),
            MIN_PANEL_WIDTH
        );
        assert_eq!(
            panel_width_for_drag(ModPanelSide::Right, 100., 1100., 150.),
            1000. - MIN_CONVERSATION_WIDTH
        );
        assert_eq!(
            panel_width_for_drag(ModPanelSide::Left, 100., 1100., 1090.),
            1000. - MIN_CONVERSATION_WIDTH
        );
        // Too narrow for both: the panel keeps its minimum.
        assert_eq!(
            panel_width_for_drag(ModPanelSide::Left, 0., 400., 300.),
            MIN_PANEL_WIDTH
        );
    }
}
