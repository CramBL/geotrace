use egui::{AreaState, Event, Key, Order, Popup};
use gt_loaded_files::LoadedFilesView;
use gt_side_panel::{NodeKey, TreeState};

use super::keyboard_scope;

#[derive(Clone, Copy, Debug)]
pub(super) enum TrackDataSurface {
    Detached {
        layer: egui::LayerId,
    },
    Docked {
        layer: egui::LayerId,
        rect: egui::Rect,
    },
}

impl TrackDataSurface {
    fn contains_pointer(self, ctx: &egui::Context, position: egui::Pos2) -> bool {
        match self {
            Self::Detached { layer } => ctx.layer_id_at(position) == Some(layer),
            Self::Docked { layer, rect } => {
                ctx.layer_id_at(position) == Some(layer) && rect.contains(position)
            }
        }
    }

    fn contains_widget(self, ctx: &egui::Context, widget: egui::Id) -> bool {
        let Some(response) = ctx.read_response(widget) else {
            return false;
        };
        match self {
            Self::Detached { layer } => response.layer_id == layer,
            Self::Docked { layer, rect } => {
                response.layer_id == layer && rect.contains(response.rect.center())
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct FrameShortcutContext {
    pub(super) surface: TrackDataSurface,
    pub(super) foreground_dialog_open: bool,
    pub(super) popup_was_open: bool,
}

#[derive(Clone, Copy)]
pub(super) struct PendingUnloadState {
    pub(super) already_applied_this_frame: bool,
}

/// Proof that the Track data selection surface owns keyboard shortcuts on this
/// frame. Only [`TrackDataKeyboardScope::resolve_delete_owner`] constructs it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct TrackDataOwner {
    text_edit_had_focus_last_frame: bool,
}

impl TrackDataOwner {
    pub(super) fn take_delete_unload_command(
        self,
        ctx: &egui::Context,
        tree: &TreeState,
        loaded_files: LoadedFilesView<'_>,
        pending_unload: PendingUnloadState,
    ) -> Option<WorkspaceUnloadCommand> {
        let command = WorkspaceUnloadCommand::from_owner(self, tree, loaded_files, pending_unload)?;
        consume_unmodified_key(ctx, Key::Delete).then_some(command)
    }

    pub(super) fn take_detached_escape(
        self,
        ctx: &egui::Context,
        surface: TrackDataSurface,
    ) -> bool {
        if !matches!(surface, TrackDataSurface::Detached { .. }) {
            return false;
        }
        if self.text_edit_had_focus_last_frame {
            consume_unmodified_key(ctx, Key::Escape);
            return false;
        }
        consume_unmodified_key(ctx, Key::Escape)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DeleteShortcutOwner {
    ForegroundDialog,
    Modal,
    OtherSurface,
    Popup,
    TextEdit,
    TrackData(TrackDataOwner),
    ViewportUnfocused,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) struct WorkspaceUnloadCommand {
    items: Vec<NodeKey>,
}

impl WorkspaceUnloadCommand {
    fn from_owner(
        _owner: TrackDataOwner,
        tree: &TreeState,
        loaded_files: LoadedFilesView<'_>,
        PendingUnloadState {
            already_applied_this_frame,
        }: PendingUnloadState,
    ) -> Option<Self> {
        if already_applied_this_frame || tree.pending_unload.is_some() {
            return None;
        }
        let files = loaded_files.files();
        let items: Vec<NodeKey> = tree
            .selection
            .iter()
            .copied()
            .filter(|key| match key {
                NodeKey::File(fi) => fi.get(files).is_some(),
                NodeKey::Track(track) => track.resolve(files).is_some(),
            })
            .collect();
        (!items.is_empty()).then_some(Self { items })
    }

    pub(super) fn items(&self) -> &[NodeKey] {
        &self.items
    }
}

#[derive(Default)]
pub(super) struct TrackDataKeyboardScope {
    activated: bool,
    focused_widget: Option<egui::Id>,
    previous_top_middle_layer: Option<egui::LayerId>,
}

impl TrackDataKeyboardScope {
    pub(super) fn clear_for_hidden_surface(&mut self, ctx: &egui::Context) {
        let (_, top_middle_layer) = inspect_middle_layers(ctx, track_data_window_layer());
        self.previous_top_middle_layer = top_middle_layer;
        self.activated = false;
        self.focused_widget = None;
    }

    pub(super) fn resolve_delete_owner(
        &mut self,
        ctx: &egui::Context,
        context: FrameShortcutContext,
    ) -> DeleteShortcutOwner {
        let modal_open = ctx.memory(|memory| memory.top_modal_layer().is_some());
        self.update_activation_from_layers_and_pointer(
            ctx,
            context.surface,
            context.foreground_dialog_open || modal_open,
        );
        let focus = self.reconcile_widget_focus(ctx, context.surface);
        self.classify_delete_owner(ctx, context, modal_open, focus)
    }

    fn update_activation_from_layers_and_pointer(
        &mut self,
        ctx: &egui::Context,
        surface: TrackDataSurface,
        blocked_by_dialog_or_modal: bool,
    ) {
        let detached_window_layer = track_data_window_layer();
        let (new_other_window_opened, top_middle_layer) =
            inspect_middle_layers(ctx, detached_window_layer);
        let other_window_raised = top_middle_layer != self.previous_top_middle_layer
            && top_middle_layer.is_some()
            && top_middle_layer != Some(detached_window_layer);
        self.previous_top_middle_layer = top_middle_layer;

        let pointer_activated = if ctx.input(|input| input.pointer.any_pressed()) {
            self.focused_widget = None;
            self.activated = ctx
                .input(|input| input.pointer.interact_pos())
                .is_some_and(|position| surface.contains_pointer(ctx, position));
            self.activated
        } else {
            false
        };

        if blocked_by_dialog_or_modal || new_other_window_opened || other_window_raised {
            self.activated = false;
            self.focused_widget = None;
        } else if pointer_activated
            && let Some(focused_id) = ctx.memory(|memory| memory.focused())
            && !surface.contains_widget(ctx, focused_id)
        {
            ctx.memory_mut(|memory| memory.surrender_focus(focused_id));
        }
    }

    fn reconcile_widget_focus(
        &mut self,
        ctx: &egui::Context,
        surface: TrackDataSurface,
    ) -> WidgetFocusSnapshot {
        let text_edit_had_focus_last_frame =
            keyboard_scope::widget_had_text_edit_focus_last_frame(ctx, self.focused_widget);
        let focused = ctx.memory(|memory| memory.focused());
        let focused_is_text_edit = ctx.text_edit_focused();
        if !ctx.input(|input| input.pointer.any_pressed() || input.pointer.any_click()) {
            if let Some(focused_id) = focused {
                let inside_surface = surface.contains_widget(ctx, focused_id);
                if inside_surface && !focused_is_text_edit {
                    self.focused_widget = Some(focused_id);
                    self.activated = true;
                } else if inside_surface {
                    self.focused_widget = Some(focused_id);
                } else {
                    self.focused_widget = None;
                    self.activated = false;
                }
            } else if !keyboard_scope::escape_pressed_in_raw_events(ctx)
                || text_edit_had_focus_last_frame
            {
                self.focused_widget = None;
            }
        } else if self.activated {
            self.focused_widget = focused;
        }
        WidgetFocusSnapshot {
            focused,
            focused_is_text_edit,
            text_edit_had_focus_last_frame,
        }
    }

    fn classify_delete_owner(
        &self,
        ctx: &egui::Context,
        FrameShortcutContext {
            surface,
            foreground_dialog_open,
            popup_was_open,
        }: FrameShortcutContext,
        modal_open: bool,
        WidgetFocusSnapshot {
            focused,
            focused_is_text_edit,
            text_edit_had_focus_last_frame,
        }: WidgetFocusSnapshot,
    ) -> DeleteShortcutOwner {
        if !ctx.input(|input| input.focused) {
            return DeleteShortcutOwner::ViewportUnfocused;
        }
        if modal_open {
            return DeleteShortcutOwner::Modal;
        }
        if foreground_dialog_open {
            return DeleteShortcutOwner::ForegroundDialog;
        }
        if popup_was_open || Popup::is_any_open(ctx) {
            return DeleteShortcutOwner::Popup;
        }
        if focused_is_text_edit {
            return DeleteShortcutOwner::TextEdit;
        }
        // Check activation first because `contains_widget` reads responses and
        // egui can surrender another surface's focus when evaluating a click.
        if !self.activated || focused.is_some_and(|id| !surface.contains_widget(ctx, id)) {
            return DeleteShortcutOwner::OtherSurface;
        }
        DeleteShortcutOwner::TrackData(TrackDataOwner {
            text_edit_had_focus_last_frame,
        })
    }
}

#[derive(Clone, Copy)]
struct WidgetFocusSnapshot {
    focused: Option<egui::Id>,
    focused_is_text_edit: bool,
    text_edit_had_focus_last_frame: bool,
}

fn track_data_window_layer() -> egui::LayerId {
    egui::LayerId::new(
        Order::Middle,
        egui::Id::unique(super::frame::TRACK_DATA_WINDOW_ID),
    )
}

fn inspect_middle_layers(
    ctx: &egui::Context,
    detached_window_layer: egui::LayerId,
) -> (bool, Option<egui::LayerId>) {
    let middle_layers: Vec<(egui::LayerId, bool)> = ctx.memory(|memory| {
        let areas = memory.areas();
        memory
            .layer_ids()
            .filter(|layer| {
                layer.order == Order::Middle
                    && areas.is_visible(layer)
                    && areas.parent_layer(*layer).is_none()
            })
            .map(|layer| (layer, areas.visible_last_frame(&layer)))
            .collect()
    });
    let mut new_other_window_opened = false;
    let mut top_middle_layer = None;
    for (layer, visible_last_frame) in middle_layers {
        let interactable = AreaState::load(ctx, layer.id).is_none_or(|state| state.interactable);
        if !interactable {
            continue;
        }
        top_middle_layer = Some(layer);
        if layer != detached_window_layer && !visible_last_frame {
            new_other_window_opened = true;
        }
    }
    (new_other_window_opened, top_middle_layer)
}

fn consume_unmodified_key(ctx: &egui::Context, target: Key) -> bool {
    ctx.input_mut(|input| {
        let mut consumed = false;
        input.events.retain(|event| {
            let matched = matches!(
                event,
                Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } if *key == target && modifiers.is_none()
            );
            consumed |= matched;
            !matched
        });
        consumed
    })
}
