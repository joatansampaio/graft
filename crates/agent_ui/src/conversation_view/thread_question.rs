use std::rc::Rc;

use acp_thread::{
    AcpThread, AcpThreadEvent, AgentConnection, AgentThreadEntry, AssistantMessageChunk,
    SubmissionResponse, ThreadStatus,
};
use agent_mods::SlotName;
use editor::{Editor, EditorElement, EditorStyle};
use futures::{StreamExt as _, channel::mpsc};
use gpui::{
    Entity, EventEmitter, FocusHandle, Focusable, KeyContext, Subscription, Task, TextStyle,
    WeakEntity, actions, prelude::*,
};
use markdown::{Markdown, MarkdownElement, MarkdownFont, MarkdownStyle};
use settings::Settings as _;
use theme_settings::ThemeSettings;
use ui::{CommonAnimationExt as _, Tooltip, prelude::*};
use util::ResultExt as _;

use super::{ConversationView, SubagentActivity};

actions!(
    agent,
    [
        /// Sends the question typed in the thread question box.
        AskThreadQuestion,
        /// Closes the thread question box.
        DismissThreadQuestion,
    ]
);

/// How much of the conversation goes into the snapshot. The latest entries are kept, since a
/// question is almost always about what is happening now.
const TRANSCRIPT_BUDGET_CHARS: usize = 40_000;
const ENTRY_LIMIT_CHARS: usize = 3_000;
const SUBAGENT_ENTRIES: usize = 3;
const SUBAGENT_ENTRY_LIMIT_CHARS: usize = 1_500;
const MOD_CONTENT_LIMIT_CHARS: usize = 8_000;

pub(crate) enum ThreadQuestionEvent {
    Dismissed,
}

enum QuestionState {
    Empty,
    Asking,
    Answered,
    Failed(SharedString),
}

/// A session of the conversation's own agent that answers one question about the
/// conversation. Graft never shows it as a thread, and closes it when the question is done.
struct HiddenSession {
    connection: Rc<dyn AgentConnection>,
    thread: Entity<AcpThread>,
    _subscription: Subscription,
}

impl HiddenSession {
    fn close(self, cx: &mut App) {
        let session_id = self.thread.read(cx).session_id().clone();
        if self.thread.read(cx).status() != ThreadStatus::Idle {
            self.connection.cancel(&session_id, cx).log_err();
        }
        if self.connection.supports_close_session() {
            self.connection
                .clone()
                .close_session(&session_id, cx)
                .detach_and_log_err(cx);
        }
    }
}

/// The box that the agent panel's question button opens: the user asks about what is happening
/// in the conversation, and a short-lived session of the same agent answers from a snapshot of
/// it, without interrupting the conversation's own turn.
pub(crate) struct ThreadQuestion {
    conversation: WeakEntity<ConversationView>,
    question_editor: Entity<Editor>,
    answer: Entity<Markdown>,
    state: QuestionState,
    agent_name: SharedString,
    session: Option<HiddenSession>,
    task: Option<Task<()>>,
    focus_handle: FocusHandle,
}

impl EventEmitter<ThreadQuestionEvent> for ThreadQuestion {}

