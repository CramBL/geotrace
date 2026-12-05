//! The draggable file-style legend overlay and its line-style swatches.

use egui::{Area, Button, Color32, Frame, Label, RichText};
use egui_phosphor::regular::ARROW_LINE_UP_LEFT as ICON_ARROW_LINE_UP_LEFT;
use egui_phosphor::regular::CARET_DOWN as ICON_CARET_DOWN;
use egui_phosphor::regular::CARET_RIGHT as ICON_CARET_RIGHT;
use egui_phosphor::regular::DOTS_SIX as ICON_DOTS_SIX;
use egui_plot::LineStyle;
use gt_loaded_files::RecordingNames;

use super::PlotState;
use super::style;

fn paint_line_style_swatch(ui: &mut egui::Ui, style: LineStyle, color: Color32) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(SWATCH_SIZE, egui::Sense::hover());
    let y = rect.center().y;
    let start = egui::pos2(rect.left(), y);
    let end = egui::pos2(rect.right(), y);
    let painter = ui.painter();
    match style {
        LineStyle::Solid => {
            painter.line_segment([start, end], egui::Stroke::new(SWATCH_STROKE_WIDTH, color));
        }
        LineStyle::Dashed { length } => {
            painter.extend(egui::Shape::dashed_line(
                &[start, end],
                egui::Stroke::new(SWATCH_STROKE_WIDTH, color),
                length,
                length * SWATCH_DASH_GAP_RATIO,
            ));
        }
        LineStyle::Dotted { spacing } => {
            painter.extend(egui::Shape::dotted_line(
                &[start, end],
                color,
                spacing,
                SWATCH_DOT_RADIUS,
            ));
        }
    }
    response
}

/// The file legend overlay of a frame.
pub(super) struct FileLegendOverlay {
    /// The file the pointer hovers in the legend.
    pub(super) hovered_file: Option<usize>,
    /// The area the legend takes on the plot.
    pub(super) rect: Option<egui::Rect>,
}

pub(super) fn show_file_legend_overlay(
    ui: &egui::Ui,
    names: &RecordingNames,
    visible_files: &[usize],
    plot_rect: egui::Rect,
    state: &mut PlotState,
) -> FileLegendOverlay {
    if visible_files.len() < 2 {
        return FileLegendOverlay {
            hovered_file: None,
            rect: None,
        };
    }

    let mut redock_requested = false;
    let show_redock_icon = !legend_is_docked(state.file_legend_offset);
    let legend_id = ui.scope_id().with(LEGEND_AREA_ID_SALT);
    let drag_bg_size = state.file_legend_size;
    let area = Area::new(legend_id)
        // Windows draw at this order too, so a focused window stacks above the
        // legend, which still draws above the panel-hosted plot.
        .order(egui::Order::Middle)
        .movable(false)
        .current_pos(plot_rect.min + state.file_legend_offset)
        .show(ui.ctx(), |ui| {
            // Drag-sense the whole body first (bottom z-order) so buttons
            // on top still get their clicks.
            let drag_rect = egui::Rect::from_min_size(ui.cursor().min, drag_bg_size);
            let drag_response =
                ui.interact(drag_rect, legend_id.with("drag_bg"), egui::Sense::drag());

            let hovered_file = Frame::default()
                .inner_margin(egui::Margin::symmetric(8, 4))
                .corner_radius(ui.visuals().window_corner_radius)
                .fill(ui.visuals().extreme_bg_color)
                .stroke(ui.visuals().window_stroke())
                .multiply_with_opacity(LEGEND_BACKGROUND_ALPHA)
                .show(ui, |ui| {
                    let mut hovered_file = None;
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            let dock_btn_size = egui::vec2(
                                ui.spacing().interact_size.y,
                                ui.spacing().interact_size.y,
                            );
                            if show_redock_icon
                                && ui
                                    .add_sized(dock_btn_size, Button::new(ICON_ARROW_LINE_UP_LEFT))
                                    .on_hover_text("Re-dock legend to top-left")
                                    .clicked()
                            {
                                redock_requested = true;
                            }
                            ui.add_sized(
                                dock_btn_size,
                                Label::new(RichText::new(ICON_DOTS_SIX).weak()),
                            )
                            .on_hover_cursor(egui::CursorIcon::Grab)
                            .on_hover_text("Drag to move legend");
                            let fold_icon = if state.file_legend_collapsed {
                                ICON_CARET_RIGHT
                            } else {
                                ICON_CARET_DOWN
                            };
                            if ui
                                .small_button(fold_icon)
                                .on_hover_text(if state.file_legend_collapsed {
                                    "Expand legend"
                                } else {
                                    "Collapse legend"
                                })
                                .clicked()
                            {
                                state.file_legend_collapsed = !state.file_legend_collapsed;
                            }
                        });
                        if !state.file_legend_collapsed {
                            for &fi in visible_files {
                                let row = ui.horizontal(|ui| {
                                    let style = style::file_line_style(fi);
                                    let file_name = super::recording_name(names, fi);
                                    let swatch = paint_line_style_swatch(
                                        ui,
                                        style,
                                        ui.visuals().text_color(),
                                    );
                                    let name = ui.label(RichText::new(file_name).small());
                                    swatch.hovered() || name.hovered()
                                });
                                if row.response.hovered() || row.inner {
                                    hovered_file = Some(fi);
                                }
                            }
                        }
                    });
                    hovered_file
                })
                .inner;

            (hovered_file, drag_response)
        });

    let (hovered_file, drag_response) = area.inner;
    state.file_legend_size = area.response.rect.size();

    if drag_response.dragged() {
        state.file_legend_offset += ui.ctx().input(|i| i.pointer.delta());
    }

    state.file_legend_offset = resolve_legend_offset(
        state.file_legend_offset,
        state.file_legend_size,
        plot_rect,
        redock_requested,
        drag_response.drag_stopped(),
    );
    FileLegendOverlay {
        hovered_file,
        rect: Some(area.response.rect),
    }
}

