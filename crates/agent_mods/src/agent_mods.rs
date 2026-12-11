mod mcp_server;
mod slot_view;

pub use mcp_server::{MCP_SERVER_FLAG, run_mcp_server_if_invoked};
pub use slot_view::{SlotView, mock_code_review, mock_issue, mock_release_checklist};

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
    str::FromStr as _,
    sync::Arc,
    time::Duration,
};
use ui::IconName;
use util::ResultExt as _;

/// The name agents see for the MCP server that fills mod slots.
pub const MCP_SERVER_NAME: &str = "graft_mods";
pub const SET_SLOT_TOOL_NAME: &str = "set_mod_slot";
pub const SAVE_MOD_TOOL_NAME: &str = "save_mod";

const KVP_NAMESPACE: &str = "agent_mods";
const HIDDEN_MODS_KEY: &str = "hidden";

const MAX_ITEMS: usize = 40;
const MAX_TEXT_CHARS: usize = 400;
const MAX_PROMPT_CHARS: usize = 4000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SlotName {
    /// A slim strip right above the message box.
    Band,
    /// A column beside the conversation.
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

/// What a mod shows in one slot.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SlotContent {
    /// Heading shown first, such as a ticket's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// An http(s) URL that the heading opens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Icon shown before the heading, by Graft icon name in snake_case, such as `debug`, `check`, `book`, `sparkle` or `warning`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// The components to show, in order.
    #[serde(default)]
    pub items: Vec<SlotItem>,
}

/// One building block of a slot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SlotItem {
    /// Plain text.
    Text {
        text: String,
        #[serde(default)]
        tone: Tone,
    },
    /// A labelled value, such as `Owner: Ana`. With a url, the value opens it.
    Field {
        label: String,
        value: String,
        #[serde(default)]
        tone: Tone,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
    /// A short colored status label.
    Pill {
        label: String,
        #[serde(default)]
        tone: Tone,
    },
    /// A link that opens an http(s) URL.
    Link { label: String, url: String },
    /// A button that sends `prompt` to the agent as the user's next message.
    Button { label: String, prompt: String },
    /// A progress bar. `value` goes from 0 to 1.
    Progress {
        value: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    /// A thin separator.
    Divider,
    /// Items kept together under an optional title. Groups can't contain groups.
    Group {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        items: Vec<SlotItem>,
    },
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

/// Show content in one of Graft's mod slots for this conversation, or clear it.
///
/// Only use mod ids and slots that the server instructions list. The content replaces whatever the
/// mod showed in that slot before; pass `content: null` to clear it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SetSlotInput {
    /// The id of the mod the content belongs to.
    pub mod_id: String,
    /// Where to show the content.
    pub slot: SlotName,
    /// What to show, or null to clear the slot.
    pub content: Option<SlotContent>,
}

impl SlotContent {
    pub fn validate(&self) -> Result<()> {
        if let Some(title) = &self.title {
            validate_text("title", title, MAX_TEXT_CHARS)?;
        }
        if let Some(url) = &self.url {
            validate_url(url)?;
        }
        if let Some(icon) = &self.icon {
            parse_icon(icon)?;
        }
        let mut count = 0;
        validate_items(&self.items, true, &mut count)
    }
}

fn validate_items(items: &[SlotItem], allow_groups: bool, count: &mut usize) -> Result<()> {
    for item in items {
        *count += 1;
        ensure!(
            *count <= MAX_ITEMS,
            "a slot can hold at most {MAX_ITEMS} items, groups and their items included"
        );
        match item {
            SlotItem::Text { text, .. } => validate_text("text", text, MAX_TEXT_CHARS)?,
            SlotItem::Field {
                label, value, url, ..
            } => {
                validate_text("field label", label, MAX_TEXT_CHARS)?;
                validate_text("field value", value, MAX_TEXT_CHARS)?;
                if let Some(url) = url {
                    validate_url(url)?;
                }
            }
            SlotItem::Pill { label, .. } => validate_text("pill label", label, MAX_TEXT_CHARS)?,
            SlotItem::Link { label, url } => {
                validate_text("link label", label, MAX_TEXT_CHARS)?;
                validate_url(url)?;
            }
            SlotItem::Button { label, prompt } => {
                validate_text("button label", label, MAX_TEXT_CHARS)?;
                ensure!(
                    !prompt.trim().is_empty(),
                    "a button's prompt can't be empty"
                );
                validate_text("button prompt", prompt, MAX_PROMPT_CHARS)?;
            }
            SlotItem::Progress { value, label } => {
                ensure!(
                    value.is_finite() && (0.0..=1.0).contains(value),
                    "a progress value must be between 0 and 1, got {value}"
                );
                if let Some(label) = label {
                    validate_text("progress label", label, MAX_TEXT_CHARS)?;
                }
            }
            SlotItem::Divider => {}
            SlotItem::Group { title, items } => {
                ensure!(allow_groups, "groups can't contain groups");
                if let Some(title) = title {
                    validate_text("group title", title, MAX_TEXT_CHARS)?;
                }
                validate_items(items, false, count)?;
            }
        }
    }
    Ok(())
}

fn validate_text(what: &str, text: &str, max_chars: usize) -> Result<()> {
    let chars = text.chars().count();
    ensure!(
        chars <= max_chars,
        "{what} is {chars} characters long; the limit is {max_chars}"
    );
    Ok(())
}

fn validate_url(url: &str) -> Result<()> {
    ensure!(
        url.starts_with("https://") || url.starts_with("http://"),
        "only http and https URLs are allowed, got {url:?}"
    );
    Ok(())
}

pub fn parse_icon(name: &str) -> Result<IconName> {
    IconName::from_str(name).map_err(|_| anyhow::anyhow!("unknown icon {name:?}"))
}

/// A change to a slot, read back from an agent's call to the set-slot tool.
#[derive(Clone, Debug, PartialEq)]
pub struct SlotUpdate {
    pub mod_id: String,
    pub slot: SlotName,
    pub content: Option<SlotContent>,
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
    let named = tool_name.is_some_and(|name| name.ends_with(SET_SLOT_TOOL_NAME));
    let shaped = object.contains_key("mod_id")
        && object.contains_key("slot")
        && object
            .keys()
            .all(|key| matches!(key.as_str(), "mod_id" | "slot" | "content"));
    if !named && !shaped {
        return None;
    }
    let input = serde_json::from_value::<SetSlotInput>(raw_input.clone()).ok()?;
    if let Some(content) = &input.content {
        content.validate().ok()?;
    }
    Some(SlotUpdate {
        mod_id: input.mod_id,
        slot: input.slot,
        content: input.content,
    })
}

/// The latest content each mod put in each slot of one conversation.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModSlots {
    entries: Vec<(String, SlotName, SlotContent)>,
}

