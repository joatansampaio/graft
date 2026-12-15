use std::time::{Duration, Instant};

use editor::Editor;
use gpui::{
    App, AppContext as _, Context, DismissEvent, Entity, EntityId, EventEmitter, FocusHandle,
    Focusable, SharedString, WeakEntity, Window,
};
use language::{Buffer, Language};
use project::Project;
use std::sync::Arc;
use tabular_data_preview::{
    CellClick, TableView,
    types::{LineNumber, TableCell, TableLikeContent},
};
use ui::{Tooltip, prelude::*, table_row::TableRow};
use util::ResultExt as _;
use workspace::{Item, ModalView, Workspace};

use crate::{
    CancelQuery, QueryManager,
    query_runner::{MessageKind, QueryMessage, QueryOutcome, ResultSet},
};

enum RunState {
    Idle,
    Running { started: Instant },
    Finished { elapsed: Duration, failed: bool },
    Canceled,
}

pub struct ResultsView {
    pub(crate) editor_id: EntityId,
    focus_handle: FocusHandle,
    table: Entity<TableView>,
    connection_label: SharedString,
    state: RunState,
    result_sets: Vec<ResultSet>,
    messages: Vec<QueryMessage>,
    selected_result_set: usize,
    _table_subscription: gpui::Subscription,
}

impl ResultsView {
    pub fn new(
        editor: WeakEntity<Editor>,
        workspace: WeakEntity<Workspace>,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor_id = editor.entity_id();
        let table = cx.new(|cx| {
            let mut table = TableView::new(window, cx);
            table.set_cell_click_handler(
                looks_like_json,
                move |click: &CellClick, window, cx| {
                    open_json_viewer(
                        click.value.to_string(),
                        workspace.clone(),
                        project.clone(),
                        editor.clone(),
                        window,
                        cx,
                    );
                },
                cx,
            );
            table
        });
        let table_subscription = cx.observe(&table, |_, _, cx| cx.notify());
        Self {
            editor_id,
            focus_handle: cx.focus_handle(),
            table,
            connection_label: SharedString::default(),
            state: RunState::Idle,
            result_sets: Vec::new(),
            messages: Vec::new(),
            selected_result_set: 0,
            _table_subscription: table_subscription,
        }
    }

    #[cfg(test)]
    pub fn result_sets(&self) -> &[ResultSet] {
        &self.result_sets
    }

    #[cfg(test)]
    pub fn messages(&self) -> &[QueryMessage] {
        &self.messages
    }

    pub fn is_running(&self) -> bool {
        matches!(self.state, RunState::Running { .. })
    }

    pub fn start(&mut self, connection_label: SharedString, cx: &mut Context<Self>) {
        self.connection_label = connection_label;
        self.state = RunState::Running {
            started: Instant::now(),
        };
        self.result_sets.clear();
        self.messages.clear();
        self.selected_result_set = 0;
        self.table.update(cx, |table, cx| {
            table.set_contents(TableLikeContent::default(), cx);
            table.set_loading(true, cx);
        });
        cx.notify();
    }

    pub fn finish(&mut self, outcome: QueryOutcome, cx: &mut Context<Self>) {
        self.state = RunState::Finished {
            elapsed: outcome.elapsed,
            failed: outcome.has_errors(),
        };
        self.result_sets = outcome.result_sets;
        self.messages = outcome.messages;
        self.select_result_set(0, cx);
    }