/// Clamps `offset` to the plot's edges, then snaps it to [`LEGEND_DOCK_OFFSET`]
/// if redocking was requested or the drag just ended near that corner.
fn resolve_legend_offset(
    offset: egui::Vec2,
    legend_size: egui::Vec2,
    plot_rect: egui::Rect,
    redock_requested: bool,
    drag_released: bool,
) -> egui::Vec2 {
    let max_x = (plot_rect.width() - legend_size.x - LEGEND_EDGE_MARGIN).max(LEGEND_EDGE_MARGIN);
    let max_y = (plot_rect.height() - legend_size.y - LEGEND_EDGE_MARGIN).max(LEGEND_EDGE_MARGIN);
    let clamped = egui::vec2(
        offset.x.clamp(LEGEND_EDGE_MARGIN, max_x),
        offset.y.clamp(LEGEND_EDGE_MARGIN, max_y),
    );
    // Snap only on release, so dragging away from the dock isn't pulled
    // straight back mid-drag.
    let near_dock =
        drag_released && (clamped - LEGEND_DOCK_OFFSET).length() < LEGEND_DOCK_SNAP_RADIUS;
    if redock_requested || near_dock {
        LEGEND_DOCK_OFFSET
    } else {
        clamped
    }
}

/// Whether `offset` is close enough to [`LEGEND_DOCK_OFFSET`] to be considered docked.
pub fn legend_is_docked(offset: egui::Vec2) -> bool {
    (offset.x - LEGEND_DOCK_OFFSET.x).abs() < LEGEND_DOCK_POSITION_TOLERANCE
        && (offset.y - LEGEND_DOCK_OFFSET.y).abs() < LEGEND_DOCK_POSITION_TOLERANCE
}

/// Default legend overlay position, anchored just inside the plot's top-left
/// corner.
pub const LEGEND_DOCK_OFFSET: egui::Vec2 = egui::vec2(10.0, 10.0);
/// Sub-pixel tolerance for [`legend_is_docked`]'s "is this exactly the dock
/// position" check - not to be confused with [`LEGEND_DOCK_SNAP_RADIUS`],
/// the much larger radius used to *move* the legend onto the dock position.
const LEGEND_DOCK_POSITION_TOLERANCE: f32 = 1.0;
/// Background opacity of the file-style legend overlay, matching the default
/// `background_alpha` of egui_plot's built-in legend.
const LEGEND_BACKGROUND_ALPHA: f32 = 0.75;
/// Minimum distance the dragged legend keeps from the plot edges.
const LEGEND_EDGE_MARGIN: f32 = 6.0;
/// Distance from the docked top-left position within which a dragged legend
/// snaps back to docking, so dropping it near the corner re-docks it without
/// requiring a click on the re-dock button.
const LEGEND_DOCK_SNAP_RADIUS: f32 = 32.0;
const LEGEND_AREA_ID_SALT: &str = "plot_file_legend_overlay";
/// Dimensions of the line-style swatch painted next to each legend entry.
const SWATCH_SIZE: egui::Vec2 = egui::vec2(26.0, 10.0);
const SWATCH_STROKE_WIDTH: f32 = 2.0;
/// Gap between dashes as a fraction of the dash length.
const SWATCH_DASH_GAP_RATIO: f32 = 0.62;
const SWATCH_DOT_RADIUS: f32 = 1.7;

