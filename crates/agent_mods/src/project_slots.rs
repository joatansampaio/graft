use crate::{SlotContent, SlotName, SlotUpdate};
use collections::{BTreeMap, HashMap};
use db::kvp::KeyValueStore;
use gpui::{App, AppContext as _, Global, TaskExt as _};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use util::ResultExt as _;

const KVP_NAMESPACE: &str = "agent_mods_projects";
/// Tool calls are remembered so that one reported twice (or replayed) is applied once; old ones
/// are forgotten after this many.
const MAX_SEEN_CALLS: usize = 5000;

/// What the project-scoped mods of one project show, shared by every conversation in it and kept
/// across restarts.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProjectSlots {
    #[serde(default)]
    slots: Vec<ProjectSlot>,
    #[serde(default)]
    seen_calls: VecDeque<String>,
    /// Run ids, mapped to the conversation that coordinates each run.
    #[serde(default)]
    runs: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct ProjectSlot {
    mod_id: String,
    slot: SlotName,
    content: Option<SlotContent>,
    /// The conversation that last changed the slot, which the answers to its questions go to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<String>,
}

impl ProjectSlots {
    /// Applies an agent's slot change once per `call_id`. A slot that no conversation changed
    /// before starts from `startup`. Returns whether anything changed.
    pub fn apply_call(
        &mut self,
        call_id: &str,
        update: SlotUpdate,
        source: &str,
        startup: Option<&SlotContent>,
    ) -> bool {
        if self.seen_calls.iter().any(|seen| seen == call_id) {
            return false;
        }
        self.seen_calls.push_back(call_id.to_string());
        while self.seen_calls.len() > MAX_SEEN_CALLS {
            self.seen_calls.pop_front();
        }
        let (mod_id, slot) = match &update {
            SlotUpdate::Set { mod_id, slot, .. } => (mod_id.clone(), *slot),
            SlotUpdate::Cards(input) => (input.mod_id.clone(), input.slot),
        };
        let entry = self.entry(&mod_id, slot, startup);
        entry.source = Some(source.to_string());
        match update {
            SlotUpdate::Set { content, .. } => entry.content = content,
            SlotUpdate::Cards(input) => entry
                .content
                .get_or_insert_with(SlotContent::default)
                .apply_card_changes(&input.cards_id, &input.upsert, &input.remove),
        }
        true
    }

    /// Replaces a slot's content with a mod command's result.
    pub fn replace(
        &mut self,
        mod_id: &str,
        slot: SlotName,
        content: Option<SlotContent>,
        startup: Option<&SlotContent>,
    ) {
        self.entry(mod_id, slot, startup).content = content;
    }

    fn entry(
        &mut self,
        mod_id: &str,
        slot: SlotName,
        startup: Option<&SlotContent>,
    ) -> &mut ProjectSlot {
        let position = match self
            .slots
            .iter()
            .position(|entry| entry.mod_id == mod_id && entry.slot == slot)
        {
            Some(position) => position,
            None => {
                self.slots.push(ProjectSlot {
                    mod_id: mod_id.to_string(),
                    slot,
                    content: startup.cloned(),
                    source: None,
                });
                self.slots.len() - 1
            }
        };
        &mut self.slots[position]
    }

    /// The slot's content, or `None` when nothing changed it yet (so the mod's startup content
    /// applies). `Some(None)` means it was cleared.
    pub fn content(&self, mod_id: &str, slot: SlotName) -> Option<Option<&SlotContent>> {
        self.slots
            .iter()
            .find(|entry| entry.mod_id == mod_id && entry.slot == slot)
            .map(|entry| entry.content.as_ref())
    }

    pub fn source(&self, mod_id: &str, slot: SlotName) -> Option<&str> {
        self.slots
            .iter()
            .find(|entry| entry.mod_id == mod_id && entry.slot == slot)
            .and_then(|entry| entry.source.as_deref())
    }

    pub fn run_conversation(&self, run: &str) -> Option<&str> {
        self.runs.get(run).map(String::as_str)
    }

    pub fn link_run(&mut self, run: &str, conversation: &str) {
        self.runs.insert(run.to_string(), conversation.to_string());
    }
}

/// The project-scoped slots of every open project, keyed by [`project_key`].
#[derive(Default)]
pub struct ProjectModSlots {
    projects: HashMap<String, ProjectSlots>,
}

impl Global for ProjectModSlots {}