    pub fn fail(&mut self, error: String, cx: &mut Context<Self>) {
        let elapsed = match self.state {
            RunState::Running { started } => started.elapsed(),
            _ => Duration::ZERO,
        };
        self.state = RunState::Finished {
            elapsed,
            failed: true,
        };
        self.result_sets.clear();
        self.messages = vec![QueryMessage {
            kind: MessageKind::Error,
            text: error,
        }];
        self.select_result_set(0, cx);
    }

    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.is_running() {
            self.state = RunState::Canceled;
            self.messages.push(QueryMessage {
                kind: MessageKind::Info,
                text: "Query canceled.".to_string(),
            });
            self.table
                .update(cx, |table, cx| table.set_loading(false, cx));
            cx.notify();
        }
    }

    fn cancel_from_view(&mut self, cx: &mut Context<Self>) {
        QueryManager::global(cx).update(cx, |manager, _| manager.stop(self.editor_id));
        self.cancel(cx);
    }

    fn handle_cancel_action(&mut self, _: &CancelQuery, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_from_view(cx);
    }

    fn select_result_set(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected_result_set = index;
        let contents = self
            .result_sets
            .get(index)
            .map(table_contents)
            .unwrap_or_default();
        self.table.update(cx, |table, cx| {
            table.set_contents(contents, cx);
            table.set_loading(false, cx);
        });
        cx.notify();
    }

    fn status_label(&self) -> (SharedString, Color) {
        match &self.state {
            RunState::Idle => ("Ready".into(), Color::Muted),
            RunState::Running { .. } => ("Running…".into(), Color::Accent),
            RunState::Canceled => ("Canceled".into(), Color::Warning),
            RunState::Finished { elapsed, failed } => {
                let elapsed = format_elapsed(*elapsed);
                if *failed {
                    (format!("Failed after {elapsed}").into(), Color::Error)
                } else {
                    (format!("Completed in {elapsed}").into(), Color::Success)
                }
            }
        }
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (status, status_color) = self.status_label();
        h_flex()
            .w_full()
            .px_2()
            .py_1()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                Icon::new(IconName::Server)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .child(
                Label::new(self.connection_label.clone())
                    .size(LabelSize::Small)
                    .truncate(),
            )
            .child(div().flex_1())
            .child(
                Label::new(status)
                    .size(LabelSize::Small)
                    .color(status_color),
            )
            .when(self.is_running(), |this| {
                this.child(
                    IconButton::new("cancel-query", IconName::Stop)
                        .icon_size(IconSize::Small)
                        .tooltip(Tooltip::text("Cancel Query"))
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_from_view(cx))),
                )
            })
    }

    fn render_result_set_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .w_full()
            .px_2()
            .py_1()
            .gap_1()
            .flex_wrap()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .children(
                self.result_sets
                    .iter()
                    .enumerate()
                    .map(|(index, result_set)| {
                        let label = format!("Result {} ({})", index + 1, result_set.total_rows);
                        Button::new(("result-set", index), label)
                            .label_size(LabelSize::Small)
                            .toggle_state(index == self.selected_result_set)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.select_result_set(index, cx);
                            }))
                    }),
            )
    }

    fn render_messages(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("query-messages")
            .w_full()
            .max_h_32()
            .overflow_y_scroll()
            .px_2()
            .py_1()
            .gap_0p5()
            .border_t_1()
            .border_color(cx.theme().colors().border_variant)
            .children(self.messages.iter().map(|message| {
                let color = match message.kind {
                    MessageKind::Info => Color::Muted,
                    MessageKind::Error => Color::Error,
                };
                Label::new(message.text.clone())
                    .size(LabelSize::Small)
                    .color(color)
                    .buffer_font(cx)
            }))
    }
}

/// A cheap test, because it runs for every visible cell on every frame. The viewer parses it.
fn looks_like_json(value: &str) -> bool {
    let value = value.trim();
    (value.starts_with('{') && value.ends_with('}'))
        || (value.starts_with('[') && value.ends_with(']'))
}

fn pretty_json(value: &str) -> String {
    serde_json::from_str::<serde_json::Value>(value)
        .ok()
        .and_then(|json| serde_json::to_string_pretty(&json).ok())
        .unwrap_or_else(|| value.to_string())
}

pub(crate) fn open_json_viewer(
    value: String,
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    editor: WeakEntity<Editor>,
    window: &mut Window,
    cx: &mut App,
) {
    let language = project.read(cx).languages().language_for_name("JSON");
    window
        .spawn(cx, async move |cx| {
            let language = language.await.log_err();
            workspace.update_in(cx, |workspace, window, cx| {
                let workspace_handle = workspace.weak_handle();
                workspace.toggle_modal(window, cx, |window, cx| {
                    JsonViewer::new(
                        pretty_json(&value),
                        language,
                        workspace_handle,
                        project,
                        editor,
                        window,
                        cx,
                    )
                });
            })
        })
        .detach_and_log_err(cx);
}

/// Shows a JSON cell formatted and colored, with a way to open it as a new editable tab.
pub struct JsonViewer {
    text: String,
    language: Option<Arc<Language>>,
    pub(crate) editor: Entity<Editor>,
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    query_editor: WeakEntity<Editor>,
}

impl JsonViewer {
    fn new(
        text: String,
        language: Option<Arc<Language>>,
        workspace: WeakEntity<Workspace>,
        project: Entity<Project>,
        query_editor: WeakEntity<Editor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let buffer = cx.new(|cx| {
            let mut buffer = Buffer::local(text.clone(), cx);
            buffer.set_language(language.clone(), cx);
            buffer
        });
        let editor = cx.new(|cx| {
            let mut editor = Editor::for_buffer(buffer, None, window, cx);
            editor.set_read_only(true);
            editor
        });
        Self {
            text,
            language,
            editor,
            workspace,
            project,
            query_editor,
        }
    }

