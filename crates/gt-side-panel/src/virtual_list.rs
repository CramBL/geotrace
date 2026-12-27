use std::ops::Range;

use crate::widgets;

pub fn selectable_row_height(ui: &egui::Ui) -> f32 {
    let padding: egui::Margin = ui.spacing().button_padding.into();
    let text_height = ui.text_style_height(&egui::TextStyle::Button);
    (text_height + padding.sum().y).max(ui.spacing().interact_size.y)
}

pub fn checkbox_row_height(ui: &egui::Ui) -> f32 {
    let checkbox = widgets::checkbox_width(ui);
    let icon_height = ui.fonts_mut(|fonts| {
        fonts.row_height(&egui::FontId::proportional(
            ui.spacing().icon_width + widgets::CHECKBOX_PADDING,
        ))
    });
    let label = ui.text_style_height(&egui::TextStyle::Body);
    checkbox.max(icon_height).max(label)
}

pub fn show_rows(
    ui: &mut egui::Ui,
    total_rows: usize,
    row_height: f32,
    mut render_row: impl FnMut(&mut egui::Ui, usize),
) {
    if total_rows == 0 {
        return;
    }
    ui.vertical(|ui| {
        let geometry = RowListGeometry {
            origin_y: ui.cursor().top(),
            row_height,
            item_spacing: ui.spacing().item_spacing.y,
            total_rows,
        };
        let visible = geometry.visible_range(ui.clip_rect().y_range());
        if visible.is_empty() {
            ui.allocate_space(egui::vec2(0.0, geometry.height_for_rows(total_rows)));
            return;
        }
        if visible.start > 0 {
            ui.allocate_space(egui::vec2(0.0, geometry.height_for_rows(visible.start)));
        }
        for index in visible.clone() {
            ui.push_id(index, |ui| render_row(ui, index));
        }
        let remaining = total_rows.saturating_sub(visible.end);
        if remaining > 0 {
            ui.allocate_space(egui::vec2(0.0, geometry.height_for_rows(remaining)));
        }
    });
}

struct RowListGeometry {
    origin_y: f32,
    row_height: f32,
    item_spacing: f32,
    total_rows: usize,
}

impl RowListGeometry {
    fn row_pitch(&self) -> f32 {
        self.row_height + self.item_spacing
    }

    fn height_for_rows(&self, count: usize) -> f32 {
        if count == 0 {
            return 0.0;
        }
        ((count as f64) * f64::from(self.row_pitch()) - f64::from(self.item_spacing)).max(0.0)
            as f32
    }

    fn visible_range(&self, clip_y: egui::Rangef) -> Range<usize> {
        if self.total_rows == 0 {
            return 0..0;
        }
        let pitch = self.row_pitch();
        if !pitch.is_finite() || pitch <= 0.0 {
            return 0..self.total_rows;
        }
        if clip_y.min >= clip_y.max {
            return 0..0;
        }
        let total_height = self.height_for_rows(self.total_rows);
        if clip_y.max <= self.origin_y || clip_y.min >= self.origin_y + total_height {
            return 0..0;
        }
        let start = if clip_y.min <= self.origin_y {
            0
        } else {
            let offset = f64::from(clip_y.min) - f64::from(self.origin_y);
            #[expect(
                clippy::cast_sign_loss,
                reason = "offset and pitch are strictly positive"
            )]
            let row = (offset / f64::from(pitch)).floor() as usize;
            row.min(self.total_rows)
        };
        let end = if !clip_y.max.is_finite() {
            self.total_rows
        } else {
            let offset = f64::from(clip_y.max) - f64::from(self.origin_y);
            #[expect(
                clippy::cast_sign_loss,
                reason = "clip_y.max > origin_y and pitch > 0 ensure a positive quotient"
            )]
            let row = (offset / f64::from(pitch)).ceil() as usize;
            row.min(self.total_rows)
        };
        start..end.max(start)
    }
}

#[cfg(test)]
mod tests {
    use egui::ScrollArea;
    use rstest::rstest;

    use super::*;
    use crate::tree::CheckState;

