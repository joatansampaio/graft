mod commands;
mod content;
mod mcp_server;
mod project_slots;
mod projectless;
mod slot_view;
// Decodes with Media Foundation; other platforms don't offer the tool yet.
#[cfg(windows)]
mod video;
mod visualization;

pub use commands::*;
pub use content::*;
pub use mcp_server::{MCP_SERVER_FLAG, run_mcp_server_if_invoked};
pub use project_slots::*;
pub use projectless::*;
pub use slot_view::{
    ModEvent, ModInputs, ModUiState, SlotView, mock_code_review, mock_decision_inbox, mock_issue,
    mock_layout, mock_release_checklist, mock_review_board, mock_work_items, pending_questions,
    slot_attention, slot_view_key,
};
pub use visualization::*;

use anyhow::{Context as _, Result, ensure};
use collections::{BTreeMap, HashSet};
use db::kvp::KeyValueStore;
use fs::Fs;
use futures::StreamExt as _;
use gpui::{App, AppContext as _, BorrowAppContext as _, Global, Task, TaskExt as _};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use util::ResultExt as _;

/// The name agents see for the MCP server that fills mod slots.
pub const MCP_SERVER_NAME: &str = "graft_mods";
pub const SET_SLOT_TOOL_NAME: &str = "set_mod_slot";
pub const UPDATE_CARDS_TOOL_NAME: &str = "update_mod_cards";
pub const SAVE_MOD_TOOL_NAME: &str = "save_mod";
pub const GUIDE_TOOL_NAME: &str = "mod_guide";
pub const INSTRUCTIONS_TOOL_NAME: &str = "mod_instructions";

const KVP_NAMESPACE: &str = "agent_mods";
const HIDDEN_MODS_KEY: &str = "hidden";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SlotName {
    /// A slim strip right above the message box, for a few facts that matter on every turn.
    Band,
    /// The collapsible side panel on the right of the conversation, for richer content such as
    /// cards, lists and tabs. When several mods use it, the user picks which one to show.
    Panel,
}

impl SlotName {
    pub fn label(self) -> &'static str {
        match self {
            SlotName::Band => "band",
            SlotName::Panel => "panel",
        }
    }
}

/// Show content in one of Graft's mod slots for this conversation, or clear it.
///
/// Only use mod ids and slots that the server instructions list. The content replaces whatever the
/// mod showed in that slot before; pass `content: null` to clear it. Call mod_guide first if you
/// haven't, for the components and examples.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SetSlotInput {
    /// The id of the mod the content belongs to.
    pub mod_id: String,
    /// Where to show the content.
    pub slot: SlotName,
    /// What to show, or null to clear the slot.
    pub content: Option<SlotContent>,
}

/// Add, change or remove cards in one cards block of a mod's slot, without resending the slot.
///
/// Made for work that runs a while: give each piece of work a card, and have whoever does it (you,
/// or a subagent you hand the mod_id, slot, cards_id and card id to) update its card as it goes.
/// Cards are matched by id; fields left out of a change keep their value. If the slot has no block
/// with that cards_id yet, Graft adds one at the end.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UpdateCardsInput {
    pub mod_id: String,
    pub slot: SlotName,
    /// The `id` of the cards block.
    pub cards_id: String,
    /// Cards to add or change.
    #[serde(default)]
    pub upsert: Vec<CardPatch>,
    /// Ids of cards to remove.
    #[serde(default)]
    pub remove: Vec<String>,
}

impl UpdateCardsInput {
    pub fn validate(&self) -> Result<()> {
        ensure!(!self.cards_id.trim().is_empty(), "cards_id can't be empty");
        ensure!(
            !self.upsert.is_empty() || !self.remove.is_empty(),
            "give at least one card to upsert or remove"
        );
        for patch in &self.upsert {
            patch.validate()?;
        }
        Ok(())
    }
}

/// A change to a slot, read back from an agent's tool call.
#[derive(Clone, Debug, PartialEq)]
pub enum SlotUpdate {
    Set {
        mod_id: String,
        slot: SlotName,
        content: Option<SlotContent>,
    },
    Cards(UpdateCardsInput),
}

impl SlotUpdate {
    /// The mod and slot the change is for.
    pub fn target(&self) -> (&str, SlotName) {
        match self {
            SlotUpdate::Set { mod_id, slot, .. } => (mod_id, *slot),
            SlotUpdate::Cards(input) => (&input.mod_id, input.slot),
        }
    }
}

/// Reads a slot change out of a finished tool call.
///
/// Agents name MCP tools in their own way (Claude Code reports `mcp__graft_mods__set_mod_slot`,
/// other agents may report only a title), so a call also counts when its input has exactly the
/// tool's shape.
pub fn slot_update_from_tool_call(
    tool_name: Option<&str>,
    raw_input: Option<&serde_json::Value>,
) -> Option<SlotUpdate> {
    let raw_input = raw_input?;
    let object = raw_input.as_object()?;
    let has_only = |keys: &[&str], required: &[&str]| {
        required.iter().all(|key| object.contains_key(*key))
            && object.keys().all(|key| keys.contains(&key.as_str()))
    };
    let named = |tool: &str| tool_name.is_some_and(|name| name.ends_with(tool));

    if named(UPDATE_CARDS_TOOL_NAME)
        || has_only(
            &["mod_id", "slot", "cards_id", "upsert", "remove"],
            &["mod_id", "slot", "cards_id"],
        )
    {
        let mut raw_input = raw_input.clone();
        fit_text_limits(&mut raw_input);
        let input = serde_json::from_value::<UpdateCardsInput>(raw_input).ok()?;
        input.validate().ok()?;
        return Some(SlotUpdate::Cards(input));
    }
    if named(SET_SLOT_TOOL_NAME) || has_only(&["mod_id", "slot", "content"], &["mod_id", "slot"]) {
        let mut raw_input = raw_input.clone();
        fit_text_limits(&mut raw_input);
        let input = serde_json::from_value::<SetSlotInput>(raw_input).ok()?;
        if let Some(content) = &input.content {
            content.validate().ok()?;
        }
        return Some(SlotUpdate::Set {
            mod_id: input.mod_id,
            slot: input.slot,
            content: input.content,
        });
    }
    None
}

/// The latest content each mod put in each slot of one conversation.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModSlots {
    entries: Vec<(String, SlotName, SlotContent)>,
    /// How many agent changes each slot has had, so a command's result can step aside once the
    /// agent changes that slot again.
    generations: Vec<(String, SlotName, usize)>,
    /// The agent's card updates since it last set each slot, with the generation each one
    /// made, so they can apply on top of a command's result instead of hiding it.
    card_updates: Vec<(String, SlotName, usize, UpdateCardsInput)>,
    /// The generation at which the agent last set each slot.
    last_sets: Vec<(String, SlotName, usize)>,
}

