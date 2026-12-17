use anyhow::{Context as _, Result};
use collections::HashSet;
use gpui::{
    Action, App, AppContext as _, AsyncWindowContext, ClickEvent, Context, DismissEvent, Entity,
    EventEmitter, FocusHandle, Focusable, MouseButton, MouseDownEvent, Pixels, Point, PromptLevel,
    SharedString, Subscription, Task, WeakEntity, Window, anchored, deferred,
};
use ui::{Checkbox, ContextMenu, ListItem, Tab, Tooltip, prelude::*};
use ui_input::InputField;
use util::ResultExt as _;
use workspace::{
    ModalView, Workspace,
    dock::{DockPosition, Panel, PanelEvent},
};

use crate::{
    NewConnection, NewFolder, ReloadConnections, ToggleFocus,
    connection_store::{
        self, Authentication, ConnectionId, ConnectionProfile, ConnectionStore, FolderId, TreeEntry,
    },
    entra_auth, forget_connection, open_query_editor, test_connection,
};

const PANEL_KEY: &str = "MssqlConnectionsPanel";
/// Which folders are open is kept across restarts, so the tree looks the way the user left it.
const EXPANDED_FOLDERS_NAMESPACE: &str = "mssql_connections_panel";
const EXPANDED_FOLDERS_KEY: &str = "expanded_folders";

pub struct ConnectionsPanel {
    workspace: WeakEntity<Workspace>,
    store: Entity<ConnectionStore>,
    focus_handle: FocusHandle,
    position: DockPosition,
    expanded_folders: HashSet<FolderId>,
    selected: Option<TreeEntry>,
    context_menu: Option<(Entity<ContextMenu>, Point<Pixels>, Subscription)>,
    error: Option<SharedString>,
    _store_subscription: Subscription,
}

fn read_expanded_folders(cx: &App) -> HashSet<FolderId> {
    db::kvp::KeyValueStore::global(cx)
        .scoped(EXPANDED_FOLDERS_NAMESPACE)
        .read(EXPANDED_FOLDERS_KEY)
        .log_err()
        .flatten()
        .and_then(|raw| serde_json::from_str::<Vec<FolderId>>(&raw).log_err())
        .map(|ids| ids.into_iter().collect())
        .unwrap_or_default()
}

#[derive(Clone)]
struct DraggedTreeEntry {
    entry: TreeEntry,
    label: SharedString,
}

impl Render for DraggedTreeEntry {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let icon = match self.entry {
            TreeEntry::Folder(_) => IconName::Folder,
            TreeEntry::Connection(_) => IconName::Server,
        };
        h_flex()
            .px_2()
            .py_1()
            .gap_1()
            .elevation_2(cx)
            .child(Icon::new(icon).size(IconSize::Small).color(Color::Muted))
            .child(Label::new(self.label.clone()).size(LabelSize::Small))
    }
}

impl ConnectionsPanel {
    pub fn register(workspace: &mut Workspace) {
        workspace
            .register_action(|workspace, _: &ToggleFocus, window, cx| {
                workspace.toggle_panel_focus::<ConnectionsPanel>(window, cx);
            })
            .register_action(|workspace, _: &NewConnection, window, cx| {
                let folder = workspace
                    .panel::<ConnectionsPanel>(cx)
                    .and_then(|panel| panel.read(cx).selected_folder(cx));
                open_connection_modal(workspace, None, folder, window, cx);
            })
            .register_action(|_, _: &ReloadConnections, _, cx| {
                ConnectionStore::global(cx).update(cx, |store, cx| store.reload(cx));
            })
            .register_action(|workspace, _: &NewFolder, window, cx| {
                let parent = workspace
                    .panel::<ConnectionsPanel>(cx)
                    .and_then(|panel| panel.read(cx).selected_folder(cx));
                open_new_folder_modal(workspace, parent, window, cx);
            });
    }

    pub fn load(
        workspace: WeakEntity<Workspace>,
        cx: AsyncWindowContext,
    ) -> Task<Result<Entity<Self>>> {
        cx.spawn(async move |cx| {
            workspace.update_in(cx, |workspace, _, cx| {
                let weak_workspace = workspace.weak_handle();
                cx.new(|cx| Self::new(weak_workspace, cx))
            })
        })
    }

    fn new(workspace: WeakEntity<Workspace>, cx: &mut Context<Self>) -> Self {
        let store = ConnectionStore::global(cx);
        let store_subscription = cx.observe(&store, |_, _, cx| cx.notify());
        Self {
            workspace,
            store,
            focus_handle: cx.focus_handle(),
            position: DockPosition::Left,
            expanded_folders: read_expanded_folders(cx),
            selected: None,
            context_menu: None,
            error: None,
            _store_subscription: store_subscription,
        }
    }

    fn selected_folder(&self, cx: &App) -> Option<FolderId> {
        match self.selected? {
            TreeEntry::Folder(id) => Some(id),
            TreeEntry::Connection(id) => self.store.read(cx).connection(id)?.folder,
        }
    }

    fn visible_entries(&self, cx: &App) -> Vec<(TreeEntry, usize)> {
        let mut entries = Vec::new();
        self.push_children(None, 0, &mut entries, cx);
        entries
    }

    fn push_children(
        &self,
        parent: Option<FolderId>,
        depth: usize,
        entries: &mut Vec<(TreeEntry, usize)>,
        cx: &App,
    ) {
        let store = self.store.read(cx);
        for folder in store.child_folders(parent) {
            entries.push((TreeEntry::Folder(folder.id), depth));
            if self.expanded_folders.contains(&folder.id) {
                self.push_children(Some(folder.id), depth + 1, entries, cx);
            }
        }
        for connection in store.child_connections(parent) {
            entries.push((TreeEntry::Connection(connection.id), depth));
        }
    }

    fn show_result(&mut self, result: Result<()>, cx: &mut Context<Self>) {
        self.error = result.err().map(|error| format!("{error:#}").into());
        cx.notify();
    }

    fn toggle_folder(&mut self, id: FolderId, cx: &mut Context<Self>) {
        if !self.expanded_folders.remove(&id) {
            self.expanded_folders.insert(id);
        }
        self.save_expanded_folders(cx);
        cx.notify();
    }

    fn expand_folder(&mut self, id: FolderId, cx: &mut Context<Self>) {
        if self.expanded_folders.insert(id) {
            self.save_expanded_folders(cx);
        }
    }

    fn save_expanded_folders(&self, cx: &mut Context<Self>) {
        let mut ids = self.expanded_folders.iter().copied().collect::<Vec<_>>();
        ids.sort();
        let Some(payload) = serde_json::to_string(&ids).log_err() else {
            return;
        };
        let kvp = db::kvp::KeyValueStore::global(cx);
        cx.background_spawn(async move {
            kvp.scoped(EXPANDED_FOLDERS_NAMESPACE)
                .write(EXPANDED_FOLDERS_KEY.to_string(), payload)
                .await
        })
        .detach_and_log_err(cx);
    }