    pub(crate) fn open_in_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        let text = self.text.clone();
        let project = self.project.clone();
        let query_editor = self.query_editor.clone();
        let create = project.update(cx, |project, cx| {
            project.create_buffer(self.language.clone(), true, cx)
        });
        cx.emit(DismissEvent);
        window
            .spawn(cx, async move |cx| {
                let buffer = create.await?;
                buffer.update(cx, |buffer, cx| {
                    buffer.set_text(text, cx);
                });
                workspace.update_in(cx, |workspace, window, cx| {
                    let editor = cx.new(|cx| Editor::for_buffer(buffer, Some(project), window, cx));
                    // Next to the query, not in the results pane where the click happened.
                    let pane = query_editor
                        .upgrade()
                        .and_then(|query_editor| workspace.pane_for(&query_editor))
                        .unwrap_or_else(|| workspace.active_pane().clone());
                    pane.update(cx, |pane, cx| {
                        pane.add_item(Box::new(editor), true, true, None, window, cx);
                    });
                })
            })
            .detach_and_log_err(cx);
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }
}

impl Render for JsonViewer {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("SqlJsonViewer")
            .on_action(cx.listener(Self::cancel))
            .elevation_3(cx)
            .w(rems(48.))
            .h(rems(32.))
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .justify_between()
                    .border_b_1()
                    .border_color(cx.theme().colors().border_variant)
                    .child(Headline::new("JSON").size(HeadlineSize::XSmall))
                    .child(
                        h_flex()
                            .gap_1()
                            .child(Button::new("open-json-in-tab", "Open in Tab").on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.open_in_tab(window, cx);
                                }),
                            ))
                            .child(
                                IconButton::new("close-json-viewer", IconName::Close)
                                    .tooltip(Tooltip::text("Close"))
                                    .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                            ),
                    ),
            )
            .child(div().flex_1().min_h_0().child(self.editor.clone()))
    }
}

impl Focusable for JsonViewer {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl EventEmitter<DismissEvent> for JsonViewer {}
impl ModalView for JsonViewer {}

fn table_contents(result_set: &ResultSet) -> TableLikeContent {
    let number_of_cols = result_set.columns.len();
    let headers = TableRow::from_vec(
        result_set
            .columns
            .iter()
            .map(|column| TableCell::Generated(column.clone().into()))
            .collect(),
        number_of_cols,
    );
    let rows = result_set
        .rows
        .iter()
        .map(|row| {
            let mut cells = row
                .iter()
                .map(|value| TableCell::Generated(value.clone().into()))
                .collect::<Vec<_>>();
            cells.resize(number_of_cols, TableCell::Virtual);
            TableRow::from_vec(cells, number_of_cols)
        })
        .collect();
    TableLikeContent {
        number_of_cols,
        headers,
        rows,
        line_numbers: (1..=result_set.rows.len()).map(LineNumber::Line).collect(),
    }
}

fn format_elapsed(elapsed: Duration) -> String {
    if elapsed.as_secs() >= 1 {
        format!("{:.2}s", elapsed.as_secs_f64())
    } else {
        format!("{}ms", elapsed.as_millis())
    }
}

impl Render for ResultsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has_result_sets = !self.result_sets.is_empty();
        let show_table = has_result_sets || self.is_running();
        v_flex()
            .key_context("SqlQueryResults")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::handle_cancel_action))
            .size_full()
            .bg(cx.theme().colors().editor_background)
            .child(self.render_toolbar(cx))
            .when(self.result_sets.len() > 1, |this| {
                this.child(self.render_result_set_tabs(cx))
            })
            .when(show_table, |this| {
                this.child(div().flex_1().min_h_0().child(self.table.clone()))
            })
            .when(!show_table, |this| this.child(div().flex_1()))
            .when(!self.messages.is_empty(), |this| {
                this.child(self.render_messages(cx))
            })
    }
}

impl Focusable for ResultsView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<()> for ResultsView {}

impl Item for ResultsView {
    type Event = ();

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::Table))
    }

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        if self.connection_label.is_empty() {
            "Query Results".into()
        } else {
            format!("Results: {}", self.connection_label).into()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_json_detection_and_formatting() {
        assert!(looks_like_json(" {\"a\": 1} "));
        assert!(looks_like_json("[1, 2]"));
        assert!(!looks_like_json("{not closed"));
        assert!(!looks_like_json("plain"));
        assert_eq!(pretty_json("{\"a\":[1]}"), "{\n  \"a\": [\n    1\n  ]\n}");
        assert_eq!(pretty_json("{oops}"), "{oops}");
    }

    #[test]
    fn test_short_rows_are_padded() {
        let result_set = ResultSet {
            columns: vec!["a".into(), "b".into()],
            rows: vec![vec!["1".into()]],
            total_rows: 1,
        };
        let contents = table_contents(&result_set);
        assert_eq!(contents.number_of_cols, 2);
        assert_eq!(contents.rows.len(), 1);
        assert_eq!(contents.line_numbers.len(), 1);
    }
}
