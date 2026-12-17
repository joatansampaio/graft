mod completions;
mod connection_store;
mod connections_panel;
mod entra_auth;
mod query_runner;
mod results_view;

use std::{rc::Rc, sync::Arc};

use anyhow::{Context as _, Result};
use collections::HashMap;
use editor::{Addon, Editor, MultiBufferOffset};
use gpui::{
    App, AppContext as _, Context, DismissEvent, Entity, EntityId, EventEmitter, FocusHandle,
    Focusable, Global, KeyContext, Subscription, Task, WeakEntity, Window, actions,
};
use gpui_tokio::Tokio;
use parking_lot::Mutex;
use picker::{Picker, PickerDelegate};
use ui::{ListItem, ListItemSpacing, prelude::*};
use ui_input::InputField;
use util::ResultExt as _;
use workspace::{ModalView, Workspace, notifications::DetachAndPromptErr as _};

pub use connection_store::{
    Authentication, ConnectionId, ConnectionProfile, ConnectionStore, FolderId,
};
pub use connections_panel::ConnectionsPanel;
use query_runner::{ConnectionParameters, SqlClient, connect, run_batches, split_batches};
use results_view::ResultsView;

actions!(
    mssql,
    [
        /// Toggles focus on the SQL Server connections panel.
        ToggleFocus,
        /// Runs the selected text, or the whole file, against the editor's SQL Server connection.
        RunQuery,
        /// Cancels the query that runs for the active editor.
        CancelQuery,
        /// Chooses the SQL Server connection that the active editor uses.
        ChangeConnection,
        /// Closes the SQL Server connection of the active editor.
        Disconnect,
        /// Adds a new SQL Server connection.
        NewConnection,
        /// Adds a new folder for SQL Server connections.
        NewFolder,
        /// Reads the SQL Server connections file again. Graft also reloads it on its own when
        /// the file changes.
        ReloadConnections,
    ]
);

pub fn init(cx: &mut App) {
    ConnectionStore::init(cx);
    entra_auth::EntraAuth::init(cx);
    let manager = cx.new(|_| QueryManager::default());
    cx.set_global(GlobalQueryManager(manager));

    cx.observe_new(|editor: &mut Editor, _, cx| {
        let editor_handle = cx.weak_entity();
        editor
            .register_action({
                let editor_handle = editor_handle.clone();
                move |_: &RunQuery, window, cx| {
                    if let Some(editor) = editor_handle.upgrade() {
                        run_query(editor, window, cx);
                    }
                }
            })
            .detach();
        editor
            .register_action({
                let editor_handle = editor_handle.clone();
                move |_: &CancelQuery, _, cx| {
                    if let Some(editor) = editor_handle.upgrade() {
                        cancel_query(editor.entity_id(), cx);
                    }
                }
            })
            .detach();
        editor
            .register_action({
                let editor_handle = editor_handle.clone();
                move |_: &ChangeConnection, window, cx| {
                    if let Some(editor) = editor_handle.upgrade() {
                        pick_connection(editor, false, window, cx);
                    }
                }
            })
            .detach();
        editor
            .register_action(move |_: &Disconnect, _, cx| {
                if let Some(editor) = editor_handle.upgrade() {
                    disconnect(&editor, cx);
                }
            })
            .detach();
    })
    .detach();

    cx.observe_new(|workspace: &mut Workspace, _, _| {
        ConnectionsPanel::register(workspace);
    })
    .detach();
}

struct GlobalQueryManager(Entity<QueryManager>);

impl Global for GlobalQueryManager {}

/// Tracks which connection each query editor uses and keeps its SQL Server session open between
/// runs, so `USE`, temporary tables and open transactions persist like they do in SSMS.
#[derive(Default)]
pub struct QueryManager {
    sessions: HashMap<EntityId, QuerySession>,
    /// Passwords typed for connections that do not save them, kept until Graft quits.
    session_passwords: HashMap<ConnectionId, String>,
    /// Tables, views and columns per connection, loaded after the first query that connects.
    schemas: HashMap<ConnectionId, Arc<completions::SqlSchema>>,
}