    fn move_entry(&mut self, entry: TreeEntry, target: Option<FolderId>, cx: &mut Context<Self>) {
        let result = self
            .store
            .update(cx, |store, cx| store.move_entry(entry, target, cx));
        if result.is_ok()
            && let Some(target) = target
        {
            self.expand_folder(target, cx);
        }
        self.show_result(result, cx);
    }

    fn with_workspace(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        callback: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>),
    ) {
        if let Some(workspace) = self.workspace.upgrade() {
            workspace.update(cx, |workspace, cx| callback(workspace, window, cx));
        }
    }

    fn open_query(&mut self, id: ConnectionId, window: &mut Window, cx: &mut Context<Self>) {
        self.with_workspace(window, cx, |workspace, window, cx| {
            open_query_editor(workspace, id, window, cx);
        });
    }

    fn new_connection(
        &mut self,
        folder: Option<FolderId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.with_workspace(window, cx, |workspace, window, cx| {
            open_connection_modal(workspace, None, folder, window, cx);
        });
    }

    fn edit_connection(&mut self, id: ConnectionId, window: &mut Window, cx: &mut Context<Self>) {
        self.with_workspace(window, cx, |workspace, window, cx| {
            open_connection_modal(workspace, Some(id), None, window, cx);
        });
    }

    fn new_folder(
        &mut self,
        parent: Option<FolderId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(parent) = parent {
            self.expand_folder(parent, cx);
        }
        self.with_workspace(window, cx, |workspace, window, cx| {
            open_new_folder_modal(workspace, parent, window, cx);
        });
    }

    fn rename_folder(&mut self, id: FolderId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(current_name) = self
            .store
            .read(cx)
            .folder(id)
            .map(|folder| folder.name.clone())
        else {
            return;
        };
        self.with_workspace(window, cx, |workspace, window, cx| {
            workspace.toggle_modal(window, cx, |window, cx| {
                FolderNameModal::new(
                    "Rename Folder",
                    &current_name,
                    Box::new(move |name, cx| {
                        ConnectionStore::global(cx)
                            .update(cx, |store, cx| store.rename_folder(id, name, cx))
                    }),
                    window,
                    cx,
                )
            });
        });
    }

    fn sign_out(&mut self, id: ConnectionId, cx: &mut Context<Self>) {
        let Some(connection) = self.store.read(cx).connection(id).cloned() else {
            return;
        };
        let Authentication::EntraId { tenant } = &connection.authentication else {
            return;
        };
        let user = Some(connection.user.as_str()).filter(|user| !user.is_empty());
        entra_auth::sign_out(tenant.as_deref(), user, cx).detach_and_log_err(cx);
        // Open sessions keep their login until they close.
        for other in self.store.read(cx).connections().to_vec() {
            if other.authentication == connection.authentication && other.user == connection.user {
                forget_connection(other.id, cx);
            }
        }
    }

    fn duplicate_connection(&mut self, id: ConnectionId, cx: &mut Context<Self>) {
        let Some(mut profile) = self.store.read(cx).connection(id).cloned() else {
            return;
        };
        profile.id = ConnectionId::new();
        profile.name = format!("{} (copy)", profile.name);
        // The copy has no saved password of its own.
        profile.save_password = false;
        let new_id = profile.id;
        let result = self
            .store
            .update(cx, |store, cx| store.upsert_connection(profile, cx));
        if result.is_ok() {
            self.selected = Some(TreeEntry::Connection(new_id));
        }
        self.show_result(result, cx);
    }

    fn delete_entry(&mut self, entry: TreeEntry, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let (message, detail) = match entry {
            TreeEntry::Folder(id) => {
                let Some(folder) = store.folder(id) else {
                    return;
                };
                (
                    format!("Delete the folder \"{}\"?", folder.name),
                    "All folders and connections inside it are deleted too.".to_string(),
                )
            }
            TreeEntry::Connection(id) => {
                let Some(connection) = store.connection(id) else {
                    return;
                };
                (
                    format!("Delete the connection \"{}\"?", connection.name),
                    "Its saved password is deleted too.".to_string(),
                )
            }
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            &message,
            Some(&detail),
            &["Delete", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await.ok() != Some(0) {
                return anyhow::Ok(());
            }
            this.update(cx, |this, cx| {
                let result = this.store.update(cx, |store, cx| match entry {
                    TreeEntry::Folder(id) => store.delete_folder(id, cx),
                    TreeEntry::Connection(id) => store.delete_connection(id, cx).map(|()| vec![id]),
                });
                match result {
                    Ok(removed) => {
                        for id in removed {
                            forget_connection(id, cx);
                            connection_store::delete_password(id, cx).detach_and_log_err(cx);
                        }
                        if this.selected == Some(entry) {
                            this.selected = None;
                        }
                        this.show_result(Ok(()), cx);
                    }
                    Err(error) => this.show_result(Err(error), cx),
                }
            })
        })
        .detach_and_log_err(cx);
    }

    fn deploy_context_menu(
        &mut self,
        entry: Option<TreeEntry>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected = entry;
        let is_entra_id = match entry {
            Some(TreeEntry::Connection(id)) => {
                self.store
                    .read(cx)
                    .connection(id)
                    .is_some_and(|connection| {
                        matches!(connection.authentication, Authentication::EntraId { .. })
                    })
            }
            _ => false,
        };
        let this = cx.weak_entity();
        let menu = ContextMenu::build(window, cx, move |menu, _, _| {
            let action = move |callback: fn(&mut Self, &mut Window, &mut Context<Self>)| {
                let this = this.clone();
                move |window: &mut Window, cx: &mut App| {
                    this.update(cx, |this, cx| callback(this, window, cx)).ok();
                }
            };
            match entry {
                None => menu
                    .entry("New Connection…", Some(NewConnection.boxed_clone()), {
                        action(|this, window, cx| this.new_connection(None, window, cx))
                    })
                    .entry("New Folder…", Some(NewFolder.boxed_clone()), {
                        action(|this, window, cx| this.new_folder(None, window, cx))
                    }),
                Some(TreeEntry::Folder(_)) => menu
                    .entry("New Connection…", None, {
                        action(|this, window, cx| {
                            let folder = this.selected_folder(cx);
                            this.new_connection(folder, window, cx)
                        })
                    })
                    .entry("New Folder…", None, {
                        action(|this, window, cx| {
                            let folder = this.selected_folder(cx);
                            this.new_folder(folder, window, cx)
                        })
                    })
                    .separator()
                    .entry("Rename…", None, {
                        action(|this, window, cx| {
                            if let Some(TreeEntry::Folder(id)) = this.selected {
                                this.rename_folder(id, window, cx);
                            }
                        })
                    })
                    .entry("Delete…", None, {
                        action(|this, window, cx| {
                            if let Some(entry) = this.selected {
                                this.delete_entry(entry, window, cx);
                            }
                        })
                    }),
                Some(TreeEntry::Connection(_)) => menu
                    .entry("New Query", None, {
                        action(|this, window, cx| {
                            if let Some(TreeEntry::Connection(id)) = this.selected {
                                this.open_query(id, window, cx);
                            }
                        })
                    })
                    .separator()
                    .entry("Edit…", None, {
                        action(|this, window, cx| {
                            if let Some(TreeEntry::Connection(id)) = this.selected {
                                this.edit_connection(id, window, cx);
                            }
                        })
                    })
                    .when(is_entra_id, |menu| {
                        menu.entry("Sign Out of Microsoft", None, {
                            action(|this, _, cx| {
                                if let Some(TreeEntry::Connection(id)) = this.selected {
                                    this.sign_out(id, cx);
                                }
                            })
                        })
                    })
                    .entry("Duplicate", None, {
                        action(|this, _, cx| {
                            if let Some(TreeEntry::Connection(id)) = this.selected {
                                this.duplicate_connection(id, cx);
                            }
                        })
                    })
                    .entry("Delete…", None, {
                        action(|this, window, cx| {
                            if let Some(entry) = this.selected {
                                this.delete_entry(entry, window, cx);
                            }
                        })
                    }),
            }
        });
        window.focus(&menu.focus_handle(cx), cx);
        let subscription = cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            this.context_menu.take();
            cx.notify();
        });
        self.context_menu = Some((menu, position, subscription));
        cx.notify();
    }

    fn render_entry(
        &self,
        entry: TreeEntry,
        depth: usize,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let store = self.store.read(cx);
        let is_selected = self.selected == Some(entry);
        let (element_id, label, detail, icon, drop_target) = match entry {
            TreeEntry::Folder(id) => {
                let folder = store.folder(id)?;
                let icon = if self.expanded_folders.contains(&id) {
                    IconName::FolderOpen
                } else {
                    IconName::Folder
                };
                (
                    SharedString::from(format!("folder-{}", id.0)),
                    SharedString::from(folder.name.clone()),
                    None,
                    icon,
                    Some(id),
                )
            }
            TreeEntry::Connection(id) => {
                let connection = store.connection(id)?;
                (
                    SharedString::from(format!("connection-{}", id.0)),
                    SharedString::from(connection.name.clone()),
                    Some(SharedString::from(connection.target_description())),
                    IconName::Server,
                    connection.folder,
                )
            }
        };
        let is_folder = matches!(entry, TreeEntry::Folder(_));
        let is_expanded = match entry {
            TreeEntry::Folder(id) => self.expanded_folders.contains(&id),
            TreeEntry::Connection(_) => false,
        };

        let item = ListItem::new(element_id.clone())
            .indent_level(depth)
            .indent_step_size(px(12.))
            .toggle_state(is_selected)
            .when(is_folder, |item| {
                item.toggle(is_expanded)
                    .on_toggle(cx.listener(move |this, _, _, cx| {
                        if let TreeEntry::Folder(id) = entry {
                            this.toggle_folder(id, cx);
                        }
                    }))
            })
            .start_slot(Icon::new(icon).size(IconSize::Small).color(Color::Muted))
            .child(
                h_flex()
                    .gap_2()
                    .overflow_hidden()
                    .child(Label::new(label.clone()).truncate())
                    .when_some(detail, |this, detail| {
                        this.child(
                            Label::new(detail)
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .truncate(),
                        )
                    }),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.selected = Some(entry);
                match entry {
                    TreeEntry::Folder(id) => this.toggle_folder(id, cx),
                    TreeEntry::Connection(id) if event.click_count() >= 2 => {
                        this.open_query(id, window, cx)
                    }
                    TreeEntry::Connection(_) => {}
                }
                cx.notify();
            }))
            .on_secondary_mouse_down(cx.listener(
                move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.deploy_context_menu(Some(entry), event.position, window, cx);
                },
            ));

        Some(
            div()
                .id(element_id)
                .on_drag(DraggedTreeEntry { entry, label }, |dragged, _, _, cx| {
                    cx.new(|_| dragged.clone())
                })
                .drag_over::<DraggedTreeEntry>(|style, _, _, cx| {
                    style.bg(cx.theme().colors().drop_target_background)
                })
                .on_drop(cx.listener(move |this, dragged: &DraggedTreeEntry, _, cx| {
                    this.move_entry(dragged.entry, drop_target, cx);
                }))
                .child(item)
                .into_any_element(),
        )
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .h(Tab::container_height(cx))
            .px_2()
            .gap_1()
            .justify_between()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .child(Label::new("SQL Server").size(LabelSize::Small))
            .child(
                h_flex()
                    .gap_0p5()
                    .child(
                        IconButton::new("reload-connections", IconName::RotateCw)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("Reload Connections"))
                            .on_click(|_, _, cx| {
                                ConnectionStore::global(cx)
                                    .update(cx, |store, cx| store.reload(cx));
                            }),
                    )
                    .child(
                        IconButton::new("new-folder", IconName::FolderAdd)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("New Folder"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                let folder = this.selected_folder(cx);
                                this.new_folder(folder, window, cx);
                            })),
                    )
                    .child(
                        IconButton::new("new-connection", IconName::Plus)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("New Connection"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                let folder = this.selected_folder(cx);
                                this.new_connection(folder, window, cx);
                            })),
                    ),
            )
    }

    fn render_empty_state(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .p_4()
            .gap_2()
            .items_center()
            .child(
                Label::new("No connections yet.")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(
                Button::new("add-first-connection", "Add Connection")
                    .style(ButtonStyle::Filled)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.new_connection(None, window, cx);
                    })),
            )
    }
}

