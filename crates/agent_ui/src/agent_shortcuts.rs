use gpui::{App, Context, Entity, Render, Window};
use project::{AgentId, AgentRegistryStore, Project};
use ui::{ButtonLike, Tooltip, prelude::*};
use workspace::{ItemHandle, StatusItemView};

use crate::NewExternalAgentThread;

/// The agents that get a status bar button, in display order.
const SHORTCUT_AGENTS: [(&str, &str, IconName); 3] = [
    ("claude-acp", "Claude", IconName::AiClaude),
    ("codex-acp", "Codex", IconName::AiOpenAi),
    ("cursor", "Cursor", IconName::Sparkle),
];

/// Status bar buttons that start a new thread with an installed external agent.
pub struct AgentShortcuts {
    project: Entity<Project>,
}

impl AgentShortcuts {
    pub fn new(project: Entity<Project>, cx: &mut Context<Self>) -> Self {
        // Agents load after startup, so the buttons follow the store.
        let agent_server_store = project.read(cx).agent_server_store().clone();
        cx.observe(&agent_server_store, |_, _, cx| cx.notify())
            .detach();
        if let Some(registry_store) = AgentRegistryStore::try_global(cx) {
            cx.observe(&registry_store, |_, _, cx| cx.notify()).detach();
        }
        Self { project }
    }
}

impl Render for AgentShortcuts {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let agent_server_store = self.project.read(cx).agent_server_store().read(cx);
        let registry_store = AgentRegistryStore::try_global(cx);
        let registry_store = registry_store.as_ref().map(|store| store.read(cx));

        let buttons = SHORTCUT_AGENTS
            .into_iter()
            .filter_map(|(id, name, fallback_icon)| {
                let agent_id = AgentId::new(id);
                if !agent_server_store
                    .external_agents()
                    .any(|installed| installed == &agent_id)
                {
                    return None;
                }

                let icon_path = agent_server_store.agent_icon(&agent_id).or_else(|| {
                    registry_store
                        .and_then(|store| store.agent(&agent_id))
                        .and_then(|agent| agent.icon_path().cloned())
                });
                let icon = match icon_path {
                    Some(path) => Icon::from_external_svg(path),
                    None => Icon::new(fallback_icon),
                };
                let label = format!("New {name} Thread");

                Some(
                    ButtonLike::new(SharedString::from(format!("agent-shortcut-{id}")))
                        .child(
                            icon.size(workspace::StatusBarSettings::icon_size_or(
                                IconSize::Small,
                                cx,
                            ))
                            .color(Color::Muted),
                        )
                        .tooltip(Tooltip::text(label))
                        .on_click(move |_, window, cx| {
                            window.dispatch_action(
                                Box::new(NewExternalAgentThread::new(agent_id.clone())),
                                cx,
                            );
                        }),
                )
            })
            .collect::<Vec<_>>();

        h_flex().gap_0p5().children(buttons)
    }
}

impl StatusItemView for AgentShortcuts {
    fn set_active_pane_item(
        &mut self,
        _active_pane_item: Option<&dyn ItemHandle>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }

    fn hide_setting(&self, _: &App) -> Option<workspace::HideStatusItem> {
        None
    }
}
