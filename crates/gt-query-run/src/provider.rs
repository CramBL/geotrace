use std::ops::{ControlFlow, Range};
use std::sync::Arc;

use gt_analysis::loss_of_lock::{self, SECS_PER_MIN, SlipRatePerPoint};
use gt_analysis::satellite_utilization::{self, UtilPerPoint};
use gt_filter::{GlobalFilter, TimeWindow};
use gt_query::{
    ChannelSamples, ChannelTimeline, MetricProvider, Params, QueryMetric, TimeSpan, Unit,
};
use gt_types::satellites::Constellation;
use gt_types::time_types::SysTime;
use gt_types::{Channel, NavPoint, SatelliteQueryScope, SystemBootDelta};
use gt_ui_types::{GeomagneticPoint, TecPoint};
use jiff::Timestamp;
use uom::si::angle::degree;
use uom::si::velocity::meter_per_second;

use crate::MICROS_PER_SEC;

/// The per-track series a run reads ready-made: the snap run's errors and
/// the two archives' per-fix values.
#[derive(Default, Clone)]
pub(crate) struct CapturedTrackValues {
    pub(crate) snap_error: Option<Arc<Vec<Option<f64>>>>,
    pub(crate) jamming: Option<Arc<Vec<Option<f64>>>>,
    pub(crate) geomagnetic: Option<Arc<Vec<GeomagneticPoint>>>,
    pub(crate) tec: Option<Arc<Vec<TecPoint>>>,
}

/// Owned per-track inputs for [`TrackProvider`], computed once per run.
#[derive(Default)]
pub struct TrackQueryData {
    util: Option<UtilPerPoint>,
    slip: Option<SlipRatePerPoint>,
    /// Dense per-point snap error values from the track's latest completed
    /// snap run at spawn time, shared with the app's per-run cache. `None`
    /// for tracks without a run.
    snap_error: Option<Arc<Vec<Option<f64>>>>,
    /// Dense per-point interference percentages at spawn time.
    jamming: Option<Arc<Vec<Option<f64>>>>,
    /// Dense per-point geomagnetic index values at spawn time, one entry per
    /// fix carrying both indices.
    geomagnetic: Option<Arc<Vec<GeomagneticPoint>>>,
    /// Dense per-point TEC values at spawn time.
    tec: Option<Arc<Vec<TecPoint>>>,
    filtered_points: TimeFilteredPoints,
}

impl TrackQueryData {
    /// Derive the series `params` calls for, over the whole track.
    ///
    /// `filtered_points` is kept so results can shift evaluation indices back
    /// to absolute positions.
    pub(crate) fn derive(
        points: &[NavPoint],
        params: Params,
        uses_util: bool,
        uses_slip: bool,
        filtered_points: TimeFilteredPoints,
        captured: CapturedTrackValues,
    ) -> Self {
        // gt_query::check::require_params guarantees these parameters whenever
        // a `util_*` or `slip_*` metric is referenced - the default below is
        // for the Option unwrap only, never a real fallback.
        debug_assert!(
            !(uses_util || uses_slip) || params.mask_deg.is_some(),
            "checker must reject util/slip metrics without a mask"
        );
        debug_assert!(
            !uses_slip || (params.snr_drop_db_hz.is_some() && params.slip_window_s.is_some()),
            "checker must reject slip metrics without snr_drop and slip_window"
        );
        let mask_deg = params.mask_deg.unwrap_or_default() as f32;
        let util = uses_util.then(|| satellite_utilization::util_per_point(points, mask_deg));
        let slip = uses_slip.then(|| {
            loss_of_lock::slip_rate_per_point(
                points,
                mask_deg,
                params.snr_drop_db_hz.unwrap_or_default() as f32,
                (params.slip_window_s.unwrap_or_default() / SECS_PER_MIN) as f32,
            )
        });
        Self {
            jamming: captured.jamming,
            geomagnetic: captured.geomagnetic,
            tec: captured.tec,
            util,
            slip,
            snap_error: captured.snap_error,
            filtered_points,
        }
    }

    /// The points the run evaluated this track over.
    pub fn filtered_points(&self) -> &TimeFilteredPoints {
        &self.filtered_points
    }
}

pub(crate) struct PointResultValues<'a> {
    provider: TrackProvider<'a>,
    slice: SliceProvider<'a>,
    slice_start: usize,
}

impl<'a> PointResultValues<'a> {
    pub(crate) fn new(points: &'a [NavPoint], data: Option<&'a TrackQueryData>) -> Self {
        let provider = TrackProvider::new(points, &[], data);
        let filtered = data.map_or_else(
            || TimeFilteredPoints::whole_track(points.len()),
            |data| data.filtered_points().clone(),
        );
        Self {
            slice_start: filtered.start(),
            slice: SliceProvider::new(provider.clone(), filtered),
            provider,
        }
    }

    pub(crate) fn value(&self, metric: QueryMetric, point_index: usize) -> Option<f64> {
        if metric == QueryMetric::Accel {
            let relative = point_index.checked_sub(self.slice_start)?;
            return gt_query::derived_accel(&self.slice, relative);
        }
        self.provider.value(metric, point_index)
    }
}

/// Provider over one track's points plus the run's derived series, in the
/// evaluator's base units (m/s, degrees, seconds, 0-1 ratios, per second).
#[derive(Clone)]
pub struct TrackProvider<'a> {
    points: &'a [NavPoint],
    channels: Vec<PreparedChannel<'a>>,
    util: Option<&'a UtilPerPoint>,
    slip: Option<&'a SlipRatePerPoint>,
    /// Dense per-point snap error values (one slot per track point), from
    /// the track's latest completed snap run. `None` for tracks without a
    /// run - the metric then resolves no values and points are skipped.
    snap_error: Option<&'a [Option<f64>]>,
    /// Dense per-point interference percentages. `None` for tracks whose
    /// days are not archived.
    jamming: Option<&'a [Option<f64>]>,
    /// Dense per-point geomagnetic index values, missing under the same
    /// conditions as [`Self::jamming`].
    geomagnetic: Option<&'a [GeomagneticPoint]>,
    /// Dense per-point TEC values, missing under the same conditions as
    /// [`Self::jamming`].
    tec: Option<&'a [TecPoint]>,
}

impl<'a> TrackProvider<'a> {
    /// The provider both a run and the match tables read through - one code
    /// path, so tables always show the values the evaluator saw.
    pub fn new(
        points: &'a [NavPoint],
        channels: &'a [Channel],
        data: Option<&'a TrackQueryData>,
    ) -> Self {
        Self {
            points,
            channels: Vec::new(),
            util: data.and_then(|d| d.util.as_ref()),
            slip: data.and_then(|d| d.slip.as_ref()),
            snap_error: data.and_then(|d| d.snap_error.as_deref().map(Vec::as_slice)),
            jamming: data.and_then(|d| d.jamming.as_deref().map(Vec::as_slice)),
            geomagnetic: data.and_then(|d| d.geomagnetic.as_deref().map(Vec::as_slice)),
            tec: data.and_then(|d| d.tec.as_deref().map(Vec::as_slice)),
        }
        .with_channels(channels)
    }

    /// The same provider reading `channels` as well, replacing the ones it
    /// reads now. A caller that reads only metrics passes no channels and pays
    /// no ordering cost: determining how a channel is searched by time sorts
    /// the samples of one whose timestamps step backwards.
    #[must_use]
    pub fn with_channels(mut self, channels: &'a [Channel]) -> Self {
        self.channels = channels.iter().map(PreparedChannel::of).collect();
        self
    }

    /// The samples of `name` whose timestamp lands in the closed span
    /// `[t_lo, t_hi]`, each with its own timestamp in Unix seconds and its
    /// values in base units. [`MetricProvider::channel_span`] serves the same
    /// samples without their timestamps, which the evaluator does not read.
    pub(crate) fn channel_span_timeline(&self, name: &str, span: TimeSpan) -> ChannelTimeline {
        let (lo, hi) = span.bounds();
        self.resolve_channel(name)
            .map(|resolved| resolved.timeline_in_span(ClosedSpan { lo, hi }))
            .unwrap_or_default()
    }