impl Render for ConnectionsPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.store.read(cx);
        let store_error = store.error().cloned();
        let is_loaded = store.is_loaded();
        let entries = self.visible_entries(cx);
        let is_empty = entries.is_empty();

        v_flex()
            .key_context("MssqlConnectionsPanel")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().panel_background)
            .child(self.render_header(cx))
            .when_some(store_error.or(self.error.clone()), |this, error| {
                this.child(
                    div()
                        .px_2()
                        .py_1()
                        .child(Label::new(error).size(LabelSize::Small).color(Color::Error)),
                )
            })
            .when(is_loaded && is_empty, |this| {
                this.child(self.render_empty_state(cx))
            })
            .child(
                v_flex()
                    .id("connection-tree")
                    .flex_1()
                    .overflow_y_scroll()
                    .py_1()
                    .children(
                        entries
                            .into_iter()
                            .filter_map(|(entry, depth)| self.render_entry(entry, depth, cx)),
                    )
                    .child(
                        div()
                            .id("connection-tree-root")
                            .flex_1()
                            .min_h_8()
                            .drag_over::<DraggedTreeEntry>(|style, _, _, cx| {
                                style.bg(cx.theme().colors().drop_target_background)
                            })
                            .on_drop(cx.listener(|this, dragged: &DraggedTreeEntry, _, cx| {
                                this.move_entry(dragged.entry, None, cx);
                            }))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.selected = None;
                                cx.notify();
                            }))
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                                    this.deploy_context_menu(None, event.position, window, cx);
                                }),
                            ),
                    ),
            )
            .children(self.context_menu.as_ref().map(|(menu, position, _)| {
                deferred(anchored().position(*position).child(menu.clone())).with_priority(1)
            }))
    }
}