    #[rstest]
    #[case::empty_list(0, 100.0, 18.0, 3.0, egui::Rangef::new(0.0, 500.0), 0..0)]
    #[case::non_positive_pitch(5, 100.0, 0.0, 0.0, egui::Rangef::new(0.0, 500.0), 0..5)]
    #[case::inverted_clip(10, 100.0, 18.0, 3.0, egui::Rangef::new(200.0, 100.0), 0..0)]
    #[case::entirely_below_clip(10, 500.0, 18.0, 3.0, egui::Rangef::new(0.0, 500.0), 0..0)]
    #[case::entirely_above_clip(10, 100.0, 18.0, 3.0, egui::Rangef::new(307.0, 600.0), 0..0)]
    #[case::unclipped(25, 100.0, 18.0, 3.0, egui::Rangef::EVERYTHING, 0..25)]
    #[case::top_slice(100, 100.0, 18.0, 3.0, egui::Rangef::new(50.0, 163.0), 0..3)]
    #[case::middle_slice(100, 100.0, 18.0, 3.0, egui::Rangef::new(310.0, 394.0), 10..14)]
    #[case::last_row_touching_top(10, 100.0, 18.0, 3.0, egui::Rangef::new(306.5, 400.0), 9..10)]
    #[case::large_list_scrolled(
        100_000,
        0.0,
        18.0,
        3.0,
        egui::Rangef::new(1_050_000.0, 1_050_210.0),
        50_000..50_010
    )]
    fn visible_range_slices_rows_against_clip_bounds(
        #[case] total_rows: usize,
        #[case] origin_y: f32,
        #[case] row_height: f32,
        #[case] item_spacing: f32,
        #[case] clip_y: egui::Rangef,
        #[case] expected: Range<usize>,
    ) {
        let geometry = RowListGeometry {
            origin_y,
            row_height,
            item_spacing,
            total_rows,
        };
        assert_eq!(geometry.visible_range(clip_y), expected);
    }

    #[rstest]
    #[case::default_scale(1.0, 3.0)]
    #[case::enlarged_font_and_spacing(1.5, 6.0)]
    fn dynamic_row_heights_match_rendered_widgets(
        #[case] font_scale: f32,
        #[case] item_spacing_y: f32,
    ) {
        let ctx = egui::Context::default();
        gt_ui_theme::install_app_style(&ctx);
        ctx.all_styles_mut(|style| {
            style.spacing.item_spacing.y = item_spacing_y;
            for font in style.text_styles.values_mut() {
                font.size *= font_scale;
            }
        });

        let mut measured_selectable = 0.0_f32;
        let mut expected_selectable = 0.0_f32;
        let mut measured_checkbox = 0.0_f32;
        let mut expected_checkbox = 0.0_f32;

        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            expected_selectable = selectable_row_height(ui);
            measured_selectable = ui.selectable_label(false, "12:34:56").rect.height();

            expected_checkbox = checkbox_row_height(ui);
            measured_checkbox = ui
                .horizontal(|ui| {
                    let checkbox = widgets::tri_checkbox(ui, CheckState::On);
                    assert!(checkbox.rect.height() > 0.0);
                    ui.label("power  12");
                })
                .response
                .rect
                .height();
        });
        output.textures_delta.clear();

        assert!(
            (measured_selectable - expected_selectable).abs() <= 0.5,
            "selectable height {measured_selectable} != expected {expected_selectable}"
        );
        assert!(
            (measured_checkbox - expected_checkbox).abs() <= 0.5,
            "checkbox height {measured_checkbox} != expected {expected_checkbox}"
        );
    }

    #[test]
    fn show_rows_preserves_total_height_and_skips_offscreen_rows() {
        let ctx = egui::Context::default();
        gt_ui_theme::install_app_style(&ctx);

        let total_rows = 200;
        let mut unvirtualized_bottom = 0.0_f32;
        let mut virtualized_bottom = 0.0_f32;
        let mut rendered_indices = Vec::new();

        let raw_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(280.0, 200.0),
            )),
            ..egui::RawInput::default()
        };

        let mut baseline_row_tops = Vec::new();
        let mut virtualized_row_tops = Vec::new();

        let mut output = ctx.run_ui(raw_input.clone(), |ui| {
            ScrollArea::vertical()
                .id_salt("baseline")
                .vertical_scroll_offset(600.0)
                .show(ui, |ui| {
                    for index in 0..total_rows {
                        let response = ui.selectable_label(false, format!("row {index}"));
                        baseline_row_tops.push(response.rect.top());
                    }
                    unvirtualized_bottom = ui.cursor().top();
                });
        });
        output.textures_delta.clear();

        let mut output = ctx.run_ui(raw_input, |ui| {
            ScrollArea::vertical()
                .id_salt("virtualized")
                .vertical_scroll_offset(600.0)
                .show(ui, |ui| {
                    let height = selectable_row_height(ui);
                    show_rows(ui, total_rows, height, |ui, index| {
                        rendered_indices.push(index);
                        let response = ui.selectable_label(false, format!("row {index}"));
                        virtualized_row_tops.push((index, response.rect.top()));
                    });
                    virtualized_bottom = ui.cursor().top();
                });
        });
        output.textures_delta.clear();

        assert!(
            !rendered_indices.is_empty() && rendered_indices.len() < 25,
            "expected only visible rows to render, got {}",
            rendered_indices.len()
        );
        assert!(
            rendered_indices.first().copied().unwrap_or(0) > 10,
            "scrolled list should skip leading rows, started at {:?}",
            rendered_indices.first()
        );
        for (index, actual_top) in virtualized_row_tops {
            let expected_top = baseline_row_tops
                .get(index)
                .copied()
                .expect("baseline row top");
            assert!(
                (actual_top - expected_top).abs() <= 1.0,
                "row {index} top {actual_top} != baseline {expected_top}"
            );
        }
        assert!(
            (virtualized_bottom - unvirtualized_bottom).abs() <= 1.0,
            "virtualized cursor {virtualized_bottom} != unvirtualized {unvirtualized_bottom}"
        );
    }
}