struct QuerySession {
    connection_id: ConnectionId,
    client: Arc<Mutex<Option<SqlClient>>>,
    results: Option<WeakEntity<ResultsView>>,
    run_task: Option<Task<()>>,
    _editor_release: Subscription,
}

impl QueryManager {
    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<GlobalQueryManager>().0.clone()
    }

    pub fn schema_for_editor(&self, editor_id: EntityId) -> Option<Arc<completions::SqlSchema>> {
        let connection_id = self.connection_for(editor_id)?;
        self.schemas.get(&connection_id).cloned()
    }

    pub fn connection_for(&self, editor_id: EntityId) -> Option<ConnectionId> {
        self.sessions
            .get(&editor_id)
            .map(|session| session.connection_id)
    }

    fn set_connection(
        &mut self,
        editor: &Entity<Editor>,
        connection_id: ConnectionId,
        cx: &mut Context<Self>,
    ) {
        let editor_id = editor.entity_id();
        let results = self
            .sessions
            .remove(&editor_id)
            .and_then(|session| session.results);
        let release = cx.observe_release(editor, move |this, _, _| {
            this.sessions.remove(&editor_id);
        });
        self.sessions.insert(
            editor_id,
            QuerySession {
                connection_id,
                client: Arc::new(Mutex::new(None)),
                results,
                run_task: None,
                _editor_release: release,
            },
        );
        cx.notify();
    }

    /// Drops the running task. Its Tokio future is aborted with it, and the client it holds is
    /// closed, because a half-read TDS stream cannot be reused.
    pub fn stop(&mut self, editor_id: EntityId) -> Option<WeakEntity<ResultsView>> {
        let session = self.sessions.get_mut(&editor_id)?;
        let run_task = session.run_task.take()?;
        drop(run_task);
        session.results.clone()
    }

    fn forget_connection(&mut self, connection_id: ConnectionId) {
        self.session_passwords.remove(&connection_id);
        self.schemas.remove(&connection_id);
        for session in self.sessions.values_mut() {
            if session.connection_id == connection_id {
                session.client.lock().take();
            }
        }
    }
}

struct SqlQueryAddon;

impl Addon for SqlQueryAddon {
    fn extend_key_context(&self, key_context: &mut KeyContext, _: &App) {
        key_context.add("mssql_query");
    }

