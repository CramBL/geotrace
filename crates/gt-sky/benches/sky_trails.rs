//! Throughput of sky trail scrub lookups, display counts, and 60 Hz plot frames.

use std::hint;

use criterion::{Criterion, Throughput};
use egui::{FullOutput, Pos2, RawInput, Shape};
use gt_bench_util::{WorkloadAxis, benchmark_case_name, benchmark_entry_point};
use gt_sky::{SkyTrails, SkyTrailsPlot, TrailMembershipFilter, TrailRunCache};
use gt_types::fixtures;
use gt_types::satellites::{
    Constellation, Prn, SatSample, Satellite, Satellites, Slip, SlipCause, SlipEvent, Snr,
};
use gt_types::{
    GeneratedMarker, GeneratedMarkerKind, GpsTime, Latitude, Longitude, NavPoint,
    TimePositionVelocity, mercator,
};
use jiff::SignedDuration;

#[derive(Clone, Copy)]
enum EpochCount {
    Epochs20000,
    Epochs5000,
}

impl EpochCount {
    const fn count(self) -> usize {
        match self {
            Self::Epochs5000 => 5_000,
            Self::Epochs20000 => 20_000,
        }
    }
}

impl WorkloadAxis for EpochCount {
    const VARIANTS: &'static [Self] = &[Self::Epochs5000, Self::Epochs20000];

    fn case_label(self) -> &'static str {
        match self {
            Self::Epochs5000 => "5000",
            Self::Epochs20000 => "20000",
        }
    }
}

#[derive(Clone, Copy)]
enum LookupOffset {
    BetweenEpochs,
    ExactEpoch,
}

impl LookupOffset {
    fn query_time(self, trails: &SkyTrails) -> GpsTime {
        let index = trails.epochs().len() * 3 / 4;
        let base = trails.epochs().get(index).map_or_else(
            || GpsTime::from_utc(fixtures::utc_instant(2026, 1, 1, 12, 0)),
            |epoch| epoch.time,
        );
        match self {
            Self::ExactEpoch => base,
            Self::BetweenEpochs => GpsTime::from_utc(base.utc() + SignedDuration::from_millis(500)),
        }
    }
}

impl WorkloadAxis for LookupOffset {
    const VARIANTS: &'static [Self] = &[Self::ExactEpoch, Self::BetweenEpochs];

    fn case_label(self) -> &'static str {
        match self {
            Self::ExactEpoch => "exact_epoch",
            Self::BetweenEpochs => "between_epochs",
        }
    }
}

#[derive(Clone, Copy)]
enum PlotFrameMode {
    ColdResize,
    WarmScrub,
}

impl WorkloadAxis for PlotFrameMode {
    const VARIANTS: &'static [Self] = &[Self::WarmScrub, Self::ColdResize];

    fn case_label(self) -> &'static str {
        match self {
            Self::WarmScrub => "warm_scrub",
            Self::ColdResize => "cold_resize",
        }
    }
}

struct PlotBenchState {
    egui_ctx: egui::Context,
    run_cache: TrailRunCache,
    step: usize,
}

impl PlotBenchState {
    fn new() -> Self {
        let egui_ctx = egui::Context::default();
        gt_ui_theme::install_app_style(&egui_ctx);
        Self {
            egui_ctx,
            run_cache: TrailRunCache::new(),
            step: 0,
        }
    }

    fn run_frame(&mut self, trails: &SkyTrails, mode: PlotFrameMode) -> FullOutput {
        let step = self.step;
        self.step = self.step.wrapping_add(1);
        let diameter = match mode {
            PlotFrameMode::WarmScrub => PLOT_DIAMETER_PX,
            PlotFrameMode::ColdResize => {
                if step.is_multiple_of(2) {
                    PLOT_DIAMETER_PX
                } else {
                    PLOT_DIAMETER_PX + RESIZE_DELTA_PX
                }
            }
        };
        let origin_shift = match mode {
            PlotFrameMode::WarmScrub => (step % 4) as f32 * 3.0,
            PlotFrameMode::ColdResize => 0.0,
        };
        let scrub = trails.time_range().map(|range| {
            let span_ms = range.end.signed_duration_since(range.start).as_millis() as i64;
            let offset_ms = if span_ms > 0 {
                ((step as i64) * SCRUB_STEP_MS) % span_ms
            } else {
                0
            };
            GpsTime::from_utc(range.start.utc() + SignedDuration::from_millis(offset_ms))
        });

        let raw_input = RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                Pos2::ZERO,
                egui::vec2(SCREEN_SIZE_PX, SCREEN_SIZE_PX),
            )),
            ..RawInput::default()
        };
        let mut output = self.egui_ctx.run_ui(raw_input, |ui| {
            ui.add_space(origin_shift);
            SkyTrailsPlot::new(trails, diameter)
                .scrub(scrub)
                .with_elevation_mask_deg(ELEVATION_MASK_DEG)
                .cached_ui(ui, &mut self.run_cache);
        });
        output.textures_delta.clear();
        output
    }
}