    /// The samples of `name` whose own timestamp the filter's time window
    /// keeps, each with that timestamp in Unix seconds and its values in base
    /// units, in the order the file stored them.
    pub(crate) fn channel_timeline_inside_time_window(
        &self,
        name: &str,
        filter: &GlobalFilter,
    ) -> ChannelTimeline {
        self.resolve_channel(name)
            .map(|resolved| resolved.timeline_inside_time_window(filter))
            .unwrap_or_default()
    }

    /// When the receiver stamped the point at `index`, `None` past the last
    /// point of the track.
    fn point_time(&self, index: usize) -> Option<Timestamp> {
        Some(self.points.get(index)?.tpv.time().utc())
    }

    /// One index's value at `index`, as the service published it.
    fn geomagnetic_value(
        &self,
        index: usize,
        value: impl Fn(&GeomagneticPoint) -> Option<f64>,
    ) -> Option<f64> {
        self.geomagnetic
            .and_then(|points| points.get(index))
            .and_then(value)
    }

    fn util_value(
        &self,
        index: usize,
        series: impl Fn(&UtilPerPoint) -> &[Option<f64>],
    ) -> Option<f64> {
        let percent = self
            .util
            .and_then(|u| series(u).get(index).copied().flatten())?;
        // gt-analysis reports percent. The evaluator's ratio base is the 0-1
        // fraction, converted through the language's canonical % factor.
        Some(percent * Unit::PERCENT.to_base())
    }

    fn slip_value(
        &self,
        index: usize,
        series: impl Fn(&SlipRatePerPoint) -> &[Option<f64>],
    ) -> Option<f64> {
        let per_min = self
            .slip
            .and_then(|s| series(s).get(index).copied().flatten())?;
        // gt-analysis reports slips per minute. The evaluator's rate base is
        // per second, converted through the language's canonical factor.
        Some(per_min * Unit::PER_MIN.to_base())
    }

    fn resolve_channel(&self, name: &str) -> Option<&PreparedChannel<'a>> {
        self.channels
            .iter()
            .find(|prepared| prepared.channel.name == name)
    }
}

#[derive(Clone, Copy)]
struct ClosedSpan {
    lo: f64,
    hi: f64,
}

enum SpanPositions<'a> {
    Contiguous(Range<usize>),
    Indexed(&'a [SampleAtTime]),
}

impl SpanPositions<'_> {
    fn len(&self) -> usize {
        match self {
            Self::Contiguous(range) => range.len(),
            Self::Indexed(samples) => samples.len(),
        }
    }

    fn for_each(self, mut visit: impl FnMut(usize)) {
        match self {
            Self::Contiguous(range) => {
                for position in range {
                    visit(position);
                }
            }
            Self::Indexed(samples) => {
                for sample in samples {
                    visit(sample.position);
                }
            }
        }
    }
}

#[derive(Clone)]
struct PreparedChannel<'a> {
    channel: &'a Channel,
    /// Value columns per sample.
    columns: usize,
    /// Factor from the channel's stored unit to base units, or `None` when
    /// values are already in base units.
    scale: Option<f64>,
    sample_order: ChannelSampleOrder,
}

impl<'a> PreparedChannel<'a> {
    fn sorted_span_slice(
        samples: &[SampleAtTime],
        ClosedSpan { lo, hi }: ClosedSpan,
    ) -> &[SampleAtTime] {
        if lo > hi {
            return &[];
        }
        let start = samples.partition_point(|sample| sample.seconds < lo);
        let end = start
            + samples
                .get(start..)
                .unwrap_or_default()
                .partition_point(|sample| sample.seconds <= hi);
        samples.get(start..end).unwrap_or_default()
    }

    fn of(channel: &'a Channel) -> Self {
        let to_base = channel
            .unit
            .as_ref()
            .and_then(|unit| unit.as_recognized())
            .map_or(1.0, Unit::to_base);
        let scale = (to_base.to_bits() != 1.0_f64.to_bits()).then_some(to_base);
        Self {
            channel,
            columns: channel.component_count(),
            scale,
            sample_order: ChannelSampleOrder::of(channel),
        }
    }

    fn chronological_span_range(&self, ClosedSpan { lo, hi }: ClosedSpan) -> Range<usize> {
        if lo > hi {
            return 0..0;
        }
        let times = &self.channel.times;
        let start = times.partition_point(|time| unix_seconds(time) < lo);
        let end = start
            + times
                .get(start..)
                .unwrap_or_default()
                .partition_point(|time| unix_seconds(time) <= hi);
        start..end
    }

    fn positions_in_span(&self, span: ClosedSpan) -> SpanPositions<'_> {
        match &self.sample_order {
            ChannelSampleOrder::StoredOrderIsChronological => {
                SpanPositions::Contiguous(self.chronological_span_range(span))
            }
            ChannelSampleOrder::PositionsInTimeOrder(samples) => {
                SpanPositions::Indexed(Self::sorted_span_slice(samples, span))
            }
        }
    }

    fn visit_rows_in_span(
        &self,
        span: TimeSpan,
        mut visit: impl FnMut(&[f64]) -> ControlFlow<()>,
    ) -> bool {
        let (lo, hi) = span.bounds();
        let closed = ClosedSpan { lo, hi };
        let mut inline_row = [0.0_f64; STACK_SCALED_ROW_CAPACITY];
        let mut heap_row = (self.scale.is_some() && self.columns > STACK_SCALED_ROW_CAPACITY)
            .then(|| vec![0.0_f64; self.columns]);
        let mut visited = false;

        let mut visit_raw_row = |raw_row: &[f64]| -> ControlFlow<()> {
            visited = true;
            let Some(factor) = self.scale else {
                return visit(raw_row);
            };
            let dst = match heap_row.as_deref_mut() {
                Some(buf) => buf,
                None => inline_row.get_mut(..self.columns).unwrap_or_default(),
            };
            for (slot, &value) in dst.iter_mut().zip(raw_row) {
                *slot = value * factor;
            }
            visit(dst)
        };

        match &self.sample_order {
            ChannelSampleOrder::StoredOrderIsChronological => {
                let range = self.chronological_span_range(closed);
                let available_rows = self.channel.values.len() / self.columns;
                let end = range.end.min(available_rows);
                if range.start < end
                    && let Some(slice) = self
                        .channel
                        .values
                        .get(range.start * self.columns..end * self.columns)
                {
                    for raw_row in slice.chunks_exact(self.columns) {
                        if visit_raw_row(raw_row).is_break() {
                            break;
                        }
                    }
                }
            }
            ChannelSampleOrder::PositionsInTimeOrder(samples) => {
                for sample in Self::sorted_span_slice(samples, closed) {
                    let Some(raw_row) = self
                        .channel
                        .values
                        .get(sample.position * self.columns..(sample.position + 1) * self.columns)
                    else {
                        continue;
                    };
                    if visit_raw_row(raw_row).is_break() {
                        break;
                    }
                }
            }
        }
        visited
    }

    /// The samples of the span, row-major and in base units.
    fn samples_in_span(&self, span: ClosedSpan) -> ChannelSamples {
        let positions = self.positions_in_span(span);
        let mut values = Vec::with_capacity(positions.len().saturating_mul(self.columns));
        positions.for_each(|position| {
            values.extend(self.row_in_base_units(position));
        });
        ChannelSamples {
            values,
            columns: self.columns,
        }
    }

    /// The samples of the span, each with its own timestamp in Unix seconds.
    fn timeline_in_span(&self, span: ClosedSpan) -> ChannelTimeline {
        let positions = self.positions_in_span(span);
        let mut times = Vec::with_capacity(positions.len());
        let mut values = Vec::with_capacity(positions.len().saturating_mul(self.columns));
        positions.for_each(|position| {
            let Some(time) = self.channel.times.get(position) else {
                return;
            };
            times.push(unix_seconds(time));
            values.extend(self.row_in_base_units(position));
        });
        ChannelTimeline {
            times,
            values,
            columns: self.columns,
        }
    }

    /// The samples the filter's time window keeps, each with its own timestamp
    /// in Unix seconds, in the order the file stored them.
    fn timeline_inside_time_window(&self, filter: &GlobalFilter) -> ChannelTimeline {
        match filter.time_window() {
            TimeWindow::Empty => {
                return ChannelTimeline {
                    times: Vec::new(),
                    values: Vec::new(),
                    columns: self.columns,
                };
            }
            TimeWindow::All => {
                let sample_count = self.channel.times.len();
                let mut times = Vec::with_capacity(sample_count);
                let mut values = Vec::with_capacity(sample_count.saturating_mul(self.columns));
                for (position, time) in self.channel.times.iter().enumerate() {
                    times.push(unix_seconds(time));
                    values.extend(self.row_in_base_units(position));
                }
                return ChannelTimeline {
                    times,
                    values,
                    columns: self.columns,
                };
            }
            TimeWindow::From(_) | TimeWindow::Until(_) | TimeWindow::Between(_) => {}
        }
        let mut times = Vec::new();
        let mut values = Vec::new();
        for (position, time) in self.channel.times.iter().enumerate() {
            if !gt_filter::point_passes_time_filter(*time, filter) {
                continue;
            }
            times.push(unix_seconds(time));
            values.extend(self.row_in_base_units(position));
        }
        ChannelTimeline {
            times,
            values,
            columns: self.columns,
        }
    }

    /// Sample `position`'s columns, converted to base units. Empty for a
    /// position past the stored values. The values are row-major
    /// `[rows, columns]`, so row `r`'s columns are `r*columns .. (r+1)*columns`.
    fn row_in_base_units(&self, position: usize) -> impl Iterator<Item = f64> {
        let to_base = self.scale.unwrap_or(1.0);
        self.channel
            .values
            .get(position * self.columns..(position + 1) * self.columns)
            .unwrap_or_default()
            .iter()
            .map(move |value| value * to_base)
    }
}