impl ModSlots {
    /// The startup content of these mods, which a conversation's own slot changes are then
    /// applied on top of.
    pub fn with_startup<'a>(manifests: impl IntoIterator<Item = &'a ModManifest>) -> Self {
        let mut slots = Self::default();
        for manifest in manifests {
            for slot in [SlotName::Band, SlotName::Panel] {
                if let Some(content) = manifest.startup.get(slot) {
                    slots
                        .entries
                        .push((manifest.id.clone(), slot, content.clone()));
                }
            }
        }
        slots
    }

    pub fn apply(&mut self, update: SlotUpdate) {
        let (mod_id, slot) = match &update {
            SlotUpdate::Set { mod_id, slot, .. } => (mod_id, *slot),
            SlotUpdate::Cards(input) => (&input.mod_id, input.slot),
        };
        match self
            .generations
            .iter_mut()
            .find(|(entry_mod_id, entry_slot, _)| entry_mod_id == mod_id && *entry_slot == slot)
        {
            Some((_, _, generation)) => *generation += 1,
            None => self.generations.push((mod_id.clone(), slot, 1)),
        }
        let generation = self.generation(mod_id, slot);
        match &update {
            SlotUpdate::Set { mod_id, slot, .. } => {
                let (mod_id, slot) = (mod_id.clone(), *slot);
                self.card_updates
                    .retain(|(entry_mod_id, entry_slot, _, _)| {
                        !(*entry_mod_id == mod_id && *entry_slot == slot)
                    });
                self.last_sets.retain(|(entry_mod_id, entry_slot, _)| {
                    !(*entry_mod_id == mod_id && *entry_slot == slot)
                });
                self.last_sets.push((mod_id, slot, generation));
            }
            SlotUpdate::Cards(input) => {
                self.card_updates.push((
                    input.mod_id.clone(),
                    input.slot,
                    generation,
                    input.clone(),
                ));
            }
        }
        self.apply_unchanged_generation(update);
    }

    /// Shows a mod command's result, which it produced when the slot had `base_generation`
    /// agent changes, with the agent's card updates since then applied on top. When the agent
    /// set the whole slot since, its content wins and this does nothing.
    pub fn show_command_result(
        &mut self,
        mod_id: &str,
        slot: SlotName,
        base_generation: usize,
        content: Option<SlotContent>,
    ) {
        let last_set = self
            .last_sets
            .iter()
            .find(|(entry_mod_id, entry_slot, _)| entry_mod_id == mod_id && *entry_slot == slot)
            .map_or(0, |(_, _, generation)| *generation);
        if last_set > base_generation {
            return;
        }
        self.replace(mod_id, slot, content);
        let updates = self
            .card_updates
            .iter()
            .filter(|(entry_mod_id, entry_slot, generation, _)| {
                entry_mod_id == mod_id && *entry_slot == slot && *generation > base_generation
            })
            .map(|(_, _, _, input)| input.clone())
            .collect::<Vec<_>>();
        for input in updates {
            self.apply_unchanged_generation(SlotUpdate::Cards(input));
        }
    }

    pub fn generation(&self, mod_id: &str, slot: SlotName) -> usize {
        self.generations
            .iter()
            .find(|(entry_mod_id, entry_slot, _)| entry_mod_id == mod_id && *entry_slot == slot)
            .map_or(0, |(_, _, generation)| *generation)
    }

    /// Replaces a slot's content without counting it as an agent change, for a mod command's
    /// result.
    pub fn replace(&mut self, mod_id: &str, slot: SlotName, content: Option<SlotContent>) {
        self.apply_unchanged_generation(SlotUpdate::Set {
            mod_id: mod_id.to_string(),
            slot,
            content,
        });
    }

    fn apply_unchanged_generation(&mut self, update: SlotUpdate) {
        match update {
            SlotUpdate::Set {
                mod_id,
                slot,
                content,
            } => {
                let position = self.position(&mod_id, slot);
                match (position, content) {
                    (Some(position), Some(content)) => {
                        if let Some(entry) = self.entries.get_mut(position) {
                            entry.2 = content;
                        }
                    }
                    (Some(position), None) => {
                        self.entries.remove(position);
                    }
                    (None, Some(content)) => self.entries.push((mod_id, slot, content)),
                    (None, None) => {}
                }
            }
            SlotUpdate::Cards(input) => {
                let position = match self.position(&input.mod_id, input.slot) {
                    Some(position) => position,
                    None => {
                        self.entries.push((
                            input.mod_id.clone(),
                            input.slot,
                            SlotContent::default(),
                        ));
                        self.entries.len() - 1
                    }
                };
                if let Some(entry) = self.entries.get_mut(position) {
                    entry
                        .2
                        .apply_card_changes(&input.cards_id, &input.upsert, &input.remove);
                }
            }
        }
    }

    fn position(&self, mod_id: &str, slot: SlotName) -> Option<usize> {
        self.entries
            .iter()
            .position(|(entry_mod_id, entry_slot, _)| entry_mod_id == mod_id && *entry_slot == slot)
    }

    pub fn get(&self, mod_id: &str, slot: SlotName) -> Option<&SlotContent> {
        self.position(mod_id, slot)
            .and_then(|position| self.entries.get(position))
            .map(|(_, _, content)| content)
    }

    pub fn in_slot(&self, slot: SlotName) -> impl Iterator<Item = (&str, &SlotContent)> {
        self.entries
            .iter()
            .filter(move |(_, entry_slot, _)| *entry_slot == slot)
            .map(|(mod_id, _, content)| (mod_id.as_str(), content))
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Which conversations share a mod's slots.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModScope {
    /// Each conversation has its own slots, drawn from its own tool calls.
    #[default]
    Conversation,
    /// Every conversation in the project shares the mod's slots: a change made in any of them
    /// shows in all of them, even while that conversation isn't on screen, and is kept across
    /// restarts. Use it for boards that one coordinating conversation fills while the user looks
    /// at others. Answers to a shared slot's questions go to the conversation that last changed
    /// the slot.
    Project,
}

impl ModScope {
    pub fn is_conversation(&self) -> bool {
        *self == ModScope::Conversation
    }
}

/// A mod's `*.json` file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ModManifest {
    /// Unique id: lowercase letters, digits, `-` or `_`. Also the file name.
    pub id: String,
    /// Shown in Graft's Mods menu, the side panel's picker and on the mod's slots.
    pub name: String,
    /// What the mod is for, in a sentence.
    #[serde(default)]
    pub description: String,
    /// The mod's icon in the side panel's picker: a Graft icon name in snake_case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// The slots the mod may fill.
    pub slots: Vec<SlotName>,
    /// `conversation` (the default) gives every conversation its own slots; `project` shares
    /// them between every conversation in the project and keeps them across restarts.
    #[serde(default, skip_serializing_if = "ModScope::is_conversation")]
    pub scope: ModScope,
    /// What an agent in a future conversation should do: when to act, where the data comes from
    /// (name the MCP tools or files), exactly which components to show with which tones, which
    /// buttons and prompts to offer, when to update cards (and whether to hand cards to
    /// subagents), and when to clear the slot. Write it as a brief to a colleague.
    pub instructions: String,
    /// What the mod shows as soon as a conversation opens, before the agent does anything. Use it
    /// for a mod that should always be there, such as a side panel with a "Load my work" button
    /// or links the user always wants at hand. The agent replaces it with set_mod_slot, patches its
    /// cards with update_mod_cards, or hides it by clearing the slot.
    #[serde(default, skip_serializing_if = "ModStartup::is_empty")]
    pub startup: ModStartup,
    /// Programs the mod's buttons can run without involving the agent, by name. Use them for
    /// anything a button should do directly: fetch fresh data from an API and redraw the slot,
    /// change a record, run a script. Buttons and menu entries run one with `command`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub commands: BTreeMap<String, ModCommand>,
}

/// A program that a mod's buttons run directly. Graft runs it in the mods folder with these
/// environment variables: `GRAFT_MOD_ID`, `GRAFT_SLOT`, `GRAFT_INPUT` (the button's `input`, with
/// placeholders filled in), `GRAFT_PROJECT_DIR` (the project's first folder, when there is one),
/// `GRAFT_SESSION_ID` (the agent's id for the conversation, when it has one) and `GRAFT_CONTENT` (the slot's current content as JSON). Its standard output is empty or a
/// JSON object that says what to do next; see `CommandOutput`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ModCommand {
    /// The program and its arguments, such as `["python3", "my-mod/refresh.py"]`. Relative paths
    /// in arguments resolve against the mods folder, and a leading `~/` is the home folder.
    pub run: Vec<String>,
    /// The slot that the command's output changes. Defaults to the slot of the button that ran
    /// it, or the mod's only slot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<SlotName>,
    /// Shown in the slot while the command runs, such as "Refreshing…".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running_label: Option<String>,
    /// How long it may run before Graft stops it. Defaults to 60 seconds; at most 600.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
    /// Runs the command again this many seconds after each run, with the same input, while the
    /// conversation is on screen, so its data doesn't go stale. From 15 to 86400.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_seconds: Option<u64>,
    /// Files or folders whose changes run the command again, with the input of its last run,
    /// while the conversation is on screen, such as the folder where a mod's scripts keep
    /// state. Relative paths resolve against the mods folder, and a leading `~/` is the home
    /// folder. The command must not write to what it watches, or it runs again and again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub watch: Vec<String>,
}