impl Focusable for ConnectionsPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<PanelEvent> for ConnectionsPanel {}

impl Panel for ConnectionsPanel {
    fn persistent_name() -> &'static str {
        "SQL Server Connections"
    }

    fn panel_key() -> &'static str {
        PANEL_KEY
    }

    fn position(&self, _window: &Window, _cx: &App) -> DockPosition {
        self.position
    }

    fn position_is_valid(&self, _position: DockPosition) -> bool {
        true
    }

    fn set_position(
        &mut self,
        position: DockPosition,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.position = position;
        cx.notify();
    }

    fn default_size(&self, _window: &Window, _cx: &App) -> Pixels {
        px(280.)
    }

    fn icon(&self, _window: &Window, _cx: &App) -> Option<IconName> {
        Some(IconName::Server)
    }

    fn icon_tooltip(&self, _window: &Window, _cx: &App) -> Option<&'static str> {
        Some("SQL Server Connections")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn activation_priority(&self) -> u32 {
        8
    }
}

fn open_new_folder_modal(
    workspace: &mut Workspace,
    parent: Option<FolderId>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    workspace.toggle_modal(window, cx, move |window, cx| {
        FolderNameModal::new(
            "New Folder",
            "",
            Box::new(move |name, cx| {
                ConnectionStore::global(cx)
                    .update(cx, |store, cx| store.add_folder(name, parent, cx))
                    .map(|_| ())
            }),
            window,
            cx,
        )
    });
}

fn open_connection_modal(
    workspace: &mut Workspace,
    existing: Option<ConnectionId>,
    folder: Option<FolderId>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    workspace.toggle_modal(window, cx, move |window, cx| {
        ConnectionModal::new(existing, folder, window, cx)
    });
}

type OnFolderName = Box<dyn Fn(String, &mut App) -> Result<()>>;

struct FolderNameModal {
    title: SharedString,
    input: Entity<InputField>,
    on_confirm: OnFolderName,
    error: Option<SharedString>,
}

impl FolderNameModal {
    fn new(
        title: &'static str,
        initial_name: &str,
        on_confirm: OnFolderName,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputField::new(window, cx, "Folder name"));
        input.update(cx, |input, cx| input.set_text(initial_name, window, cx));
        Self {
            title: title.into(),
            input,
            on_confirm,
            error: None,
        }
    }

    fn confirm(&mut self, _: &menu::Confirm, _: &mut Window, cx: &mut Context<Self>) {
        let name = self.input.read(cx).text(cx);
        match (self.on_confirm)(name, cx) {
            Ok(()) => cx.emit(DismissEvent),
            Err(error) => {
                self.error = Some(format!("{error:#}").into());
                cx.notify();
            }
        }
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }
}

impl Render for FolderNameModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("SqlFolderNameModal")
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .elevation_3(cx)
            .w_80()
            .p_3()
            .gap_2()
            .child(Headline::new(self.title.clone()).size(HeadlineSize::XSmall))
            .child(self.input.clone())
            .when_some(self.error.clone(), |this, error| {
                this.child(Label::new(error).size(LabelSize::Small).color(Color::Error))
            })
    }
}

impl Focusable for FolderNameModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl EventEmitter<DismissEvent> for FolderNameModal {}
impl ModalView for FolderNameModal {}

enum ModalStatus {
    Idle,
    Busy(SharedString),
    Success(SharedString),
    Error(SharedString),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SignIn {
    SqlLogin,
    EntraId,
    ConnectionString,
}

struct ConnectionModal {
    existing: Option<ConnectionProfile>,
    folder: Option<FolderId>,
    name: Entity<InputField>,
    server: Entity<InputField>,
    port: Entity<InputField>,
    database: Entity<InputField>,
    user: Entity<InputField>,
    password: Entity<InputField>,
    tenant: Entity<InputField>,
    connection_string: Entity<InputField>,
    sign_in: SignIn,
    save_password: bool,
    encrypt: bool,
    trust_server_certificate: bool,
    status: ModalStatus,
    task: Option<Task<()>>,
}

impl ConnectionModal {
    fn new(
        existing: Option<ConnectionId>,
        folder: Option<FolderId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let existing =
            existing.and_then(|id| ConnectionStore::global(cx).read(cx).connection(id).cloned());
        let mut tab_index = 0;
        let mut field = |label: &str, placeholder: &str, value: &str, masked: bool| {
            tab_index += 1;
            let index = tab_index;
            let input = cx.new(|cx| {
                let input = InputField::new(window, cx, placeholder)
                    .label(label.to_string())
                    .label_size(LabelSize::Small)
                    .tab_stop(true)
                    .tab_index(index)
                    // The dialog sizes each column itself, so a narrow one such as the port's
                    // mustn't be pushed wider than its column.
                    .min_width(px(0.));
                // Only a secret gets the show/hide button that `masked` adds.
                if masked { input.masked(true) } else { input }
            });
            if !value.is_empty() {
                input.update(cx, |input, cx| input.set_text(value, window, cx));
            }
            input
        };
        let profile = existing.as_ref();
        let name = field(
            "Name",
            "My server",
            profile.map_or("", |profile| profile.name.as_str()),
            false,
        );
        let server = field(
            "Server",
            r"host, host,port or host\instance",
            profile.map_or("", |profile| profile.server.as_str()),
            false,
        );
        let port_text = profile
            .and_then(|profile| profile.port)
            .map(|port| port.to_string())
            .unwrap_or_default();
        let port = field("Port", "1433", &port_text, false);
        let database = field(
            "Database",
            "Default database of the login",
            profile
                .and_then(|profile| profile.database.as_deref())
                .unwrap_or_default(),
            false,
        );
        let user = field(
            "User",
            "sa",
            profile.map_or("", |profile| profile.user.as_str()),
            false,
        );
        let password_placeholder = if profile.is_some_and(|profile| profile.save_password) {
            "Leave empty to keep the saved password"
        } else {
            "Password"
        };
        let password = field("Password", password_placeholder, "", true);
        let tenant_text = match profile.map(|profile| &profile.authentication) {
            Some(Authentication::EntraId {
                tenant: Some(tenant),
            }) => tenant.clone(),
            _ => String::new(),
        };
        let tenant = field(
            "Tenant",
            "organizations, or a tenant ID or domain",
            &tenant_text,
            false,
        );

        let sign_in = match profile.map(|profile| &profile.authentication) {
            Some(Authentication::EntraId { .. }) => SignIn::EntraId,
            Some(Authentication::ConnectionString) => SignIn::ConnectionString,
            _ => SignIn::SqlLogin,
        };
        let connection_string_placeholder = if profile.is_some_and(|profile| {
            profile.save_password && profile.authentication == Authentication::ConnectionString
        }) {
            "Leave empty to keep the saved connection string"
        } else {
            "Server=localhost,1433;Database=…;User Id=sa;Password=…;TrustServerCertificate=True"
        };
        let connection_string = field("Connection string", connection_string_placeholder, "", true);
        Self {
            save_password: profile.is_none_or(|profile| profile.save_password),
            encrypt: profile.is_none_or(|profile| profile.encrypt),
            trust_server_certificate: profile
                .is_some_and(|profile| profile.trust_server_certificate),
            folder: profile.map_or(folder, |profile| profile.folder),
            existing,
            name,
            server,
            port,
            database,
            user,
            password,
            tenant,
            connection_string,
            sign_in,
            status: ModalStatus::Idle,
            task: None,
        }
    }