/// A sample's timestamp as the evaluator's Unix seconds.
fn unix_seconds(time: &Timestamp) -> f64 {
    time.as_microsecond() as f64 / MICROS_PER_SEC
}

/// How a channel's samples are found by time.
#[derive(Clone)]
enum ChannelSampleOrder {
    /// The sample positions in timestamp order, for a channel whose stored
    /// timestamps step backwards somewhere. The channel itself keeps the order
    /// the file gave it.
    PositionsInTimeOrder(Vec<SampleAtTime>),
    /// The stored timestamps never decrease, so a binary search over them
    /// locates a time span.
    StoredOrderIsChronological,
}

impl ChannelSampleOrder {
    fn of(channel: &Channel) -> Self {
        if !channel.has_a_backward_time_step() {
            return Self::StoredOrderIsChronological;
        }
        log::debug!(
            "Sorting the sample positions of channel {:?} by timestamp: its stored timestamps step backwards",
            channel.name
        );
        let mut samples: Vec<SampleAtTime> = channel
            .times
            .iter()
            .enumerate()
            .map(|(position, time)| SampleAtTime {
                seconds: unix_seconds(time),
                position,
            })
            .collect();
        samples.sort_by(|a, b| a.seconds.total_cmp(&b.seconds));
        Self::PositionsInTimeOrder(samples)
    }
}

/// One sample's position within a channel, and its timestamp in Unix seconds.
#[derive(Clone)]
struct SampleAtTime {
    seconds: f64,
    position: usize,
}

impl MetricProvider for TrackProvider<'_> {
    fn len(&self) -> usize {
        self.points.len()
    }

    fn value(&self, metric: QueryMetric, index: usize) -> Option<f64> {
        let point = self.points.get(index)?;
        match metric {
            QueryMetric::Time => Some(point.tpv.time().as_secs_f64_with_subseconds()),
            QueryMetric::SysTime => point
                .tpv
                .sys_time()
                .map(SysTime::as_secs_f64_with_subseconds),
            QueryMetric::Lat | QueryMetric::Lon if point.has_unreported_position() => None,
            QueryMetric::Lat => Some(point.tpv.lat().as_written()),
            QueryMetric::Lon => Some(point.tpv.lon().as_written()),
            QueryMetric::InvalidCoordinates => Some(if point.has_unreported_position() {
                0.0
            } else {
                f64::from(point.tpv.invalid_coordinate_count())
            }),
            QueryMetric::Velocity => point.tpv.velocity().map(|v| v.get::<meter_per_second>()),
            QueryMetric::Heading => point.tpv.heading().map(|h| h.get::<degree>()),
            // Derived by the evaluator (`gt_query::derived_accel`), never
            // requested from providers.
            QueryMetric::Accel => None,
            QueryMetric::Eph => point.tpv.eph_m().map(f64::from),
            QueryMetric::Hdop => point.navigation.hdop,
            QueryMetric::Vdop => point.navigation.vdop,
            QueryMetric::Pdop => point.navigation.pdop,
            QueryMetric::SystemBootDelta => point
                .tpv
                .system_boot_delta()
                .map(SystemBootDelta::as_secs_f64),
            QueryMetric::ClockDelta => point
                .tpv
                .gps_system_clock_offset()
                .map(|offset| offset.as_secs_f64()),
            QueryMetric::SatsSeen => point
                .resolved_seen_count(SatelliteQueryScope::Global)
                .map(|count| f64::from(count.count)),
            QueryMetric::SatsFix => point
                .resolved_used_count(SatelliteQueryScope::Global)
                .map(|count| f64::from(count.count)),
            QueryMetric::GpsSeen => point
                .resolved_seen_count(SatelliteQueryScope::Constellation(Constellation::Gps))
                .map(|count| f64::from(count.count)),
            QueryMetric::GpsFix => point
                .resolved_used_count(SatelliteQueryScope::Constellation(Constellation::Gps))
                .map(|count| f64::from(count.count)),
            QueryMetric::GlonassSeen => point
                .resolved_seen_count(SatelliteQueryScope::Constellation(Constellation::Glonass))
                .map(|count| f64::from(count.count)),
            QueryMetric::GlonassFix => point
                .resolved_used_count(SatelliteQueryScope::Constellation(Constellation::Glonass))
                .map(|count| f64::from(count.count)),
            QueryMetric::GalileoSeen => point
                .resolved_seen_count(SatelliteQueryScope::Constellation(Constellation::Galileo))
                .map(|count| f64::from(count.count)),
            QueryMetric::GalileoFix => point
                .resolved_used_count(SatelliteQueryScope::Constellation(Constellation::Galileo))
                .map(|count| f64::from(count.count)),
            QueryMetric::BeidouSeen => point
                .resolved_seen_count(SatelliteQueryScope::Constellation(Constellation::Beidou))
                .map(|count| f64::from(count.count)),
            QueryMetric::BeidouFix => point
                .resolved_used_count(SatelliteQueryScope::Constellation(Constellation::Beidou))
                .map(|count| f64::from(count.count)),
            QueryMetric::NavicSeen => point
                .resolved_seen_count(SatelliteQueryScope::Constellation(Constellation::Navic))
                .map(|count| f64::from(count.count)),
            QueryMetric::NavicFix => point
                .resolved_used_count(SatelliteQueryScope::Constellation(Constellation::Navic))
                .map(|count| f64::from(count.count)),
            QueryMetric::QzssSeen => point
                .resolved_seen_count(SatelliteQueryScope::Constellation(Constellation::Qzss))
                .map(|count| f64::from(count.count)),
            QueryMetric::QzssFix => point
                .resolved_used_count(SatelliteQueryScope::Constellation(Constellation::Qzss))
                .map(|count| f64::from(count.count)),
            QueryMetric::UtilAll => self.util_value(index, |u| &u.all),
            QueryMetric::UtilGps => self.util_value(index, |u| &u.gps),
            QueryMetric::UtilGlonass => self.util_value(index, |u| &u.glonass),
            QueryMetric::UtilGalileo => self.util_value(index, |u| &u.galileo),
            QueryMetric::UtilBeidou => self.util_value(index, |u| &u.beidou),
            QueryMetric::UtilNavic => self.util_value(index, |u| &u.navic),
            QueryMetric::UtilQzss => self.util_value(index, |u| &u.qzss),
            QueryMetric::SlipAll => self.slip_value(index, |s| &s.all),
            QueryMetric::SlipGps => self.slip_value(index, |s| &s.gps),
            QueryMetric::SlipGlonass => self.slip_value(index, |s| &s.glonass),
            QueryMetric::SlipGalileo => self.slip_value(index, |s| &s.galileo),
            QueryMetric::SlipBeidou => self.slip_value(index, |s| &s.beidou),
            QueryMetric::SlipNavic => self.slip_value(index, |s| &s.navic),
            QueryMetric::SlipQzss => self.slip_value(index, |s| &s.qzss),
            QueryMetric::SnapError => self
                .snap_error
                .and_then(|values| values.get(index).copied().flatten()),
            QueryMetric::Jamming => self
                .jamming
                .and_then(|values| values.get(index).copied().flatten())
                // A percentage, converted to the 0-1 ratio base like the
                // `util_*` metrics.
                .map(|percent| percent * Unit::PERCENT.to_base()),
            QueryMetric::Hp30 => self.geomagnetic_value(index, |point| point.hp30),
            QueryMetric::Kp => self.geomagnetic_value(index, |point| point.kp),
            QueryMetric::Tec => self
                .tec
                .and_then(|points| points.get(index))
                .and_then(|point| point.tecu),
        }
    }

    /// A channel's samples whose timestamp lands in `[t_lo, t_hi]`, in timestamp
    /// order, as row-major rows (one column per component, one for a scalar
    /// channel), converted from the channel's stored unit to the evaluator's
    /// base units.
    ///
    /// A span between two fixes of one second selects the samples between those
    /// two fixes. `t_lo`/`t_hi` and a sample's own timestamp both carry the
    /// sub-second fraction.
    fn channel_span(&self, name: &str, t_lo: f64, t_hi: f64) -> ChannelSamples {
        self.resolve_channel(name)
            .map(|resolved| resolved.samples_in_span(ClosedSpan { lo: t_lo, hi: t_hi }))
            .unwrap_or_default()
    }

    fn visit_channel_span(
        &self,
        name: &str,
        span: TimeSpan,
        visit: impl FnMut(&[f64]) -> ControlFlow<()>,
    ) -> bool {
        self.resolve_channel(name)
            .is_some_and(|resolved| resolved.visit_rows_in_span(span, visit))
    }

    /// The whole sample timeline of `name` in base units, for a query whose
    /// source is that channel. Each sample keeps its own (sub-second) time: the
    /// channel is the timeline here.
    fn channel_timeline(&self, name: &str) -> ChannelTimeline {
        self.channel_timeline_inside_time_window(name, &GlobalFilter::default())
    }
}

