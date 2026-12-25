use std::mem;

use gt_types::{Latitude, Longitude, MercPoint, mercator};
use walkers::{MapMemory, Position};

use crate::MAX_MAP_ZOOM;
use crate::transform::MapScale;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CameraPose {
    pub(crate) center: Position,
    pub(crate) zoom: f64,
}

impl CameraPose {
    pub(crate) fn from_memory(memory: &MapMemory, fallback_center: Position) -> Self {
        Self {
            center: memory.detached().unwrap_or(fallback_center),
            zoom: memory.zoom(),
        }
    }

    pub(crate) fn apply(self, memory: &mut MapMemory) {
        let clamped_lat = Latitude::new(self.center.y())
            .clamped_to_the_mercator_limit()
            .as_degrees();
        let wrapped_lon = mercator::wrap_longitude_degrees(self.center.x());
        memory.center_at(walkers::lat_lon(clamped_lat, wrapped_lon));
        memory
            .set_zoom(self.zoom.clamp(MIN_MAP_ZOOM, MAX_MAP_ZOOM))
            .ok();
    }

    pub(crate) fn to_map_memory(self) -> MapMemory {
        let mut memory = MapMemory::default();
        self.apply(&mut memory);
        memory
    }

    fn merc_point(self) -> MercPoint {
        mercator::normalize(
            Latitude::new(self.center.y()),
            Longitude::new(mercator::wrap_longitude_degrees(self.center.x())),
        )
    }

    fn merc_delta_to(self, target: Self) -> (f64, f64) {
        let start = self.merc_point();
        let end = target.merc_point();
        let dx = (end.x - start.x + 0.5).rem_euclid(1.0) - 0.5;
        let dy = end.y - start.y;
        (dx, dy)
    }

