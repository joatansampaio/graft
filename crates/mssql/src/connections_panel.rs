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
    NewConnection, NewFolder, ToggleFocus,
    connection_store::{
        self, ConnectionId, ConnectionProfile, ConnectionStore, FolderId, TreeEntry,
    },
    forget_connection, open_query_editor, test_connection,
};

const PANEL_KEY: &str = "MssqlConnectionsPanel";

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
            expanded_folders: HashSet::default(),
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
        cx.notify();
    }

    fn move_entry(&mut self, entry: TreeEntry, target: Option<FolderId>, cx: &mut Context<Self>) {
        let result = self
            .store
            .update(cx, |store, cx| store.move_entry(entry, target, cx));
        if result.is_ok()
            && let Some(target) = target
        {
            self.expanded_folders.insert(target);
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
            self.expanded_folders.insert(parent);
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

struct ConnectionModal {
    existing: Option<ConnectionProfile>,
    folder: Option<FolderId>,
    name: Entity<InputField>,
    server: Entity<InputField>,
    port: Entity<InputField>,
    database: Entity<InputField>,
    user: Entity<InputField>,
    password: Entity<InputField>,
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
                InputField::new(window, cx, placeholder)
                    .label(label.to_string())
                    .label_size(LabelSize::Small)
                    .tab_stop(true)
                    .tab_index(index)
                    .masked(masked)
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
            status: ModalStatus::Idle,
            task: None,
        }
    }

    fn profile_from_fields(&self, cx: &App) -> Result<ConnectionProfile> {
        let text = |input: &Entity<InputField>| input.read(cx).text(cx).trim().to_string();
        let server = text(&self.server);
        anyhow::ensure!(!server.is_empty(), "Enter a server.");
        let user = text(&self.user);
        anyhow::ensure!(!user.is_empty(), "Enter a user.");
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
            id: self
                .existing
                .as_ref()
                .map_or_else(ConnectionId::new, |existing| existing.id),
            name,
            folder: self.folder,
            server,
            port,
            database,
            user,
            save_password: self.save_password,
            encrypt: self.encrypt,
            trust_server_certificate: self.trust_server_certificate,
        })
    }

    /// The typed password, or the saved one when the field is empty while editing.
    fn resolve_password(&self, cx: &App) -> Task<Result<String>> {
        let typed = self.password.read(cx).text(cx);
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
        let password = self.resolve_password(cx);
        self.status = ModalStatus::Busy("Connecting…".into());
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
        let typed_password = self.password.read(cx).text(cx);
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
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(self.server.clone()))
                    .child(div().w_20().child(self.port.clone())),
            )
            .child(self.database.clone())
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(self.user.clone()))
                    .child(div().flex_1().child(self.password.clone())),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        Checkbox::new("save-password", toggle_state(self.save_password))
                            .label("Save password in the system keychain")
                            .on_click(cx.listener(|this, state: &ToggleState, _, cx| {
                                this.save_password = state.selected();
                                cx.notify();
                            })),
                    )
                    .child(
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
                    ),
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