#[cfg(test)]
mod tests {
    use super::*;

    /// The plot rectangle the legend is laid out over, 400 by 300 points.
    fn plot_rect_400_by_300() -> egui::Rect {
        egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0))
    }

    #[test]
    fn file_legend_overlay_draws_below_floating_windows() {
        let ctx = egui::Context::default();
        let names = RecordingNames::default();
        let mut state = PlotState::default();
        let mut legend_id = None;
        let window_id = egui::Id::unique("test window");

        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            show_file_legend_overlay(ui, &names, &[0, 1], plot_rect_400_by_300(), &mut state);
            legend_id = Some(ui.scope_id().with(LEGEND_AREA_ID_SALT));
            egui::Window::new("Settings")
                .id(window_id)
                .show(ui.ctx(), |ui| {
                    ui.label("window body");
                });
        });
        // Dropping a `TexturesDelta` with unapplied deltas panics.
        output.textures_delta.clear();

        // Back-to-front, so a higher index draws on top.
        let layers: Vec<egui::LayerId> = ctx.memory(|memory| memory.layer_ids().collect());
        let legend_id = legend_id.expect("the legend renders with two visible files");
        let position = |target: egui::Id| {
            layers
                .iter()
                .position(|layer| layer.id == target)
                .expect("layer is registered")
        };
        let legend_position = position(legend_id);
        assert_eq!(
            layers.get(legend_position).map(|layer| layer.order),
            Some(egui::Order::Middle),
            "the legend draws above the panel-hosted plot"
        );
        assert!(
            legend_position < position(window_id),
            "the legend draws below the window, got {layers:?}"
        );
    }

    /// The offset the legend settles at: clamped to the plot's edges, then
    /// docked on an explicit request or on a drag released near the dock.
    #[rstest::rstest]
    #[case::clamps_to_the_plot_edges(
        egui::vec2(-50.0, 1000.0),
        false,
        false,
        egui::vec2(LEGEND_EDGE_MARGIN, 300.0 - 50.0 - LEGEND_EDGE_MARGIN)
    )]
    #[case::redocks_on_request(egui::vec2(200.0, 150.0), true, false, LEGEND_DOCK_OFFSET)]
    #[case::stays_put_mid_drag_near_the_dock(
        LEGEND_DOCK_OFFSET + egui::vec2(LEGEND_DOCK_SNAP_RADIUS - 1.0, 0.0),
        false,
        false,
        LEGEND_DOCK_OFFSET + egui::vec2(LEGEND_DOCK_SNAP_RADIUS - 1.0, 0.0)
    )]
    #[case::snaps_on_release_near_the_dock(
        LEGEND_DOCK_OFFSET + egui::vec2(LEGEND_DOCK_SNAP_RADIUS - 1.0, 0.0),
        false,
        true,
        LEGEND_DOCK_OFFSET
    )]
    #[case::stays_put_far_from_the_dock(
        egui::vec2(200.0, 150.0),
        false,
        true,
        egui::vec2(200.0, 150.0)
    )]
    fn resolve_legend_offset_clamps_snaps_and_redocks(
        #[case] requested: egui::Vec2,
        #[case] redock_requested: bool,
        #[case] drag_released: bool,
        #[case] expected: egui::Vec2,
    ) {
        let offset = resolve_legend_offset(
            requested,
            LEGEND_SIZE,
            plot_rect_400_by_300(),
            redock_requested,
            drag_released,
        );

        assert_eq!(offset, expected);
    }

    /// The size every offset case gives the legend.
    const LEGEND_SIZE: egui::Vec2 = egui::vec2(100.0, 50.0);
}