    fn to_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// With `connect_in`, the editor also connects at once in that workspace.
fn set_editor_connection(
    editor: &Entity<Editor>,
    connection_id: ConnectionId,
    connect_in: Option<WeakEntity<Workspace>>,
    window: &mut Window,
    cx: &mut App,
) {
    QueryManager::global(cx).update(cx, |manager, cx| {
        manager.set_connection(editor, connection_id, cx);
    });
    editor.update(cx, |editor, cx| {
        editor.register_addon(SqlQueryAddon);
        editor.set_completion_provider(Some(Rc::new(completions::SqlCompletionProvider)));
        cx.notify();
    });
    if let Some(workspace) = connect_in {
        connect_editor(editor.clone(), workspace, connection_id, window, cx);
    }
}

struct ConnectErrorToast;

/// Opens the editor's session as soon as it gets a connection, like SSMS does: the sign-in or
/// password prompt comes first, the first query reuses the connection, and completions load.
fn connect_editor(
    editor: Entity<Editor>,
    workspace: WeakEntity<Workspace>,
    connection_id: ConnectionId,
    window: &mut Window,
    cx: &mut App,
) {
    let manager = QueryManager::global(cx);
    let editor_id = editor.entity_id();
    let Some(client_slot) = manager
        .read(cx)
        .sessions
        .get(&editor_id)
        .filter(|session| session.connection_id == connection_id)
        .map(|session| session.client.clone())
    else {
        return;
    };
    let Some(profile) = ConnectionStore::global(cx)
        .read(cx)
        .connection(connection_id)
        .cloned()
    else {
        return;
    };
    let Some(workspace) = workspace.upgrade() else {
        return;
    };
    let needs_schema = !manager.read(cx).schemas.contains_key(&connection_id);
    #[cfg(test)]
    let fake_backend = cx.try_global::<FakeQueryBackend>().map(|backend| backend.0);
    let secret_task: Task<Result<Option<String>>> = match &profile.authentication {
        Authentication::EntraId { tenant } => {
            let token = entra_auth::access_token(tenant.as_deref(), Some(&profile.user), cx);
            cx.background_spawn(async move { token.await.map(Some) })
        }
        Authentication::SqlLogin | Authentication::ConnectionString => {
            match manager.read(cx).session_passwords.get(&connection_id) {
                Some(password) => Task::ready(Ok(Some(password.clone()))),
                None if profile.save_password => connection_store::read_password(connection_id, cx),
                None => Task::ready(Ok(None)),
            }
        }
    };

    window
        .spawn(cx, async move |cx| {
            let secret = match secret_task.await {
                Ok(Some(secret)) => secret,
                Ok(None) => {
                    workspace
                        .update_in(cx, |workspace, window, cx| {
                            let workspace_handle = workspace.weak_handle();
                            let title = secret_prompt_title(&profile);
                            workspace.toggle_modal(window, cx, move |window, cx| {
                                PasswordPrompt::new(
                                    title,
                                    Box::new(move |password, window, cx| {
                                        QueryManager::global(cx).update(cx, |manager, _| {
                                            manager
                                                .session_passwords
                                                .insert(connection_id, password);
                                        });
                                        connect_editor(
                                            editor,
                                            workspace_handle,
                                            connection_id,
                                            window,
                                            cx,
                                        );
                                    }),
                                    window,
                                    cx,
                                )
                            });
                        })
                        .log_err();
                    return;
                }
                Err(error) => {
                    show_connect_error(&workspace, &profile, &error, cx);
                    return;
                }
            };

            let parameters = ConnectionParameters::new(&profile, secret);
            // UI tests replace the server: a real connection would reach Tokio threads.
            #[cfg(test)]
            if let Some(fake_backend) = fake_backend {
                if let Err(error) = fake_backend(Some(&parameters), &[]) {
                    manager.update(cx, |manager, _| {
                        manager.session_passwords.remove(&connection_id);
                    });
                    show_connect_error(&workspace, &profile, &error, cx);
                }
                return;
            }
            let result = Tokio::spawn_result(cx, async move {
                let mut client = connect(parameters).await?;
                let schema = if needs_schema {
                    completions::load_schema(&mut client)
                        .await
                        .context("could not load the schema for completions")
                        .log_err()
                } else {
                    None
                };
                let mut slot = client_slot.lock();
                // A query that started meanwhile already opened its own session.
                if slot.is_none() {
                    *slot = Some(client);
                }
                anyhow::Ok(schema)
            })
            .await;

            match result {
                Ok(schema) => {
                    if let Some(schema) = schema {
                        manager.update(cx, |manager, _| {
                            manager.schemas.insert(connection_id, Arc::new(schema));
                        });
                    }
                }
                Err(error) => {
                    manager.update(cx, |manager, _| {
                        manager.session_passwords.remove(&connection_id);
                    });
                    show_connect_error(&workspace, &profile, &error, cx);
                }
            }
        })
        .detach();
}

fn show_connect_error(
    workspace: &Entity<Workspace>,
    profile: &ConnectionProfile,
    error: &anyhow::Error,
    cx: &mut gpui::AsyncWindowContext,
) {
    let message = format!("Could not connect to {}: {error:#}", profile.name);
    log::warn!("{message}");
    workspace.update(cx, |workspace, cx| {
        workspace.show_toast(
            workspace::Toast::new(
                workspace::notifications::NotificationId::composite::<ConnectErrorToast>(
                    SharedString::from(profile.id.0.to_string()),
                ),
                message,
            ),
            cx,
        );
    });
}

/// Whether the editor holds SQL that `RunQuery` can run: a `.sql` file, a SQL buffer, or an
/// editor that already has a connection.
pub fn is_sql_editor(editor: &Entity<Editor>, cx: &App) -> bool {
    if QueryManager::global(cx)
        .read(cx)
        .connection_for(editor.entity_id())
        .is_some()
    {
        return true;
    }
    let Some(buffer) = editor.read(cx).buffer().read(cx).as_singleton() else {
        return false;
    };
    let buffer = buffer.read(cx);
    buffer
        .language()
        .is_some_and(|language| language.name().as_ref() == "SQL")
        || buffer.file().is_some_and(|file| {
            file.path()
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("sql"))
        })
}

