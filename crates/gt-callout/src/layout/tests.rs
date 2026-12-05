use egui::Rect;
use rstest::rstest;

use super::*;

/// Whether two pixel measures are the same.
fn same_measure(left: f32, right: f32) -> bool {
    (left - right).abs() < 0.001
}

/// A square focus box of a side.
fn focus_box_of(side: f32) -> Rect {
    Rect::from_center_size(egui::pos2(0.0, 0.0), egui::vec2(side, side))
}

/// A focus box of a point target at a place.
fn point_focus(center: egui::Pos2) -> Rect {
    FocusTarget::Point(center).focus_box()
}

/// A badge with a label and a dismiss button.
fn badge_content() -> BadgeContent {
    BadgeContent {
        label_size: Some(egui::vec2(40.0, 12.0)),
        dismiss_button_size: egui::vec2(DISMISS_BUTTON_PX, DISMISS_BUTTON_PX),
    }
}

#[test]
fn a_point_target_gets_a_square_focus_box_centred_on_it() {
    let focus = point_focus(egui::pos2(100.0, 100.0));

    assert!(same_measure(focus.width(), MIN_FOCUS_BOX_PX));
    assert!(same_measure(focus.height(), MIN_FOCUS_BOX_PX));
    assert_eq!(focus.center(), egui::pos2(100.0, 100.0));
}

#[test]
fn a_range_target_gets_a_padded_box_around_its_bounds() {
    let bounds = Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(100.0, 50.0));

    let focus = FocusTarget::Bounds(bounds).focus_box();

    assert_eq!(focus.min, egui::pos2(6.0, 16.0));
    assert_eq!(focus.max, egui::pos2(114.0, 74.0));
}

#[test]
fn a_narrow_range_gets_a_box_that_is_no_sliver() {
    let bounds = Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(100.0, 2.0));

    let focus = FocusTarget::Bounds(bounds).focus_box();

    assert!(same_measure(focus.height(), MIN_FOCUS_BOX_PX));
    assert_eq!(focus.center().y, bounds.center().y);
    assert_eq!(focus.width(), 108.0);
}

#[test]
fn the_badge_sits_above_the_focus_box() {
    let focus = point_focus(egui::pos2(100.0, 100.0));
    let canvas = BadgeCanvas::new(Rect::from_min_size(
        egui::pos2(0.0, 0.0),
        egui::vec2(400.0, 400.0),
    ));

    let placement = place_badge(focus, badge_content(), canvas, &[]);

    assert_eq!(
        placement.rect.max.y,
        focus.min.y - BADGE_GAP_PX - BADGE_OUTER_BAND_PX
    );
    assert_eq!(placement.rect.center().x, focus.center().x);
}

#[test]
fn the_badge_moves_below_the_focus_box_when_there_is_no_room_above() {
    let focus = point_focus(egui::pos2(100.0, 100.0));
    let canvas = BadgeCanvas::new(Rect::from_min_size(
        egui::pos2(0.0, 80.0),
        egui::vec2(400.0, 320.0),
    ));

    let placement = place_badge(focus, badge_content(), canvas, &[]);

    assert_eq!(
        placement.rect.min.y,
        focus.max.y + BADGE_GAP_PX + BADGE_OUTER_BAND_PX
    );
}

#[test]
fn the_badge_avoids_the_area_that_is_taken() {
    let focus = point_focus(egui::pos2(100.0, 100.0));
    let canvas = BadgeCanvas::new(Rect::from_min_size(
        egui::pos2(0.0, 0.0),
        egui::vec2(400.0, 400.0),
    ));
    let taken = Rect::from_min_size(egui::pos2(60.0, 60.0), egui::vec2(80.0, 40.0));

    let placement = place_badge(focus, badge_content(), canvas, &[taken]);

    assert!(!placement.rect.intersects(taken));
}

#[test]
fn the_badge_and_the_bands_outside_its_plate_stay_inside_the_canvas() {
    let focus = point_focus(egui::pos2(10.0, 10.0));
    let canvas = BadgeCanvas::new(Rect::from_min_size(
        egui::pos2(0.0, 0.0),
        egui::vec2(400.0, 400.0),
    ));

    let placement = place_badge(focus, badge_content(), canvas, &[]);

    assert!(
        canvas
            .rect()
            .contains_rect(placement.plate_with_its_bands())
    );
}