impl Focusable for ThreadQuestion {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ThreadQuestion {
    pub(crate) fn new(
        conversation: WeakEntity<ConversationView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let question_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text(
                "Ask about this thread, such as \"What is each subagent doing?\"",
                window,
                cx,
            );
            editor
        });
        Self {
            conversation,
            question_editor,
            answer: cx.new(|cx| Markdown::new("".into(), None, None, cx)),
            state: QuestionState::Empty,
            agent_name: "the agent".into(),
            session: None,
            task: None,
            focus_handle: cx.focus_handle(),
        }
    }

    pub(crate) fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.question_editor.focus_handle(cx).focus(window, cx);
    }

    fn dismiss(&mut self, _: &DismissThreadQuestion, _window: &mut Window, cx: &mut Context<Self>) {
        self.stop(cx);
        cx.emit(ThreadQuestionEvent::Dismissed);
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.task = None;
        if let Some(session) = self.session.take() {
            session.close(cx);
        }
        if matches!(self.state, QuestionState::Asking) {
            self.state = QuestionState::Answered;
        }
        cx.notify();
    }

    fn ask(&mut self, _: &AskThreadQuestion, _window: &mut Window, cx: &mut Context<Self>) {
        let question = self.question_editor.read(cx).text(cx).trim().to_string();
        if question.is_empty() {
            return;
        }
        self.stop(cx);
        self.answer
            .update(cx, |answer, cx| answer.reset("".into(), cx));

        let Some(context) = self
            .conversation
            .upgrade()
            .and_then(|conversation| QuestionContext::read(conversation.read(cx), cx))
        else {
            self.state = QuestionState::Failed("This thread hasn't started yet.".into());
            cx.notify();
            return;
        };
        self.agent_name = context.agent_name.clone();
        self.state = QuestionState::Asking;
        let prompt = question_prompt(&context.snapshot, &question);
        let new_session = context.connection.clone().new_session(
            context.project.clone(),
            context.work_dirs.clone(),
            cx,
        );
        let connection = context.connection;
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = async {
                let thread = new_session.await?;
                let (stopped_tx, mut stopped_rx) = mpsc::unbounded::<()>();
                let submission = this.update(cx, |this, cx| {
                    let subscription =
                        cx.subscribe(&thread, move |this, thread, event, cx| match event {
                            AcpThreadEvent::NewEntry | AcpThreadEvent::EntryUpdated(_) => {
                                this.show_answer(&thread, cx);
                            }
                            AcpThreadEvent::ToolAuthorizationRequested(_) => {
                                // The answer must come from the snapshot alone, so a tool call
                                // that needs the user's permission ends the question.
                                if let Some(session) = &this.session {
                                    let session_id = session.thread.read(cx).session_id().clone();
                                    session.connection.cancel(&session_id, cx).log_err();
                                }
                            }
                            AcpThreadEvent::Stopped { .. }
                            | AcpThreadEvent::Error
                            | AcpThreadEvent::ConnectionLost => {
                                stopped_tx.unbounded_send(()).ok();
                            }
                            _ => {}
                        });
                    this.session = Some(HiddenSession {
                        connection: connection.clone(),
                        thread: thread.clone(),
                        _subscription: subscription,
                    });
                    thread.update(cx, |thread, cx| thread.send(vec![prompt.into()], cx))
                })?;
                // A completion-based agent answers when the prompt resolves; an agent that only
                // acknowledges the prompt reports the end of the turn with a stop event.
                if let Some(SubmissionResponse::Accepted(_)) = submission.await? {
                    while thread.read_with(cx, |thread, _| thread.status()) != ThreadStatus::Idle {
                        if stopped_rx.next().await.is_none() {
                            break;
                        }
                    }
                }
                this.update(cx, |this, cx| this.show_answer(&thread, cx))?;
                anyhow::Ok(())
            }
            .await;
            this.update(cx, |this, cx| {
                if let Some(session) = this.session.take() {
                    session.close(cx);
                }
                this.state = match result {
                    Ok(()) => QuestionState::Answered,
                    Err(error) => QuestionState::Failed(format!("{error:#}").into()),
                };
                cx.notify();
            })
            .log_err();
        }));
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn ask_for_test(
        &mut self,
        question: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.question_editor
            .update(cx, |editor, cx| editor.set_text(question, window, cx));
        self.ask(&AskThreadQuestion, window, cx);
    }

    #[cfg(test)]
    pub(crate) fn answer_source(&self, cx: &App) -> String {
        self.answer.read(cx).source().to_string()
    }

    fn show_answer(&mut self, thread: &Entity<AcpThread>, cx: &mut Context<Self>) {
        let text = answer_text(thread.read(cx), cx);
        self.answer
            .update(cx, |answer, cx| answer.reset(text.into(), cx));
        cx.notify();
    }
}

/// What the hidden session needs from the conversation, read when the question is sent.
struct QuestionContext {
    snapshot: String,
    agent_name: SharedString,
    connection: Rc<dyn AgentConnection>,
    project: Entity<project::Project>,
    work_dirs: util::path_list::PathList,
}

impl QuestionContext {
    fn read(conversation: &ConversationView, cx: &App) -> Option<Self> {
        let root_thread = conversation.root_thread(cx)?;
        let root = root_thread.read(cx);
        let agent_name: SharedString = root
            .connection()
            .agent_display_name()
            .map(|name| SharedString::from(name.to_string()))
            .unwrap_or_else(|| "the agent".into());

        let subagents = conversation
            .subagent_summaries(cx)
            .into_iter()
            .filter_map(|summary| {
                let thread = root.subagent(&summary.session_id)?.read(cx);
                Some(SubagentSnapshot {
                    title: summary.title.to_string(),
                    activity: summary.activity,
                    latest: thread
                        .entries()
                        .iter()
                        .rev()
                        .take(SUBAGENT_ENTRIES)
                        .rev()
                        .map(|entry| {
                            util::truncate_and_trailoff(
                                entry.to_markdown(cx).trim(),
                                SUBAGENT_ENTRY_LIMIT_CHARS,
                            )
                        })
                        .collect(),
                })
            })
            .collect::<Vec<_>>();

        let mut mod_content = Vec::new();
        if let Some(root_view) = conversation.root_thread_view() {
            let slots = root_view.read(cx).mod_slots(cx);
            for slot in [SlotName::Band, SlotName::Panel] {
                for (mod_id, content) in slots.in_slot(slot) {
                    if let Some(json) = serde_json::to_string(content).log_err() {
                        mod_content.push(format!(
                            "{} of mod {mod_id}: {}",
                            slot.label(),
                            util::truncate_and_trailoff(&json, MOD_CONTENT_LIMIT_CHARS)
                        ));
                    }
                }
            }
        }

        let entries = root
            .entries()
            .iter()
            .map(|entry| entry.to_markdown(cx))
            .collect::<Vec<_>>();
        let snapshot = build_snapshot(&SnapshotParts {
            title: root.title().map(|title| title.to_string()),
            agent_name: agent_name.to_string(),
            generating: root.status() == ThreadStatus::Generating,
            entries,
            subagents,
            mod_content,
        });

        Some(Self {
            snapshot,
            agent_name,
            connection: root.connection().clone(),
            project: root.project().clone(),
            work_dirs: root.work_dirs().cloned().unwrap_or_default(),
        })
    }
}