/// Runs the editor's selection, or its whole text, like the `RunQuery` action.
pub fn run_query_in_editor(editor: Entity<Editor>, window: &mut Window, cx: &mut App) {
    run_query(editor, window, cx);
}

fn disconnect(editor: &Entity<Editor>, cx: &mut App) {
    let removed = QueryManager::global(cx).update(cx, |manager, cx| {
        let removed = manager.sessions.remove(&editor.entity_id());
        cx.notify();
        removed
    });
    if let Some(results) = removed
        .and_then(|session| session.results)
        .and_then(|results| results.upgrade())
    {
        results.update(cx, |results, cx| results.cancel(cx));
    }
    editor.update(cx, |editor, cx| {
        editor.unregister_addon::<SqlQueryAddon>();
        cx.notify();
    });
}

fn cancel_query(editor_id: EntityId, cx: &mut App) {
    let results = QueryManager::global(cx).update(cx, |manager, _| manager.stop(editor_id));
    if let Some(results) = results.and_then(|results| results.upgrade()) {
        results.update(cx, |results, cx| results.cancel(cx));
    }
}

fn query_text(editor: &Entity<Editor>, cx: &mut App) -> (String, usize) {
    editor.update(cx, |editor, cx| {
        let display_snapshot = editor.display_snapshot(cx);
        let selection = editor
            .selections
            .newest::<MultiBufferOffset>(&display_snapshot);
        let buffer = display_snapshot.buffer_snapshot();
        if selection.is_empty() {
            (buffer.text(), 0)
        } else {
            let first_line = buffer.offset_to_point(selection.start).row as usize;
            (
                buffer.text_for_range(selection.range()).collect(),
                first_line,
            )
        }
    })
}

fn run_query(editor: Entity<Editor>, window: &mut Window, cx: &mut App) {
    let (script, first_line) = query_text(&editor, cx);
    let batches = split_batches(&script, first_line);
    if batches.is_empty() {
        return;
    }
    let store = ConnectionStore::global(cx);
    let connection_id = QueryManager::global(cx)
        .read(cx)
        .connection_for(editor.entity_id())
        .filter(|id| store.read(cx).connection(*id).is_some());
    match connection_id {
        Some(connection_id) => execute(editor, connection_id, batches, window, cx),
        None => pick_connection(editor, true, window, cx),
    }
}

