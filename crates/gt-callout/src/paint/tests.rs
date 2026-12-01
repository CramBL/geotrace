use egui::{Color32, FontId, RawInput};

use super::*;

/// The label of a badge, laid out with the fonts of a context of its own.
fn badge_label(label: Option<&str>) -> BadgeLabel {
    let ctx = egui::Context::default();
    let mut laid_out = BadgeLabel::default();
    let mut output = ctx.run_ui(RawInput::default(), |ui| {
        laid_out = BadgeLabel::new(
            ui.painter(),
            label,
            FontId::proportional(BADGE_FONT_PX),
            Color32::WHITE,
        );
    });
    output.textures_delta.clear();
    laid_out
}

#[test]
fn a_label_that_fits_the_badge_is_shown_whole() {
    let label = badge_label(Some("Fix 12"));

    assert!(!label.is_shortened());
    assert_eq!(label.whole.as_deref(), Some("Fix 12"));
    assert!(label.size().is_some());
}

#[test]
fn a_long_label_is_shortened_and_the_whole_one_is_kept_for_the_tooltip() {
    let whole = "a label that is far too long to fit on the badge of a callout";

    let label = badge_label(Some(whole));

    assert!(label.is_shortened());
    assert_eq!(label.whole.as_deref(), Some(whole));
    assert!(label.size().unwrap().x <= MAX_BADGE_LABEL_PX);
}

#[test]
fn a_callout_without_a_label_has_no_text_on_its_badge() {
    let label = badge_label(None);

    assert!(label.shown.is_none());
    assert!(label.whole.is_none());
}