    fn profile_from_fields(&self, cx: &App) -> Result<ConnectionProfile> {
        let text = |input: &Entity<InputField>| input.read(cx).text(cx).trim().to_string();
        let id = self
            .existing
            .as_ref()
            .map_or_else(ConnectionId::new, |existing| existing.id);
        if self.sign_in == SignIn::ConnectionString {
            let connection_string = text(&self.connection_string);
            let kept = self.existing.as_ref().filter(|existing| {
                existing.save_password
                    && existing.authentication == Authentication::ConnectionString
            });
            let (server, database) = if connection_string.is_empty() {
                let existing = kept.context("Enter a connection string.")?;
                (existing.server.clone(), existing.database.clone())
            } else {
                crate::query_runner::validate_connection_string(&connection_string)?;
                let (server, database) =
                    connection_store::connection_string_target(&connection_string);
                (server.unwrap_or_else(|| "localhost".into()), database)
            };
            let name = Some(text(&self.name))
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| server.clone());
            return Ok(ConnectionProfile {
                id,
                name,
                folder: self.folder,
                server,
                port: None,
                database,
                authentication: Authentication::ConnectionString,
                user: String::new(),
                save_password: self.save_password,
                encrypt: self.encrypt,
                trust_server_certificate: self.trust_server_certificate,
            });
        }
        let entra_id = self.sign_in == SignIn::EntraId;
        let server = text(&self.server);
        anyhow::ensure!(!server.is_empty(), "Enter a server.");
        let user = text(&self.user);
        anyhow::ensure!(entra_id || !user.is_empty(), "Enter a user.");
        let authentication = if entra_id {
            Authentication::EntraId {
                tenant: Some(text(&self.tenant)).filter(|tenant| !tenant.is_empty()),
            }
        } else {
            Authentication::SqlLogin
        };
        let port_text = text(&self.port);
        let port = if port_text.is_empty() {
            None
        } else {
            Some(
                port_text
                    .parse::<u16>()
                    .ok()
                    .context("The port must be a number from 0 to 65535.")?,
            )
        };
        let database = Some(text(&self.database)).filter(|database| !database.is_empty());
        let name = Some(text(&self.name))
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| server.clone());
        Ok(ConnectionProfile {
            id,
            name,
            folder: self.folder,
            server,
            port,
            database,
            authentication,
            user,
            save_password: self.save_password && !entra_id,
            encrypt: self.encrypt,
            trust_server_certificate: self.trust_server_certificate,
        })
    }

    /// What the user typed as the secret: the connection string, or the password.
    fn typed_secret(&self, cx: &App) -> String {
        match self.sign_in {
            SignIn::ConnectionString => self.connection_string.read(cx).text(cx).trim().to_string(),
            _ => self.password.read(cx).text(cx),
        }
    }

    /// The access token for Entra ID; otherwise the typed password, or the saved one when the
    /// field is empty while editing.
    fn resolve_secret(&self, profile: &ConnectionProfile, cx: &mut App) -> Task<Result<String>> {
        if let Authentication::EntraId { tenant } = &profile.authentication {
            return entra_auth::access_token(tenant.as_deref(), Some(&profile.user), cx);
        }
        let typed = self.typed_secret(cx);
        match &self.existing {
            Some(existing) if typed.is_empty() && existing.save_password => {
                let task = connection_store::read_password(existing.id, cx);
                cx.background_spawn(async move { Ok(task.await?.unwrap_or_default()) })
            }
            _ => Task::ready(Ok(typed)),
        }
    }

    fn test(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        let profile = match self.profile_from_fields(cx) {
            Ok(profile) => profile,
            Err(error) => {
                self.status = ModalStatus::Error(format!("{error:#}").into());
                cx.notify();
                return;
            }
        };
        let password = self.resolve_secret(&profile, cx);
        self.status = ModalStatus::Busy(if self.sign_in == SignIn::EntraId {
            "Signing in with Microsoft in your browser…".into()
        } else {
            "Connecting…".into()
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = async {
                let password = password.await?;
                cx.update(|cx| test_connection(&profile, password, cx))
                    .await
            }
            .await;
            this.update(cx, |this, cx| {
                this.status = match result {
                    Ok(version) => ModalStatus::Success(format!("Connected. {version}").into()),
                    Err(error) => ModalStatus::Error(format!("{error:#}").into()),
                };
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let profile = match self.profile_from_fields(cx) {
            Ok(profile) => profile,
            Err(error) => {
                self.status = ModalStatus::Error(format!("{error:#}").into());
                cx.notify();
                return;
            }
        };
        let typed_password = self.typed_secret(cx);
        let had_saved_password = self
            .existing
            .as_ref()
            .is_some_and(|existing| existing.save_password);
        let credentials_task = if profile.save_password && !typed_password.is_empty() {
            Some(connection_store::write_password(
                profile.id,
                profile.user.clone(),
                typed_password,
                cx,
            ))
        } else if !profile.save_password && had_saved_password {
            Some(connection_store::delete_password(profile.id, cx))
        } else {
            None
        };
        self.status = ModalStatus::Busy("Saving…".into());
        self.task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = async {
                if let Some(task) = credentials_task {
                    task.await.context("Could not update the saved password")?;
                }
                this.update(cx, |_, cx| {
                    let id = profile.id;
                    ConnectionStore::global(cx)
                        .update(cx, |store, cx| store.upsert_connection(profile, cx))?;
                    forget_connection(id, cx);
                    anyhow::Ok(())
                })?
            }
            .await;
            this.update(cx, |this, cx| match result {
                Ok(()) => cx.emit(DismissEvent),
                Err(error) => {
                    this.status = ModalStatus::Error(format!("{error:#}").into());
                    cx.notify();
                }
            })
            .log_err();
        }));
        cx.notify();
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        self.save(window, cx);
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn focus_next(&mut self, _: &menu::SelectNext, window: &mut Window, cx: &mut Context<Self>) {
        window.focus_next(cx);
    }

    fn focus_previous(
        &mut self,
        _: &menu::SelectPrevious,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus_prev(cx);
    }

    fn render_status(&self) -> Option<AnyElement> {
        let (text, color) = match &self.status {
            ModalStatus::Idle => return None,
            ModalStatus::Busy(text) => (text.clone(), Color::Muted),
            ModalStatus::Success(text) => (text.clone(), Color::Success),
            ModalStatus::Error(text) => (text.clone(), Color::Error),
        };
        Some(
            Label::new(text)
                .size(LabelSize::Small)
                .color(color)
                .into_any_element(),
        )
    }
}

impl Render for ConnectionModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = if self.existing.is_some() {
            "Edit Connection"
        } else {
            "New Connection"
        };
        let folder_path = ConnectionStore::global(cx)
            .read(cx)
            .folder_path(self.folder);
        let is_busy = matches!(self.status, ModalStatus::Busy(_));
        let toggle_state = |value: bool| {
            if value {
                ToggleState::Selected
            } else {
                ToggleState::Unselected
            }
        };

        v_flex()
            .key_context("SqlConnectionModal")
            .tab_group()
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::focus_next))
            .on_action(cx.listener(Self::focus_previous))
            .elevation_3(cx)
            .w(rems(30.))
            .p_3()
            .gap_2()
            .child(
                v_flex()
                    .child(Headline::new(title).size(HeadlineSize::XSmall))
                    .when(!folder_path.is_empty(), |this| {
                        this.child(
                            Label::new(format!("In {folder_path}"))
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                    }),
            )
            .child(self.name.clone())
            .child(
                h_flex().gap_1().children(
                    [
                        ("auth-sql-login", "SQL Login", SignIn::SqlLogin),
                        ("auth-entra-id", "Microsoft Entra ID (MFA)", SignIn::EntraId),
                        (
                            "auth-connection-string",
                            "Connection String",
                            SignIn::ConnectionString,
                        ),
                    ]
                    .into_iter()
                    .map(|(id, label, sign_in)| {
                        Button::new(id, label)
                            .label_size(LabelSize::Small)
                            .toggle_state(self.sign_in == sign_in)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.sign_in = sign_in;
                                cx.notify();
                            }))
                    }),
                ),
            )
            .when(self.sign_in == SignIn::ConnectionString, |this| {
                this.child(self.connection_string.clone()).child(
                    Label::new(
                        "The connection string sets the server, database, login and encryption.",
                    )
                    .size(LabelSize::Small)
                    .color(Color::Muted),
                )
            })
            .when(self.sign_in != SignIn::ConnectionString, |this| {
                this.child(
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().min_w_0().child(self.server.clone()))
                        .child(div().w_20().flex_none().child(self.port.clone())),
                )
                .child(self.database.clone())
            })
            .when(self.sign_in == SignIn::SqlLogin, |this| {
                this.child(
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().min_w_0().child(self.user.clone()))
                        .child(div().flex_1().min_w_0().child(self.password.clone())),
                )
            })
            .when(self.sign_in == SignIn::EntraId, |this| {
                this.child(
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().min_w_0().child(self.user.clone()))
                        .child(div().flex_1().min_w_0().child(self.tenant.clone())),
                )
                .child(
                    Label::new(
                        "Graft signs in through your browser. The user is the account to \
                         suggest, and can stay empty.",
                    )
                    .size(LabelSize::Small)
                    .color(Color::Muted),
                )
            })
            .child(
                v_flex()
                    .gap_1()
                    .when(self.sign_in != SignIn::EntraId, |this| {
                        this.child(
                            Checkbox::new("save-password", toggle_state(self.save_password))
                                .label(if self.sign_in == SignIn::ConnectionString {
                                    "Save the connection string in the system keychain"
                                } else {
                                    "Save password in the system keychain"
                                })
                                .on_click(cx.listener(|this, state: &ToggleState, _, cx| {
                                    this.save_password = state.selected();
                                    cx.notify();
                                })),
                        )
                    })
                    .when(self.sign_in != SignIn::ConnectionString, |this| {
                        this.child(
                            Checkbox::new("encrypt", toggle_state(self.encrypt))
                                .label("Encrypt the connection")
                                .on_click(cx.listener(|this, state: &ToggleState, _, cx| {
                                    this.encrypt = state.selected();
                                    cx.notify();
                                })),
                        )
                        .child(
                            Checkbox::new(
                                "trust-server-certificate",
                                toggle_state(self.trust_server_certificate),
                            )
                            .label("Trust the server certificate")
                            .on_click(cx.listener(
                                |this, state: &ToggleState, _, cx| {
                                    this.trust_server_certificate = state.selected();
                                    cx.notify();
                                },
                            )),
                        )
                    }),
            )
            .children(self.render_status())
            .child(
                h_flex()
                    .pt_1()
                    .gap_1()
                    .justify_between()
                    .child(
                        Button::new("test-connection", "Test Connection")
                            .disabled(is_busy)
                            .on_click(cx.listener(Self::test)),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(Button::new("cancel", "Cancel").on_click(cx.listener(
                                |_, _, _, cx| {
                                    cx.emit(DismissEvent);
                                },
                            )))
                            .child(
                                Button::new("save", "Save")
                                    .style(ButtonStyle::Filled)
                                    .disabled(is_busy)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.save(window, cx);
                                    })),
                            ),
                    ),
            )
    }
}