fn execute(
    editor: Entity<Editor>,
    connection_id: ConnectionId,
    batches: Vec<query_runner::Batch>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(workspace) = editor.read(cx).workspace() else {
        return;
    };
    let Some(profile) = ConnectionStore::global(cx)
        .read(cx)
        .connection(connection_id)
        .cloned()
    else {
        return;
    };
    let manager = QueryManager::global(cx);
    let editor_id = editor.entity_id();
    let Some(client_slot) = manager
        .read(cx)
        .sessions
        .get(&editor_id)
        .map(|session| session.client.clone())
    else {
        return;
    };
    let is_entra_id = matches!(profile.authentication, Authentication::EntraId { .. });
    let needs_schema = !manager.read(cx).schemas.contains_key(&connection_id);
    // An open client is reused, so it needs no password or token.
    let secret_task = if client_slot.lock().is_some() {
        None
    } else {
        Some(match &profile.authentication {
            Authentication::EntraId { tenant } => {
                let token = entra_auth::access_token(tenant.as_deref(), Some(&profile.user), cx);
                cx.background_spawn(async move { token.await.map(Some) })
            }
            Authentication::SqlLogin | Authentication::ConnectionString => {
                match manager.read(cx).session_passwords.get(&connection_id) {
                    Some(password) => Task::ready(Ok(Some(password.clone()))),
                    None if profile.save_password => {
                        connection_store::read_password(connection_id, cx)
                    }
                    None => Task::ready(Ok(None)),
                }
            }
        })
    };

    #[cfg(test)]
    let fake_backend = cx.try_global::<FakeQueryBackend>().map(|backend| backend.0);

    let task = window.spawn(cx, {
        let manager = manager.clone();
        async move |cx| {
            let start_results = |cx: &mut gpui::AsyncWindowContext| {
                workspace
                    .update_in(cx, |workspace, window, cx| {
                        let results = ensure_results_view(workspace, &editor, window, cx);
                        results.update(cx, |results, cx| {
                            results.start(profile.name.clone().into(), cx);
                        });
                        results
                    })
                    .log_err()
            };

            let (results, secret) = if is_entra_id {
                // The results view shows "Running…" while the browser sign-in happens.
                let Some(results) = start_results(cx) else {
                    return;
                };
                let token = match secret_task {
                    Some(task) => match task.await {
                        Ok(token) => token,
                        Err(error) => {
                            results
                                .update(cx, |results, cx| results.fail(format!("{error:#}"), cx));
                            return;
                        }
                    },
                    None => None,
                };
                (results, token)
            } else {
                let password = match secret_task {
                    Some(task) => {
                        let password = task.await.unwrap_or_else(|error| {
                            log::error!("failed to read the saved SQL Server password: {error:#}");
                            None
                        });
                        let Some(password) = password else {
                            prompt_for_password(&workspace, editor.clone(), &profile, batches, cx);
                            return;
                        };
                        Some(password)
                    }
                    None => None,
                };
                let Some(results) = start_results(cx) else {
                    return;
                };
                (results, password)
            };

            let parameters = secret.map(|secret| ConnectionParameters::new(&profile, secret));
            #[cfg(test)]
            if let Some(fake_backend) = fake_backend {
                let result =
                    fake_backend(parameters.as_ref(), &batches).map(|outcome| (outcome, None));
                finish_run(&manager, &results, connection_id, result, cx);
                return;
            }
            let result = Tokio::spawn_result(cx, async move {
                let existing_client = client_slot.lock().take();
                let mut client = match (existing_client, parameters) {
                    (Some(client), _) => client,
                    (None, Some(parameters)) => connect(parameters).await?,
                    (None, None) => anyhow::bail!("The connection closed. Run the query again."),
                };
                let (outcome, connection_usable) = run_batches(&mut client, &batches).await;
                let mut schema = None;
                if connection_usable {
                    if needs_schema {
                        schema = completions::load_schema(&mut client)
                            .await
                            .context("could not load the schema for completions")
                            .log_err();
                    }
                    *client_slot.lock() = Some(client);
                }
                anyhow::Ok((outcome, schema))
            })
            .await;
            finish_run(&manager, &results, connection_id, result, cx);
        }
    });

    manager.update(cx, |manager, _| {
        if let Some(session) = manager.sessions.get_mut(&editor_id) {
            session.run_task = Some(task);
        }
    });
}

