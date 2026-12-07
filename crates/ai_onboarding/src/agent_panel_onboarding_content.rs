use std::sync::Arc;

use client::{Client, UserStore};
use gpui::{Entity, IntoElement, ParentElement};
use ui::{Tooltip, prelude::*};

use crate::{AgentPanelOnboardingCard, ApiKeysWithoutProviders};

/// Shown in the agent panel until a model provider is configured.
pub struct AgentPanelOnboarding {
    dismiss: Arc<dyn Fn(&mut Window, &mut App)>,
}

impl AgentPanelOnboarding {
    pub fn new(
        _user_store: Entity<UserStore>,
        _client: Arc<Client>,
        dismiss: impl Fn(&mut Window, &mut App) + 'static,
        _cx: &mut Context<Self>,
    ) -> Self {
        Self {
            dismiss: Arc::new(dismiss),
        }
    }
}

impl Render for AgentPanelOnboarding {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let dismiss = self.dismiss.clone();

        AgentPanelOnboardingCard::new().child(
            v_flex()
                .w_full()
                .relative()
                .child(ApiKeysWithoutProviders::new())
                .child(
                    h_flex().absolute().top_0().right_0().child(
                        IconButton::new("dismiss_onboarding", IconName::Close)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("Dismiss"))
                            .on_click(move |_, window, cx| dismiss(window, cx)),
                    ),
                ),
        )
    }
}