impl Focusable for ConnectionModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.name.focus_handle(cx)
    }
}

impl EventEmitter<DismissEvent> for ConnectionModal {}
impl ModalView for ConnectionModal {}

#[cfg(test)]
mod tests {
    use editor::Editor;
    use gpui::{KeyBinding, TestAppContext, VisualTestContext, point};
    use project::{FakeFs, Project};
    use workspace::{AppState, MultiWorkspace};

    use super::*;
    use crate::{
        ConnectionPicker, FakeQueryBackend, PasswordPrompt, QueryManager, RunQuery,
        query_runner::{
            Batch, ConnectionParameters, Credential, MessageKind, QueryOutcome, ResultSet,
        },
        results_view::ResultsView,
    };

    /// Answers every batch with one row that holds the batch text, and rejects the password
    /// "wrong" like a failed login.
    fn fake_backend(
        parameters: Option<&ConnectionParameters>,
        batches: &[Batch],
    ) -> Result<QueryOutcome> {
        if let Some(ConnectionParameters {
            credential: Credential::SqlLogin { user, password },
            ..
        }) = parameters
        {
            anyhow::ensure!(password != "wrong", "Login failed for user '{user}'");
        }
        Ok(QueryOutcome {
            result_sets: batches
                .iter()
                .map(|batch| ResultSet {
                    columns: vec!["batch".into()],
                    rows: vec![vec![batch.text.trim().to_string()]],
                    total_rows: 1,
                })
                .collect(),
            ..QueryOutcome::default()
        })
    }

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            AppState::test(cx);
            editor::init(cx);
            crate::init(cx);
            cx.set_global(FakeQueryBackend(fake_backend));
            cx.bind_keys([
                KeyBinding::new("enter", menu::Confirm, None),
                KeyBinding::new("escape", menu::Cancel, None),
                KeyBinding::new("tab", menu::SelectNext, None),
                KeyBinding::new("shift-tab", menu::SelectPrevious, None),
            ]);
        });
    }

    fn input_text(input: &Entity<InputField>, cx: &mut VisualTestContext) -> String {
        input.read_with(cx, |input, cx| input.text(cx))
    }

    fn results_for(
        workspace: &Entity<Workspace>,
        editor: &Entity<Editor>,
        cx: &mut VisualTestContext,
    ) -> Option<Entity<ResultsView>> {
        workspace.read_with(cx, |workspace, cx| {
            workspace.panes().iter().find_map(|pane| {
                pane.read(cx)
                    .items_of_type::<ResultsView>()
                    .find(|view| view.read(cx).editor_id == editor.entity_id())
            })
        })
    }

    fn has_modal<V: workspace::ModalView>(
        workspace: &Entity<Workspace>,
        cx: &mut VisualTestContext,
    ) -> bool {
        workspace.read_with(cx, |workspace, cx| {
            workspace.active_modal::<V>(cx).is_some()
        })
    }

    /// Drives the panel, the modals, query editors and the results view with keystrokes, the
    /// way a user does.
    #[gpui::test]
    async fn test_open_folders_are_remembered(cx: &mut TestAppContext) {
        init_test(cx);
        let project = Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        cx.run_until_parked();
        let store = cx.update(|_, cx| ConnectionStore::global(cx));
        let folder = store
            .update(cx, |store, cx| store.add_folder("Tools".into(), None, cx))
            .expect("folder is added");
        let new_panel = |cx: &mut VisualTestContext| {
            workspace.update_in(cx, |workspace, _, cx| {
                let workspace = workspace.weak_handle();
                cx.new(|cx| ConnectionsPanel::new(workspace, cx))
            })
        };

        let panel = new_panel(cx);
        panel.update(cx, |panel, cx| panel.toggle_folder(folder, cx));
        cx.run_until_parked();
        let reopened = new_panel(cx);
        assert!(
            reopened.read_with(cx, |panel, _| panel.expanded_folders.contains(&folder)),
            "a folder the user opened is open again next time"
        );

        reopened.update(cx, |panel, cx| panel.toggle_folder(folder, cx));
        cx.run_until_parked();
        assert!(!new_panel(cx).read_with(cx, |panel, _| panel.expanded_folders.contains(&folder)));
    }

    #[gpui::test]
    async fn test_a_connection_can_use_a_connection_string(cx: &mut TestAppContext) {
        init_test(cx);
        let project = Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let (_multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        cx.run_until_parked();
        let modal =
            cx.update(|window, cx| cx.new(|cx| ConnectionModal::new(None, None, window, cx)));
        modal.update_in(cx, |modal, window, cx| {
            modal.sign_in = SignIn::ConnectionString;
            modal.connection_string.update(cx, |input, cx| {
                input.set_text(
                    "Server=localhost,1433;Database=Tmly;User Id=sa;Password=x;TrustServerCertificate=True",
                    window,
                    cx,
                )
            });
        });
        let profile = modal
            .read_with(cx, |modal, cx| modal.profile_from_fields(cx))
            .expect("a valid connection string makes a profile");
        assert_eq!(profile.authentication, Authentication::ConnectionString);
        assert_eq!(profile.server, "localhost,1433");
        assert_eq!(profile.database.as_deref(), Some("Tmly"));
        assert_eq!(profile.name, "localhost,1433");
        assert_eq!(
            modal.read_with(cx, |modal, cx| modal.typed_secret(cx)),
            "Server=localhost,1433;Database=Tmly;User Id=sa;Password=x;TrustServerCertificate=True"
        );

        modal.update_in(cx, |modal, window, cx| {
            modal
                .connection_string
                .update(cx, |input, cx| input.set_text("", window, cx));
        });
        assert!(
            modal
                .read_with(cx, |modal, cx| modal.profile_from_fields(cx))
                .is_err(),
            "a new connection needs its connection string"
        );
    }

    #[gpui::test]
    async fn test_panel_modals_and_query_flow(cx: &mut TestAppContext) {
        init_test(cx);
        let project = Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        let panel = workspace.update_in(cx, |workspace, window, cx| {
            let panel = cx.new(|cx| ConnectionsPanel::new(workspace.weak_handle(), cx));
            workspace.add_panel(panel.clone(), window, cx);
            workspace.toggle_panel_focus::<ConnectionsPanel>(window, cx);
            panel
        });
        cx.run_until_parked();
        let store = cx.update(|_, cx| ConnectionStore::global(cx));
        assert!(store.read_with(cx, |store, _| store.is_loaded()));

        cx.dispatch_action(NewFolder);
        cx.run_until_parked();
        assert!(has_modal::<FolderNameModal>(&workspace, cx));
        cx.simulate_input("Production");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(!has_modal::<FolderNameModal>(&workspace, cx));
        let folders = store.read_with(cx, |store, _| {
            store
                .child_folders(None)
                .iter()
                .map(|folder| (folder.id, folder.name.clone()))
                .collect::<Vec<_>>()
        });
        let [(folder_id, folder_name)] = folders.as_slice() else {
            panic!("expected one folder, got {folders:?}");
        };
        let folder_id = *folder_id;
        assert_eq!(folder_name, "Production");

        panel.update(cx, |panel, cx| {
            panel.selected = Some(TreeEntry::Folder(folder_id));
            cx.notify();
        });
        cx.dispatch_action(NewConnection);
        cx.run_until_parked();
        let modal = workspace
            .read_with(cx, |workspace, cx| {
                workspace.active_modal::<ConnectionModal>(cx)
            })
            .expect("the connection modal opens");
        cx.simulate_input("Local");
        cx.simulate_keystrokes("tab");
        cx.simulate_input("127.0.0.1");
        cx.simulate_keystrokes("tab");
        cx.simulate_input("1433");
        cx.simulate_keystrokes("tab tab");
        cx.simulate_input("sa");
        let (name, server, port, user) = modal.read_with(cx, |modal, _| {
            (
                modal.name.clone(),
                modal.server.clone(),
                modal.port.clone(),
                modal.user.clone(),
            )
        });
        assert_eq!(input_text(&name, cx), "Local");
        assert_eq!(input_text(&server, cx), "127.0.0.1");
        assert_eq!(input_text(&port, cx), "1433");
        assert_eq!(input_text(&user, cx), "sa");
        // Saving a password would write to the real keychain.
        modal.update(cx, |modal, cx| {
            modal.save_password = false;
            cx.notify();
        });
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(!has_modal::<ConnectionModal>(&workspace, cx));
        let connection = store
            .read_with(cx, |store, _| store.connections().first().cloned())
            .expect("the modal saves the connection");
        assert_eq!(connection.name, "Local");
        assert_eq!(connection.port, Some(1433));
        assert_eq!(connection.folder, Some(folder_id));
        assert!(!connection.save_password);

        panel.update(cx, |panel, cx| panel.toggle_folder(folder_id, cx));
        assert_eq!(
            panel.read_with(cx, |panel, cx| panel.visible_entries(cx)),
            vec![
                (TreeEntry::Folder(folder_id), 0),
                (TreeEntry::Connection(connection.id), 1),
            ]
        );
        panel.update_in(cx, |panel, window, cx| {
            panel.deploy_context_menu(
                Some(TreeEntry::Connection(connection.id)),
                point(px(10.), px(10.)),
                window,
                cx,
            );
        });
        cx.run_until_parked();
        assert!(panel.read_with(cx, |panel, _| panel.context_menu.is_some()));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(panel.read_with(cx, |panel, _| panel.context_menu.is_none()));

        panel.update_in(cx, |panel, window, cx| {
            panel.open_query(connection.id, window, cx)
        });
        cx.run_until_parked();
        let editor = workspace
            .read_with(cx, |workspace, cx| workspace.active_item_as::<Editor>(cx))
            .expect("New Query opens an editor");
        assert_eq!(
            cx.update(|_, cx| QueryManager::global(cx)
                .read(cx)
                .connection_for(editor.entity_id())),
            Some(connection.id)
        );
        // New Query signs in before any query runs, and a failed login asks again at the run.
        assert!(
            has_modal::<PasswordPrompt>(&workspace, cx),
            "New Query asks for the password at once"
        );
        cx.simulate_input("wrong");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(!has_modal::<PasswordPrompt>(&workspace, cx));
        editor.update_in(cx, |editor, window, cx| {
            editor.focus_handle(cx).focus(window, cx)
        });
        cx.simulate_input("SELECT 1\nGO\nSELECT 2");

        cx.dispatch_action(RunQuery);
        cx.run_until_parked();
        assert!(has_modal::<PasswordPrompt>(&workspace, cx));
        cx.simulate_input("wrong");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let results = results_for(&workspace, &editor, cx).expect("the results view opens");
        results.read_with(cx, |results, _| {
            assert!(!results.is_running());
            assert!(results.result_sets().is_empty());
            let error = results
                .messages()
                .iter()
                .find(|message| message.kind == MessageKind::Error)
                .expect("the failed login is reported");
            assert!(error.text.contains("Login failed"), "{}", error.text);
        });

        editor.update_in(cx, |editor, window, cx| {
            editor.focus_handle(cx).focus(window, cx)
        });
        cx.dispatch_action(RunQuery);
        cx.run_until_parked();
        assert!(
            has_modal::<PasswordPrompt>(&workspace, cx),
            "a failed login asks for the password again"
        );
        cx.simulate_input("right");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(
            results_for(&workspace, &editor, cx),
            Some(results.clone()),
            "the editor reuses its results view"
        );
        results.read_with(cx, |results, _| {
            let rows = results
                .result_sets()
                .iter()
                .map(|result_set| result_set.rows.clone())
                .collect::<Vec<_>>();
            assert_eq!(rows, [[["SELECT 1"]], [["SELECT 2"]]]);
        });
        assert!(cx.update(|_, cx| crate::is_sql_editor(&editor, cx)));

        let (editor_pane, results_pane) = workspace.read_with(cx, |workspace, _| {
            (
                workspace.pane_for(&editor).expect("the editor has a pane"),
                workspace
                    .pane_for(&results)
                    .expect("the results have a pane"),
            )
        });
        assert_ne!(editor_pane, results_pane, "results open in their own pane");
        let (editor_bounds, results_bounds) = workspace.read_with(cx, |workspace, _| {
            (
                workspace.bounding_box_for_pane(&editor_pane),
                workspace.bounding_box_for_pane(&results_pane),
            )
        });
        let (Some(editor_bounds), Some(results_bounds)) = (editor_bounds, results_bounds) else {
            panic!("both panes are laid out");
        };
        assert!(
            results_bounds.top() >= editor_bounds.bottom() - px(1.),
            "results open below the editor: {editor_bounds:?} {results_bounds:?}"
        );

        cx.update(|window, cx| {
            crate::results_view::open_json_viewer(
                r#"{"b":[1,2],"a":"x"}"#.to_string(),
                workspace.downgrade(),
                project.clone(),
                editor.downgrade(),
                window,
                cx,
            )
        });
        cx.run_until_parked();
        let viewer = workspace
            .read_with(cx, |workspace, cx| {
                workspace.active_modal::<crate::results_view::JsonViewer>(cx)
            })
            .expect("a JSON cell opens the viewer");
        let pretty = "{\n  \"b\": [\n    1,\n    2\n  ],\n  \"a\": \"x\"\n}";
        assert_eq!(
            viewer.read_with(cx, |viewer, cx| viewer.editor.read(cx).text(cx)),
            pretty
        );
        viewer.update_in(cx, |viewer, window, cx| viewer.open_in_tab(window, cx));
        cx.run_until_parked();
        assert!(!has_modal::<crate::results_view::JsonViewer>(
            &workspace, cx
        ));
        let json_tab = editor_pane
            .read_with(cx, |pane, _| pane.active_item()?.downcast::<Editor>())
            .expect("Open in Tab adds an editor next to the query");
        assert_eq!(json_tab.read_with(cx, |tab, cx| tab.text(cx)), pretty);

        // An editor without a connection asks for one, then uses the remembered password.
        let second_editor = workspace.update_in(cx, |workspace, window, cx| {
            let buffer = project.update(cx, |project, cx| {
                project.create_local_buffer("SELECT 4", None, true, cx)
            });
            let editor = cx.new(|cx| Editor::for_buffer(buffer, Some(project.clone()), window, cx));
            workspace.add_item_to_active_pane(Box::new(editor.clone()), None, true, window, cx);
            editor
        });
        cx.run_until_parked();
        cx.dispatch_action(RunQuery);
        cx.run_until_parked();
        assert!(has_modal::<ConnectionPicker>(&workspace, cx));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(!has_modal::<PasswordPrompt>(&workspace, cx));
        assert_eq!(
            cx.update(|_, cx| QueryManager::global(cx)
                .read(cx)
                .connection_for(second_editor.entity_id())),
            Some(connection.id)
        );
        let second_results =
            results_for(&workspace, &second_editor, cx).expect("the second editor has results");
        second_results.read_with(cx, |results, _| {
            assert_eq!(results.result_sets()[0].rows, [["SELECT 4"]]);
        });
        assert_eq!(
            workspace.read_with(cx, |workspace, _| workspace.pane_for(&second_results)),
            Some(results_pane),
            "every editor's results share one pane"
        );
    }
}