pub const DEFAULT_COMMAND_TIMEOUT_SECONDS: u64 = 60;
const MAX_WATCHED_PATHS: usize = 8;
const MAX_COMMAND_TIMEOUT_SECONDS: u64 = 600;
pub(crate) const MIN_REFRESH_SECONDS: u64 = 15;
pub(crate) const MAX_REFRESH_SECONDS: u64 = 86_400;

/// Content a mod shows in every conversation until the agent changes it. It's static: buttons in
/// it send prompts that ask the agent for live data.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ModStartup {
    /// Shown in the band. Only for mods that declare the band slot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub band: Option<SlotContent>,
    /// Shown in the side panel, so the panel opens with every conversation. Only for mods that
    /// declare the panel slot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel: Option<SlotContent>,
    /// A command from the mod's `commands` that runs whenever a conversation opens, so the slot
    /// fills with live data without asking the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

impl ModStartup {
    pub fn is_empty(&self) -> bool {
        self.band.is_none() && self.panel.is_none() && self.command.is_none()
    }

    pub fn get(&self, slot: SlotName) -> Option<&SlotContent> {
        match slot {
            SlotName::Band => self.band.as_ref(),
            SlotName::Panel => self.panel.as_ref(),
        }
    }
}

/// Create or change one of the user's Graft mods. Use it when the user asks for a mod, or for
/// something they want shown around the conversation, such as a band with a ticket's status, a
/// side panel with their open work items, or cards that track reviews done by subagents.
///
/// A mod is a set of instructions for future agents, who carry them out with set_mod_slot and
/// update_mod_cards. Call mod_guide first for the components they can use. Graft saves the mod to
/// its mods folder and loads it right away, and new conversations get its instructions. This
/// conversation doesn't, so to try the mod the user starts a new conversation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SaveModInput {
    /// The mod.
    #[serde(rename = "mod")]
    pub manifest: ModManifest,
    /// Replace an existing mod with the same id. Only set it when the user asked to change that
    /// mod.
    #[serde(default)]
    pub replace: bool,
}

impl ModManifest {
    pub fn parse(text: &str) -> Result<Self> {
        let manifest: Self = serde_json::from_str(text).context("reading mod manifest")?;
        ensure!(
            !manifest.id.is_empty()
                && manifest
                    .id
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_'),
            "mod id {:?} must be lowercase letters, digits, '-' or '_'",
            manifest.id
        );
        ensure!(
            !manifest.name.trim().is_empty(),
            "mod {} has no name",
            manifest.id
        );
        ensure!(
            !manifest.slots.is_empty(),
            "mod {} declares no slots",
            manifest.id
        );
        ensure!(
            !manifest.instructions.trim().is_empty(),
            "mod {} has no instructions",
            manifest.id
        );
        if let Some(icon) = &manifest.icon {
            parse_icon(icon)?;
        }
        for (name, command) in &manifest.commands {
            validate_command_name(name)?;
            ensure!(
                command
                    .run
                    .first()
                    .is_some_and(|program| !program.trim().is_empty()),
                "mod {}'s command {name} has nothing to run",
                manifest.id
            );
            if let Some(slot) = command.slot {
                ensure!(
                    manifest.slots.contains(&slot),
                    "mod {}'s command {name} changes the {} but the mod doesn't declare that slot",
                    manifest.id,
                    slot.label()
                );
            }
            ensure!(
                command
                    .timeout_seconds
                    .is_none_or(|seconds| (1..=MAX_COMMAND_TIMEOUT_SECONDS).contains(&seconds)),
                "mod {}'s command {name} needs a timeout from 1 to {MAX_COMMAND_TIMEOUT_SECONDS} seconds",
                manifest.id
            );
            ensure!(
                command
                    .refresh_seconds
                    .is_none_or(
                        |seconds| (MIN_REFRESH_SECONDS..=MAX_REFRESH_SECONDS).contains(&seconds)
                    ),
                "mod {}'s command {name} can refresh every {MIN_REFRESH_SECONDS} to {MAX_REFRESH_SECONDS} seconds",
                manifest.id
            );
            ensure!(
                command.watch.len() <= MAX_WATCHED_PATHS
                    && command.watch.iter().all(|path| !path.trim().is_empty()),
                "mod {}'s command {name} can watch up to {MAX_WATCHED_PATHS} paths, none empty",
                manifest.id
            );
        }
        for slot in [SlotName::Band, SlotName::Panel] {
            if let Some(content) = manifest.startup.get(slot) {
                ensure!(
                    manifest.slots.contains(&slot),
                    "mod {} has startup content for the {} but doesn't declare that slot",
                    manifest.id,
                    slot.label()
                );
                let commands = content.validated_commands().with_context(|| {
                    format!(
                        "mod {}'s startup content for the {}",
                        manifest.id,
                        slot.label()
                    )
                })?;
                manifest.check_commands(&commands)?;
            }
        }
        if let Some(command) = &manifest.startup.command {
            manifest.check_commands([command])?;
            ensure!(
                manifest.command_slot(command, None).is_some(),
                "mod {}'s startup command {command} needs a `slot`, since the mod has several",
                manifest.id
            );
        }
        Ok(manifest)
    }

    /// Fails when content refers to commands the mod doesn't declare.
    pub fn check_commands<'a>(&self, names: impl IntoIterator<Item = &'a String>) -> Result<()> {
        for name in names {
            ensure!(
                self.commands.contains_key(name),
                "mod {} has no command {name:?}; declare it in the mod's `commands` (with save_mod) first",
                self.id
            );
        }
        Ok(())
    }

    /// The slot a command changes when it's run from `clicked_slot` (or on startup).
    pub fn command_slot(&self, name: &str, clicked_slot: Option<SlotName>) -> Option<SlotName> {
        let command = self.commands.get(name)?;
        command
            .slot
            .or(clicked_slot)
            .or_else(|| match self.slots.as_slice() {
                [slot] => Some(*slot),
                _ => None,
            })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct InstalledMod {
    pub manifest: ModManifest,
    pub path: PathBuf,
}

/// Where a command's path argument or watched path points: relative paths resolve against the
/// mods folder, and a leading `~/` is the home folder.
pub fn resolve_mod_path(mods_dir: &Path, path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => util::paths::home_dir().join(rest),
        None => mods_dir.join(path),
    }
}

pub fn mods_dir() -> PathBuf {
    paths::config_dir().join("mods")
}

/// Loads every `*.json` file in `dir`. Problems with single files are returned rather than
/// failing the whole load.
pub fn load_mods(dir: &Path) -> (Vec<InstalledMod>, Vec<String>) {
    let mut mods: Vec<InstalledMod> = Vec::new();
    let mut errors = Vec::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return (mods, errors),
        Err(error) => {
            errors.push(format!("reading {}: {error}", dir.display()));
            return (mods, errors);
        }
    };
    let mut paths = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect::<Vec<_>>();
    paths.sort();

    for path in paths {
        let manifest = std::fs::read_to_string(&path)
            .map_err(anyhow::Error::from)
            .and_then(|text| ModManifest::parse(&text));
        match manifest {
            Ok(manifest) => {
                if let Some(existing) = mods
                    .iter()
                    .find(|installed| installed.manifest.id == manifest.id)
                {
                    errors.push(format!(
                        "{}: mod id {:?} is already used by {}",
                        path.display(),
                        manifest.id,
                        existing.path.display()
                    ));
                    continue;
                }
                mods.push(InstalledMod { manifest, path });
            }
            Err(error) => errors.push(format!("{}: {error:#}", path.display())),
        }
    }
    (mods, errors)
}

pub struct AgentMods {
    mods: Vec<InstalledMod>,
    hidden: HashSet<String>,
    load_errors: Vec<String>,
    _watch_task: Task<()>,
}

impl Global for AgentMods {}