/// What the prompt for a connection's secret asks for: its password, or its connection string,
/// which holds the password.
fn secret_prompt_title(profile: &ConnectionProfile) -> String {
    match profile.authentication {
        Authentication::ConnectionString => format!("Connection string for {}", profile.name),
        _ => format!("Password for {}", profile.name),
    }
}

fn prompt_for_password(
    workspace: &Entity<Workspace>,
    editor: Entity<Editor>,
    profile: &ConnectionProfile,
    batches: Vec<query_runner::Batch>,
    cx: &mut gpui::AsyncWindowContext,
) {
    let connection_id = profile.id;
    let title = secret_prompt_title(&profile);
    workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.toggle_modal(window, cx, move |window, cx| {
                PasswordPrompt::new(
                    title,
                    Box::new(move |password, window, cx| {
                        QueryManager::global(cx).update(cx, |manager, _| {
                            manager.session_passwords.insert(connection_id, password);
                        });
                        execute(editor, connection_id, batches, window, cx);
                    }),
                    window,
                    cx,
                )
            });
        })
        .log_err();
}

fn finish_run(
    manager: &Entity<QueryManager>,
    results: &Entity<ResultsView>,
    connection_id: ConnectionId,
    result: Result<(query_runner::QueryOutcome, Option<completions::SqlSchema>)>,
    cx: &mut gpui::AsyncWindowContext,
) {
    match result {
        Ok((outcome, schema)) => {
            if let Some(schema) = schema {
                manager.update(cx, |manager, _| {
                    manager.schemas.insert(connection_id, Arc::new(schema));
                });
            }
            results.update(cx, |results, cx| results.finish(outcome, cx));
        }
        Err(error) => {
            // A failed login must ask for the password again on the next run.
            manager.update(cx, |manager, _| {
                manager.session_passwords.remove(&connection_id);
            });
            results.update(cx, |results, cx| results.fail(format!("{error:#}"), cx));
        }
    }
}

/// Replaces the server in UI tests: the GPUI test scheduler rejects wakeups from Tokio threads.
#[cfg(test)]
pub(crate) struct FakeQueryBackend(
    pub  fn(
        Option<&ConnectionParameters>,
        &[query_runner::Batch],
    ) -> Result<query_runner::QueryOutcome>,
);

#[cfg(test)]
impl Global for FakeQueryBackend {}