    fn approx_eq(self, other: Self) -> bool {
        let (dx, dy) = self.merc_delta_to(other);
        dx.hypot(dy) <= POSITION_EPSILON_MERC && (self.zoom - other.zoom).abs() <= ZOOM_EPSILON
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TransitionRequest {
    pub(crate) start: CameraPose,
    pub(crate) target: CameraPose,
    pub(crate) viewport: egui::Rect,
    pub(crate) now: f64,
    pub(crate) reduce_motion: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TickOutcome {
    Idle,
    Running,
    Settled,
}

#[derive(Debug, Default)]
pub(crate) struct CameraTransitionState {
    active: Option<ActiveTransition>,
    settled: bool,
}

impl CameraTransitionState {
    pub(crate) fn abort(&mut self) {
        self.active = None;
        self.settled = false;
    }

    pub(crate) fn snap(&mut self, memory: &mut MapMemory, target: CameraPose, mark_settled: bool) {
        self.active = None;
        target.apply(memory);
        self.settled = mark_settled;
    }

    pub(crate) fn start_or_snap(
        &mut self,
        memory: &mut MapMemory,
        TransitionRequest {
            start,
            target,
            viewport,
            now,
            reduce_motion,
        }: TransitionRequest,
    ) {
        if reduce_motion || !viewport.is_finite() || !viewport.is_positive() {
            self.snap(memory, target, true);
            return;
        }
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.target.approx_eq(target))
        {
            return;
        }
        if start.approx_eq(target) {
            self.snap(memory, target, true);
            return;
        }
        self.settled = false;
        self.active = Some(ActiveTransition::new(start, target, viewport, now));
    }

    pub(crate) fn tick(
        &mut self,
        now: f64,
        reduce_motion: bool,
        memory: &mut MapMemory,
    ) -> TickOutcome {
        let Some(active) = self.active else {
            return TickOutcome::Idle;
        };
        let elapsed = (now - active.start_time).max(0.0);
        if reduce_motion || elapsed >= active.duration {
            self.active = None;
            active.target.apply(memory);
            self.settled = true;
            return TickOutcome::Settled;
        }
        let progress = (elapsed / active.duration).clamp(0.0, 1.0);
        active.sample(progress).apply(memory);
        TickOutcome::Running
    }

    pub(crate) fn take_settled(&mut self) -> bool {
        mem::take(&mut self.settled)
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active.is_some()
    }

    pub(crate) fn target_pose(&self) -> Option<CameraPose> {
        self.active.map(|active| active.target)
    }
}

#[derive(Clone, Copy, Debug)]
struct FlyToGeometry {
    w0: f64,
    w1: f64,
    distance: f64,
    viewport_span_px: f64,
}

#[derive(Clone, Copy, Debug)]
struct FlyToParams {
    w0: f64,
    r0: f64,
    total_path: f64,
    viewport_span_px: f64,
}

impl FlyToParams {
    fn compute(
        FlyToGeometry {
            w0,
            w1,
            distance,
            viewport_span_px,
        }: FlyToGeometry,
    ) -> Option<Self> {
        let rho2 = FLY_TO_RHO * FLY_TO_RHO;
        let rho4 = rho2 * rho2;
        let w_diff = w1 * w1 - w0 * w0;
        let u_term = rho4 * distance * distance;
        let b0 = (w_diff + u_term) / (2.0 * w0 * rho2 * distance);
        let b1 = (w_diff - u_term) / (2.0 * w1 * rho2 * distance);
        let r0 = (-b0).asinh();
        let r1 = (-b1).asinh();
        let total_path = (r1 - r0) / FLY_TO_RHO;
        (total_path.is_finite() && total_path > 0.0).then_some(Self {
            w0,
            r0,
            total_path,
            viewport_span_px,
        })
    }
}

#[derive(Clone, Copy, Debug)]
enum TransitionCurve {
    FlyTo(FlyToParams),
    PanZoom,
}

#[derive(Clone, Copy, Debug)]
struct ActiveTransition {
    start_merc: MercPoint,
    start_zoom: f64,
    delta_x: f64,
    delta_y: f64,
    distance: f64,
    target: CameraPose,
    start_time: f64,
    duration: f64,
    curve: TransitionCurve,
}

impl ActiveTransition {
    fn new(start: CameraPose, target: CameraPose, viewport: egui::Rect, now: f64) -> Self {
        let start_merc = start.merc_point();
        let (delta_x, delta_y) = start.merc_delta_to(target);
        let distance = delta_x.hypot(delta_y);
        let viewport_span_px = f64::from(viewport.width())
            .min(f64::from(viewport.height()))
            .max(1.0);
        let w0 = viewport_span_px / MapScale::from_zoom(start.zoom).px_per_merc();
        let w1 = viewport_span_px / MapScale::from_zoom(target.zoom).px_per_merc();
        let viewports_away = distance / w0.max(w1);

        let curve = if viewports_away > FLY_TO_THRESHOLD_VIEWPORTS {
            FlyToParams::compute(FlyToGeometry {
                w0,
                w1,
                distance,
                viewport_span_px,
            })
            .map_or(TransitionCurve::PanZoom, TransitionCurve::FlyTo)
        } else {
            TransitionCurve::PanZoom
        };
        let duration = match curve {
            TransitionCurve::FlyTo(params) => (params.total_path / FLY_TO_PATH_PER_SEC)
                .clamp(FLY_TO_MIN_DURATION_SEC, FLY_TO_MAX_DURATION_SEC),
            TransitionCurve::PanZoom => {
                let effort =
                    viewports_away + (target.zoom - start.zoom).abs() * PAN_ZOOM_DELTA_WEIGHT;
                (PAN_ZOOM_MIN_DURATION_SEC + effort * PAN_ZOOM_EFFORT_SEC)
                    .clamp(PAN_ZOOM_MIN_DURATION_SEC, PAN_ZOOM_MAX_DURATION_SEC)
            }
        };

        Self {
            start_merc,
            start_zoom: start.zoom,
            delta_x,
            delta_y,
            distance,
            target,
            start_time: now,
            duration,
            curve,
        }
    }

    fn sample(self, t: f64) -> CameraPose {
        if t >= 1.0 {
            return self.target;
        }
        let eased = ease_in_out_cubic(t);
        let (path_fraction, zoom) = match self.curve {
            TransitionCurve::PanZoom => (
                eased,
                self.start_zoom + (self.target.zoom - self.start_zoom) * eased,
            ),
            TransitionCurve::FlyTo(params) => {
                // Hyperbolic zoom-out-pan-zoom-in trajectory in Mercator scale space.
                let s = eased * params.total_path;
                let rho_s_plus_r0 = FLY_TO_RHO * s + params.r0;
                let w = params.w0 * params.r0.cosh() / rho_s_plus_r0.cosh();
                let rho2 = FLY_TO_RHO * FLY_TO_RHO;
                let u = (params.w0 / rho2)
                    * (params.r0.cosh() * rho_s_plus_r0.tanh() - params.r0.sinh());
                let fraction = (u / self.distance).clamp(0.0, 1.0);
                let zoom = MapScale::zoom_for_world_px(params.viewport_span_px / w)
                    .clamp(MIN_MAP_ZOOM, MAX_MAP_ZOOM);
                (fraction, zoom)
            }
        };
        let merc = MercPoint {
            x: self.start_merc.x + self.delta_x * path_fraction,
            y: self.start_merc.y + self.delta_y * path_fraction,
        };
        let (lat, lon) = mercator::denormalize(merc);
        let clamped_lat = Latitude::new(lat)
            .clamped_to_the_mercator_limit()
            .as_degrees();
        CameraPose {
            center: walkers::lat_lon(clamped_lat, lon),
            zoom,
        }
    }
}

fn ease_in_out_cubic(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

const MIN_MAP_ZOOM: f64 = 0.0;

const POSITION_EPSILON_MERC: f64 = 1e-9;
const ZOOM_EPSILON: f64 = 1e-6;

const FLY_TO_THRESHOLD_VIEWPORTS: f64 = 1.75;
const FLY_TO_RHO: f64 = 1.42;
const FLY_TO_PATH_PER_SEC: f64 = 8.0;
const FLY_TO_MIN_DURATION_SEC: f64 = 0.50;
const FLY_TO_MAX_DURATION_SEC: f64 = 0.80;

const PAN_ZOOM_MIN_DURATION_SEC: f64 = 0.30;
const PAN_ZOOM_MAX_DURATION_SEC: f64 = 0.60;
const PAN_ZOOM_DELTA_WEIGHT: f64 = 0.25;
const PAN_ZOOM_EFFORT_SEC: f64 = 0.15;

#[cfg(test)]
mod tests {
    use egui::{Event, Modifiers, MouseWheelSource, MouseWheelUnit, TouchPhase};
    use gt_types::LoadedFile;
    use gt_types::fixtures::{self, FixKind};
    use jiff::SignedDuration;
    use rstest::rstest;

    use super::*;
    use crate::PresentationCamera;
    use crate::test_util::{self, MapScene, RenderedMap};

    const VIEWPORT: egui::Rect =
        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(800.0, 600.0));
    const ANIMATION_STEP_SEC: f64 = 0.05;

    fn recording_at(positions: &[(f64, f64)]) -> LoadedFile {
        let points = positions
            .iter()
            .enumerate()
            .map(|(index, &(lat, lon))| {
                fixtures::nav_point(
                    test_util::epoch() + SignedDuration::from_secs(index as i64),
                    Latitude::new(lat),
                    Longitude::new(lon),
                    FixKind::Measured,
                )
            })
            .collect();
        gt_test_utils::loaded_file_with_tracks(vec![gt_test_utils::loaded_track_with_points(
            points,
        )])
    }

    fn enable_motion(map: &RenderedMap) {
        map.harness
            .inner
            .ctx
            .all_styles_mut(|style| style.animation_time = 0.2);
    }

    fn step_by(map: &mut RenderedMap, dt_sec: f64) {
        let now = map.harness.inner.ctx.input(|input| input.time);
        map.harness.inner.input_mut().time = Some(now + dt_sec);
        map.render_one_more_frame();
        map.harness.inner.input_mut().time = None;
    }

    fn step_until_settled(map: &mut RenderedMap) -> bool {
        for _ in 0..30 {
            step_by(map, ANIMATION_STEP_SEC);
            if map.map_mut().expect("rendered map").take_camera_settled() {
                return true;
            }
        }
        false
    }

    #[rstest]
    #[case::eastbound(178.0, -178.0)]
    #[case::westbound(-178.0, 178.0)]
    fn shortest_arc_crosses_the_antimeridian(#[case] start_lon: f64, #[case] end_lon: f64) {
        let start = CameraPose {
            center: walkers::lat_lon(0.0, start_lon),
            zoom: 10.0,
        };
        let end = CameraPose {
            center: walkers::lat_lon(0.0, end_lon),
            zoom: 10.0,
        };
        let transition = ActiveTransition::new(start, end, VIEWPORT, 0.0);
        let mid = transition.sample(0.5);
        assert!(
            mid.center.x().abs() > 179.5,
            "expected midpoint near ±180°, got {}",
            mid.center.x()
        );
    }

    #[test]
    fn mercator_interpolation_differs_from_linear_latitude_interpolation() {
        let start = CameraPose {
            center: walkers::lat_lon(0.0, 0.0),
            zoom: 4.0,
        };
        let target = CameraPose {
            center: walkers::lat_lon(80.0, 0.0),
            zoom: 4.0,
        };
        let transition = ActiveTransition::new(start, target, VIEWPORT, 0.0);
        let mid = transition.sample(0.5);
        let expected_y = (start.merc_point().y + target.merc_point().y) * 0.5;
        let (expected_lat, _) = mercator::denormalize(MercPoint {
            x: 0.5,
            y: expected_y,
        });
        assert!((mid.center.y() - expected_lat).abs() < 1e-6);
        assert!(mid.center.y() > 50.0);
    }

    #[test]
    fn nearby_transition_uses_pan_zoom_without_mid_flight_zoom_dip() {
        let start = CameraPose {
            center: walkers::lat_lon(55.676, 12.565),
            zoom: 14.0,
        };
        let target = CameraPose {
            center: walkers::lat_lon(55.678, 12.570),
            zoom: 15.0,
        };
        let transition = ActiveTransition::new(start, target, VIEWPORT, 0.0);
        assert!(matches!(transition.curve, TransitionCurve::PanZoom));
        assert!(
            (PAN_ZOOM_MIN_DURATION_SEC..=PAN_ZOOM_MAX_DURATION_SEC).contains(&transition.duration)
        );
        let mid = transition.sample(0.5);
        assert!(
            (mid.zoom - 14.5).abs() < 1e-6,
            "expected midpoint zoom 14.5, got {}",
            mid.zoom
        );
    }

    #[test]
    fn distant_high_zoom_transition_uses_fly_to_and_dips_zoom_mid_flight() {
        let start = CameraPose {
            center: walkers::lat_lon(55.676, 12.565),
            zoom: 15.0,
        };
        let target = CameraPose {
            center: walkers::lat_lon(48.8566, 2.3522),
            zoom: 15.0,
        };
        let transition = ActiveTransition::new(start, target, VIEWPORT, 0.0);
        assert!(matches!(transition.curve, TransitionCurve::FlyTo(_)));
        assert!((FLY_TO_MIN_DURATION_SEC..=FLY_TO_MAX_DURATION_SEC).contains(&transition.duration));
        let mid = transition.sample(0.5);
        assert!(
            mid.zoom < start.zoom - 3.0 && mid.zoom < target.zoom - 3.0,
            "expected mid-flight zoom dip below 12.0, got {}",
            mid.zoom
        );
        assert_eq!(transition.sample(1.0), target);
    }

    #[test]
    fn reduce_motion_snaps_immediately_and_marks_settled() {
        let mut memory = MapMemory::default();
        let start = CameraPose {
            center: walkers::lat_lon(55.676, 12.565),
            zoom: 14.0,
        };
        let target = CameraPose {
            center: walkers::lat_lon(48.8566, 2.3522),
            zoom: 12.0,
        };
        start.apply(&mut memory);
        let mut state = CameraTransitionState::default();
        state.start_or_snap(
            &mut memory,
            TransitionRequest {
                start,
                target,
                viewport: VIEWPORT,
                now: 10.0,
                reduce_motion: true,
            },
        );
        assert!(!state.is_active());
        assert!(state.take_settled());
        assert!(!state.take_settled());
        assert!((memory.zoom() - target.zoom).abs() < 1e-9);
        let center = memory.detached().expect("snapped center");
        assert!((center.y() - target.center.y()).abs() < 1e-9);
        assert!((center.x() - target.center.x()).abs() < 1e-9);
    }

    #[test]
    fn initial_load_snaps_and_subsequent_load_animates_with_target_bounds_and_settled_signal() {
        let mut rendered = MapScene::of(Vec::new()).render_one_frame();
        enable_motion(&rendered);

        let copenhagen = recording_at(&[(55.67, 12.55), (55.69, 12.59)]);
        rendered.add_file(copenhagen);
        step_by(&mut rendered, ANIMATION_STEP_SEC);
        let map = rendered.map_mut().expect("rendered map");
        assert!(!map.is_camera_transitioning());
        assert!(!map.take_camera_settled());
        let initial_bounds = map.viewport_geo_bounds().expect("initial bounds");

        let paris = recording_at(&[(48.85, 2.34), (48.87, 2.36)]);
        rendered.add_file(paris);
        step_by(&mut rendered, ANIMATION_STEP_SEC);
        let map = rendered.map_mut().expect("rendered map");
        assert!(map.is_camera_transitioning());
        assert!(!map.take_camera_settled());
        let mid_flight_bounds = map.viewport_geo_bounds().expect("mid-flight target bounds");
        assert!(mid_flight_bounds.lat_min < initial_bounds.lat_min);
        assert!((mid_flight_bounds.lat_min..=mid_flight_bounds.lat_max).contains(&48.86));
        assert!((mid_flight_bounds.lat_min..=mid_flight_bounds.lat_max).contains(&55.68));

        assert!(step_until_settled(&mut rendered));
        let map = rendered.map_mut().expect("rendered map");
        assert!(!map.is_camera_transitioning());
        assert!(!map.take_camera_settled());

        let settled_bounds = map.viewport_geo_bounds().expect("settled bounds");
        let deltas = [
            (settled_bounds.lat_min - mid_flight_bounds.lat_min).abs(),
            (settled_bounds.lat_max - mid_flight_bounds.lat_max).abs(),
            (settled_bounds.lon_min - mid_flight_bounds.lon_min).abs(),
            (settled_bounds.lon_max - mid_flight_bounds.lon_max).abs(),
        ];
        assert!(deltas.into_iter().all(|delta| delta < 1e-6));
    }

    #[test]
    fn user_scroll_aborts_active_transition_without_marking_settled() {
        let mut rendered =
            MapScene::of(vec![recording_at(&[(55.67, 12.55), (55.69, 12.59)])]).render_one_frame();
        enable_motion(&rendered);

        rendered.overlays().presentation_camera = Some(PresentationCamera::Center {
            latitude: Latitude::new(48.8566),
            longitude: Longitude::new(2.3522),
        });
        step_by(&mut rendered, ANIMATION_STEP_SEC);
        rendered.overlays().presentation_camera = None;
        step_by(&mut rendered, 0.20);
        assert!(
            rendered
                .map()
                .expect("rendered map")
                .is_camera_transitioning()
        );

        let center = test_util::viewport_center();
        let now = rendered.harness.inner.ctx.input(|input| input.time);
        {
            let input = rendered.harness.inner.input_mut();
            input.time = Some(now + ANIMATION_STEP_SEC);
            input.events.push(Event::PointerMoved(center));
            input.events.push(Event::MouseWheel {
                unit: MouseWheelUnit::Line,
                source: MouseWheelSource::Wheel,
                delta: egui::vec2(0.0, 1.0),
                phase: TouchPhase::Move,
                modifiers: Modifiers::NONE,
            });
        }
        rendered.render_one_more_frame();
        rendered.harness.inner.input_mut().time = None;

        let map = rendered.map_mut().expect("rendered map");
        assert!(!map.is_camera_transitioning());
        assert!(!map.take_camera_settled());
        let aborted_center = map.map_memory.detached().expect("aborted center");
        assert!(
            (aborted_center.y() - 48.8566).abs() > 0.5,
            "camera stopped mid-flight at lat {}",
            aborted_center.y()
        );
    }

    #[test]
    fn fit_notice_is_recorded_once_per_animated_transition() {
        let mut rendered =
            MapScene::of(vec![recording_at(&[(55.67, 12.55), (55.69, 12.59)])]).render_one_frame();
        enable_motion(&rendered);
        assert!(
            rendered
                .map_mut()
                .expect("rendered map")
                .take_fit_notice()
                .is_none()
        );

        rendered.add_file(recording_at(&[(87.0, 12.55), (88.0, 12.59)]));
        step_by(&mut rendered, ANIMATION_STEP_SEC);
        let map = rendered.map_mut().expect("rendered map");
        assert!(map.is_camera_transitioning());
        assert!(map.take_fit_notice().is_some());

        step_by(&mut rendered, ANIMATION_STEP_SEC);
        assert!(
            rendered
                .map_mut()
                .expect("rendered map")
                .take_fit_notice()
                .is_none()
        );
    }
}