struct SubagentSnapshot {
    title: String,
    activity: SubagentActivity,
    latest: Vec<String>,
}

struct SnapshotParts {
    title: Option<String>,
    agent_name: String,
    generating: bool,
    entries: Vec<String>,
    subagents: Vec<SubagentSnapshot>,
    mod_content: Vec<String>,
}

fn build_snapshot(parts: &SnapshotParts) -> String {
    let mut transcript = Vec::new();
    let mut used = 0;
    for entry in parts.entries.iter().rev() {
        let entry = util::truncate_and_trailoff(entry.trim(), ENTRY_LIMIT_CHARS);
        if entry.is_empty() {
            continue;
        }
        used += entry.chars().count();
        if used > TRANSCRIPT_BUDGET_CHARS && !transcript.is_empty() {
            transcript.push("(Earlier parts of the conversation are left out.)".to_string());
            break;
        }
        transcript.push(entry);
    }
    transcript.reverse();

    let mut snapshot = format!(
        "# Conversation: {}\n\nAgent: {}. State: {}.\n\n## Transcript (oldest first, long parts cut)\n\n{}\n",
        parts.title.as_deref().unwrap_or("Untitled"),
        parts.agent_name,
        if parts.generating {
            "the agent is working on a turn now"
        } else {
            "the agent is idle"
        },
        transcript.join("\n\n"),
    );
    if !parts.subagents.is_empty() {
        snapshot.push_str("\n## Subagents\n");
        for subagent in &parts.subagents {
            let activity = match subagent.activity {
                SubagentActivity::Running => "running",
                SubagentActivity::WaitingForConfirmation => "waiting for the user's permission",
                SubagentActivity::Done => "done",
                SubagentActivity::Failed => "failed",
            };
            snapshot.push_str(&format!(
                "\n### {} ({activity})\n\n{}\n",
                subagent.title,
                subagent.latest.join("\n\n")
            ));
        }
    }
    if !parts.mod_content.is_empty() {
        snapshot.push_str("\n## Mod panels shown beside the conversation (JSON)\n\n");
        snapshot.push_str(&parts.mod_content.join("\n\n"));
        snapshot.push('\n');
    }
    snapshot
}

fn question_prompt(snapshot: &str, question: &str) -> String {
    format!(
        "You answer one question from the user of Graft, a code editor, about an agent \
         conversation that is happening in Graft right now. Graft gives you a snapshot of that \
         conversation below. Answer from the snapshot only: don't use tools, read files or run \
         commands, and don't continue the work it describes. Be brief: a few sentences or a \
         short list. If the snapshot doesn't show the answer, say so.\n\n\
         <snapshot>\n{snapshot}\n</snapshot>\n\nQuestion: {question}"
    )
}