#[rstest]
#[case::labelled_badge(true)]
#[case::badge_without_a_label(false)]
fn the_dismiss_button_sits_in_the_top_left_corner_of_a_badge(#[case] labelled: bool) {
    let focus = point_focus(egui::pos2(100.0, 100.0));
    let canvas = BadgeCanvas::new(Rect::from_min_size(
        egui::pos2(0.0, 0.0),
        egui::vec2(400.0, 400.0),
    ));
    let label_height = 12.0;
    let content = BadgeContent {
        label_size: labelled.then_some(egui::vec2(40.0, label_height)),
        dismiss_button_size: egui::vec2(DISMISS_BUTTON_PX, DISMISS_BUTTON_PX),
    };

    let placement = place_badge(focus, content, canvas, &[]);

    assert_eq!(
        placement.dismiss_button.min.x,
        placement.rect.min.x + BADGE_PADDING_PX
    );
    assert_eq!(
        placement.dismiss_button.min.y,
        placement.rect.min.y + BADGE_PADDING_PX
    );
    if labelled {
        let label_position = placement.label_position(label_height);
        assert_eq!(
            label_position.x,
            placement.dismiss_button.max.x + BADGE_LABEL_GAP_PX
        );
        let label_centre = label_position.y + label_height / 2.0;
        let button_centre = placement.dismiss_button.center().y;
        assert!(same_measure(
            label_centre - button_centre,
            BADGE_CORNER_ROW_PX + (label_height - DISMISS_BUTTON_PX) / 2.0
        ));
    } else {
        assert_eq!(
            placement.rect,
            placement.dismiss_button.expand(BADGE_PADDING_PX)
        );
    }
}

#[test]
fn the_dismiss_button_of_a_badge_the_canvas_clamped_stays_on_its_plate() {
    let focus = point_focus(egui::pos2(100.0, 100.0));
    let canvas = BadgeCanvas::new(Rect::from_min_size(
        egui::pos2(0.0, 0.0),
        egui::vec2(30.0, 30.0),
    ));

    let placement = place_badge(focus, badge_content(), canvas, &[]);

    assert!(placement.rect.contains_rect(placement.dismiss_button));
    assert!(canvas.rect().contains_rect(placement.dismiss_button));
}

#[test]
fn the_badge_of_a_callout_without_a_label_is_a_chip_around_its_button() {
    let focus = point_focus(egui::pos2(100.0, 100.0));
    let canvas = BadgeCanvas::new(Rect::from_min_size(
        egui::pos2(0.0, 0.0),
        egui::vec2(400.0, 400.0),
    ));
    let content = BadgeContent {
        label_size: None,
        dismiss_button_size: egui::vec2(DISMISS_BUTTON_PX, DISMISS_BUTTON_PX),
    };

    let placement = place_badge(focus, content, canvas, &[]);

    assert_eq!(placement.rect.width(), 26.0);
    assert_eq!(placement.rect.height(), 26.0);
}

#[test]
fn the_ping_contracts_onto_the_focus_box() {
    let start = motion_after(0.0, focus_box_of(MIN_FOCUS_BOX_PX), false);
    let middle = motion_after(
        PING_DURATION_SECS / 2.0,
        focus_box_of(MIN_FOCUS_BOX_PX),
        false,
    );

    let CalloutMotion::Contracting {
        size: start_size,
        alpha: start_alpha,
    } = start
    else {
        panic!("the ping starts contracting");
    };
    let CalloutMotion::Contracting {
        size: middle_size,
        alpha: middle_alpha,
    } = middle
    else {
        panic!("the ping contracts");
    };
    assert!(same_measure(start_size, PING_MIN_PX));
    assert_eq!(start_alpha, 0.0);
    assert!(middle_size < start_size && middle_size > MIN_FOCUS_BOX_PX);
    assert!(middle_alpha > 0.9);
}

#[rstest]
#[case::at_the_largest_start(PING_MAX_PX)]
#[case::above_the_largest_start(PING_MAX_PX * 2.0)]
fn the_ping_of_a_focus_box_at_least_as_large_as_the_largest_start_fades_over_the_box(
    #[case] side: f32,
) {
    let focus = focus_box_of(side);

    let CalloutMotion::Fading { size, alpha } = motion_after(0.0, focus, false) else {
        panic!("the ping of a large focus box fades over it");
    };
    let CalloutMotion::Fading {
        alpha: later_alpha, ..
    } = motion_after(PING_DURATION_SECS / 2.0, focus, false)
    else {
        panic!("the ping of a large focus box fades over it");
    };

    assert!(same_measure(size, side));
    assert!(alpha > 0.0);
    assert!(later_alpha < alpha);
}

#[rstest]
#[case::at_the_start_of_the_pulse(0.0, 1.0)]
#[case::in_the_middle_of_the_pulse(2.0, 0.8)]
fn the_focus_box_pulses_after_the_ping(#[case] into: f32, #[case] alpha: f32) {
    let motion = motion_after(
        PING_DURATION_SECS + into,
        focus_box_of(MIN_FOCUS_BOX_PX),
        false,
    );

    let CalloutMotion::Throbbing { alpha: actual } = motion else {
        panic!("the focus box pulses");
    };
    assert!((actual - alpha).abs() < 0.01);
}

#[test]
fn the_callout_rests_after_the_pulse() {
    let motion = motion_after(
        PING_DURATION_SECS + THROB_DURATION_SECS,
        focus_box_of(MIN_FOCUS_BOX_PX),
        false,
    );

    assert_eq!(motion, CalloutMotion::Settled);
}

#[test]
fn a_callout_with_the_motion_reduced_never_moves() {
    let motion = motion_after(0.0, focus_box_of(MIN_FOCUS_BOX_PX), true);

    assert_eq!(motion, CalloutMotion::Settled);
}