/// The points of one track a query runs over: the smallest contiguous range of
/// track indices covering every point inside the global filter's time window,
/// and the filter, which rejects the points that range covers without the
/// window keeping them. The two differ only on a track whose timestamps step
/// backwards.
#[derive(Clone)]
pub struct TimeFilteredPoints {
    range: Range<usize>,
    filter: GlobalFilter,
}

impl TimeFilteredPoints {
    pub fn of(points: &[NavPoint], filter: &GlobalFilter) -> Self {
        Self {
            range: gt_filter::time_filtered_range(points, filter),
            filter: *filter,
        }
    }

    /// All `point_count` points of a track, for a caller with no filter.
    pub fn whole_track(point_count: usize) -> Self {
        Self {
            range: 0..point_count,
            filter: GlobalFilter::default(),
        }
    }

    /// The track index the evaluator's index 0 stands for: the offset from
    /// evaluation indices back to absolute point indices.
    pub fn start(&self) -> usize {
        self.range.start
    }

    fn len(&self) -> usize {
        self.range.len()
    }

    fn window_keeps(&self, time: Timestamp) -> bool {
        gt_filter::point_passes_time_filter(time, &self.filter)
    }

    fn time_filter(&self) -> &GlobalFilter {
        &self.filter
    }
}

impl Default for TimeFilteredPoints {
    fn default() -> Self {
        Self::whole_track(0)
    }
}

/// A window onto another provider: the evaluator sees only the points inside
/// the global time filter, while the inner [`TrackProvider`] (and the derived
/// series it carries) stays indexed by absolute track position.
///
/// A point the range covers but the window rejects matches nothing and poisons
/// a window stage it falls in: it has no value for any metric.
///
/// The evaluator sees a channel sample by its own timestamp, whatever points it
/// sits between: a channel's samples are on their own clock.
pub struct SliceProvider<'a> {
    inner: TrackProvider<'a>,
    points: TimeFilteredPoints,
}

impl<'a> SliceProvider<'a> {
    pub fn new(inner: TrackProvider<'a>, points: TimeFilteredPoints) -> Self {
        Self { inner, points }
    }

    /// The track index of the evaluator's `index`, `None` past the end of the
    /// range and on a point the time window rejects.
    fn absolute_index_inside_the_window(&self, index: usize) -> Option<usize> {
        if index >= self.points.len() {
            return None;
        }
        let absolute = self.points.start() + index;
        let time = self.inner.point_time(absolute)?;
        self.points.window_keeps(time).then_some(absolute)
    }
}

impl MetricProvider for SliceProvider<'_> {
    fn len(&self) -> usize {
        self.points.len()
    }

    fn value(&self, metric: QueryMetric, index: usize) -> Option<f64> {
        self.inner
            .value(metric, self.absolute_index_inside_the_window(index)?)
    }

    fn point_can_match(&self, index: usize) -> bool {
        self.absolute_index_inside_the_window(index).is_some()
    }

    fn channel_span(&self, name: &str, t_lo: f64, t_hi: f64) -> ChannelSamples {
        // Channel samples are keyed by absolute time, so the slice's time span
        // selects them directly from the inner provider - no index offset.
        self.inner.channel_span(name, t_lo, t_hi)
    }

    fn visit_channel_span(
        &self,
        name: &str,
        span: TimeSpan,
        visit: impl FnMut(&[f64]) -> ControlFlow<()>,
    ) -> bool {
        self.inner.visit_channel_span(name, span, visit)
    }

    fn channel_timeline(&self, name: &str) -> ChannelTimeline {
        self.inner
            .channel_timeline_inside_time_window(name, self.points.time_filter())
    }
}

const STACK_SCALED_ROW_CAPACITY: usize = 8;

#[cfg(test)]
mod tests {
    use geotrace_sdk_units::ChannelUnit;
    use gt_types::coordinates::{Latitude, Longitude, RecordedLatitude, RecordedLongitude};
    use gt_types::time_types::GpsTime;
    use gt_types::tpv::TimePositionVelocity;
    use gt_types::{FileIdx, PositionProvenance, SolutionState, TrackIdx, TrackRef};
    use rstest::rstest;

    use super::*;
    use crate::check;
    use crate::schema;
    use crate::test_util::{self, FixClocksMicros, TEST_EPOCH};

    /// The points of a track from the second one on, as a window starting at
    /// the second point's timestamp selects them.
    fn from_the_second_point(points: &[NavPoint]) -> TimeFilteredPoints {
        let filter = GlobalFilter::default()
            .with_time_bounds(Timestamp::from_second(TEST_EPOCH + 1).ok(), None);
        TimeFilteredPoints::of(points, &filter)
    }

    /// A latitude and a longitude in range, for the fixes a test leaves valid.
    fn in_range() -> (RecordedLatitude, RecordedLongitude) {
        (
            RecordedLatitude::from_degrees(55.5),
            RecordedLongitude::from_degrees(12.25),
        )
    }

    #[test]
    fn dop_queries_preserve_recorded_values_and_missing_fields() {
        let mut points = test_util::test_points();
        points[0].navigation.hdop = Some(0.9);
        points[0].navigation.vdop = Some(0.0);
        points[0].navigation.pdop = Some(1.25);
        let provider = TrackProvider::new(&points, &[], None);
        for (metric, expected) in [
            (QueryMetric::Hdop, 0.9),
            (QueryMetric::Vdop, 0.0),
            (QueryMetric::Pdop, 1.25),
        ] {
            assert_eq!(provider.value(metric, 0), Some(expected));
            assert_eq!(provider.value(metric, 1), None);
        }
    }

