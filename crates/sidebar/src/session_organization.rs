use agent_ui::{TerminalId, ThreadId};
use gpui::{App, Hsla};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use theme::ActiveTheme;
use ui::IconName;
use workspace::ProjectGroupKey;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SessionIcon {
    Folder,
    Star,
    Sparkle,
    Flame,
    Code,
    FileCode,
    Terminal,
    Book,
    Bookmark,
    Pin,
    Bell,
    Lock,
    Check,
    Archive,
    ZedAgent,
}

impl SessionIcon {
    pub const ALL: &'static [Self] = &[
        Self::Folder,
        Self::Star,
        Self::Sparkle,
        Self::Flame,
        Self::Code,
        Self::FileCode,
        Self::Terminal,
        Self::Book,
        Self::Bookmark,
        Self::Pin,
        Self::Bell,
        Self::Lock,
        Self::Check,
        Self::Archive,
        Self::ZedAgent,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Folder => "Folder",
            Self::Star => "Star",
            Self::Sparkle => "Sparkle",
            Self::Flame => "Flame",
            Self::Code => "Code",
            Self::FileCode => "File",
            Self::Terminal => "Terminal",
            Self::Book => "Book",
            Self::Bookmark => "Bookmark",
            Self::Pin => "Pin",
            Self::Bell => "Bell",
            Self::Lock => "Lock",
            Self::Check => "Check",
            Self::Archive => "Archive",
            Self::ZedAgent => "Agent",
        }
    }

    pub fn icon_name(self) -> IconName {
        match self {
            Self::Folder => IconName::Folder,
            Self::Star => IconName::Star,
            Self::Sparkle => IconName::Sparkle,
            Self::Flame => IconName::Flame,
            Self::Code => IconName::Code,
            Self::FileCode => IconName::FileCode,
            Self::Terminal => IconName::Terminal,
            Self::Book => IconName::Book,
            Self::Bookmark => IconName::Bookmark,
            Self::Pin => IconName::Pin,
            Self::Bell => IconName::Bell,
            Self::Lock => IconName::Lock,
            Self::Check => IconName::Check,
            Self::Archive => IconName::Archive,
            Self::ZedAgent => IconName::ZedAgent,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SessionHighlightColor {
    Red,
    Orange,
    Yellow,
    Green,
    Teal,
    Blue,
    Purple,
    Pink,
}

impl SessionHighlightColor {
    pub const ALL: &'static [Self] = &[
        Self::Red,
        Self::Orange,
        Self::Yellow,
        Self::Green,
        Self::Teal,
        Self::Blue,
        Self::Purple,
        Self::Pink,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Red => "Red",
            Self::Orange => "Orange",
            Self::Yellow => "Yellow",
            Self::Green => "Green",
            Self::Teal => "Teal",
            Self::Blue => "Blue",
            Self::Purple => "Purple",
            Self::Pink => "Pink",
        }
    }

    pub fn swatch_color(self, cx: &App) -> Hsla {
        let status = cx.theme().status();
        let players = cx.theme().players();
        match self {
            Self::Red => status.error,
            Self::Orange => players.color_for_participant(4).cursor,
            Self::Yellow => status.warning,
            Self::Green => status.created,
            Self::Teal => players.color_for_participant(2).cursor,
            Self::Blue => status.info,
            Self::Purple => players.color_for_participant(3).cursor,
            Self::Pink => players.color_for_participant(5).cursor,
        }
    }

    pub fn bg_color(self, cx: &App) -> Hsla {
        self.swatch_color(cx).opacity(0.16)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionFolder {
    pub id: u64,
    pub project_group_key: String,
    pub name: String,
    #[serde(default)]
    pub icon: Option<SessionIcon>,
    #[serde(default)]
    pub highlight: Option<SessionHighlightColor>,
    #[serde(default)]
    pub collapsed: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionAppearance {
    #[serde(default)]
    pub icon: Option<SessionIcon>,
    #[serde(default)]
    pub highlight: Option<SessionHighlightColor>,
}

impl SessionAppearance {
    pub fn is_empty(&self) -> bool {
        self.icon.is_none() && self.highlight.is_none()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionOrganizationState {
    #[serde(default)]
    pub next_folder_id: u64,
    #[serde(default)]
    pub folders: Vec<SessionFolder>,
    #[serde(default)]
    pub session_folders: HashMap<String, u64>,
    #[serde(default)]
    pub session_appearances: HashMap<String, SessionAppearance>,
}

impl SessionOrganizationState {
    pub fn project_group_id(key: &ProjectGroupKey) -> String {
        let paths = key
            .path_list()
            .paths()
            .iter()
            .map(|path| path.to_string_lossy())
            .collect::<Vec<_>>()
            .join("\n");
        match key.host() {
            Some(host) => format!("{}::{}", host.display_name(), paths),
            None => paths,
        }
    }

    pub fn thread_key(thread_id: ThreadId) -> String {
        format!("thread:{thread_id:?}")
    }

    pub fn terminal_key(terminal_id: TerminalId) -> String {
        format!("terminal:{terminal_id}")
    }

    pub fn create_folder(&mut self, project_group_key: &ProjectGroupKey, name: String) -> u64 {
        self.next_folder_id += 1;
        let id = self.next_folder_id;
        self.folders.push(SessionFolder {
            id,
            project_group_key: Self::project_group_id(project_group_key),
            name,
            icon: None,
            highlight: None,
            collapsed: false,
        });
        id
    }

    pub fn folder(&self, folder_id: u64) -> Option<&SessionFolder> {
        self.folders.iter().find(|folder| folder.id == folder_id)
    }

    pub fn folders_for_group<'a>(
        &'a self,
        project_group_key: &ProjectGroupKey,
    ) -> Vec<&'a SessionFolder> {
        let group_id = Self::project_group_id(project_group_key);
        self.folders
            .iter()
            .filter(|folder| folder.project_group_key == group_id)
            .collect()
    }

    pub fn rename_folder(&mut self, folder_id: u64, name: String) {
        if let Some(folder) = self
            .folders
            .iter_mut()
            .find(|folder| folder.id == folder_id)
        {
            folder.name = name;
        }
    }

    pub fn delete_folder(&mut self, folder_id: u64) {
        self.folders.retain(|folder| folder.id != folder_id);
        self.session_folders
            .retain(|_, assigned_id| *assigned_id != folder_id);
    }

    pub fn toggle_folder_collapsed(&mut self, folder_id: u64) {
        if let Some(folder) = self
            .folders
            .iter_mut()
            .find(|folder| folder.id == folder_id)
        {
            folder.collapsed = !folder.collapsed;
        }
    }

    pub fn set_folder_collapsed(&mut self, folder_id: u64, collapsed: bool) {
        if let Some(folder) = self
            .folders
            .iter_mut()
            .find(|folder| folder.id == folder_id)
        {
            folder.collapsed = collapsed;
        }
    }

    pub fn set_folder_icon(&mut self, folder_id: u64, icon: Option<SessionIcon>) {
        if let Some(folder) = self
            .folders
            .iter_mut()
            .find(|folder| folder.id == folder_id)
        {
            folder.icon = icon;
        }
    }

    pub fn set_folder_highlight(
        &mut self,
        folder_id: u64,
        highlight: Option<SessionHighlightColor>,
    ) {
        if let Some(folder) = self
            .folders
            .iter_mut()
            .find(|folder| folder.id == folder_id)
        {
            folder.highlight = highlight;
        }
    }

    pub fn session_folder(&self, session_key: &str) -> Option<u64> {
        let folder_id = self.session_folders.get(session_key).copied()?;
        self.folder(folder_id).map(|folder| folder.id)
    }

    pub fn move_session_to_folder(&mut self, session_key: String, folder_id: Option<u64>) {
        match folder_id {
            Some(id) if self.folder(id).is_some() => {
                self.session_folders.insert(session_key, id);
            }
            _ => {
                self.session_folders.remove(&session_key);
            }
        }
    }

    pub fn session_appearance(&self, session_key: &str) -> Option<&SessionAppearance> {
        self.session_appearances.get(session_key)
    }

    pub fn set_session_icon(&mut self, session_key: String, icon: Option<SessionIcon>) {
        let entry = self
            .session_appearances
            .entry(session_key.clone())
            .or_default();
        entry.icon = icon;
        if entry.is_empty() {
            self.session_appearances.remove(&session_key);
        }
    }

    pub fn set_session_highlight(
        &mut self,
        session_key: String,
        highlight: Option<SessionHighlightColor>,
    ) {
        let entry = self
            .session_appearances
            .entry(session_key.clone())
            .or_default();
        entry.highlight = highlight;
        if entry.is_empty() {
            self.session_appearances.remove(&session_key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use util::path_list::PathList;

    #[test]
    fn test_folder_and_session_organization_roundtrip() {
        let mut state = SessionOrganizationState::default();
        let group = ProjectGroupKey::new(None, PathList::new(&[PathBuf::from("/tmp/project")]));

        let folder_id = state.create_folder(&group, "Backend".to_string());
        assert_eq!(state.folders_for_group(&group).len(), 1);

        state.rename_folder(folder_id, "API".to_string());
        state.set_folder_icon(folder_id, Some(SessionIcon::Flame));
        state.set_folder_highlight(folder_id, Some(SessionHighlightColor::Blue));
        state.toggle_folder_collapsed(folder_id);

        let thread_key = SessionOrganizationState::thread_key(ThreadId::new());
        state.move_session_to_folder(thread_key.clone(), Some(folder_id));
        state.set_session_icon(thread_key.clone(), Some(SessionIcon::Star));
        state.set_session_highlight(thread_key.clone(), Some(SessionHighlightColor::Green));

        let json = serde_json::to_string(&state).expect("serialize");
        let restored: SessionOrganizationState = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(restored, state);

        let folder = restored.folder(folder_id).expect("folder exists");
        assert_eq!(folder.name, "API");
        assert_eq!(folder.icon, Some(SessionIcon::Flame));
        assert_eq!(folder.highlight, Some(SessionHighlightColor::Blue));
        assert!(folder.collapsed);
        assert_eq!(restored.session_folder(&thread_key), Some(folder_id));

        let appearance = restored
            .session_appearance(&thread_key)
            .expect("appearance exists");
        assert_eq!(appearance.icon, Some(SessionIcon::Star));
        assert_eq!(appearance.highlight, Some(SessionHighlightColor::Green));

        // Deleting a folder ungroups its sessions without losing session appearance.
        state.delete_folder(folder_id);
        assert!(state.folder(folder_id).is_none());
        assert_eq!(state.session_folder(&thread_key), None);
        assert!(state.session_appearance(&thread_key).is_some());

        // Clearing both icon and highlight removes the empty appearance entry.
        state.set_session_icon(thread_key.clone(), None);
        state.set_session_highlight(thread_key.clone(), None);
        assert!(state.session_appearance(&thread_key).is_none());
    }
}