fn build_trails(epoch_count: usize) -> SkyTrails {
    let start = fixtures::utc_instant(2026, 1, 1, 12, 0);
    let lat = Latitude::new(55.0);
    let lon = Longitude::new(12.0);
    let mut points = Vec::with_capacity(epoch_count);
    let denom = epoch_count.saturating_sub(1).max(1) as f32;

    for epoch in 0..epoch_count {
        let time = GpsTime::from_utc(start + SignedDuration::from_secs(epoch as i64));
        let progress = epoch as f32 / denom;
        let mut satellites = Vec::with_capacity(SATELLITE_COUNT);
        let mut sat_index = 0usize;

        for &(constellation, count) in CONSTELLATION_COUNTS {
            for prn in 1..=count {
                let dropout = sat_index.is_multiple_of(DROPOUT_SAT_STRIDE)
                    && (epoch % DROPOUT_PERIOD_EPOCHS)
                        >= DROPOUT_PERIOD_EPOCHS - DROPOUT_LEN_EPOCHS;
                if !dropout {
                    let phase = sat_index as f32 * 9.0;
                    let azimuth = (phase + progress * 150.0) % 360.0;
                    let elevation =
                        12.0 + 68.0 * ((phase * 0.7 + progress * 180.0).to_radians().sin()).abs();
                    let in_fix = if sat_index.is_multiple_of(NEVER_IN_FIX_STRIDE) {
                        false
                    } else if sat_index.is_multiple_of(INTERMITTENT_FIX_STRIDE) {
                        (epoch / INTERMITTENT_BLOCK_EPOCHS).is_multiple_of(2)
                    } else {
                        true
                    };
                    let snr = 34.0 + (sat_index % 12) as f32;
                    satellites.push(Satellite::new(
                        constellation,
                        prn,
                        Some(elevation),
                        Some(azimuth),
                        Some(snr),
                        in_fix,
                    ));
                }
                sat_index += 1;
            }
        }

        let tpv = TimePositionVelocity::builder()
            .time(time)
            .lat(lat)
            .lon(lon)
            .build();
        points.push(NavPoint::new(
            tpv,
            Some(Satellites::new(Some(time), None, satellites)),
        ));
    }

    let mut track = gt_test_utils::loaded_track_with_points(points);
    let slips: Vec<Slip> = (0..SLIP_COUNT)
        .map(|i| {
            let &(constellation, count) = CONSTELLATION_COUNTS
                .get(i % CONSTELLATION_COUNTS.len())
                .unwrap_or(&(Constellation::Gps, 12));
            let prn = (i as u32 % count) + 1;
            Slip {
                constellation,
                prn: Prn::new(prn),
                cause: if i.is_multiple_of(2) {
                    SlipCause::LostLock
                } else {
                    SlipCause::SnrDrop
                },
                from: SatSample {
                    elevation: Some(25.0 + (i % 5) as f32 * 10.0),
                    azimuth: Some((i as f32 * 37.0) % 360.0),
                    snr: Some(Snr::new(36.0)),
                },
                to: None,
            }
        })
        .collect();
    track.generated_markers.push(GeneratedMarker {
        time: start + SignedDuration::from_secs(epoch_count as i64 / 2),
        kind: GeneratedMarkerKind::Slip(SlipEvent { slips }),
        lat,
        lon,
        merc: mercator::normalize(lat, lon),
    });

    let trails = gt_sky::extract_trails(&track);
    assert_eq!(trails.trails().len(), SATELLITE_COUNT);
    assert_eq!(trails.epochs().len(), epoch_count);
    assert_eq!(trails.slips().len(), SLIP_COUNT);
    trails
}

fn bench_sky_trails(criterion: &mut Criterion) {
    let fixtures: Vec<(EpochCount, SkyTrails)> = EpochCount::VARIANTS
        .iter()
        .map(|&epochs| (epochs, build_trails(epochs.count())))
        .collect();

    bench_display_counts(criterion, &fixtures);
    bench_marker_at(criterion, &fixtures);
    bench_plot_frames(criterion, &fixtures);
}

