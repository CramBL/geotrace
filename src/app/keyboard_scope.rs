use egui::text_edit::TextEditState;
use egui::{Event, Key, Modifiers, Popup};

#[derive(Clone, Copy, Default)]
pub(super) enum KeyboardAccess {
    #[default]
    Block,
    Permit,
}

impl KeyboardAccess {
    pub(super) fn available(self, ctx: &egui::Context) -> bool {
        matches!(self, Self::Permit)
            && ctx.input(|input| input.focused)
            && !Popup::is_any_open(ctx)
            && ctx.memory(|memory| memory.top_modal_layer().is_none())
    }

    pub(super) fn field_owns_keyboard(self, ui: &egui::Ui, field: egui::Id) -> bool {
        self.available(ui.ctx())
            && ui.memory(|memory| {
                memory.focused() == Some(field)
                    || (memory.focused().is_none() && memory.had_focus_last_frame(field))
            })
    }
}

#[derive(Clone, Copy)]
pub(super) struct EscapeDismissalGuard {
    popup_was_open: bool,
    text_edit_had_focus_last_frame: bool,
}

#[derive(Clone, Copy, Default)]
pub(super) struct LocalEscapeClaim {
    pub(super) child_dialog: bool,
    pub(super) local_editor: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WindowEscapeAction {
    CloseWindow,
    KeepOpen,
}

#[derive(Default)]
pub(super) struct WindowKeyboardScope {
    activated: bool,
    focused_widget: Option<egui::Id>,
}

impl WindowKeyboardScope {
    pub(super) fn activate(&mut self) {
        self.activated = true;
    }

    pub(super) fn begin_window_frame(
        &mut self,
        ctx: &egui::Context,
        was_open: &mut bool,
    ) -> EscapeDismissalGuard {
        if !*was_open {
            self.activated = true;
            *was_open = true;
        }
        EscapeDismissalGuard {
            popup_was_open: Popup::is_any_open(ctx),
            text_edit_had_focus_last_frame: widget_had_text_edit_focus_last_frame(
                ctx,
                self.focused_widget,
            ),
        }
    }

    pub(super) fn finish_window_escape(
        &mut self,
        ctx: &egui::Context,
        layer: egui::LayerId,
        keyboard_access: KeyboardAccess,
        EscapeDismissalGuard {
            popup_was_open,
            text_edit_had_focus_last_frame,
        }: EscapeDismissalGuard,
        LocalEscapeClaim {
            child_dialog,
            local_editor,
        }: LocalEscapeClaim,
    ) -> WindowEscapeAction {
        let owns_keyboard = self.owns_keyboard(ctx, layer);
        if !owns_keyboard || popup_was_open || child_dialog || !keyboard_access.available(ctx) {
            return WindowEscapeAction::KeepOpen;
        }
        if !ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) {
            return WindowEscapeAction::KeepOpen;
        }
        if local_editor || text_edit_had_focus_last_frame {
            self.focused_widget = None;
            WindowEscapeAction::KeepOpen
        } else {
            WindowEscapeAction::CloseWindow
        }
    }

    pub(super) fn reset_closed(&mut self, was_open: &mut bool) {
        *was_open = false;
        *self = Self::default();
    }

    pub(super) fn remember_focus(&mut self, ctx: &egui::Context, layer: egui::LayerId) {
        // egui can clear focus when `Context::read_response` evaluates a pointer click.
        if ctx.input(|input| input.pointer.any_pressed() || input.pointer.any_click()) {
            if self.activated {
                self.focused_widget = ctx.memory(|memory| memory.focused());
            }
            return;
        }
        if let Some(focused) = ctx.memory(|memory| memory.focused()) {
            let owns_focus = ctx
                .read_response(focused)
                .is_some_and(|response| response.layer_id == layer);
            self.focused_widget = owns_focus.then_some(focused);
            self.activated = owns_focus;
        } else if escape_pressed_in_raw_events(ctx) {
            if self
                .focused_widget
                .is_some_and(|id| !ctx.memory(|memory| memory.had_focus_last_frame(id)))
            {
                self.activated = false;
                self.focused_widget = None;
            }
        } else {
            self.focused_widget = None;
        }
    }

    pub(super) fn owns_keyboard(&mut self, ctx: &egui::Context, layer: egui::LayerId) -> bool {
        if ctx.input(|input| input.pointer.any_pressed()) {
            self.focused_widget = None;
            self.activated = ctx
                .input(|input| input.pointer.interact_pos())
                .is_some_and(|position| ctx.layer_id_at(position) == Some(layer));
        }
        self.remember_focus(ctx, layer);
        self.activated
            && (ctx.memory(|memory| memory.focused()).is_some()
                || self
                    .focused_widget
                    .is_none_or(|id| ctx.memory(|memory| memory.had_focus_last_frame(id))))
    }
}

pub(super) fn escape_pressed_in_raw_events(ctx: &egui::Context) -> bool {
    ctx.input(|input| {
        input.raw.events.iter().any(|event| {
            matches!(
                event,
                Event::Key {
                    key: Key::Escape,
                    pressed: true,
                    ..
                }
            )
        })
    })
}

pub(super) fn widget_had_text_edit_focus_last_frame(
    ctx: &egui::Context,
    widget: Option<egui::Id>,
) -> bool {
    widget.is_some_and(|id| {
        ctx.memory(|memory| memory.had_focus_last_frame(id))
            && TextEditState::load(ctx, id).is_some()
    })
}