    #[test]
    fn provider_maps_metrics_to_base_units() {
        let points = test_util::test_points();
        let util = UtilPerPoint {
            gps: vec![Some(50.0), None],
            ..UtilPerPoint::default()
        };
        let slip = SlipRatePerPoint {
            all: vec![Some(2.0), None],
            ..SlipRatePerPoint::default()
        };
        let data = TrackQueryData {
            // Point 0 in a cell where 10 % of aircraft reported low
            // accuracy. Point 1's day is not archived.
            jamming: Some(Arc::new(vec![Some(10.0), None])),
            // Point 0 is in an archived storm period, Hp30 above the Kp
            // ceiling. Point 1's day is not archived.
            geomagnetic: Some(Arc::new(vec![
                GeomagneticPoint {
                    x_secs: 0.0,
                    hp30: Some(11.333),
                    kp: Some(9.0),
                },
                GeomagneticPoint {
                    x_secs: 1.0,
                    hp30: None,
                    kp: None,
                },
            ])),
            // Point 0 sits under an archived storm-day map. Point 1's day is
            // not archived.
            tec: Some(Arc::new(vec![
                TecPoint {
                    x_secs: 0.0,
                    tecu: Some(112.5),
                },
                TecPoint {
                    x_secs: 1.0,
                    tecu: None,
                },
            ])),
            util: Some(util),
            slip: Some(slip),
            // Point 0 snapped with a 3.5 m error. Point 1 has no value
            // (unsnapped, thinned, or beyond the sent range).
            snap_error: Some(Arc::new(vec![Some(3.5), None])),
            filtered_points: TimeFilteredPoints::whole_track(points.len()),
        };
        let provider = TrackProvider::new(&points, &[], Some(&data));

        // (metric, point index, expected base-unit value)
        let cases = [
            (QueryMetric::Lat, 0, Some(55.5)),
            (QueryMetric::Lon, 0, Some(12.25)),
            (QueryMetric::Velocity, 0, Some(10.0)), // 36 km/h in m/s
            (QueryMetric::Heading, 0, Some(90.0)),
            (QueryMetric::Eph, 0, Some(2.5)),
            (QueryMetric::SatsSeen, 0, Some(2.0)),
            (QueryMetric::SatsFix, 0, Some(2.0)),
            (QueryMetric::GpsSeen, 0, Some(1.0)),
            (QueryMetric::GpsFix, 0, Some(1.0)),
            (QueryMetric::GalileoFix, 0, Some(1.0)),
            (QueryMetric::BeidouSeen, 0, Some(0.0)),
            (QueryMetric::UtilGps, 0, Some(0.5)), // 50 % as a fraction
            (QueryMetric::SlipAll, 0, Some(2.0 / 60.0)), // 2 per minute as a rate per second
            (QueryMetric::SnapError, 0, Some(3.5)), // already metres
            (QueryMetric::Jamming, 0, Some(0.1)), // 10 % as a fraction
            (QueryMetric::Hp30, 0, Some(11.333)), // the published index value
            (QueryMetric::Kp, 0, Some(9.0)),
            (QueryMetric::Tec, 0, Some(112.5)), // already TEC units
            // The reportless point: counts and derived series are missing,
            // never zero.
            (QueryMetric::Velocity, 1, None),
            (QueryMetric::SatsSeen, 1, None),
            (QueryMetric::GpsSeen, 1, None),
            (QueryMetric::UtilGps, 1, None),
            (QueryMetric::SlipAll, 1, None),
            (QueryMetric::SnapError, 1, None),
            (QueryMetric::Jamming, 1, None),
            (QueryMetric::Hp30, 1, None),
            (QueryMetric::Kp, 1, None),
            (QueryMetric::Tec, 1, None),
        ];
        for (metric, index, expected) in cases {
            let value = provider.value(metric, index);
            match expected {
                Some(want) => {
                    let got = value.unwrap_or_else(|| panic!("{metric} at {index} missing"));
                    assert!(
                        (got - want).abs() < 1e-9,
                        "{metric} at {index}: {got} != {want}"
                    );
                }
                None => assert_eq!(value, None, "{metric} at {index}"),
            }
        }
        assert_eq!(provider.len(), 2);
    }