fn bench_display_counts(criterion: &mut Criterion, fixtures: &[(EpochCount, SkyTrails)]) {
    let mut group = criterion.benchmark_group("sky_trails_display_counts");
    let filter = TrailMembershipFilter {
        show_not_in_fix: true,
        in_fix_only: false,
    };

    for (epochs, trails) in fixtures {
        for &offset in LookupOffset::VARIANTS {
            let query_time = offset.query_time(trails);
            let case = benchmark_case_name!("display_counts_at", *epochs, offset);
            let counts = trails.display_counts_at(query_time, filter);
            let total_shown: usize = counts.iter().map(|count| count.shown).sum();
            assert_eq!(counts.len(), CONSTELLATION_COUNTS.len(), "{case}");
            assert!(total_shown >= SATELLITE_COUNT / 2, "{case}");

            group.throughput(Throughput::Elements(trails.trails().len() as u64));
            group.bench_function(&case, |bencher| {
                bencher.iter(|| {
                    trails.display_counts_at(hint::black_box(query_time), hint::black_box(filter))
                });
            });
        }
    }

    group.finish();
}

fn bench_marker_at(criterion: &mut Criterion, fixtures: &[(EpochCount, SkyTrails)]) {
    let mut group = criterion.benchmark_group("sky_trails_marker_at");

    for (epochs, trails) in fixtures {
        for &offset in LookupOffset::VARIANTS {
            let query_time = offset.query_time(trails);
            let case = benchmark_case_name!("marker_at", *epochs, offset);
            let found = trails
                .trails()
                .iter()
                .filter_map(|trail| trail.marker_at(query_time))
                .count();
            assert!(found >= SATELLITE_COUNT / 2, "{case}");

            group.throughput(Throughput::Elements(trails.trails().len() as u64));
            group.bench_function(&case, |bencher| {
                bencher.iter(|| {
                    let query = hint::black_box(query_time);
                    let mut hits = 0usize;
                    for trail in trails.trails() {
                        if trail.marker_at(query).is_some() {
                            hits += 1;
                        }
                    }
                    hint::black_box(hits)
                });
            });
        }
    }

    group.finish();
}

fn bench_plot_frames(criterion: &mut Criterion, fixtures: &[(EpochCount, SkyTrails)]) {
    let mut group = criterion.benchmark_group("sky_trails_plot_frame");
    group.sample_size(10);

    for (epochs, trails) in fixtures {
        for &mode in PlotFrameMode::VARIANTS {
            let case = benchmark_case_name!("plot_ui", *epochs, mode);
            let mut state = PlotBenchState::new();
            let first = state.run_frame(trails, mode);
            assert!(!first.shapes.is_empty(), "{case} rendered shapes");
            let path_count = first
                .shapes
                .iter()
                .filter(|clipped| matches!(clipped.shape, Shape::Path(_)))
                .count();
            assert!(path_count >= SATELLITE_COUNT, "{case} rendered trail paths");

            let sample_count: usize = trails
                .trails()
                .iter()
                .map(|trail| trail.samples().len())
                .sum();
            group.throughput(Throughput::Elements(sample_count as u64));
            group.bench_function(&case, |bencher| {
                bencher.iter_with_large_drop(|| state.run_frame(trails, mode));
            });
        }
    }

    group.finish();
}

const CONSTELLATION_COUNTS: &[(Constellation, u32)] = &[
    (Constellation::Gps, 12),
    (Constellation::Galileo, 10),
    (Constellation::Glonass, 10),
    (Constellation::Beidou, 8),
];
const SATELLITE_COUNT: usize = 40;
const SLIP_COUNT: usize = 20;
const DROPOUT_SAT_STRIDE: usize = 5;
const DROPOUT_PERIOD_EPOCHS: usize = 200;
const DROPOUT_LEN_EPOCHS: usize = 10;
const NEVER_IN_FIX_STRIDE: usize = 10;
const INTERMITTENT_FIX_STRIDE: usize = 4;
const INTERMITTENT_BLOCK_EPOCHS: usize = 120;
const PLOT_DIAMETER_PX: f32 = 420.0;
const RESIZE_DELTA_PX: f32 = 2.0;
const SCREEN_SIZE_PX: f32 = 480.0;
const SCRUB_STEP_MS: i64 = 250;
const ELEVATION_MASK_DEG: f32 = 10.0;

benchmark_entry_point!(bench_sky_trails);
