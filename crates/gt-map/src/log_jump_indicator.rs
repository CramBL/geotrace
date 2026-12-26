use std::time::Duration;

use egui::{Pos2, Stroke};
use gt_types::MercPoint;

use crate::transform::MercTransform;

#[derive(Debug, Default)]
pub(crate) struct LogJumpIndicator {
    phase: IndicatorPhase,
}

impl LogJumpIndicator {
    pub(crate) fn request(&mut self, merc: MercPoint) {
        self.phase = IndicatorPhase::Pending { merc };
    }

    pub(crate) fn cancel_pending(&mut self) {
        if matches!(self.phase, IndicatorPhase::Pending { .. }) {
            self.phase = IndicatorPhase::Idle;
        }
    }

    pub(crate) fn draw(&mut self, ui: &egui::Ui, transform: &MercTransform, frame: IndicatorFrame) {
        let Some((merc, sample)) = self.tick(frame) else {
            return;
        };
        ui.ctx().request_repaint_after(sample.repaint_after);
        let center = transform.to_screen(merc);
        let visible_margin = sample.visual.radius_px + RING_OUTER_STROKE_PX * 0.5;
        if !frame.map_rect.expand(visible_margin).contains(center) {
            return;
        }
        let painter = ui
            .painter()
            .with_clip_rect(ui.clip_rect().intersect(frame.map_rect));
        sample.visual.paint(&painter, center);
    }

    fn tick(&mut self, frame: IndicatorFrame) -> Option<(MercPoint, IndicatorSample)> {
        let (merc, elapsed) = match self.phase {
            IndicatorPhase::Idle => return None,
            IndicatorPhase::Pending { .. } if frame.view_moving => return None,
            IndicatorPhase::Pending { merc } => {
                self.phase = IndicatorPhase::Active {
                    merc,
                    start_time: frame.now,
                };
                (merc, 0.0)
            }
            IndicatorPhase::Active { merc, start_time } => {
                (merc, (frame.now - start_time).max(0.0) as f32)
            }
        };
        let Some(sample) = IndicatorSample::at(elapsed, frame.reduce_motion) else {
            self.phase = IndicatorPhase::Idle;
            return None;
        };
        Some((merc, sample))
    }
}

#[derive(Clone, Copy)]
pub(crate) struct IndicatorFrame {
    pub(crate) map_rect: egui::Rect,
    pub(crate) now: f64,
    pub(crate) reduce_motion: bool,
    pub(crate) view_moving: bool,
}

