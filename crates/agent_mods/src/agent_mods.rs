mod content;
mod mcp_server;
mod slot_view;

pub use content::*;
pub use mcp_server::{MCP_SERVER_FLAG, run_mcp_server_if_invoked};
pub use slot_view::{
    ModEvent, ModUiState, SlotView, mock_code_review, mock_issue, mock_release_checklist,
    mock_review_board, mock_work_items,
};

use anyhow::{Context as _, Result, ensure};
use collections::HashSet;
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
        let input = serde_json::from_value::<UpdateCardsInput>(raw_input.clone()).ok()?;
        input.validate().ok()?;
        return Some(SlotUpdate::Cards(input));
    }
    if named(SET_SLOT_TOOL_NAME) || has_only(&["mod_id", "slot", "content"], &["mod_id", "slot"]) {
        let input = serde_json::from_value::<SetSlotInput>(raw_input.clone()).ok()?;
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
}

impl ModSlots {
    pub fn apply(&mut self, update: SlotUpdate) {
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
    /// What an agent in a future conversation should do: when to act, where the data comes from
    /// (name the MCP tools or files), exactly which components to show with which tones, which
    /// buttons and prompts to offer, when to update cards (and whether to hand cards to
    /// subagents), and when to clear the slot. Write it as a brief to a colleague.
    pub instructions: String,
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
        Ok(manifest)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct InstalledMod {
    pub manifest: ModManifest,
    pub path: PathBuf,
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

        let deep = parse(
            json!({"items": [{"type": "group", "items": [{"type": "group", "items": [
                {"type": "group", "items": [{"type": "group", "items": [{"type": "group", "items": []}]}]}
            ]}]}]}),
        );
        assert!(deep.validate().is_err());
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
        assert_eq!(
            cards[0].status.as_ref().map(|status| status.label.as_str()),
            Some("Running")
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
}