pub fn init(fs: Arc<dyn Fs>, cx: &mut App) {
    let hidden = KeyValueStore::global(cx)
        .scoped(KVP_NAMESPACE)
        .read(HIDDEN_MODS_KEY)
        .log_err()
        .flatten()
        .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).log_err())
        .unwrap_or_default();
    let watch_task = watch_mods_dir(fs, cx);
    cx.set_global(AgentMods {
        mods: Vec::new(),
        hidden: hidden.into_iter().collect(),
        load_errors: Vec::new(),
        _watch_task: watch_task,
    });
    AgentMods::reload(cx);
}

/// Reloads whenever a file in the mods folder changes, so a mod that an agent saves with
/// `save_mod` (or that the user edits) reaches new conversations without a manual reload.
fn watch_mods_dir(fs: Arc<dyn Fs>, cx: &mut App) -> Task<()> {
    let dir = mods_dir();
    cx.spawn(async move |cx| {
        // Watching needs the folder to exist, and an empty mods folder is harmless.
        if let Err(error) = fs.create_dir(&dir).await {
            log::error!("creating {}: {error:#}", dir.display());
            return;
        }
        let (mut events, _watcher) = fs.watch(&dir, Duration::from_millis(300)).await;
        while events.next().await.is_some() {
            cx.update(AgentMods::reload);
        }
    })
}

impl AgentMods {
    pub fn try_global(cx: &App) -> Option<&Self> {
        cx.try_global::<Self>()
    }

    pub fn mods(&self) -> &[InstalledMod] {
        &self.mods
    }

    pub fn load_errors(&self) -> &[String] {
        &self.load_errors
    }

    pub fn find(&self, mod_id: &str) -> Option<&InstalledMod> {
        self.mods
            .iter()
            .find(|installed| installed.manifest.id == mod_id)
    }

    pub fn is_hidden(&self, mod_id: &str) -> bool {
        self.hidden.contains(mod_id)
    }

    pub fn visible_manifests(&self) -> impl Iterator<Item = &ModManifest> {
        self.mods
            .iter()
            .map(|installed| &installed.manifest)
            .filter(|manifest| !self.hidden.contains(&manifest.id))
    }

    pub fn is_visible(&self, mod_id: &str) -> bool {
        self.find(mod_id).is_some() && !self.is_hidden(mod_id)
    }

    pub fn reload(cx: &mut App) {
        let dir = mods_dir();
        let load = cx.background_spawn(async move { load_mods(&dir) });
        cx.spawn(async move |cx| {
            let (mods, errors) = load.await;
            for error in &errors {
                log::error!("loading agent mods: {error}");
            }
            cx.update(|cx| {
                if cx.has_global::<Self>() {
                    cx.update_global(|this: &mut Self, _| {
                        this.mods = mods;
                        this.load_errors = errors;
                    });
                }
                cx.refresh_windows();
            });
        })
        .detach();
    }