#[derive(Debug, Default)]
enum IndicatorPhase {
    Active {
        merc: MercPoint,
        start_time: f64,
    },
    #[default]
    Idle,
    Pending {
        merc: MercPoint,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct IndicatorVisual {
    radius_px: f32,
    ring_alpha: f32,
    pinpoint_alpha: f32,
}

impl IndicatorVisual {
    // Use the bright gold highlight inside the dark tile casing on both themes.
    // Map tiles can be light or dark regardless of app visuals.
    fn paint(self, painter: &egui::Painter, center: Pos2) {
        let ring_alpha = gt_ui_theme::unit_to_u8(self.ring_alpha);
        if ring_alpha > 0 {
            let outer = gt_ui_theme::with_alpha(gt_ui_theme::LOG_HEXAGON_OUTLINE, ring_alpha);
            let inner = gt_ui_theme::with_alpha(gt_ui_theme::LOG_LIVE_FILTER.dark(), ring_alpha);
            painter.circle_stroke(
                center,
                self.radius_px,
                Stroke::new(RING_OUTER_STROKE_PX, outer),
            );
            painter.circle_stroke(
                center,
                self.radius_px,
                Stroke::new(RING_INNER_STROKE_PX, inner),
            );
        }

        let pinpoint_alpha = gt_ui_theme::unit_to_u8(self.pinpoint_alpha);
        if pinpoint_alpha > 0 {
            let outline = gt_ui_theme::with_alpha(gt_ui_theme::LOG_HEXAGON_OUTLINE, pinpoint_alpha);
            let fill = gt_ui_theme::with_alpha(gt_ui_theme::LOG_LIVE_FILTER.dark(), pinpoint_alpha);
            painter.circle(
                center,
                PINPOINT_RADIUS_PX,
                fill,
                Stroke::new(PINPOINT_OUTLINE_PX, outline),
            );
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct IndicatorSample {
    visual: IndicatorVisual,
    repaint_after: Duration,
}

impl IndicatorSample {
    fn at(elapsed_secs: f32, reduce_motion: bool) -> Option<Self> {
        if !elapsed_secs.is_finite() {
            return None;
        }
        if reduce_motion {
            if elapsed_secs >= REDUCED_MOTION_DURATION_SEC {
                return None;
            }
            let remaining = (REDUCED_MOTION_DURATION_SEC - elapsed_secs).max(0.0);
            return Some(Self {
                visual: IndicatorVisual {
                    radius_px: SETTLED_RADIUS_PX,
                    ring_alpha: 1.0,
                    pinpoint_alpha: 1.0,
                },
                repaint_after: Duration::from_secs_f32(remaining),
            });
        }
        if elapsed_secs >= TOTAL_DURATION_SEC {
            return None;
        }
        let visual = if elapsed_secs < CONTRACT_DURATION_SEC {
            let progress = (elapsed_secs / CONTRACT_DURATION_SEC).clamp(0.0, 1.0);
            let remaining = 1.0 - progress;
            let eased = 1.0 - remaining * remaining * remaining;
            IndicatorVisual {
                radius_px: START_RADIUS_PX + (SETTLED_RADIUS_PX - START_RADIUS_PX) * eased,
                ring_alpha: CONTRACT_START_ALPHA + (1.0 - CONTRACT_START_ALPHA) * eased,
                pinpoint_alpha: 1.0,
            }
        } else {
            let progress =
                ((elapsed_secs - CONTRACT_DURATION_SEC) / FADE_DURATION_SEC).clamp(0.0, 1.0);
            let alpha = 1.0 - progress * progress;
            IndicatorVisual {
                radius_px: SETTLED_RADIUS_PX,
                ring_alpha: alpha,
                pinpoint_alpha: alpha,
            }
        };
        Some(Self {
            visual,
            repaint_after: ANIMATION_FRAME_INTERVAL,
        })
    }
}

const ANIMATION_FRAME_INTERVAL: Duration = Duration::from_millis(16);

const CONTRACT_DURATION_SEC: f32 = 0.45;
const FADE_DURATION_SEC: f32 = 0.60;
const TOTAL_DURATION_SEC: f32 = CONTRACT_DURATION_SEC + FADE_DURATION_SEC;
const REDUCED_MOTION_DURATION_SEC: f32 = 0.80;

const START_RADIUS_PX: f32 = 44.0;
const SETTLED_RADIUS_PX: f32 = 11.0;
const CONTRACT_START_ALPHA: f32 = 0.85;

const RING_OUTER_STROKE_PX: f32 = 5.0;
const RING_INNER_STROKE_PX: f32 = 2.5;
const PINPOINT_RADIUS_PX: f32 = 3.5;
const PINPOINT_OUTLINE_PX: f32 = 1.5;

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use egui::{Color32, Event, Modifiers, MouseWheelSource, MouseWheelUnit, TouchPhase};
    use gt_types::{FileIdx, FixRef, Latitude, Longitude, PointIdx, TrackIdx, TrackRef, mercator};
    use gt_ui_types::{CalloutBadge, CalloutLifetime, CalloutTarget, DisplayCategory};

    use super::*;
    use crate::test_util::{self, CENTRE_FIX, MapScene, PaintedCircle, RenderedMap};

    const STEP_SEC: f64 = 0.05;

    fn step_until_camera_settles(map: &mut RenderedMap) -> bool {
        for _ in 0..30 {
            map.step_by(STEP_SEC);
            if !map.map().expect("rendered map").is_camera_transitioning() {
                return true;
            }
        }
        false
    }

    fn indicator_inner_rings(map: &RenderedMap) -> Vec<PaintedCircle> {
        let gold = gt_ui_theme::LOG_LIVE_FILTER.dark().to_srgba_unmultiplied();
        map.painted_circles()
            .into_iter()
            .filter(|circle| {
                circle.fill == Color32::TRANSPARENT
                    && (circle.stroke_width - RING_INNER_STROKE_PX).abs() < 0.01
                    && circle.stroke_color.to_srgba_unmultiplied()[..3] == gold[..3]
            })
            .collect()
    }

    fn single_indicator_ring(map: &RenderedMap) -> PaintedCircle {
        let rings = indicator_inner_rings(map);
        assert_eq!(rings.len(), 1);
        rings[0]
    }

    fn indicator_pinpoints(map: &RenderedMap) -> Vec<PaintedCircle> {
        let gold = gt_ui_theme::LOG_LIVE_FILTER.dark().to_srgba_unmultiplied();
        map.painted_circles()
            .into_iter()
            .filter(|circle| {
                (circle.radius - PINPOINT_RADIUS_PX).abs() < 0.01
                    && circle.fill.to_srgba_unmultiplied()[..3] == gold[..3]
                    && (circle.stroke_width - PINPOINT_OUTLINE_PX).abs() < 0.01
            })
            .collect()
    }

    #[test]
    fn map_draws_indicator_after_camera_transition_then_contracts_fades_and_expires() {
        let files = test_util::a_walking_recording();
        let mut map = MapScene::of(files).centred_on_fix(CENTRE_FIX).render();
        map.release_camera_overrides();
        map.enable_motion();

        map.draw_state().log_jump_request = Some((Latitude::new(48.8566), Longitude::new(2.3522)));
        map.step_by(STEP_SEC);
        assert!(map.map().expect("rendered map").is_camera_transitioning());
        assert!(
            indicator_inner_rings(&map).is_empty(),
            "the map draws no indicator while the camera moves"
        );

        assert!(step_until_camera_settles(&mut map));
        let start = single_indicator_ring(&map);
        assert_eq!(indicator_pinpoints(&map).len(), 1);
        assert!((start.radius - START_RADIUS_PX).abs() < 0.01);
        assert!((start.center - test_util::viewport_center()).length() < 1.0);
        assert!(map.repaint_delay() <= ANIMATION_FRAME_INTERVAL);

        map.step_by(0.20);
        let mid = single_indicator_ring(&map);
        assert!(
            mid.radius < START_RADIUS_PX && mid.radius > SETTLED_RADIUS_PX,
            "ring contracts from {START_RADIUS_PX} to {SETTLED_RADIUS_PX}, got {}",
            mid.radius
        );

        map.step_by(0.55);
        let faded = single_indicator_ring(&map);
        assert!((faded.radius - SETTLED_RADIUS_PX).abs() < 0.01);
        let fade_alpha = faded.stroke_color.to_srgba_unmultiplied()[3];
        assert!(
            fade_alpha > 0 && fade_alpha < 255,
            "ring fades after settling, got alpha {fade_alpha}"
        );

        map.step_by(0.40);
        assert!(indicator_inner_rings(&map).is_empty());
        assert!(indicator_pinpoints(&map).is_empty());
        assert_eq!(map.repaint_delay(), Duration::MAX);
    }

    #[test]
    fn indicator_starts_immediately_when_camera_is_already_at_target() {
        let files = test_util::a_walking_recording();
        let (lat, lon) = test_util::fix_position(&files, CENTRE_FIX);
        let mut map = MapScene::of(files).centred_on_fix(CENTRE_FIX).render();
        map.release_camera_overrides();
        map.enable_motion();

        map.draw_state().log_jump_request = Some((Latitude::new(lat), Longitude::new(lon)));
        map.step_by(STEP_SEC);

        assert!(!map.map().expect("rendered map").is_camera_transitioning());
        let rings = indicator_inner_rings(&map);
        assert_eq!(rings.len(), 1);
        assert!((rings[0].radius - START_RADIUS_PX).abs() < 0.01);
        assert!((rings[0].center - test_util::viewport_center()).length() < 1.0);
    }

    #[test]
    fn aborting_camera_transition_clears_pending_indicator() {
        let files = test_util::a_walking_recording();
        let mut map = MapScene::of(files).centred_on_fix(CENTRE_FIX).render();
        map.release_camera_overrides();
        map.enable_motion();

        map.draw_state().log_jump_request = Some((Latitude::new(48.8566), Longitude::new(2.3522)));
        map.step_by(STEP_SEC);
        assert!(map.map().expect("rendered map").is_camera_transitioning());
        assert!(indicator_inner_rings(&map).is_empty());

        let center = test_util::viewport_center();
        let now = map.harness.inner.ctx.input(|input| input.time);
        {
            let input = map.harness.inner.input_mut();
            input.time = Some(now + STEP_SEC);
            input.events.push(Event::PointerMoved(center));
            input.events.push(Event::MouseWheel {
                unit: MouseWheelUnit::Line,
                source: MouseWheelSource::Wheel,
                delta: egui::vec2(0.0, 1.0),
                phase: TouchPhase::Move,
                modifiers: Modifiers::NONE,
            });
        }
        map.render_one_more_frame();
        map.harness.inner.input_mut().time = None;

        assert!(!map.map().expect("rendered map").is_camera_transitioning());
        assert!(matches!(
            map.map().expect("rendered map").log_jump_indicator.phase,
            IndicatorPhase::Idle
        ));
        assert!(indicator_inner_rings(&map).is_empty());
        map.step_by(STEP_SEC);
        assert!(matches!(
            map.map().expect("rendered map").log_jump_indicator.phase,
            IndicatorPhase::Idle
        ));
        assert!(indicator_inner_rings(&map).is_empty());
    }

    #[test]
    fn repeated_log_jump_replaces_running_indicator_and_restarts() {
        let files = test_util::a_walking_recording();
        let (lat, lon) = test_util::fix_position(&files, CENTRE_FIX);
        let mut map = MapScene::of(files).centred_on_fix(CENTRE_FIX).render();
        map.release_camera_overrides();
        map.enable_motion();

        map.draw_state().log_jump_request = Some((Latitude::new(lat), Longitude::new(lon)));
        map.step_by(STEP_SEC);
        map.step_by(0.50);
        let settled = indicator_inner_rings(&map);
        assert_eq!(settled.len(), 1);
        assert!((settled[0].radius - SETTLED_RADIUS_PX).abs() < 0.01);

        map.draw_state().log_jump_request = Some((Latitude::new(lat), Longitude::new(lon)));
        map.step_by(STEP_SEC);
        let restarted = indicator_inner_rings(&map);
        assert_eq!(restarted.len(), 1);
        assert!((restarted[0].radius - START_RADIUS_PX).abs() < 0.01);
    }

    #[test]
    fn new_log_jump_while_pending_replaces_target_position() {
        let files = test_util::a_walking_recording();
        let mut map = MapScene::of(files).centred_on_fix(CENTRE_FIX).render();
        map.release_camera_overrides();
        map.enable_motion();

        map.draw_state().log_jump_request = Some((Latitude::new(48.8566), Longitude::new(2.3522)));
        map.step_by(STEP_SEC);
        assert!(map.map().expect("rendered map").is_camera_transitioning());
        assert!(indicator_inner_rings(&map).is_empty());

        let target = (Latitude::new(40.7128), Longitude::new(-74.0060));
        map.draw_state().log_jump_request = Some(target);
        map.step_by(STEP_SEC);
        assert!(map.map().expect("rendered map").is_camera_transitioning());
        assert!(indicator_inner_rings(&map).is_empty());

        assert!(step_until_camera_settles(&mut map));
        let bounds = map
            .map()
            .expect("rendered map")
            .viewport_geo_bounds()
            .expect("viewport bounds");
        assert!((bounds.lat_min..=bounds.lat_max).contains(&target.0.as_degrees()));
        assert!((bounds.lon_min..=bounds.lon_max).contains(&target.1.as_degrees()));
        let ring = single_indicator_ring(&map);
        assert!((ring.radius - START_RADIUS_PX).abs() < 0.01);
        assert!((ring.center - test_util::viewport_center()).length() < 1.0);
    }

    #[test]
    fn active_indicator_tracks_geographic_position_across_pan_and_zoom() {
        let files = test_util::a_walking_recording();
        let (lat, lon) = test_util::fix_position(&files, CENTRE_FIX);
        let merc = mercator::normalize(Latitude::new(lat), Longitude::new(lon));
        let mut map = MapScene::of(files).centred_on_fix(CENTRE_FIX).render();
        map.release_camera_overrides();
        map.enable_motion();

        map.draw_state().log_jump_request = Some((Latitude::new(lat), Longitude::new(lon)));
        map.step_by(STEP_SEC);
        let initial_center = single_indicator_ring(&map).center;
        assert!((initial_center - test_util::viewport_center()).length() < 1.0);

        let from = test_util::viewport_center();
        let to = from + egui::vec2(40.0, 0.0);
        map.harness.inner.hover_at(from);
        map.step_by(STEP_SEC);
        map.harness.inner.drag_at(from);
        map.step_by(STEP_SEC);
        map.harness.inner.hover_at(to);
        map.step_by(STEP_SEC);
        map.harness.inner.drop_at(to);
        map.step_by(STEP_SEC);

        let panned = single_indicator_ring(&map);
        let viewport_rect = egui::Rect::from_min_size(Pos2::ZERO, test_util::VIEWPORT);
        let nav_map = map.map().expect("rendered map");
        let expected_after_pan = nav_map
            .map_transform(
                viewport_rect,
                nav_map
                    .map_memory
                    .detached()
                    .expect("detached center after pan"),
            )
            .to_screen(merc);
        assert!(panned.center.x > initial_center.x + 20.0);
        assert!(
            (panned.center - expected_after_pan).length() < 0.5,
            "indicator projected to {:?}, expected {expected_after_pan:?}",
            panned.center
        );

        let before_zoom = map.map().expect("rendered map").map_memory.zoom();
        map.map_mut()
            .expect("rendered map")
            .map_memory
            .set_zoom(before_zoom + 1.0)
            .expect("zoom in");
        map.step_by(STEP_SEC);

        let zoomed = single_indicator_ring(&map);
        let nav_map = map.map().expect("rendered map");
        let expected_after_zoom = nav_map
            .map_transform(
                viewport_rect,
                nav_map
                    .map_memory
                    .detached()
                    .expect("detached center after zoom"),
            )
            .to_screen(merc);
        assert!(
            (zoomed.center - panned.center).length() > 10.0,
            "zoom shifted the off-center target on screen"
        );
        assert!(
            (zoomed.center - expected_after_zoom).length() < 0.5,
            "indicator projected to {:?}, expected {expected_after_zoom:?}",
            zoomed.center
        );
    }

    #[test]
    fn map_draws_static_indicator_under_reduced_motion_and_expires() {
        let files = test_util::a_walking_recording();
        let mut map = MapScene::of(files)
            .centred_on_fix(CENTRE_FIX)
            .without_motion()
            .render();
        map.release_camera_overrides();

        map.draw_state().log_jump_request = Some((Latitude::new(48.8566), Longitude::new(2.3522)));
        map.step_by(STEP_SEC);

        assert!(!map.map().expect("rendered map").is_camera_transitioning());
        let first = indicator_inner_rings(&map);
        assert_eq!(first.len(), 1);
        assert!((first[0].radius - SETTLED_RADIUS_PX).abs() < 0.01);
        assert_eq!(first[0].stroke_color.to_srgba_unmultiplied()[3], 255);
        assert!(map.repaint_delay() > ANIMATION_FRAME_INTERVAL);

        map.step_by(0.40);
        let midway = indicator_inner_rings(&map);
        assert_eq!(midway.len(), 1);
        assert!((midway[0].radius - SETTLED_RADIUS_PX).abs() < 0.01);
        assert_eq!(midway[0].stroke_color.to_srgba_unmultiplied()[3], 255);

        map.step_by(0.45);
        assert!(indicator_inner_rings(&map).is_empty());
        assert!(indicator_pinpoints(&map).is_empty());
        assert_eq!(map.repaint_delay(), Duration::MAX);
    }

    #[test]
    fn map_skips_indicator_for_center_request_draws_without_log_matches_and_preserves_callouts() {
        let files = test_util::a_walking_recording();
        let (lat, lon) = test_util::fix_position(&files, CENTRE_FIX);
        let target_fix = FixRef::new(
            TrackRef::new(FileIdx::new(0), TrackIdx::new(0)),
            PointIdx::new(CENTRE_FIX),
        );
        let mut map = MapScene::of(files)
            .centred_on_fix(CENTRE_FIX)
            .draw_state(move |state| {
                state
                    .display_mask
                    .set_visible(DisplayCategory::LogMatches, false);
                state.callouts.add(
                    CalloutTarget::MapPoint(target_fix),
                    CalloutBadge::DismissOnly,
                    CalloutLifetime::Persistent,
                );
            })
            .render();
        map.release_camera_overrides();
        map.enable_motion();

        map.draw_state().center_request = Some((lat, lon));
        map.step_by(STEP_SEC);
        map.draw_state().center_request = None;
        assert!(
            indicator_inner_rings(&map).is_empty(),
            "the map draws no log-jump indicator for a plain center_request"
        );

        map.draw_state().log_jump_request = Some((Latitude::new(lat), Longitude::new(lon)));
        map.step_by(STEP_SEC);
        assert_eq!(indicator_inner_rings(&map).len(), 1);
        assert_eq!(
            map.map()
                .expect("rendered map")
                .callout_dismiss_rects()
                .len(),
            1
        );
    }
}
