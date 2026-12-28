//! Sessions that belong to no project. They share one folder, and their agent can suggest the
//! project to continue in.

use std::path::PathBuf;

use acp_thread::{ToolCall, ToolCallStatus};
use agent_mods::SuggestProjectInput;
use anyhow::{Context as _, Result};
use collections::HashSet;
use fs::Fs;
use gpui::{App, Entity, Task, WeakEntity, Window};
use project::trusted_worktrees::{PathTrust, TrustedWorktrees};
use util::{ResultExt as _, path_list::PathList};
use workspace::{
    MultiWorkspace, OpenMode, SerializedWorkspaceLocation, Workspace, WorkspaceDb,
    notifications::DetachAndPromptErr as _,
};

use crate::{Agent, AgentPanel};

pub(crate) fn suggested_project(tool_call: &ToolCall) -> Option<SuggestProjectInput> {
    if !matches!(tool_call.status(), ToolCallStatus::Completed) {
        return None;
    }
    agent_mods::suggested_project_from_tool_call(
        tool_call.tool_name.as_deref(),
        tool_call.raw_input.as_ref(),
    )
}

/// Opens the workspace that sessions without a project share.
pub fn open_no_project_workspace(
    multi_workspace: &Entity<MultiWorkspace>,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<Entity<Workspace>>> {
    let fs = <dyn Fs>::global(cx);
    let database = WorkspaceDb::global(cx);
    let multi_workspace = multi_workspace.downgrade();
    window.spawn(cx, async move |cx| {
        let folder = paths::no_project_dir().clone();
        fs.create_dir(&folder)
            .await
            .with_context(|| format!("creating {}", folder.display()))?;
        // The session works without the list, only its agent can't look projects up.
        save_known_projects(&database, fs.as_ref()).await.log_err();

        let open = multi_workspace.update_in(cx, |multi_workspace, window, cx| {
            multi_workspace.find_or_create_local_workspace(
                PathList::new(std::slice::from_ref(&folder)),
                None,
                Some(Box::new(move |workspace, _, cx| {
                    // Graft made this folder, so it must not ask whether the user trusts it.
                    let worktree_store = workspace.project().read(cx).worktree_store();
                    if let Some(trusted_worktrees) = TrustedWorktrees::try_get_global(cx) {
                        trusted_worktrees.update(cx, |trusted_worktrees, cx| {
                            trusted_worktrees.trust(
                                &worktree_store,
                                HashSet::from_iter([PathTrust::AbsPath(folder)]),
                                cx,
                            )
                        });
                    }
                })),
                OpenMode::Activate,
                None,
                window,
                cx,
            )
        })?;
        let workspace = open.await?;
        wait_for_panels(&workspace, cx).await?;
        Ok(workspace)
    })
}

async fn save_known_projects(database: &WorkspaceDb, fs: &dyn Fs) -> Result<()> {
    let projects = database
        .recent_project_workspaces(fs)
        .await?
        .into_iter()
        .filter(|recent| matches!(recent.location, SerializedWorkspaceLocation::Local))
        .flat_map(|recent| recent.paths.ordered_paths().cloned().collect::<Vec<_>>())
        .filter(|path| path != paths::no_project_dir())
        .collect::<Vec<PathBuf>>();
    fs.atomic_write(
        agent_mods::projects_file(),
        serde_json::to_string_pretty(&projects)?,
    )
    .await
}

async fn wait_for_panels(
    workspace: &Entity<Workspace>,
    cx: &mut gpui::AsyncWindowContext,
) -> Result<()> {
    let panels = workspace.update(cx, |workspace, _| workspace.take_panels_task());
    if let Some(panels) = panels {
        panels.await?;
    }
    Ok(())
}

/// Opens the suggested project and starts a session there with the agent's handoff.
pub(crate) fn continue_in_project(
    suggestion: SuggestProjectInput,
    agent: Agent,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    let fs = <dyn Fs>::global(cx);
    let multi_workspace = window.root::<MultiWorkspace>().flatten();
    window
        .spawn(cx, async move |cx| {
            let multi_workspace = multi_workspace.context("this window has no projects")?;
            anyhow::ensure!(
                fs.is_dir(&suggestion.path).await,
                "{} is no folder",
                suggestion.path.display()
            );
            let open = multi_workspace.update_in(cx, |multi_workspace, window, cx| {
                multi_workspace.find_or_create_local_workspace(
                    PathList::new(&[suggestion.path]),
                    None,
                    None,
                    OpenMode::Activate,
                    Some(workspace),
                    window,
                    cx,
                )
            })?;
            let workspace = open.await?;
            wait_for_panels(&workspace, cx).await?;
            workspace.update_in(cx, |workspace, window, cx| {
                let panel = workspace
                    .panel::<AgentPanel>(cx)
                    .context("the project has no agent panel")?;
                panel.update(cx, |panel, cx| {
                    panel.start_thread_with_prompt(agent, suggestion.handoff, window, cx)
                });
                workspace.focus_panel::<AgentPanel>(window, cx);
                anyhow::Ok(())
            })?
        })
        .detach_and_prompt_err("Failed to open the project", window, cx, |error, _, _| {
            Some(format!("{error:#}"))
        });
}