fn ensure_results_view(
    workspace: &mut Workspace,
    editor: &Entity<Editor>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Entity<ResultsView> {
    let manager = QueryManager::global(cx);
    let editor_id = editor.entity_id();
    let existing = manager
        .read(cx)
        .sessions
        .get(&editor_id)
        .and_then(|session| session.results.as_ref()?.upgrade());
    if let Some(results) = existing
        && let Some(pane) = workspace.pane_for(&results)
    {
        pane.update(cx, |pane, cx| {
            if let Some(index) = pane.index_for_item(&results) {
                pane.activate_item(index, false, false, window, cx);
            }
        });
        return results;
    }

    let results = cx.new(|cx| {
        ResultsView::new(
            editor.downgrade(),
            workspace.weak_handle(),
            workspace.project().clone(),
            window,
            cx,
        )
    });
    // All results share one pane, below the editors: the first one splits it off, and later
    // ones join whichever pane holds results now, also after the user moves it.
    let results_pane = workspace
        .panes()
        .iter()
        .find(|pane| {
            pane.read(cx)
                .items_of_type::<ResultsView>()
                .next()
                .is_some()
        })
        .cloned();
    let target_pane = match results_pane {
        Some(pane) => pane,
        None => {
            let origin_pane = workspace
                .pane_for(editor)
                .unwrap_or_else(|| workspace.active_pane().clone());
            workspace.split_pane(origin_pane, workspace::SplitDirection::Down, window, cx)
        }
    };
    target_pane.update(cx, |pane, cx| {
        pane.add_item(Box::new(results.clone()), false, false, None, window, cx);
    });
    manager.update(cx, |manager, _| {
        if let Some(session) = manager.sessions.get_mut(&editor_id) {
            session.results = Some(results.downgrade());
        }
    });
    results
}

fn pick_connection(editor: Entity<Editor>, run_after: bool, window: &mut Window, cx: &mut App) {
    let Some(workspace) = editor.read(cx).workspace() else {
        return;
    };
    let workspace_handle = workspace.downgrade();
    workspace.update(cx, |workspace, cx| {
        workspace.toggle_modal(window, cx, move |window, cx| {
            ConnectionPicker::new(
                Box::new(move |connection_id, window, cx| {
                    // When a query runs right away, it signs in itself.
                    let connect_in = (!run_after).then(|| workspace_handle.clone());
                    set_editor_connection(&editor, connection_id, connect_in, window, cx);
                    if run_after {
                        run_query(editor, window, cx);
                    }
                }),
                window,
                cx,
            )
        });
    });
}

/// Opens an empty SQL editor that already uses the given connection.
pub fn open_query_editor(
    workspace: &mut Workspace,
    connection_id: ConnectionId,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let project = workspace.project().clone();
    let language = project.read(cx).languages().language_for_name("SQL");
    cx.spawn_in(window, async move |workspace, cx| {
        let language = language.await.log_err();
        let buffer = project
            .update(cx, |project, cx| project.create_buffer(language, true, cx))
            .await?;
        workspace.update_in(cx, |workspace, window, cx| {
            let editor = cx.new(|cx| Editor::for_buffer(buffer, Some(project.clone()), window, cx));
            workspace.add_item_to_active_pane(Box::new(editor.clone()), None, true, window, cx);
            let workspace_handle = workspace.weak_handle();
            set_editor_connection(&editor, connection_id, Some(workspace_handle), window, cx);
        })
    })
    .detach_and_prompt_err("Failed to open a query editor", window, cx, |_, _, _| None);
}

type OnConnectionPicked = Box<dyn FnOnce(ConnectionId, &mut Window, &mut App)>;

struct ConnectionPicker {
    picker: Entity<Picker<ConnectionPickerDelegate>>,
}

impl ConnectionPicker {
    fn new(on_pick: OnConnectionPicked, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let store = ConnectionStore::global(cx);
        let candidates = store
            .read(cx)
            .connections()
            .iter()
            .map(|connection| ConnectionCandidate {
                id: connection.id,
                name: connection.name.clone(),
                detail: {
                    let folder = store.read(cx).folder_path(connection.folder);
                    if folder.is_empty() {
                        connection.target_description()
                    } else {
                        format!("{folder} · {}", connection.target_description())
                    }
                },
            })
            .collect::<Vec<_>>();
        let delegate = ConnectionPickerDelegate {
            picker: cx.entity().downgrade(),
            matches: (0..candidates.len()).collect(),
            candidates,
            selected_index: 0,
            on_pick: Some(on_pick),
        };
        let picker = cx.new(|cx| Picker::uniform_list(delegate, window, cx));
        Self { picker }
    }
}

impl Render for ConnectionPicker {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        v_flex().w(rems(34.)).child(self.picker.clone())
    }
}

impl Focusable for ConnectionPicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl EventEmitter<DismissEvent> for ConnectionPicker {}
impl ModalView for ConnectionPicker {}

struct ConnectionCandidate {
    id: ConnectionId,
    name: String,
    detail: String,
}

struct ConnectionPickerDelegate {
    picker: WeakEntity<ConnectionPicker>,
    candidates: Vec<ConnectionCandidate>,
    matches: Vec<usize>,
    selected_index: usize,
    on_pick: Option<OnConnectionPicked>,
}