/// The hidden session's reply: its assistant messages, without thoughts or tool calls.
fn answer_text(thread: &AcpThread, cx: &App) -> String {
    thread
        .entries()
        .iter()
        .filter_map(|entry| match entry {
            AgentThreadEntry::AssistantMessage(message) => Some(message),
            _ => None,
        })
        .flat_map(|message| &message.chunks)
        .filter_map(|chunk| match chunk {
            AssistantMessageChunk::Message { block, .. } => Some(block.to_markdown(cx)),
            AssistantMessageChunk::Thought { .. } => None,
        })
        .filter(|text| !text.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

impl Render for ThreadQuestion {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().colors();
        let mut key_context = KeyContext::new_with_defaults(cx.platform_info().os);
        key_context.add("AcpThreadQuestion");
        let asking = matches!(self.state, QuestionState::Asking);
        let has_answer = !self.answer.read(cx).source().is_empty();

        let status = match &self.state {
            QuestionState::Asking => Some(
                h_flex()
                    .gap_1p5()
                    .child(
                        Icon::new(IconName::LoadCircle)
                            .size(IconSize::Small)
                            .color(Color::Muted)
                            .with_rotate_animation(2),
                    )
                    .child(
                        Label::new(format!("Asking {}…", self.agent_name))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .into_any_element(),
            ),
            QuestionState::Failed(error) => Some(
                Label::new(error.clone())
                    .size(LabelSize::Small)
                    .color(Color::Error)
                    .into_any_element(),
            ),
            QuestionState::Answered if !has_answer => Some(
                Label::new("No answer.")
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .into_any_element(),
            ),
            QuestionState::Empty | QuestionState::Answered => None,
        };

        v_flex()
            .id("thread-question")
            .track_focus(&self.focus_handle)
            .key_context(key_context)
            .on_action(cx.listener(Self::ask))
            .on_action(cx.listener(Self::dismiss))
            .mx_2()
            .mb_2()
            .p_2()
            .gap_2()
            .border_1()
            .border_color(theme.border)
            .rounded_md()
            .bg(theme.panel_background)
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Icon::new(IconName::CircleHelp)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        h_flex()
                            .flex_1()
                            .min_h_8()
                            .px_2()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.editor_background)
                            .rounded_md()
                            .child(
                                div()
                                    .flex_1()
                                    .child(render_question_input(&self.question_editor, cx)),
                            ),
                    )
                    .child(
                        IconButton::new("thread-question-ask", IconName::ArrowUp)
                            .icon_size(IconSize::Small)
                            .disabled(asking)
                            .tooltip(Tooltip::text("Ask"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.ask(&AskThreadQuestion, window, cx)
                            })),
                    )
                    .child(
                        IconButton::new("thread-question-close", IconName::Close)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("Close"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.dismiss(&DismissThreadQuestion, window, cx)
                            })),
                    ),
            )
            .when(has_answer, |this| {
                this.child(
                    div()
                        .id("thread-question-answer")
                        .max_h(rems(18.))
                        .overflow_y_scroll()
                        .child(MarkdownElement::new(
                            self.answer.clone(),
                            MarkdownStyle::themed(MarkdownFont::Agent, window, cx),
                        )),
                )
            })
            .children(status)
    }
}

fn render_question_input(editor: &Entity<Editor>, cx: &App) -> impl IntoElement {
    let theme = cx.theme().colors();
    let settings = ThemeSettings::get_global(cx);
    let text_style = TextStyle {
        color: theme.text,
        font_family: settings.ui_font.family.clone(),
        font_features: settings.ui_font.features.clone(),
        font_fallbacks: settings.ui_font.fallbacks.clone(),
        font_size: rems(0.875).into(),
        font_weight: settings.ui_font.weight,
        line_height: relative(1.3),
        ..TextStyle::default()
    };
    EditorElement::new(
        editor,
        EditorStyle {
            background: theme.editor_background,
            local_player: cx.theme().players().local(),
            text: text_style,
            ..EditorStyle::default()
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_keeps_the_latest_entries_and_lists_subagents() {
        let entries = (0..40)
            .map(|index| format!("## Entry {index}\n\n{}", "x".repeat(2_000)))
            .collect::<Vec<_>>();
        let snapshot = build_snapshot(&SnapshotParts {
            title: Some("KR-779 review".into()),
            agent_name: "Claude Agent".into(),
            generating: true,
            entries,
            subagents: vec![SubagentSnapshot {
                title: "KR-779 #1 overlay rows".into(),
                activity: SubagentActivity::Running,
                latest: vec!["Reading PlacementPeriodRecipe.cs".into()],
            }],
            mod_content: vec!["Side panel of mod nmo-karen: {}".into()],
        });

        assert!(snapshot.starts_with("# Conversation: KR-779 review"));
        assert!(snapshot.contains("the agent is working on a turn now"));
        assert!(snapshot.contains("## Entry 39"), "the latest entry stays");
        assert!(
            !snapshot.contains("## Entry 0\n"),
            "the oldest entries go first"
        );
        assert!(snapshot.contains("(Earlier parts of the conversation are left out.)"));
        assert!(snapshot.contains("### KR-779 #1 overlay rows (running)"));
        assert!(snapshot.contains("Side panel of mod nmo-karen"));
        assert!(snapshot.len() < TRANSCRIPT_BUDGET_CHARS + 10_000);
    }

    #[test]
    fn prompt_asks_for_an_answer_from_the_snapshot_only() {
        let prompt = question_prompt("SNAPSHOT", "What is #1 doing?");
        assert!(prompt.contains("<snapshot>\nSNAPSHOT\n</snapshot>"));
        assert!(prompt.ends_with("Question: What is #1 doing?"));
        assert!(prompt.contains("don't use tools"));
    }
}