impl ModSlots {
    pub fn apply(&mut self, update: SlotUpdate) {
        let position = self
            .entries
            .iter()
            .position(|(mod_id, slot, _)| *mod_id == update.mod_id && *slot == update.slot);
        match (position, update.content) {
            (Some(position), Some(content)) => {
                if let Some(entry) = self.entries.get_mut(position) {
                    entry.2 = content;
                }
            }
            (Some(position), None) => {
                self.entries.remove(position);
            }
            (None, Some(content)) => self.entries.push((update.mod_id, update.slot, content)),
            (None, None) => {}
        }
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
    /// Shown in Graft's Mods menu and on the mod's slots.
    pub name: String,
    /// What the mod is for, in a sentence.
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// The slots the mod may fill.
    pub slots: Vec<SlotName>,
    /// What an agent in a future conversation should do: when to act, where the data comes from
    /// (name the MCP tools or files), exactly which set_mod_slot items to show with which tones,
    /// and when to update or clear the slot. Write it as a brief to a colleague.
    pub instructions: String,
}

/// Create or change one of the user's Graft mods. Use it when the user asks for a mod, or for
/// something they want shown around the conversation, such as a band with a ticket's status or a
/// panel with a checklist.
///
/// A mod is a set of instructions for future agents, who carry them out with set_mod_slot: the
/// `band` slot is a strip above the message box, the `panel` slot a column beside the
/// conversation. Graft saves the mod to its mods folder and loads it right away, and new
/// conversations get its instructions. This conversation doesn't, so to try the mod the user
/// starts a new conversation.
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
    use serde_json::json;

    #[test]
    fn mock_contents_are_valid() {
        for content in [mock_issue(), mock_code_review(), mock_release_checklist()] {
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
        let expected = SlotUpdate {
            mod_id: "issue-tracker".into(),
            slot: SlotName::Band,
            content: Some(SlotContent {
                title: Some("PRJ-12".into()),
                items: vec![SlotItem::Pill {
                    label: "Open".into(),
                    tone: Tone::Neutral,
                }],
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
            Some(SlotUpdate {
                mod_id: "issue-tracker".into(),
                slot: SlotName::Band,
                content: None,
            })
        );
    }

    #[test]
    fn rejects_invalid_content() {
        let nested = SlotContent {
            items: vec![SlotItem::Group {
                title: None,
                items: vec![SlotItem::Group {
                    title: None,
                    items: Vec::new(),
                }],
            }],
            ..SlotContent::default()
        };
        assert!(nested.validate().is_err());

        let bad_url = SlotContent {
            url: Some("file:///etc/passwd".into()),
            ..SlotContent::default()
        };
        assert!(bad_url.validate().is_err());

        let bad_icon = SlotContent {
            icon: Some("not_an_icon".into()),
            ..SlotContent::default()
        };
        assert!(bad_icon.validate().is_err());

        let bad_progress = SlotContent {
            items: vec![SlotItem::Progress {
                value: 1.5,
                label: None,
            }],
            ..SlotContent::default()
        };
        assert!(bad_progress.validate().is_err());
    }

    #[test]
    fn mod_slots_replace_and_clear() {
        let mut slots = ModSlots::default();
        let content = |title: &str| SlotContent {
            title: Some(title.into()),
            ..SlotContent::default()
        };
        slots.apply(SlotUpdate {
            mod_id: "a".into(),
            slot: SlotName::Band,
            content: Some(content("first")),
        });
        slots.apply(SlotUpdate {
            mod_id: "b".into(),
            slot: SlotName::Band,
            content: Some(content("other")),
        });
        slots.apply(SlotUpdate {
            mod_id: "a".into(),
            slot: SlotName::Band,
            content: Some(content("second")),
        });
        let titles = slots
            .in_slot(SlotName::Band)
            .map(|(mod_id, content)| (mod_id, content.title.as_deref()))
            .collect::<Vec<_>>();
        assert_eq!(titles, [("a", Some("second")), ("b", Some("other"))]);

        slots.apply(SlotUpdate {
            mod_id: "a".into(),
            slot: SlotName::Band,
            content: None,
        });
        assert_eq!(slots.in_slot(SlotName::Band).count(), 1);
        assert_eq!(slots.in_slot(SlotName::Panel).count(), 0);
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
