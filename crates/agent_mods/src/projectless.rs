use anyhow::{Context as _, Result, ensure};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const LIST_PROJECTS_TOOL_NAME: &str = "list_projects";
pub const SUGGEST_PROJECT_TOOL_NAME: &str = "suggest_project";
/// Tells the MCP server that the session has no project, and which file lists the projects.
pub const PROJECTS_FILE_FLAG: &str = "--projects-file";

/// Suggest the project this conversation belongs in. The user gets a button that continues the
/// conversation there, in a new session that starts from `handoff`.
///
/// The user decides, so end your turn after this call. Call it again only for another project.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SuggestProjectInput {
    /// The absolute path of the project's folder.
    pub path: PathBuf,
    /// Why this project fits, in one short sentence for the user.
    pub reason: String,
    /// The first message of the new session. It knows nothing of this conversation, so include
    /// the user's request, what you found out and any files you made, with absolute paths.
    pub handoff: String,
}

impl SuggestProjectInput {
    pub(crate) fn check(&self) -> Result<()> {
        ensure!(
            self.path.is_absolute(),
            "`path` must be an absolute path, not {}",
            self.path.display()
        );
        ensure!(self.path.is_dir(), "{} is no folder", self.path.display());
        ensure!(
            self.path != *paths::no_project_dir(),
            "this session already runs in that folder; suggest one of the user's projects"
        );
        ensure!(!self.handoff.trim().is_empty(), "`handoff` is empty");
        Ok(())
    }
}

/// The project a finished tool call suggests. Agents name MCP tools in their own way, so the input
/// decides when the name doesn't.
pub fn suggested_project_from_tool_call(
    tool_name: Option<&str>,
    raw_input: Option<&serde_json::Value>,
) -> Option<SuggestProjectInput> {
    let raw_input = raw_input?;
    let named = tool_name.is_some_and(|name| name.ends_with(SUGGEST_PROJECT_TOOL_NAME));
    let has_the_shape = || {
        raw_input.as_object().is_some_and(|object| {
            object.len() == 3
                && ["path", "reason", "handoff"]
                    .iter()
                    .all(|key| object.contains_key(*key))
        })
    };
    if !named && !has_the_shape() {
        return None;
    }
    serde_json::from_value(raw_input.clone()).ok()
}

/// Where Graft keeps the list of the user's projects for sessions without one.
pub fn projects_file() -> PathBuf {
    paths::data_dir().join("known_projects.json")
}

pub(crate) fn list_projects(projects_file: &Path) -> Result<String> {
    let text = std::fs::read_to_string(projects_file)
        .with_context(|| format!("reading {}", projects_file.display()))?;
    let projects = serde_json::from_str::<Vec<PathBuf>>(&text)
        .with_context(|| format!("reading {}", projects_file.display()))?;
    let projects = projects
        .iter()
        .filter(|path| path.is_dir())
        .map(|path| format!("- {}", path.display()))
        .collect::<Vec<_>>();
    if projects.is_empty() {
        return Ok("Graft knows no projects yet. Ask the user for the folder.".into());
    }
    Ok(format!(
        "The user's projects, last used first:\n{}",
        projects.join("\n")
    ))
}