    /// Installs these mods without reading the mods folder.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_for_tests(manifests: Vec<ModManifest>, cx: &mut App) {
        let mods = manifests
            .into_iter()
            .map(|manifest| InstalledMod {
                path: mods_dir().join(format!("{}.json", manifest.id)),
                manifest,
            })
            .collect();
        cx.set_global(AgentMods {
            mods,
            hidden: HashSet::default(),
            load_errors: Vec::new(),
            _watch_task: Task::ready(()),
        });
    }

    pub fn set_hidden(mod_id: &str, hidden: bool, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let hidden_ids = cx.update_global(|this: &mut Self, _| {
            if hidden {
                this.hidden.insert(mod_id.to_string());
            } else {
                this.hidden.remove(mod_id);
            }
            let mut hidden_ids = this.hidden.iter().cloned().collect::<Vec<_>>();
            hidden_ids.sort();
            hidden_ids
        });
        cx.refresh_windows();

        let payload = match serde_json::to_string(&hidden_ids) {
            Ok(payload) => payload,
            Err(error) => {
                log::error!("saving hidden agent mods: {error}");
                return;
            }
        };
        let kvp = KeyValueStore::global(cx);
        cx.background_spawn(async move {
            kvp.scoped(KVP_NAMESPACE)
                .write(HIDDEN_MODS_KEY.to_string(), payload)
                .await
        })
        .detach_and_log_err(cx);
    }

    /// The command that starts the mods MCP server for a new agent session: this same binary,
    /// run in its `--mods-mcp` mode. Hidden mods are left out so agents don't spend effort on them.
    pub fn mcp_server_command(&self) -> Result<(PathBuf, Vec<String>)> {
        let executable = std::env::current_exe().context("finding Graft's executable")?;
        let mut args = vec![
            MCP_SERVER_FLAG.to_string(),
            "--mods-dir".to_string(),
            mods_dir().to_string_lossy().into_owned(),
        ];
        let mut hidden = self.hidden.iter().collect::<Vec<_>>();
        hidden.sort();
        for mod_id in hidden {
            args.push("--hide".to_string());
            args.push(mod_id.clone());
        }
        Ok((executable, args))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use collections::BTreeSet;
    use serde_json::json;

    #[test]
    fn mock_contents_are_valid() {
        for content in [
            mock_issue(),
            mock_code_review(),
            mock_release_checklist(),
            mock_review_board(),
            mock_work_items(),
            mock_decision_inbox(),
            mock_layout(),
        ] {
            content.validate().expect("mock content should be valid");
        }
    }

    #[test]
    fn reads_slot_updates_from_named_and_shaped_tool_calls() {
        let input = json!({
            "mod_id": "issue-tracker",
            "slot": "band",
            "content": {"title": "PRJ-12", "items": [{"type": "pill", "label": "Open"}]}
        });
        let expected = SlotUpdate::Set {
            mod_id: "issue-tracker".into(),
            slot: SlotName::Band,
            content: Some(SlotContent {
                title: Some("PRJ-12".into()),
                items: vec![SlotItem::Pill(PillData {
                    label: "Open".into(),
                    tone: Tone::Neutral,
                    icon: None,
                    ..PillData::default()
                })],
                ..SlotContent::default()
            }),
        };
        assert_eq!(
            slot_update_from_tool_call(Some("mcp__graft_mods__set_mod_slot"), Some(&input)),
            Some(expected.clone())
        );
        assert_eq!(
            slot_update_from_tool_call(None, Some(&input)),
            Some(expected)
        );

        let unrelated = json!({"mod_id": "x", "slot": "band", "path": "/tmp"});
        assert_eq!(slot_update_from_tool_call(None, Some(&unrelated)), None);

        let clear = json!({"mod_id": "issue-tracker", "slot": "band", "content": null});
        assert_eq!(
            slot_update_from_tool_call(None, Some(&clear)),
            Some(SlotUpdate::Set {
                mod_id: "issue-tracker".into(),
                slot: SlotName::Band,
                content: None,
            })
        );

        let cards = json!({
            "mod_id": "reviews", "slot": "panel", "cards_id": "reviews",
            "upsert": [{"id": "kr-1", "status": {"label": "Running", "tone": "accent"}, "progress": 0.5}]
        });
        assert!(matches!(
            slot_update_from_tool_call(None, Some(&cards)),
            Some(SlotUpdate::Cards(_))
        ));
        let bad_cards = json!({
            "mod_id": "reviews", "slot": "panel", "cards_id": "reviews",
            "upsert": [{"id": "kr-1", "progress": 3.0}]
        });
        assert_eq!(slot_update_from_tool_call(None, Some(&bad_cards)), None);
    }

    #[test]
    fn rejects_invalid_content() {
        let parse = |value: serde_json::Value| {
            serde_json::from_value::<SlotContent>(value).expect("content should parse")
        };
        let nested_tabs = parse(json!({"items": [{"type": "tabs", "tabs": [
            {"label": "A", "items": [{"type": "tabs", "tabs": [{"label": "B", "items": []}]}]}
        ]}]}));
        assert!(nested_tabs.validate().is_err());

        let bad_url = parse(json!({"url": "file:///etc/passwd"}));
        assert!(bad_url.validate().is_err());

        let bad_icon = parse(json!({"icon": "not_an_icon"}));
        assert!(bad_icon.validate().is_err());

        let bad_progress = parse(json!({"items": [{"type": "progress", "value": 1.5}]}));
        assert!(bad_progress.validate().is_err());

        let both_targets = parse(json!({"actions": [
            {"label": "Go", "prompt": "do it", "url": "https://example.com"}
        ]}));
        assert!(both_targets.validate().is_err());

        let short_row = parse(json!({"items": [
            {"type": "table", "columns": ["A", "B"], "rows": [["1"]]}
        ]}));
        assert!(short_row.validate().is_err());

        let duplicate_cards = parse(json!({"items": [{"type": "cards", "id": "c", "cards": [
            {"id": "1", "title": "One"}, {"id": "1", "title": "Again"}
        ]}]}));
        assert!(duplicate_cards.validate().is_err());

        let nested = |levels: usize| {
            let mut item = json!({"type": "box", "items": []});
            for _ in 1..levels {
                item = json!({"type": "box", "items": [item]});
            }
            parse(json!({ "items": [item] }))
        };
        assert!(nested(8).validate().is_ok());
        assert!(nested(9).validate().is_err());
    }

    #[test]
    fn layout_primitives_are_checked() {
        let content = |items: serde_json::Value| {
            serde_json::from_value::<SlotContent>(json!({ "plain": true, "items": items }))
                .expect("content parses")
        };
        let valid = content(json!([
            {"type": "box", "id": "lane", "direction": "row", "gap": "md", "padding": "sm",
             "align": "center", "justify": "between", "wrap": true, "grow": true, "width": 240,
             "border": "warning", "background": "surface", "rounded": true,
             "action": {"label": "Open", "url": "https://example.com"}, "tooltip": "Open it",
             "items": [
                {"type": "icon", "name": "sparkle", "size": "lg", "color": "#8b5a2b"},
                {"type": "text", "text": "KR-715", "size": "xl", "weight": "bold", "mono": true,
                 "truncate": true, "color": "teal"},
                {"type": "spacer"},
                {"type": "box", "width": "full", "border": true, "background": "#123456", "items": []}
             ]},
            {"type": "text", "text": "Old style still works", "style": "mono", "tone": "muted"}
        ]));
        valid.validate().expect("layout is valid");
        assert!(valid.plain);

        for bad in [
            json!([{"type": "box", "width": 0, "items": []}]),
            json!([{"type": "box", "width": 5000, "items": []}]),
            json!([{"type": "box", "background": "plaid", "items": []}]),
            json!([{"type": "box", "border": "plaid", "items": []}]),
            json!([{"type": "box", "action": {"label": "Go", "url": "file:///etc"}, "items": []}]),
            json!([{"type": "icon", "name": "no_such_icon"}]),
            json!([{"type": "text", "text": "x", "color": "plaid"}]),
            json!([{"type": "cards", "id": "c", "cards": [{"id": "a", "title": "A",
                    "items": [{"type": "icon", "name": "no_such_icon"}]}]}]),
            json!([{"type": "list", "rows": [{"title": "A",
                    "items": [{"type": "text", "text": "x", "color": "plaid"}]}]}]),
        ] {
            let description = bad.to_string();
            assert!(
                serde_json::from_value::<SlotContent>(json!({ "items": bad }))
                    .map_or(true, |content| content.validate().is_err()),
                "{description}"
            );
        }
    }

    #[test]
    fn select_actions_are_checked() {
        let content = |actions: serde_json::Value| {
            serde_json::from_value::<SlotContent>(json!({"items": [
                {"type": "select", "id": "reviews", "style": "dropdown", "multiple": true,
                 "options": [{"label": "KR-715"}], "actions": actions}
            ]}))
            .expect("content parses")
        };
        let valid = content(json!([
            {"label": "Address", "prompt": "Address {{input.reviews}}"},
            {"label": "Resolve", "command": "resolve", "input": "{{input.reviews}}"}
        ]));
        assert_eq!(
            valid
                .validated_commands()
                .expect("valid")
                .into_iter()
                .collect::<Vec<_>>(),
            ["resolve"]
        );
        assert!(
            content(json!([{"label": "Bad", "url": "file:///etc"}]))
                .validate()
                .is_err()
        );
    }

    #[test]
    fn items_inside_cards_and_rows_get_their_placeholders() {
        let mut items = serde_json::from_value::<Vec<SlotItem>>(json!([
            {"type": "box", "action": {"label": "Open", "prompt": "Open {{card.id}}"}, "items": [
                {"type": "button", "label": "Fix", "run": "run-{{card.id}}", "prompt": "Fix {{card.title}}"},
                {"type": "menu", "label": "More", "entries": [
                    {"label": "Show", "open": {"path": "src/{{card.id}}.rs", "line": 3}}
                ]}
            ]}
        ]))
        .expect("items parse");
        let card = Card {
            id: "kr-715".into(),
            title: "KR-715".into(),
            ..Card::default()
        };
        expand_item_actions(&mut items, &|text| expand_card_prompt(text, &card));
        let SlotItem::Box(data) = &items[0] else {
            panic!("expected a box");
        };
        assert_eq!(
            data.action
                .as_ref()
                .and_then(|action| action.prompt.as_deref()),
            Some("Open kr-715")
        );
        let SlotItem::Button(button) = &data.items[0] else {
            panic!("expected a button");
        };
        assert_eq!(button.run.as_deref(), Some("run-kr-715"));
        assert_eq!(button.prompt.as_deref(), Some("Fix KR-715"));
        let SlotItem::Menu { entries, .. } = &data.items[1] else {
            panic!("expected a menu");
        };
        assert_eq!(
            entries[0].open.as_ref().map(|open| open.path.as_str()),
            Some("src/kr-715.rs")
        );
    }

    #[test]
    fn card_updates_reach_cards_inside_boxes() {
        let mut content: SlotContent = serde_json::from_value(serde_json::json!({"items": [
            {"type": "box", "items": [
                {"type": "cards", "id": "work", "cards": [{"id": "one", "title": "One"}]}
            ]}
        ]}))
        .expect("content parses");
        content.apply_card_changes(
            "work",
            &[CardPatch {
                id: "one".into(),
                body: Some("Fixed".into()),
                ..CardPatch::default()
            }],
            &[],
        );
        assert_eq!(content.items.len(), 1);
        let blocks = content.cards_blocks_mut();
        assert_eq!(blocks[0].cards[0].body.as_deref(), Some("Fixed"));
    }

    #[test]
    fn styles_and_clickable_stats_are_checked() {
        let parse = |style: serde_json::Value| {
            let content: SlotContent = serde_json::from_value(serde_json::json!({"items": [
                {"type": "stat", "label": "Over", "value": "2", "style": style,
                 "action": {"label": "Show", "command": "refresh", "input": "red"}},
                {"type": "list", "dividers": true, "rows": [{"title": "One", "style": style}]},
                {"type": "box", "style": style},
                {"type": "progress", "value": 0.5, "color": "orange"},
            ]}))
            .expect("content parses");
            content.validate()
        };
        parse(serde_json::json!({
            "gradient": {"from": "red", "to": "transparent", "angle": 90}, "strength": 0.3,
            "border": "error", "accent": "#ff8800", "corners": "md", "padding": "md",
            "shadow": true, "glow": "warning"
        }))
        .expect("a full style is valid");
        for bad in [
            serde_json::json!({"background": "mauvelous"}),
            serde_json::json!({"accent": "transparent"}),
            serde_json::json!({"strength": 2}),
            serde_json::json!({"gradient": {"from": "red", "to": "nope"}}),
            serde_json::json!({"gradient": {"from": "red", "to": "blue", "angle": 900}}),
        ] {
            assert!(parse(bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn mod_slots_replace_clear_and_patch_cards() {
        let mut slots = ModSlots::default();
        let content = |title: &str| SlotContent {
            title: Some(title.into()),
            ..SlotContent::default()
        };
        let set = |mod_id: &str, content: Option<SlotContent>| SlotUpdate::Set {
            mod_id: mod_id.into(),
            slot: SlotName::Band,
            content,
        };
        slots.apply(set("a", Some(content("first"))));
        slots.apply(set("b", Some(content("other"))));
        slots.apply(set("a", Some(content("second"))));
        let titles = slots
            .in_slot(SlotName::Band)
            .map(|(mod_id, content)| (mod_id, content.title.as_deref()))
            .collect::<Vec<_>>();
        assert_eq!(titles, [("a", Some("second")), ("b", Some("other"))]);
        slots.apply(set("a", None));
        assert_eq!(slots.in_slot(SlotName::Band).count(), 1);

        let patch = |id: &str, status: &str| CardPatch {
            id: id.into(),
            status: Some(CardStatus {
                label: status.into(),
                tone: Tone::Accent,
                color: None,
            }),
            ..CardPatch::default()
        };
        slots.apply(SlotUpdate::Cards(UpdateCardsInput {
            mod_id: "reviews".into(),
            slot: SlotName::Panel,
            cards_id: "reviews".into(),
            upsert: vec![patch("one", "Queued"), patch("two", "Queued")],
            remove: Vec::new(),
        }));
        slots.apply(SlotUpdate::Cards(UpdateCardsInput {
            mod_id: "reviews".into(),
            slot: SlotName::Panel,
            cards_id: "reviews".into(),
            upsert: vec![CardPatch {
                progress: Some(0.5),
                busy: Some(true),
                ..patch("one", "Running")
            }],
            remove: vec!["two".into()],
        }));
        let mut panel = slots
            .get("reviews", SlotName::Panel)
            .cloned()
            .expect("cards create the slot");
        let blocks = panel.cards_blocks_mut();
        assert_eq!(blocks.len(), 1);
        let cards = &blocks[0].cards;
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].title, "one");
        assert_eq!(cards[0].progress, Some(0.5));
        assert!(cards[0].busy);
        assert_eq!(
            cards[0].status.as_ref().map(|status| status.label.as_str()),
            Some("Running")
        );
    }

    #[test]
    fn card_updates_apply_on_top_of_a_command_result() {
        let panel = SlotName::Panel;
        let command_content = SlotContent {
            title: Some("My work".into()),
            ..SlotContent::default()
        };
        let card_update = |status: &str| {
            SlotUpdate::Cards(UpdateCardsInput {
                mod_id: "work".into(),
                slot: panel,
                cards_id: "items".into(),
                upsert: vec![CardPatch {
                    id: "kr-1".into(),
                    title: Some("KR-1".into()),
                    status: Some(CardStatus {
                        label: status.into(),
                        tone: Tone::Accent,
                        color: None,
                    }),
                    ..CardPatch::default()
                }],
                remove: Vec::new(),
            })
        };

        let mut slots = ModSlots::default();
        slots.apply(card_update("Analyzing"));
        slots.show_command_result("work", panel, 0, Some(command_content.clone()));
        let mut shown = slots.get("work", panel).cloned().expect("the panel shows");
        assert_eq!(shown.title.as_deref(), Some("My work"));
        assert_eq!(
            shown.cards_blocks_mut()[0].cards[0]
                .status
                .as_ref()
                .map(|status| status.label.as_str()),
            Some("Analyzing"),
            "a card update after the command's run shows on top of its panel"
        );

        let mut slots = ModSlots::default();
        slots.apply(card_update("Analyzing"));
        slots.show_command_result("work", panel, 1, Some(command_content.clone()));
        let mut shown = slots.get("work", panel).cloned().expect("the panel shows");
        assert!(
            shown.cards_blocks_mut().is_empty(),
            "a card update the command's run already saw isn't applied twice"
        );

        let mut slots = ModSlots::default();
        slots.apply(SlotUpdate::Set {
            mod_id: "work".into(),
            slot: panel,
            content: Some(SlotContent {
                title: Some("From the agent".into()),
                ..SlotContent::default()
            }),
        });
        slots.show_command_result("work", panel, 0, Some(command_content));
        assert_eq!(
            slots
                .get("work", panel)
                .and_then(|content| content.title.as_deref()),
            Some("From the agent"),
            "the agent setting the whole slot since wins"
        );
    }

    #[test]
    fn expands_prompt_placeholders() {
        let block = CardsBlock {
            id: "reviews".into(),
            cards: vec![
                Card {
                    id: "kr-1".into(),
                    title: "Export retries".into(),
                    status: Some(CardStatus {
                        label: "Done".into(),
                        tone: Tone::Success,
                        color: None,
                    }),
                    ..Card::default()
                },
                Card {
                    id: "kr-2".into(),
                    title: "Batch dropdown".into(),
                    ..Card::default()
                },
            ],
            ..CardsBlock::default()
        };
        let none = BTreeSet::default();
        assert_eq!(
            expand_cards_prompt("{{count}}: {{selected_ids}}", &block, &none),
            "2: kr-1, kr-2"
        );
        let one = BTreeSet::from_iter(["kr-2".to_string()]);
        assert_eq!(
            expand_cards_prompt("{{selected_count}}\n{{selected}}", &block, &one),
            "1\n- Batch dropdown (kr-2)"
        );
        assert_eq!(
            expand_card_prompt("Fix {{card.title}} ({{card.status}})", &block.cards[0]),
            "Fix Export retries (Done)"
        );
        let row = ListRow {
            title: "NMO-1".into(),
            ..ListRow::default()
        };
        assert_eq!(expand_row_prompt("Open {{row.id}}", &row), "Open NMO-1");
    }

    #[test]
    fn placeholders_fill_once_and_fall_back_to_all_cards() {
        let block = CardsBlock {
            id: "reviews".into(),
            cards: vec![Card {
                id: "a".into(),
                title: "Shows {{count}} items".into(),
                ..Card::default()
            }],
            ..CardsBlock::default()
        };
        assert_eq!(
            expand_cards_prompt(
                "{{selected}} / {{unknown}} / {{",
                &block,
                &BTreeSet::default()
            ),
            "- Shows {{count}} items (a) / {{unknown}} / {{"
        );
        let stale = BTreeSet::from_iter(["gone".to_string()]);
        assert_eq!(
            expand_cards_prompt("{{selected_ids}} {{selected_count}}", &block, &stale),
            "a 1"
        );
    }

    #[test]
    fn overall_progress_counts_every_card() {
        let card = |progress: Option<f32>, tone: Option<Tone>| Card {
            progress,
            status: tone.map(|tone| CardStatus {
                label: String::new(),
                tone,
                color: None,
            }),
            ..Card::default()
        };
        let mut block = CardsBlock {
            cards: vec![card(None, None), card(None, Some(Tone::Muted))],
            ..CardsBlock::default()
        };
        assert_eq!(cards_progress(&block), None);
        block.cards = vec![
            card(Some(0.5), None),
            card(None, Some(Tone::Success)),
            card(None, Some(Tone::Error)),
            card(Some(0.5), None),
        ];
        assert_eq!(cards_progress(&block), Some(0.5));
    }

    #[test]
    fn loads_mod_files_and_reports_bad_ones() {
        let dir = std::env::temp_dir().join(format!("graft-mods-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create test dir");
        let manifest = r#"{"id": "issue-tracker", "name": "Issues", "slots": ["band"], "instructions": "Do it."}"#;
        std::fs::write(dir.join("a.json"), manifest).expect("write mod");
        std::fs::write(dir.join("b.json"), manifest).expect("write duplicate mod");
        std::fs::write(dir.join("broken.json"), "{").expect("write broken mod");
        std::fs::write(dir.join("notes.txt"), "not a mod").expect("write other file");

        let (mods, errors) = load_mods(&dir);
        std::fs::remove_dir_all(&dir).expect("remove test dir");

        assert_eq!(mods.len(), 1);
        assert_eq!(mods[0].manifest.name, "Issues");
        assert_eq!(mods[0].path, dir.join("a.json"));
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert_eq!(load_mods(&dir.join("missing")), (Vec::new(), Vec::new()));
    }

    #[test]
    fn startup_content_is_checked_and_shown_until_the_agent_changes_it() {
        let manifest = ModManifest::parse(
            &json!({
                "id": "work",
                "name": "Work",
                "slots": ["panel"],
                "instructions": "Load my work when I click the button.",
                "startup": {
                    "panel": {
                        "title": "My work",
                        "items": [
                            {"type": "button", "label": "Load my work", "prompt": "Show my work"},
                            {"type": "cards", "id": "jobs", "cards": [{"id": "one", "title": "One"}]}
                        ]
                    }
                }
            })
            .to_string(),
        )
        .expect("startup content is valid");

        let undeclared_slot = json!({
            "id": "work",
            "name": "Work",
            "slots": ["panel"],
            "instructions": "Do it.",
            "startup": {"band": {"title": "Work"}}
        });
        assert!(ModManifest::parse(&undeclared_slot.to_string()).is_err());
        let invalid_content = json!({
            "id": "work",
            "name": "Work",
            "slots": ["panel"],
            "instructions": "Do it.",
            "startup": {"panel": {"items": [{"type": "link", "label": "Bad", "url": "file:///etc"}]}}
        });
        assert!(ModManifest::parse(&invalid_content.to_string()).is_err());

        let mut slots = ModSlots::with_startup([&manifest]);
        assert_eq!(
            slots
                .get("work", SlotName::Panel)
                .and_then(|content| content.title.as_deref()),
            Some("My work")
        );
        assert!(slots.get("work", SlotName::Band).is_none());

        slots.apply(SlotUpdate::Cards(UpdateCardsInput {
            mod_id: "work".into(),
            slot: SlotName::Panel,
            cards_id: "jobs".into(),
            upsert: vec![CardPatch {
                id: "one".into(),
                progress: Some(1.0),
                ..CardPatch::default()
            }],
            remove: Vec::new(),
        }));
        let mut panel = slots
            .get("work", SlotName::Panel)
            .cloned()
            .expect("patching keeps the startup content");
        assert_eq!(panel.title.as_deref(), Some("My work"));
        assert_eq!(panel.cards_blocks_mut()[0].cards[0].progress, Some(1.0));

        slots.apply(SlotUpdate::Set {
            mod_id: "work".into(),
            slot: SlotName::Panel,
            content: None,
        });
        assert!(slots.is_empty());
    }

    #[test]
    fn forms_and_questions_are_checked() {
        let content = |items: serde_json::Value| {
            serde_json::from_value::<SlotContent>(json!({ "items": items }))
                .expect("content parses")
        };
        let valid = content(json!([
            {"type": "input", "id": "message"},
            {"type": "select", "id": "after", "multiple": true,
             "options": [{"value": "push", "label": "Push"}, {"label": "Tag"}],
             "selected": ["push", "Tag"]},
            {"type": "question", "id": "q1", "text": "Fix it?", "options": [{"label": "Yes"}]},
            {"type": "question", "id": "q2", "text": "Anything else?"}
        ]));
        valid.validate().expect("forms are valid");

        for bad in [
            json!([{"type": "input", "id": "x"}, {"type": "select", "id": "x", "options": [{"label": "A"}]}]),
            json!([{"type": "select", "id": "s", "options": []}]),
            json!([{"type": "select", "id": "s", "options": [{"label": "A"}], "selected": ["B"]}]),
            json!([{"type": "select", "id": "s", "options": [{"label": "A"}, {"label": "B"}], "selected": ["A", "B"]}]),
            json!([{"type": "select", "id": "s", "options": [{"label": "A"}, {"value": "A", "label": "Other"}]}]),
            json!([{"type": "question", "id": "q", "text": "Pick", "allow_text": false}]),
            json!([{"type": "question", "id": "q", "text": " ", "options": [{"label": "A"}]}]),
            json!([{"type": "question", "id": "q", "text": "A?"}, {"type": "question", "id": "q", "text": "B?"}]),
            json!([{"type": "list", "selectable": true, "rows": [],
                    "actions": [{"label": "Go", "url": "file:///etc"}]}]),
        ] {
            assert!(content(bad.clone()).validate().is_err(), "{bad}");
        }
    }

    #[test]
    fn pill_colors_and_menus_are_checked() {
        let content = |items: serde_json::Value| {
            serde_json::from_value::<SlotContent>(json!({ "items": items }))
                .expect("content parses")
        };
        let valid = content(json!([
            {"type": "pill", "label": "Dev Done", "color": "brown"},
            {"type": "pill", "label": "Custom", "color": "#8b5a2b"},
            {"type": "pill", "label": "Short", "color": "#abc"},
            {"type": "list", "rows": [{"id": "NMO-1", "title": "NMO-1", "pills": [
                {"label": "To Do", "tone": "accent", "menu": [
                    {"kind": "header", "label": "Change status"},
                    {"label": "Dev Done", "command": "set-status", "input": "{{row.id}}|Dev Done"}
                ]}
            ]}]},
            {"type": "cards", "id": "c", "cards": [{"id": "a", "title": "A",
                "status": {"label": "Waiting", "color": "Purple"}}]}
        ]));
        assert_eq!(
            valid.validated_commands().expect("pills are valid"),
            BTreeSet::from_iter(["set-status".to_string()])
        );

        for bad in [
            json!([{"type": "pill", "label": "x", "color": "chartreuse"}]),
            json!([{"type": "pill", "label": "x", "color": "#12345"}]),
            json!([{"type": "pill", "label": "x", "color": "#ggg"}]),
            json!([{"type": "pill", "label": "x", "menu": [{"label": "Nowhere"}]}]),
            json!([{"type": "cards", "id": "c", "cards": [{"id": "a", "title": "A",
                "status": {"label": "x", "color": "beige"}}]}]),
        ] {
            assert!(content(bad.clone()).validate().is_err(), "{bad}");
        }
    }

    #[test]
    fn fills_list_input_and_answer_placeholders() {
        let rows = vec![
            ListRow {
                id: Some("KR-715".into()),
                title: "KR-715".into(),
                ..ListRow::default()
            },
            ListRow {
                id: Some("KR-714".into()),
                title: "Sort order".into(),
                ..ListRow::default()
            },
        ];
        assert_eq!(
            expand_list_prompt("{{count}}: {{selected_ids}}", &rows, &BTreeSet::default()),
            "2: KR-715, KR-714"
        );
        let ticked = BTreeSet::from_iter(["KR-714".to_string(), "gone".to_string()]);
        assert_eq!(
            expand_list_prompt("{{selected_count}}\n{{selected}}\n{{rows}}", &rows, &ticked),
            "1\n- Sort order (KR-714)\n- KR-715\n- Sort order (KR-714)"
        );

        let filled = expand_input_placeholders(
            "Commit \"{{input.message}}\" then {{input.after}} {{input.missing}} {{card.id}}",
            |id| match id {
                "message" => Some("fix: sort".into()),
                "after" => Some("push".into()),
                _ => None,
            },
        );
        assert_eq!(
            filled,
            "Commit \"fix: sort\" then push {{input.missing}} {{card.id}}"
        );

        let mut question = QuestionData {
            id: "q1".into(),
            title: Some("KR-714 #1".into()),
            text: "Sort by GP?".into(),
            ..QuestionData::default()
        };
        assert_eq!(
            question.answer_prompt("Won't fix"),
            "Answer to question q1 (KR-714 #1): Won't fix"
        );
        question.prompt = Some("{{question.id}} -> {{answer}}".into());
        assert_eq!(question.answer_prompt("{{answer}}"), "q1 -> {{answer}}");
    }

    #[test]
    fn remembers_answers_and_picks() {
        let mut state = ModUiState::default();
        state.apply(&ModEvent::Answer {
            key: "mod:runs:panel/question#q1".into(),
            answer: "Won't fix".into(),
            prompt: "Answer to question q1: Won't fix".into(),
        });
        assert_eq!(
            state.answer("mod:runs:panel/question#q1"),
            Some("Won't fix")
        );
        assert_eq!(state.answer("mod:runs:panel/question#q2"), None);
    }

    #[test]
    fn runs_and_new_conversations_are_checked() {
        let content = |action: serde_json::Value| {
            serde_json::from_value::<SlotContent>(json!({"actions": [action]}))
                .expect("content parses")
        };
        for valid in [
            json!({"label": "Start", "run": "kr-1", "prompt": "Coordinate kr-1."}),
            json!({"label": "Open", "run": "kr-1"}),
            json!({"label": "Fresh", "new_conversation": true, "prompt": "Start over."}),
        ] {
            content(valid.clone())
                .validate()
                .unwrap_or_else(|error| panic!("{valid}: {error}"));
        }
        for invalid in [
            json!({"label": "Fresh", "new_conversation": true}),
            json!({"label": "Both", "run": "kr-1", "url": "https://example.com"}),
            json!({"label": "Both", "run": "kr-1", "command": "refresh"}),
            json!({"label": "Empty", "run": " ", "prompt": "Go."}),
        ] {
            assert!(content(invalid.clone()).validate().is_err(), "{invalid}");
        }

        let manifest = ModManifest::parse(
            &json!({"id": "runs", "name": "Runs", "slots": ["panel"], "scope": "project",
                    "instructions": "Show runs."})
            .to_string(),
        )
        .expect("valid mod");
        assert_eq!(manifest.scope, ModScope::Project);
        let saved = serde_json::to_value(&manifest).expect("serializes");
        assert_eq!(saved["scope"], "project");
        let conversation = ModManifest::parse(
            &json!({"id": "a", "name": "A", "slots": ["band"], "instructions": "x"}).to_string(),
        )
        .expect("valid mod");
        assert_eq!(conversation.scope, ModScope::Conversation);
        assert!(
            serde_json::to_value(&conversation)
                .expect("serializes")
                .get("scope")
                .is_none()
        );
    }

    #[test]
    fn open_diff_and_confirmations_are_checked() {
        let content = |action: serde_json::Value| {
            serde_json::from_value::<SlotContent>(json!({"actions": [action]}))
                .expect("content parses")
        };
        for valid in [
            json!({"label": "Show code", "open": {"path": "src/ledger.rs", "line": 88}}),
            json!({"label": "View diff", "diff": true}),
            json!({"label": "Watch", "subagent": "KR-776 #2"}),
            json!({"label": "Commit and push", "prompt": "Commit and push.",
                   "confirm": "Commit 3 work items and push?",
                   "confirm_detail": "3 commits, 8 files to origin/main"}),
            json!({"label": "Work on this", "prompt": "Work on PRJ-1. {{answer}}",
                   "ask": {"label": "Extra context (optional)", "submit": "Start"}}),
            json!({"label": "Rename", "command": "rename", "input": "PRJ-1|{{answer}}",
                   "ask": {"value": "Old name", "required": true}}),
        ] {
            content(valid.clone())
                .validate()
                .unwrap_or_else(|error| panic!("{valid}: {error}"));
        }
        for invalid in [
            json!({"label": "Both", "open": {"path": "a.rs"}, "diff": true}),
            json!({"label": "Both", "open": {"path": "a.rs"}, "prompt": "Go."}),
            json!({"label": "Both", "diff": true, "url": "https://example.com"}),
            json!({"label": "Both", "subagent": "KR-776 #2", "prompt": "Go."}),
            json!({"label": "Both", "subagent": "KR-776 #2", "diff": true}),
            json!({"label": "No title", "subagent": " "}),
            json!({"label": "No path", "open": {"path": " "}}),
            json!({"label": "Line zero", "open": {"path": "a.rs", "line": 0}}),
            json!({"label": "Detail only", "prompt": "Go.", "confirm_detail": "Why"}),
            json!({"label": "Empty", "prompt": "Go.", "confirm": " "}),
            json!({"label": "Answer goes nowhere", "prompt": "Go.", "ask": {}}),
            json!({"label": "Both", "prompt": "{{answer}}", "ask": {}, "confirm": "Sure?"}),
            json!({"label": "Not a prompt", "diff": true, "ask": {}}),
        ] {
            assert!(content(invalid.clone()).validate().is_err(), "{invalid}");
        }
        let question = serde_json::from_value::<SlotContent>(json!({"items": [
            {"type": "question", "id": "q", "text": "Sort by GP?",
             "location": {"path": "src/ledger.rs", "line": 0}}
        ]}))
        .expect("content parses");
        assert!(question.validate().is_err());
    }

    #[test]
    fn steps_card_groups_refreshes_and_attention() {
        let content = |items: serde_json::Value| {
            serde_json::from_value::<SlotContent>(json!({ "items": items }))
                .expect("content parses")
        };
        content(json!([{"type": "steps", "steps": [
            {"label": "Pick", "state": "done"},
            {"label": "Analyze", "state": "current", "detail": "2 of 3 reviews"},
            {"label": "Decide"}
        ]}]))
        .validate()
        .expect("steps are valid");
        assert!(
            content(json!([{"type": "steps", "steps": []}]))
                .validate()
                .is_err()
        );

        let mut card = Card::default();
        CardPatch {
            id: "KR-716".into(),
            group: Some("Commissions".into()),
            pills: Some(vec![PillData {
                label: "shares Ledger.cs".into(),
                tone: Tone::Warning,
                icon: None,
                ..PillData::default()
            }]),
            ..CardPatch::default()
        }
        .apply(&mut card);
        assert_eq!(card.group.as_deref(), Some("Commissions"));
        assert_eq!(card.pills.len(), 1);
        assert!(
            CardPatch {
                id: "x".into(),
                pills: Some(vec![PillData {
                    label: "x".into(),
                    tone: Tone::Muted,
                    icon: Some("no_such_icon".into()),
                    ..PillData::default()
                }]),
                ..CardPatch::default()
            }
            .validate()
            .is_err()
        );

        let with_refresh = |seconds: u64| {
            ModManifest::parse(
                &json!({"id": "work", "name": "Work", "slots": ["panel"], "instructions": "x",
                        "commands": {"refresh": {"run": ["true"], "refresh_seconds": seconds}}})
                .to_string(),
            )
        };
        assert!(with_refresh(60).is_ok());
        assert!(with_refresh(5).is_err());
        assert!(with_refresh(100_000).is_err());

        let panel = content(json!([
            {"type": "question", "id": "q1", "text": "Fix it?", "options": [{"label": "Yes"}]},
            {"type": "group", "items": [
                {"type": "question", "id": "q2", "text": "And this?"},
                {"type": "question", "id": "q3", "text": "Done?", "answer": "Yes"}
            ]}
        ]));
        let mut state = ModUiState::default();
        assert_eq!(
            slot_attention(&panel, &state, "runs", SlotName::Panel).as_deref(),
            Some("2 questions")
        );
        state.apply(&ModEvent::Answer {
            key: format!("{}/question#q1", slot_view_key("runs", SlotName::Panel)),
            answer: "Yes".into(),
            prompt: "Answer to question q1: Yes".into(),
        });
        assert_eq!(
            slot_attention(&panel, &state, "runs", SlotName::Panel).as_deref(),
            Some("1 question")
        );
        let ready = SlotContent {
            attention: Some("Ready to commit".into()),
            ..SlotContent::default()
        };
        assert_eq!(
            slot_attention(&ready, &state, "runs", SlotName::Panel).as_deref(),
            Some("Ready to commit")
        );
        assert_eq!(
            slot_attention(&SlotContent::default(), &state, "runs", SlotName::Panel),
            None
        );
    }

    #[test]
    fn row_menus_are_checked() {
        let content = |row: serde_json::Value| {
            serde_json::from_value::<SlotContent>(json!({
                "items": [{"type": "list", "rows": [row]}]
            }))
            .expect("content parses")
        };
        let commands = content(json!({
            "id": "KR-1",
            "title": "KR-1",
            "menu": [
                {"label": "Open", "url": "https://example.com/KR-1"},
                {"label": "Resolve", "command": "resolve", "input": "{{row.id}}"}
            ]
        }))
        .validated_commands()
        .expect("a row menu is valid");
        assert_eq!(commands.into_iter().collect::<Vec<_>>(), ["resolve"]);

        let clicks_twice = content(json!({
            "title": "KR-1",
            "url": "https://example.com/KR-1",
            "menu": [{"label": "Open", "url": "https://example.com/KR-1"}]
        }));
        assert!(clicks_twice.validate().is_err());
    }
}