impl PickerDelegate for ConnectionPickerDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "SQL Server connection picker"
    }

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        "Select a SQL Server connection…".into()
    }

    fn no_matches_text(&self, _window: &mut Window, _cx: &mut App) -> Option<SharedString> {
        Some(if self.candidates.is_empty() {
            "No connections. Add one in the SQL Server panel.".into()
        } else {
            "No matching connections.".into()
        })
    }

    fn match_count(&self) -> usize {
        self.matches.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(&mut self, index: usize, _: &mut Window, _: &mut Context<Picker<Self>>) {
        self.selected_index = index;
    }

    fn update_matches(
        &mut self,
        query: String,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        let query = query.to_lowercase();
        self.matches = self
            .candidates
            .iter()
            .enumerate()
            .filter(|(_, candidate)| {
                candidate.name.to_lowercase().contains(&query)
                    || candidate.detail.to_lowercase().contains(&query)
            })
            .map(|(index, _)| index)
            .collect();
        self.selected_index = 0;
        Task::ready(())
    }

    fn confirm(&mut self, _secondary: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let candidate = self
            .matches
            .get(self.selected_index)
            .and_then(|index| self.candidates.get(*index));
        if let Some(candidate) = candidate
            && let Some(on_pick) = self.on_pick.take()
        {
            let connection_id = candidate.id;
            window.defer(cx, move |window, cx| on_pick(connection_id, window, cx));
        }
        self.dismissed(window, cx);
    }

    fn dismissed(&mut self, _window: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.picker.update(cx, |_, cx| cx.emit(DismissEvent)).ok();
    }

    fn render_match(
        &self,
        index: usize,
        selected: bool,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let candidate = self.candidates.get(*self.matches.get(index)?)?;
        Some(
            ListItem::new(index)
                .inset(true)
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
                .start_slot(
                    Icon::new(IconName::Server)
                        .size(IconSize::Small)
                        .color(Color::Muted),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(Label::new(candidate.name.clone()))
                        .child(
                            Label::new(candidate.detail.clone())
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .truncate(),
                        ),
                ),
        )
    }
}

type OnPasswordEntered = Box<dyn FnOnce(String, &mut Window, &mut App)>;

struct PasswordPrompt {
    title: SharedString,
    input: Entity<InputField>,
    on_submit: Option<OnPasswordEntered>,
}

impl PasswordPrompt {
    fn new(
        title: String,
        on_submit: OnPasswordEntered,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputField::new(window, cx, "Password").masked(true));
        Self {
            title: title.into(),
            input,
            on_submit: Some(on_submit),
        }
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        let password = self.input.read(cx).text(cx);
        if let Some(on_submit) = self.on_submit.take() {
            window.defer(cx, move |window, cx| on_submit(password, window, cx));
        }
        cx.emit(DismissEvent);
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }
}

impl Render for PasswordPrompt {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("SqlPasswordPrompt")
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .elevation_3(cx)
            .w_96()
            .p_3()
            .gap_2()
            .child(Headline::new(self.title.clone()).size(HeadlineSize::XSmall))
            .child(self.input.clone())
            .child(
                Label::new("Press Enter to connect. Graft keeps this password until it quits.")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
    }
}

impl Focusable for PasswordPrompt {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl EventEmitter<DismissEvent> for PasswordPrompt {}
impl ModalView for PasswordPrompt {}

/// Runs a short query with the given profile, to check the details before they are saved.
pub(crate) fn test_connection(
    profile: &ConnectionProfile,
    secret: String,
    cx: &App,
) -> Task<Result<String>> {
    let parameters = ConnectionParameters::new(profile, secret);
    Tokio::spawn_result(cx, async move {
        let mut client = connect(parameters).await?;
        let version = query_runner::server_version(&mut client).await?;
        client.close().await.log_err();
        Ok(version)
    })
}

pub(crate) fn forget_connection(connection_id: ConnectionId, cx: &mut App) {
    QueryManager::global(cx).update(cx, |manager, _| manager.forget_connection(connection_id));
}