    #[rstest]
    #[case::fix(f64::NAN, f64::NAN, Some(SolutionState::Fix), None, 0.0)]
    #[case::loss(f64::NAN, f64::NAN, Some(SolutionState::NoFix), None, 0.0)]
    #[case::unknown(f64::NAN, f64::NAN, Some(SolutionState::Unknown), None, 0.0)]
    #[case::estimated(f64::NAN, f64::NAN, Some(SolutionState::EstimatedOnly), None, 0.0)]
    #[case::source_provided(
        f64::NAN,
        f64::NAN,
        Some(SolutionState::Fix),
        Some(PositionProvenance::SourceProvided),
        2.0
    )]
    #[case::synthesized(
        f64::NAN,
        f64::NAN,
        Some(SolutionState::NoFix),
        Some(PositionProvenance::SdkSynthesized),
        2.0
    )]
    #[case::unclassified(f64::NAN, f64::NAN, None, None, 2.0)]
    #[case::missing_latitude(f64::NAN, 12.0, Some(SolutionState::NoFix), None, 1.0)]
    #[case::missing_longitude(55.0, f64::NAN, Some(SolutionState::Fix), None, 1.0)]
    #[case::infinite(
        f64::INFINITY,
        f64::NEG_INFINITY,
        Some(SolutionState::NoFix),
        None,
        2.0
    )]
    #[case::out_of_range(
        91.0,
        181.0,
        Some(SolutionState::Fix),
        Some(PositionProvenance::SourceProvided),
        2.0
    )]
    #[case::positioned(55.0, 12.0, Some(SolutionState::Fix), None, 0.0)]
    fn invalid_coordinates_counts_the_axes_outside_their_range(
        #[case] lat_degrees: f64,
        #[case] lon_degrees: f64,
        #[case] state: Option<SolutionState>,
        #[case] origin: Option<PositionProvenance>,
        #[case] expected: f64,
    ) {
        let mut points = test_util::points_at_recorded_coordinates(&[(
            RecordedLatitude::from_degrees(lat_degrees),
            RecordedLongitude::from_degrees(lon_degrees),
        )]);
        let point = points.first_mut().unwrap();
        point.navigation.state = state;
        point.navigation.position_provenance = origin;
        point.navigation.used_count = Some(8);
        let position_unreported = point.has_unreported_position();
        let provider = TrackProvider::new(&points, &[], None);

        assert_eq!(
            provider.value(QueryMetric::InvalidCoordinates, 0),
            Some(expected)
        );
        for (metric, raw) in [
            (QueryMetric::Lat, lat_degrees),
            (QueryMetric::Lon, lon_degrees),
        ] {
            let value = provider.value(metric, 0);
            if position_unreported {
                assert_eq!(value, None);
            } else {
                assert_eq!(value.unwrap().to_bits(), raw.to_bits());
            }
        }
    }

    /// The query the metric exists for: the fixes with an out-of-range
    /// coordinate match. The fixes between them do not.
    #[test]
    fn invalid_coordinates_matches_the_out_of_range_fixes_end_to_end() {
        let points = test_util::points_at_recorded_coordinates(&[
            in_range(),
            (
                RecordedLatitude::from_degrees(f64::NAN),
                RecordedLongitude::from_degrees(12.25),
            ),
            in_range(),
            (
                RecordedLatitude::from_degrees(91.0),
                RecordedLongitude::from_degrees(-181.0),
            ),
        ]);
        let query = check::check_text(
            "points | where invalid_coordinates > 0",
            &schema::schema_from_files(&[]),
        )
        .expect("a count compares against a bare number");

        let provider = TrackProvider::new(&points, &[], None);
        let output = gt_query::run(
            &query,
            &[gt_query::TrackInput {
                track: TrackRef::new(FileIdx::new(0), TrackIdx::new(0)),
                provider: &provider,
            }],
        );

        assert_eq!(
            output.matches[0].ranges,
            vec![test_util::rng(1, 2), test_util::rng(3, 4)]
        );
    }

    /// The metric's documented windowed example: the union of the matching
    /// windows is the last window, the only one reaching the out-of-range fix.
    #[test]
    fn a_window_matches_when_one_of_its_fixes_is_out_of_range() {
        const POINT_COUNT: usize = 12;
        let mut coordinates = vec![in_range(); POINT_COUNT];
        coordinates[POINT_COUNT - 1] = (
            RecordedLatitude::from_degrees(91.0),
            RecordedLongitude::from_degrees(12.25),
        );
        let points = test_util::points_at_recorded_coordinates(&coordinates);
        let query = check::check_text(
            "points | window 10 | where max(invalid_coordinates) > 0",
            &schema::schema_from_files(&[]),
        )
        .expect("an aggregated count compares against a bare number");

        let provider = TrackProvider::new(&points, &[], None);
        let output = gt_query::run(
            &query,
            &[gt_query::TrackInput {
                track: TrackRef::new(FileIdx::new(0), TrackIdx::new(0)),
                provider: &provider,
            }],
        );

        assert_eq!(
            output.matches[0].ranges,
            vec![test_util::rng(2, POINT_COUNT)]
        );
    }

    #[test]
    fn the_time_metric_keeps_the_sub_second_fraction_of_a_fix() {
        let points = test_util::points_at_millis(&[0, 500]);
        let provider = TrackProvider::new(&points, &[], None);

        assert_eq!(
            provider.value(QueryMetric::Time, 0),
            Some(TEST_EPOCH as f64)
        );
        assert_eq!(
            provider.value(QueryMetric::Time, 1),
            Some(TEST_EPOCH as f64 + 0.5)
        );
    }

    #[test]
    fn the_sys_time_metric_keeps_the_microseconds_of_a_host_timestamp() {
        let points = test_util::points_stamped_by_both_clocks(&[FixClocksMicros {
            receiver: 0,
            host: 1_500,
        }]);
        let provider = TrackProvider::new(&points, &[], None);

        assert_eq!(
            provider.value(QueryMetric::SysTime, 0),
            Some(TEST_EPOCH as f64 + 0.001_5)
        );
    }

    #[test]
    fn the_clock_delta_metric_keeps_the_microseconds_of_the_offset() {
        let points = test_util::points_stamped_by_both_clocks(&[FixClocksMicros {
            receiver: 1_500,
            host: 0,
        }]);
        let provider = TrackProvider::new(&points, &[], None);

        assert_eq!(provider.value(QueryMetric::ClockDelta, 0), Some(0.001_5));
    }

    /// A track without a snap run resolves no `snap_error` values - the
    /// metric never invents data. A provider only reads what the app captured,
    /// and never triggers an upload.
    #[test]
    fn snap_error_is_absent_without_a_run() {
        let points = test_util::test_points();
        let provider = TrackProvider::new(&points, &[], None);
        assert_eq!(provider.value(QueryMetric::SnapError, 0), None);
        assert_eq!(provider.value(QueryMetric::SnapError, 1), None);
    }

    /// The correlation query the geomagnetic metrics exist for: a fix under
    /// a storm that also lost lock. Only the fix inside the archived storm
    /// period matches, so the index is what narrows the result.
    #[test]
    fn a_storm_and_slip_correlation_checks_and_runs_end_to_end() {
        let points = test_util::test_points();
        let data = TrackQueryData {
            geomagnetic: Some(Arc::new(vec![
                GeomagneticPoint {
                    x_secs: 0.0,
                    hp30: Some(6.333),
                    kp: Some(5.0),
                },
                GeomagneticPoint {
                    x_secs: 1.0,
                    hp30: Some(2.667),
                    kp: Some(2.667),
                },
            ])),
            slip: Some(SlipRatePerPoint {
                all: vec![Some(3.0), Some(3.0)],
                ..SlipRatePerPoint::default()
            }),
            ..TrackQueryData::default()
        };
        let schema = schema::schema_from_files(&[]);
        let query = check::check_text(
            "points | with mask 15 deg, snr_drop 10, slip_window 5 min | \
             where hp30 > 5 and slip_all > 2 per min",
            &schema,
        )
        .expect("the index compares against a bare number");

        let provider = TrackProvider::new(&points, &[], Some(&data));
        let output = gt_query::run(
            &query,
            &[gt_query::TrackInput {
                track: TrackRef::new(FileIdx::new(0), TrackIdx::new(0)),
                provider: &provider,
            }],
        );
        assert_eq!(
            output.summary.match_count, 1,
            "only the fix under the storm"
        );
    }

    /// The correlation query the TEC metric exists for: a fix under a storm
    /// ionosphere that also lost lock. Only the fix under the enhanced TEC
    /// matches, so the metric is what narrows the result.
    #[test]
    fn a_tec_and_slip_correlation_checks_and_runs_end_to_end() {
        let points = test_util::test_points();
        let data = TrackQueryData {
            tec: Some(Arc::new(vec![
                TecPoint {
                    x_secs: 0.0,
                    tecu: Some(112.5),
                },
                TecPoint {
                    x_secs: 1.0,
                    tecu: Some(18.4),
                },
            ])),
            slip: Some(SlipRatePerPoint {
                all: vec![Some(3.0), Some(3.0)],
                ..SlipRatePerPoint::default()
            }),
            ..TrackQueryData::default()
        };
        let schema = schema::schema_from_files(&[]);
        let query = check::check_text(
            "points | with mask 15 deg, snr_drop 10, slip_window 5 min | \
             where tec > 100 and slip_all > 2 per min",
            &schema,
        )
        .expect("TEC compares against a bare number");

        let provider = TrackProvider::new(&points, &[], Some(&data));
        let output = gt_query::run(
            &query,
            &[gt_query::TrackInput {
                track: TrackRef::new(FileIdx::new(0), TrackIdx::new(0)),
                provider: &provider,
            }],
        );
        assert_eq!(
            output.summary.match_count, 1,
            "only the fix under the enhanced ionosphere"
        );
    }

    #[test]
    fn slice_provider_offsets_and_bounds() {
        let points = test_util::test_points();
        let slice = SliceProvider::new(
            TrackProvider::new(&points, &[], None),
            from_the_second_point(&points),
        );
        assert_eq!(slice.len(), 1);
        // Index 0 of the slice is point 1 of the track (the bare point).
        assert_eq!(slice.value(QueryMetric::Lat, 0), Some(55.6));
        assert_eq!(slice.value(QueryMetric::Lat, 1), None, "out of the slice");
    }

    /// The range covers every point the window keeps, and on a track whose
    /// timestamps step backwards it covers points the window rejects as well.
    /// The rejected ones have no value for any metric, so nothing evaluates
    /// them.
    #[test]
    fn a_point_the_time_window_rejects_has_no_value_inside_the_covering_range() {
        let time = |secs: i64| {
            GpsTime::from_utc(Timestamp::from_second(TEST_EPOCH + secs).expect("valid"))
        };
        let fix = |secs: i64, lat: f64| {
            NavPoint::new(
                TimePositionVelocity::builder()
                    .time(time(secs))
                    .lat(Latitude::new(lat))
                    .lon(Longitude::new(12.0))
                    .build(),
                None,
            )
        };
        // The clock steps back at the second fix, which the window rejects
        // while it keeps the two around it.
        let points = vec![fix(0, 55.0), fix(600, 55.1), fix(1, 55.2)];
        let filter = GlobalFilter::default()
            .with_time_bounds(None, Timestamp::from_second(TEST_EPOCH + 5).ok());
        let slice = SliceProvider::new(
            TrackProvider::new(&points, &[], None),
            TimeFilteredPoints::of(&points, &filter),
        );

        assert_eq!(slice.len(), 3);
        assert_eq!(slice.value(QueryMetric::Lat, 0), Some(55.0));
        assert_eq!(slice.value(QueryMetric::Lat, 1), None);
        assert_eq!(slice.value(QueryMetric::Lat, 2), Some(55.2));
    }

    #[test]
    fn channel_span_converts_units_and_filters_time() {
        // A g-valued scalar accel channel: `channel_span` converts each sample
        // to base m/s2 and keeps only those whose absolute time lands in the
        // span.
        let base = TEST_EPOCH as f64;
        let accel = test_util::scalar_channel(
            "accel",
            Some("g"),
            &[(0, 1.0), (1, 1.5), (2, 2.0), (3, 0.5)],
        );
        let channels = [accel];
        let points = test_util::test_points();
        let provider = TrackProvider::new(&points, &channels, None);

        let got = provider.channel_span("accel", base, base + 2.0);
        // The first three samples (the fourth is past `t_hi`), each g -> m/s2,
        // one column (scalar).
        let g = Unit::G.to_base();
        let want = [1.0 * g, 1.5 * g, 2.0 * g];
        assert_eq!(got.columns, 1);
        assert_eq!(got.values.len(), want.len());
        for (a, b) in got.values.iter().zip(want) {
            assert!((a - b).abs() < 1e-9, "{a} != {b}");
        }
    }

    #[test]
    fn channel_span_reads_vector_rows() {
        // A vector channel returns row-major values, all columns per row, each
        // converted to base. An unknown channel returns a span with no values.
        let base = TEST_EPOCH as f64;
        let accel = test_util::vector_channel(
            "accel",
            Some("g"),
            &["x", "y", "z"],
            &[(0, [1.0, 2.0, 3.0]), (1, [1.1, 2.2, 3.3])],
        );
        let channels = [accel];
        let points = test_util::test_points();
        let provider = TrackProvider::new(&points, &channels, None);

        let g = Unit::G.to_base();
        let got = provider.channel_span("accel", base, base + 1.0);
        assert_eq!(got.columns, 3);
        let want = [1.0, 2.0, 3.0, 1.1, 2.2, 3.3];
        assert_eq!(got.values.len(), want.len());
        for (a, raw) in got.values.iter().zip(want) {
            assert!((a - raw * g).abs() < 1e-9, "{a}");
        }
        assert!(
            provider
                .channel_span("missing", 0.0, f64::MAX)
                .values
                .is_empty()
        );
    }

    #[rstest]
    #[case::ascending(&[0, 1, 2], true)]
    #[case::two_samples_at_one_timestamp(&[0, 1, 1], true)]
    #[case::a_timestamp_before_the_sample_stored_ahead_of_it(&[0, 2, 1], false)]
    fn a_channel_keeps_the_binary_search_while_its_stored_times_never_decrease(
        #[case] offsets_secs: &[i64],
        #[case] stored_order_is_chronological: bool,
    ) {
        let samples: Vec<(i64, f64)> = offsets_secs.iter().map(|&secs| (secs, 1.0)).collect();
        let channel = test_util::scalar_channel("sensor", None, &samples);

        let order = ChannelSampleOrder::of(&channel);

        assert_eq!(
            matches!(order, ChannelSampleOrder::StoredOrderIsChronological),
            stored_order_is_chronological
        );
    }

    #[test]
    fn a_span_of_an_out_of_order_channel_yields_whole_rows_in_timestamp_order() {
        let base = TEST_EPOCH as f64;
        let accel = test_util::vector_channel(
            "accel",
            None,
            &["x", "y", "z"],
            &[
                (2, [2.0, 2.1, 2.2]),
                (0, [0.0, 0.1, 0.2]),
                (1, [1.0, 1.1, 1.2]),
            ],
        );
        let channels = [accel];
        let points = test_util::test_points();
        let provider = TrackProvider::new(&points, &channels, None);

        let got = provider.channel_span("accel", base, base + 1.0);

        assert_eq!(got.columns, 3);
        assert_eq!(got.values, vec![0.0, 0.1, 0.2, 1.0, 1.1, 1.2]);
    }

    /// The timed span serves the samples [`MetricProvider::channel_span`]
    /// serves, whatever order the file stored them in.
    #[rstest]
    #[case::stored_in_time_order(&[(0, 0.0), (1, 1.0), (2, 2.0)])]
    #[case::stored_out_of_time_order(&[(2, 2.0), (0, 0.0), (1, 1.0)])]
    fn a_timed_span_has_the_timestamp_of_every_sample_of_the_span(#[case] samples: &[(i64, f64)]) {
        let base = TEST_EPOCH as f64;
        let channels = [test_util::scalar_channel("accel", Some("g"), samples)];
        let points = test_util::test_points();
        let provider = TrackProvider::new(&points, &channels, None);

        let timeline = provider
            .channel_span_timeline("accel", TimeSpan::covering([base, base + 1.0]).unwrap());

        let g = Unit::G.to_base();
        assert_eq!(timeline.columns, 1);
        assert_eq!(timeline.times, vec![base, base + 1.0]);
        assert_eq!(timeline.values, vec![0.0, g]);
        assert_eq!(
            timeline.values,
            provider.channel_span("accel", base, base + 1.0).values
        );
    }

    #[test]
    fn a_timed_span_of_an_unknown_channel_is_empty() {
        let channels = [test_util::scalar_channel("accel", Some("g"), &[(0, 1.0)])];
        let points = test_util::test_points();
        let provider = TrackProvider::new(&points, &channels, None);

        let timeline =
            provider.channel_span_timeline("missing", TimeSpan::covering([0.0, f64::MAX]).unwrap());

        assert!(timeline.times.is_empty());
        assert!(timeline.values.is_empty());
    }

    /// A provider built for metric columns alone reads a channel only once one
    /// is given to it.
    #[test]
    fn a_provider_given_channels_reads_them() {
        let base = TEST_EPOCH as f64;
        let channels = [test_util::scalar_channel("accel", Some("g"), &[(0, 1.0)])];
        let points = test_util::test_points();
        let without = TrackProvider::new(&points, &[], None);

        assert!(without.channel_timeline("accel").times.is_empty());
        assert_eq!(
            without
                .clone()
                .with_channels(&channels)
                .channel_span_timeline("accel", TimeSpan::covering([base]).unwrap())
                .times,
            vec![base]
        );
    }

    #[test]
    fn slice_provider_channel_span_ignores_the_index_offset() {
        // Channels are absolute-time-keyed, so a SliceProvider selects the same
        // samples as its inner provider regardless of the point-index start.
        let base = TEST_EPOCH as f64;
        let accel = test_util::scalar_channel("accel", Some("g"), &[(0, 1.0), (1, 1.5), (2, 2.0)]);
        let channels = [accel];
        let points = test_util::test_points();
        let inner = TrackProvider::new(&points, &channels, None);
        let slice = SliceProvider::new(inner.clone(), from_the_second_point(&points));

        // The span [base, base+1] holds the first two samples through either
        // provider. The slice's start does not shift the time window.
        assert_eq!(
            slice.channel_span("accel", base, base + 1.0),
            inner.channel_span("accel", base, base + 1.0),
        );
        let g = Unit::G.to_base();
        let want = [1.0 * g, 1.5 * g];
        let got = slice.channel_span("accel", base, base + 1.0);
        assert_eq!(got.values.len(), want.len());
        for (a, b) in got.values.iter().zip(want) {
            assert!((a - b).abs() < 1e-9, "{a} != {b}");
        }
    }

    #[test]
    fn channel_timeline_serves_the_whole_channel_in_base_units() {
        // The channel-source timeline carries every sample's time and value,
        // converted to base units (g -> m/s2), independent of the point slice.
        let base = TEST_EPOCH as f64;
        let accel = test_util::scalar_channel("accel", Some("g"), &[(0, 1.0), (1, 2.0)]);
        let channels = [accel];
        let points = test_util::test_points();
        let provider = TrackProvider::new(&points, &channels, None);

        let timeline = provider.channel_timeline("accel");
        assert_eq!(timeline.columns, 1);
        assert_eq!(timeline.times.len(), 2);
        assert!((timeline.times[0] - base).abs() < 1e-6);
        let g = Unit::G.to_base();
        assert!((timeline.values[0] - g).abs() < 1e-9);
        assert!((timeline.values[1] - 2.0 * g).abs() < 1e-9);
        // Unknown channel yields an empty timeline.
        assert!(provider.channel_timeline("missing").times.is_empty());
    }

    #[test]
    fn a_slice_provider_drops_a_vector_sample_outside_the_time_window_row_by_row() {
        let base = TEST_EPOCH as f64;
        let channels = [test_util::vector_channel(
            "accel",
            None,
            &["x", "y", "z"],
            &[
                (0, [0.0, 0.1, 0.2]),
                (1, [1.0, 1.1, 1.2]),
                (2, [2.0, 2.1, 2.2]),
            ],
        )];
        let points = test_util::points_at_millis(&[0, 1_000, 2_000]);
        let filter = GlobalFilter::default()
            .with_time_bounds(Timestamp::from_second(TEST_EPOCH + 2).ok(), None);
        let slice = SliceProvider::new(
            TrackProvider::new(&points, &channels, None),
            TimeFilteredPoints::of(&points, &filter),
        );

        let timeline = slice.channel_timeline("accel");

        assert_eq!(timeline.columns, 3);
        assert_eq!(timeline.times, vec![base + 2.0]);
        assert_eq!(timeline.values, vec![2.0, 2.1, 2.2]);

        let empty_filter = GlobalFilter::default().with_time_window(TimeWindow::Empty);
        let empty_slice = SliceProvider::new(
            TrackProvider::new(&points, &channels, None),
            TimeFilteredPoints::of(&points, &empty_filter),
        );
        let empty_timeline = empty_slice.channel_timeline("accel");
        assert_eq!(empty_timeline.columns, 3);
        assert!(empty_timeline.times.is_empty());
        assert!(empty_timeline.values.is_empty());
    }

    /// A channel sample is kept by its own timestamp, independent of the
    /// points. This window excludes every point of the track and still keeps
    /// the sample past its last fix.
    #[test]
    fn a_slice_provider_keeps_a_channel_sample_the_window_covers_without_a_point() {
        let base = TEST_EPOCH as f64;
        let channels = [test_util::scalar_channel(
            "sensor",
            None,
            &[(0, 0.0), (5, 5.0)],
        )];
        let points = test_util::points_at_millis(&[0, 1_000]);
        let filter = GlobalFilter::default()
            .with_time_bounds(Timestamp::from_second(TEST_EPOCH + 4).ok(), None);
        let slice = SliceProvider::new(
            TrackProvider::new(&points, &channels, None),
            TimeFilteredPoints::of(&points, &filter),
        );

        assert_eq!(slice.len(), 0);
        assert_eq!(slice.channel_timeline("sensor").times, vec![base + 5.0]);
        assert_eq!(slice.channel_timeline("sensor").values, vec![5.0]);
    }

    /// The whole app path: build the editor schema from the loaded file, check
    /// a channel query against it, then run it over a provider built from the
    /// same channel. Every case has exactly one sample above its threshold.
    #[rstest]
    #[case::a_scalar_channel(
        test_util::scalar_channel("accel", Some("g"), &[(0, 0.9), (1, 1.5)]),
        "points | window 2 | where max(@accel) > 1 g"
    )]
    #[case::a_vector_component(
        test_util::vector_channel(
            "accel",
            Some("g"),
            &["x", "y", "z"],
            &[(0, [0.9, 0.9, 0.9]), (1, [0.9, 1.5, 0.9])],
        ),
        "points | window 2 | where max(@accel.y) > 1 g"
    )]
    #[case::an_si_prefix_on_both_sides(
        test_util::vector_channel(
            "accel",
            Some("mg"),
            &["x", "y", "z"],
            &[(0, [20.0, 0.0, 0.0]), (1, [80.0, 0.0, 0.0])],
        ),
        "points | window 2 | where max(@accel.x) > 50 mg"
    )]
    #[case::the_norm_of_a_vector(
        test_util::vector_channel(
            "accel",
            Some("g"),
            &["x", "y", "z"],
            &[(0, [3.0, 4.0, 0.0]), (1, [0.1, 0.0, 0.0])],
        ),
        "points | window 2 | where max(norm(@accel)) > 0.1 g"
    )]
    fn a_loaded_channel_checks_against_its_schema_and_runs(
        #[case] channel: Channel,
        #[case] text: &str,
    ) {
        let files = [test_util::file_with_channels(vec![channel.clone()])];
        let schema = schema::schema_from_files(&files);
        let query = check::check_text(text, &schema).expect("checks against the loaded schema");

        let points = test_util::test_points();
        let channels = [channel];
        let provider = TrackProvider::new(&points, &channels, None);
        let output = gt_query::run(
            &query,
            &[gt_query::TrackInput {
                track: TrackRef::new(FileIdx::new(0), TrackIdx::new(0)),
                provider: &provider,
            }],
        );

        assert_eq!(output.matches.len(), 1, "one window clears the threshold");
        assert_eq!(output.summary.match_count, 1);
    }

    /// The checker accepts a g threshold against a channel declared in mg.
    /// Both labels measure the same quantity.
    #[test]
    fn a_channel_unit_checks_against_a_literal_of_another_si_prefix() {
        let channel = test_util::vector_channel(
            "accel",
            Some("mg"),
            &["x", "y", "z"],
            &[(0, [20.0, 0.0, 0.0]), (1, [80.0, 0.0, 0.0])],
        );
        let schema = schema::schema_from_files(&[test_util::file_with_channels(vec![channel])]);

        check::check_text("points | window 2 | where max(@accel.x) > 0.05 g", &schema)
            .expect("an mg channel compares to a g literal");
    }

    /// The samples of a closed span are the ones whose timestamp lands inside
    /// it, whatever order the file stored them in. Only the sample at 1 s does
    /// here.
    #[test]
    fn a_channel_span_holds_only_the_samples_inside_it_when_the_file_stored_them_out_of_order() {
        let base = TEST_EPOCH as f64;
        let channels = [test_util::scalar_channel(
            "sensor",
            None,
            &[(0, 0.0), (2, 20.0), (1, 10.0)],
        )];
        let points = test_util::test_points();
        let provider = TrackProvider::new(&points, &channels, None);

        let span = provider.channel_span("sensor", base + 0.5, base + 1.5);

        assert_eq!(span.values, vec![10.0]);
    }

    #[test]
    fn visit_channel_span_matches_channel_span_across_scaling_ordering_and_width() {
        let base = TEST_EPOCH as f64;
        let scaled = test_util::vector_channel(
            "scaled",
            Some("g"),
            &["x", "y", "z"],
            &[(0, [1.0, 2.0, 3.0]), (1, [4.0, 5.0, 6.0])],
        );
        let unordered =
            test_util::scalar_channel("unordered", Some("g"), &[(2, 2.0), (0, 0.5), (1, 1.0)]);
        let wide_cols = STACK_SCALED_ROW_CAPACITY + 2;
        let wide = Channel {
            name: "wide".to_owned(),
            unit: Some(ChannelUnit::from_file_label("g")),
            period: None,
            description: None,
            components: (0..wide_cols).map(|i| format!("c{i}")).collect(),
            times: vec![
                Timestamp::from_second(TEST_EPOCH).expect("valid timestamp"),
                Timestamp::from_second(TEST_EPOCH + 1).expect("valid timestamp"),
            ],
            boot_times: vec![None; 2],
            values: (1..=(2 * wide_cols)).map(|v| v as f64).collect(),
        };
        let channels = [scaled, unordered, wide];
        let points = test_util::test_points();
        let provider = TrackProvider::new(&points, &channels, None);
        let span = TimeSpan::covering([base, base + 2.0]).expect("non-empty span");

        for name in ["scaled", "unordered", "wide"] {
            let expected = provider.channel_span(name, base, base + 2.0);
            let mut visited = Vec::new();
            let had_samples = provider.visit_channel_span(name, span, |row| {
                visited.extend_from_slice(row);
                ControlFlow::Continue(())
            });
            assert!(had_samples, "{name} has samples in span");
            assert_eq!(visited, expected.values, "{name} visited values match");
        }

        let mut stopped_after = 0;
        let had_samples = provider.visit_channel_span("scaled", span, |_| {
            stopped_after += 1;
            ControlFlow::Break(())
        });
        assert!(had_samples);
        assert_eq!(stopped_after, 1);

        assert!(!provider.visit_channel_span("missing", span, |_| ControlFlow::Continue(())));
        let empty_span = TimeSpan::covering([base + 100.0]).expect("non-empty span");
        assert!(!provider.visit_channel_span("scaled", empty_span, |_| ControlFlow::Continue(())));
    }
}