/// Identifies a project by its folders, so its slots come back when it's opened again.
pub fn project_key<'a>(folders: impl IntoIterator<Item = &'a std::path::Path>) -> Option<String> {
    let mut folders = folders
        .into_iter()
        .map(|folder| folder.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    if folders.is_empty() {
        return None;
    }
    folders.sort();
    Some(folders.join("\n"))
}

impl ProjectModSlots {
    /// The project's slots, loading them from disk the first time.
    pub fn get<'a>(project: &str, cx: &'a mut App) -> &'a ProjectSlots {
        Self::load(project, cx);
        cx.global::<Self>()
            .projects
            .get(project)
            .unwrap_or_else(|| unreachable!("loaded above"))
    }

    /// The project's slots if they're loaded; [`Self::get`] loads them.
    pub fn loaded<'a>(project: &str, cx: &'a App) -> Option<&'a ProjectSlots> {
        cx.try_global::<Self>()?.projects.get(project)
    }

    fn load(project: &str, cx: &mut App) {
        if !cx.has_global::<Self>() {
            cx.set_global(Self::default());
        }
        if cx.global::<Self>().projects.contains_key(project) {
            return;
        }
        let saved = KeyValueStore::global(cx)
            .scoped(KVP_NAMESPACE)
            .read(project)
            .log_err()
            .flatten()
            .and_then(|raw| serde_json::from_str::<ProjectSlots>(&raw).log_err())
            .unwrap_or_default();
        cx.global_mut::<Self>()
            .projects
            .insert(project.to_string(), saved);
    }

    /// Changes the project's slots, then saves them and redraws, when `change` says it changed
    /// something.
    pub fn update(
        project: &str,
        cx: &mut App,
        change: impl FnOnce(&mut ProjectSlots) -> bool,
    ) -> bool {
        Self::load(project, cx);
        let Some(slots) = cx.global_mut::<Self>().projects.get_mut(project) else {
            return false;
        };
        if !change(slots) {
            return false;
        }
        let payload = serde_json::to_string(slots);
        match payload {
            Ok(payload) => {
                let kvp = KeyValueStore::global(cx);
                let key = project.to_string();
                cx.background_spawn(
                    async move { kvp.scoped(KVP_NAMESPACE).write(key, payload).await },
                )
                .detach_and_log_err(cx);
            }
            Err(error) => log::error!("saving project mod slots: {error}"),
        }
        cx.refresh_windows();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CardPatch, UpdateCardsInput};

    fn set(title: &str) -> SlotUpdate {
        SlotUpdate::Set {
            mod_id: "runs".into(),
            slot: SlotName::Panel,
            content: Some(SlotContent {
                title: Some(title.into()),
                ..SlotContent::default()
            }),
        }
    }

    #[test]
    fn applies_each_call_once_and_remembers_its_source() {
        let mut slots = ProjectSlots::default();
        let startup = SlotContent {
            title: Some("Startup".into()),
            ..SlotContent::default()
        };
        assert_eq!(slots.content("runs", SlotName::Panel), None);

        let cards = SlotUpdate::Cards(UpdateCardsInput {
            mod_id: "runs".into(),
            slot: SlotName::Panel,
            cards_id: "lanes".into(),
            upsert: vec![CardPatch {
                id: "KR-715".into(),
                ..CardPatch::default()
            }],
            remove: Vec::new(),
        });
        assert!(slots.apply_call("a/1", cards.clone(), "thread-a", Some(&startup)));
        assert!(!slots.apply_call("a/1", cards, "thread-a", Some(&startup)));
        let mut content = slots
            .content("runs", SlotName::Panel)
            .flatten()
            .cloned()
            .expect("cards add to the startup content");
        assert_eq!(content.title.as_deref(), Some("Startup"));
        assert_eq!(content.cards_blocks_mut()[0].cards.len(), 1);
        assert_eq!(slots.source("runs", SlotName::Panel), Some("thread-a"));

        assert!(slots.apply_call("b/7", set("Board"), "thread-b", None));
        assert_eq!(
            slots
                .content("runs", SlotName::Panel)
                .flatten()
                .and_then(|content| content.title.as_deref()),
            Some("Board")
        );
        assert_eq!(slots.source("runs", SlotName::Panel), Some("thread-b"));

        let clear = SlotUpdate::Set {
            mod_id: "runs".into(),
            slot: SlotName::Panel,
            content: None,
        };
        assert!(slots.apply_call("b/8", clear, "thread-b", None));
        assert_eq!(slots.content("runs", SlotName::Panel), Some(None));

        slots.replace("runs", SlotName::Band, Some(startup.clone()), None);
        assert_eq!(slots.content("runs", SlotName::Band), Some(Some(&startup)));
        assert_eq!(slots.source("runs", SlotName::Band), None);
    }

    #[test]
    fn forgets_old_calls_and_links_runs() {
        let mut slots = ProjectSlots::default();
        for index in 0..MAX_SEEN_CALLS + 10 {
            slots.apply_call(&format!("call/{index}"), set("x"), "thread", None);
        }
        assert_eq!(slots.seen_calls.len(), MAX_SEEN_CALLS);
        assert!(slots.apply_call("call/0", set("again"), "thread", None));

        slots.link_run("kr-2026-12-14", "thread-a");
        assert_eq!(slots.run_conversation("kr-2026-12-14"), Some("thread-a"));
        assert_eq!(slots.run_conversation("other"), None);

        let saved = serde_json::to_string(&slots).expect("serializes");
        let loaded: ProjectSlots = serde_json::from_str(&saved).expect("deserializes");
        assert_eq!(loaded, slots);
    }

    #[test]
    fn project_keys_ignore_folder_order() {
        let first = project_key([std::path::Path::new("/b"), std::path::Path::new("/a")]);
        let second = project_key([std::path::Path::new("/a"), std::path::Path::new("/b")]);
        assert_eq!(first, second);
        assert_eq!(project_key([]), None);
    }
}
