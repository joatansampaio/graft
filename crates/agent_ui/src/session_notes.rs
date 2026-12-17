//! Notes the user keeps about one session, in a small panel that floats over the agent panel.
//! The text is kept per thread, so it stays with the session when it's archived and is deleted
//! with it.

use std::time::Duration;

use db::kvp::KeyValueStore;
use editor::{Editor, EditorEvent};
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, MouseButton,
    MouseDownEvent, Pixels, Point, Subscription, Task, Window, point, px,
};
use ui::{Tooltip, prelude::*};
use util::ResultExt as _;

use crate::thread_metadata_store::ThreadId;

const NAMESPACE: &str = "agent_session_notes";
const SAVE_DELAY: Duration = Duration::from_millis(400);
pub(crate) const NOTE_WIDTH: f32 = 300.;
const NOTE_EDITOR_HEIGHT: f32 = 200.;
/// The whole panel's height, header included, to keep it inside the agent panel while dragging.
pub(crate) const NOTE_HEIGHT: f32 = NOTE_EDITOR_HEIGHT + 32.;
/// Where the note first opens, from the agent panel's top-right corner: just below its toolbar.
pub(crate) const DEFAULT_NOTE_OFFSET: Point<Pixels> = Point {
    x: px(12.),
    y: px(44.),
};

pub fn read(thread_id: ThreadId, cx: &App) -> Option<String> {
    KeyValueStore::global(cx)
        .scoped(NAMESPACE)
        .read(&thread_id.to_key_string())
        .log_err()
        .flatten()
        .filter(|text| !text.trim().is_empty())
}

pub fn write(thread_id: ThreadId, text: String, cx: &App) -> Task<anyhow::Result<()>> {
    let kvp = KeyValueStore::global(cx);
    let key = thread_id.to_key_string();
    cx.background_spawn(async move {
        let notes = kvp.scoped(NAMESPACE);
        if text.trim().is_empty() {
            notes.delete(key).await
        } else {
            notes.write(key, text).await
        }
    })
}

pub fn delete(thread_id: ThreadId, cx: &App) -> Task<anyhow::Result<()>> {
    let kvp = KeyValueStore::global(cx);
    let key = thread_id.to_key_string();
    cx.background_spawn(async move { kvp.scoped(NAMESPACE).delete(key).await })
}

pub(crate) enum SessionNoteEvent {
    Closed,
    /// Whether the note has text now, so the toolbar button can show it.
    Changed {
        has_text: bool,
    },
}

/// The note panel's drag payload. The panel moves itself from where the drag started.
pub(crate) struct DraggedSessionNote;

impl Render for DraggedSessionNote {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

pub(crate) struct SessionNote {
    thread_id: ThreadId,
    editor: Entity<Editor>,
    /// Distance of the panel's top-right corner from the agent panel's top-right corner.
    offset: Point<Pixels>,
    drag_start: Option<(Point<Pixels>, Point<Pixels>)>,
    pending_save: Option<Task<()>>,
    focus_handle: FocusHandle,
    _editor_subscription: Subscription,
}

impl EventEmitter<SessionNoteEvent> for SessionNote {}

impl Focusable for SessionNote {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl SessionNote {
    pub(crate) fn new(
        thread_id: ThreadId,
        offset: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let text = read(thread_id, cx).unwrap_or_default();
        let editor = cx.new(|cx| {
            let mut editor = Editor::multi_line(window, cx);
            editor.set_placeholder_text("Notes about this session…", window, cx);
            editor.set_text(text, window, cx);
            editor.set_show_gutter(false, cx);
            editor
        });
        let editor_subscription = cx.subscribe(&editor, |this, _, event, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                this.schedule_save(cx);
            }
        });
        Self {
            thread_id,
            editor,
            offset,
            drag_start: None,
            pending_save: None,
            focus_handle: cx.focus_handle(),
            _editor_subscription: editor_subscription,
        }
    }

    pub(crate) fn thread_id(&self) -> ThreadId {
        self.thread_id
    }

    pub(crate) fn offset(&self) -> Point<Pixels> {
        self.offset
    }

    pub(crate) fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.focus_handle(cx).focus(window, cx);
    }

    pub(crate) fn text(&self, cx: &App) -> String {
        self.editor.read(cx).text(cx)
    }

    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        let has_text = !self.text(cx).trim().is_empty();
        cx.emit(SessionNoteEvent::Changed { has_text });
        self.pending_save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            this.update(cx, |this, cx| this.save_now(cx)).log_err();
        }));
    }

    /// Writes the note right away. Closing the panel calls it, since dropping the panel would
    /// otherwise drop a save that hasn't run yet.
    pub(crate) fn save_now(&mut self, cx: &mut Context<Self>) {
        if self.pending_save.take().is_none() {
            return;
        }
        write(self.thread_id, self.text(cx), cx).detach_and_log_err(cx);
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.save_now(cx);
        cx.emit(SessionNoteEvent::Closed);
    }

    /// Moves the panel while the user drags its header. `pointer` is in window coordinates, and
    /// `max` is the farthest offset that keeps the panel inside the agent panel.
    pub(crate) fn drag_to(
        &mut self,
        pointer: Point<Pixels>,
        max: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some((start_pointer, start_offset)) = self.drag_start else {
            return;
        };
        let moved = pointer - start_pointer;
        // The offset is measured from the right edge, so moving right makes it smaller.
        self.offset = point(
            (start_offset.x - moved.x).clamp(px(0.), max.x.max(px(0.))),
            (start_offset.y + moved.y).clamp(px(0.), max.y.max(px(0.))),
        );
        cx.notify();
    }
}

impl Render for SessionNote {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().colors();
        v_flex()
            .id("session-note")
            .key_context("SessionNote")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &menu::Cancel, _, cx| this.close(cx)))
            .on_action(cx.listener(|this, _: &editor::actions::Cancel, _, cx| this.close(cx)))
            .w(px(NOTE_WIDTH))
            .elevation_3(cx)
            .overflow_hidden()
            .child(
                h_flex()
                    .id("session-note-header")
                    .px_2()
                    .py_1()
                    .gap_1()
                    .border_b_1()
                    .border_color(theme.border_variant)
                    .cursor_grab()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _, _| {
                            this.drag_start = Some((event.position, this.offset));
                        }),
                    )
                    .on_drag(DraggedSessionNote, |_, _, _, cx| {
                        cx.new(|_| DraggedSessionNote)
                    })
                    .child(
                        Icon::new(IconName::Notepad)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new("Session Notes")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(div().flex_1())
                    .child(
                        IconButton::new("session-note-close", IconName::Close)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("Close Notes"))
                            .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                    ),
            )
            .child(
                div()
                    .id("session-note-text")
                    .h(px(NOTE_EDITOR_HEIGHT))
                    .p_2()
                    .overflow_y_scroll()
                    .child(self.editor.clone()),
            )
    }
}
