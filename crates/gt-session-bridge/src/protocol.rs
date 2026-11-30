use std::num::NonZeroUsize;
use std::ops::{Range, RangeInclusive};
use std::time::Duration;

use chrono::{DateTime, Datelike as _, TimeDelta, Utc};
use gt_loaded_files::{
    LoadedFileEntry, LoadedFilesView, MAX_RECORDINGS_PER_PAGE, RecordingPage, RecordingSummary,
    SessionTrackRef,
};
use gt_query::TimeSpan;
use gt_types::{TimeRange as LoadedTimeRange, TrackIdx, TrackRef};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::framing::{Frame, MAX_REPLY_BYTES};
use crate::history::{
    GetHistoryOpenStatus, HistoryOpenStatus, HistoryRecordings, ListHistoryRecordings,
    OpenHistoryRecording,
};
use crate::inspection::{RangeDetails, RecordingDetails, TrackDetails};
use crate::metrics::Metrics;
use crate::query_job::{GetQueryStatus, QueryJobId, QueryJobRequest, QueryJobStatus};
use crate::query_results::{GetQueryResults, QueryMatchPosition, QueryResults};
use crate::query_validation::QueryValidation;
use crate::recording_control::{ManageRecordings, OpenedFile};
use crate::session_state::{OpenPanel, PanelOpenState, SessionPanel, SessionState};
use crate::session_view::SetSessionView;
use crate::settings::{SetSetting, SettingInfo, SettingKey, SettingSelection};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "method", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    ApplyProcessing(ApplyProcessing),
    CancelQuery(QueryJobRequest),
    CheckQuery(QueryText),
    DescribeSetting(SettingSelection),
    GetHistoryOpenStatus(GetHistoryOpenStatus),
    GetQueryResults(GetQueryResults),
    GetQueryStatus(GetQueryStatus),
    GetRangeDetails(GetRangeDetails),
    GetRecording(GetRecording),
    GetSessionState,
    GetSettings,
    GetTrack(GetTrack),
    ListHistoryRecordings(ListHistoryRecordings),
    ListMetrics(ListMetrics),
    ListRecordings(ListRecordings),
    ManageRecordings(ManageRecordings),
    OpenHistoryRecording(OpenHistoryRecording),
    OpenPanel(OpenPanel),
    OpenPoint(OpenPoint),
    OpenQuery(QueryText),
    OpenSetting(SettingSelection),
    RunQuery(QueryText),
    SetSessionView(SetSessionView),
    SetSetting(SetSetting),
    SetTrackVisibility(SetTrackVisibility),
    ShowOnMap(ShowOnMap),
    ShowOnPlot(ShowOnPlot),
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ApplyProcessing {}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SetTrackVisibility {
    pub action: TrackVisibilityAction,
    pub tracks: VisibilityTrackRefs,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TrackVisibilityAction {
    Hide,
    Show,
    Solo,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(
    feature = "schema",
    schemars(extend("minItems" = 1, "maxItems" = MAX_VISIBILITY_TRACKS))
)]
#[serde(try_from = "Vec<TrackReference>")]
pub struct VisibilityTrackRefs(Vec<TrackReference>);

#[derive(Clone, Copy, Debug, thiserror::Error)]
#[error("Provide 1 to {} track references", MAX_VISIBILITY_TRACKS)]
pub struct TrackVisibilityCountError;

impl TryFrom<Vec<TrackReference>> for VisibilityTrackRefs {
    type Error = TrackVisibilityCountError;

    fn try_from(tracks: Vec<TrackReference>) -> Result<Self, Self::Error> {
        if (1..=MAX_VISIBILITY_TRACKS).contains(&tracks.len()) {
            Ok(Self(tracks))
        } else {
            Err(TrackVisibilityCountError)
        }
    }
}

impl AsRef<[TrackReference]> for VisibilityTrackRefs {
    fn as_ref(&self) -> &[TrackReference] {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct OpenPoint {
    pub track: TrackReference,
    pub point: usize,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ShowOnMap {
    pub target: RangeTarget,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ShowOnPlot {
    pub target: RangeTarget,
    /// Metric or channel identifiers to enable on the plot. Use `@name` for a
    /// channel, `@name.component` for one of its components, and a bare name
    /// for the one series it identifies. A reference to a component enables
    /// the whole channel.
    #[serde(default)]
    pub metrics: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RangeTarget {
    /// A moment or a span of a track in data coordinates.
    DataSpace(DataSpaceTarget),
    QueryMatch {
        job: QueryJobId,
        query: usize,
        matched: QueryMatchPosition,
    },
    Track {
        track: TrackReference,
        start: Option<usize>,
        end: Option<usize>,
    },
}

/// A target in data coordinates: a moment or a span of a track, with the
/// series the target points at.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct DataSpaceTarget {
    pub track: TrackReference,
    /// The moment to point at. A span uses `start` and `end` instead.
    #[serde(default)]
    pub time: Option<DateTime<Utc>>,
    /// The first moment of the span.
    #[serde(default)]
    pub start: Option<DateTime<Utc>>,
    /// The last moment of the span.
    #[serde(default)]
    pub end: Option<DateTime<Utc>>,
    /// The series the target points at.
    /// The plot enables it beside the metrics the request lists.
    #[serde(default)]
    pub series: Option<String>,
}

/// The span of a data-space target: one moment, or a span of moments.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DataSpaceSpan {
    Range {
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    },
    Time(DateTime<Utc>),
}

impl DataSpaceTarget {
    /// The span the target covers.
    pub fn span(&self) -> Result<DataSpaceSpan, ErrorCode> {
        match (self.time, self.start, self.end) {
            (Some(time), None, None) => Ok(DataSpaceSpan::Time(time)),
            (None, Some(start), Some(end)) if start <= end => {
                Ok(DataSpaceSpan::Range { start, end })
            }
            _ => Err(ErrorCode::InvalidDataSpaceTarget),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct QueryText {
    pub text: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct GetRangeDetails {
    pub track: TrackReference,
    /// First zero-based point index. Defaults to zero.
    pub start: Option<usize>,
    /// Exclusive point index. Defaults to the track's point count.
    pub end: Option<usize>,
    pub limit: Option<NonZeroUsize>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct GetRecording {
    pub recording: RecordingReference,
    /// Continue after the track reference from the previous page.
    pub after: Option<TrackReference>,
    /// First one-based stored track number. Defaults to one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stored_track_start: Option<NonZeroUsize>,
    pub limit: Option<NonZeroUsize>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct GetTrack {
    pub track: TrackReference,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ListMetrics {
    /// Channel offset in name order. Defaults to zero.
    pub channel_start: Option<usize>,
    pub channel_limit: Option<NonZeroUsize>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ListRecordings {
    /// Cursor from the previous page in this desktop session.
    pub after: Option<RecordingReference>,
    pub limit: Option<NonZeroUsize>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RecordingReference {
    pub session: Uuid,
    pub number: u64,
}

impl RecordingReference {
    pub(crate) fn number_in(self, session: Uuid) -> Result<u64, ErrorCode> {
        if self.session == session {
            Ok(self.number)
        } else {
            Err(ErrorCode::StaleSession)
        }
    }

    pub fn resolve(
        self,
        files: LoadedFilesView<'_>,
        session: Uuid,
    ) -> Result<LoadedFileEntry<'_>, ErrorCode> {
        files
            .entry_for_id_number(self.number_in(session)?)
            .ok_or(ErrorCode::RecordingNotFound)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct TrackReference {
    pub recording: RecordingReference,
    pub index: usize,
    pub revision: u64,
}

impl TrackReference {
    pub fn new(session: Uuid, track: SessionTrackRef) -> Self {
        Self {
            recording: RecordingReference {
                session,
                number: track.recording().into(),
            },
            index: track.index().as_usize(),
            revision: track.revision(),
        }
    }

    pub fn resolve(self, files: LoadedFilesView<'_>, session: Uuid) -> Result<TrackRef, ErrorCode> {
        let entry = self.recording.resolve(files, session)?;
        files
            .resolve_track_at_revision(entry.id(), TrackIdx::new(self.index), self.revision)
            .ok_or(ErrorCode::StaleTrack)
    }

    pub fn resolve_range(
        self,
        files: LoadedFilesView<'_>,
        session: Uuid,
        bounds: Range<Option<usize>>,
    ) -> Result<(TrackRef, Range<usize>), ErrorCode> {
        let track = self.resolve(files, session)?;
        let loaded = track.resolve(files.files()).ok_or(ErrorCode::StaleTrack)?;
        let points = bounds.start.unwrap_or_default()..bounds.end.unwrap_or(loaded.points.len());
        if points.is_empty() || points.end > loaded.points.len() {
            return Err(ErrorCode::InvalidRange);
        }
        Ok((track, points))
    }

    /// The points of the track that cover the span: the points within the
    /// span, or the range that spans the two points nearest the span in
    /// time when no point falls within it.
    pub fn resolve_data_space(
        self,
        files: LoadedFilesView<'_>,
        session: Uuid,
        span: DataSpaceSpan,
    ) -> Result<(TrackRef, Range<usize>), ErrorCode> {
        let track = self.resolve(files, session)?;
        let loaded = track.resolve(files.files()).ok_or(ErrorCode::StaleTrack)?;
        let (start, end) = match span {
            DataSpaceSpan::Time(time) => (time, time),
            DataSpaceSpan::Range { start, end } => (start, end),
        };
        let points = points_covering(
            loaded.points.iter().map(|point| point.tpv.time().utc()),
            start..=end,
        )
        .ok_or(ErrorCode::DataSpaceTargetOutsideTrack)?;
        Ok((track, points))
    }

    /// The points of the track within the channel's sample times. When no
    /// point falls inside them, the range spans the two points nearest
    /// them in time.
    pub fn resolve_channel_times(
        self,
        files: LoadedFilesView<'_>,
        session: Uuid,
        times: &[f64],
    ) -> Result<(TrackRef, Range<usize>), ErrorCode> {
        let track = self.resolve(files, session)?;
        let loaded = track.resolve(files.files()).ok_or(ErrorCode::StaleTrack)?;
        let points = points_within_channel_times(
            loaded
                .points
                .iter()
                .map(|point| point.tpv.time().as_secs_f64_with_subseconds()),
            times,
        )?;
        Ok((track, points))
    }
}

/// The points within the channel's sample times. When no point falls inside
/// them, the range spans the two points nearest them in time.
fn points_within_channel_times(
    fix_times: impl Iterator<Item = f64>,
    times: &[f64],
) -> Result<Range<usize>, ErrorCode> {
    let (start, end) = TimeSpan::covering(times.iter().copied().filter(|time| time.is_finite()))
        .map(|span| span.bounds())
        .ok_or(ErrorCode::ChannelMatchOutsideTrack)?;
    points_covering(fix_times, start..=end).ok_or(ErrorCode::ChannelMatchOutsideTrack)
}

/// The points within a span of times. When no point falls inside it, the
/// range spans the two points nearest it in time. The caller passes the
/// times and the span in the same unit.
fn points_covering<T: Copy + PartialOrd>(
    times: impl Iterator<Item = T>,
    span: RangeInclusive<T>,
) -> Option<Range<usize>> {
    let mut inside: Option<Range<usize>> = None;
    let mut before: Option<(usize, T)> = None;
    let mut after: Option<(usize, T)> = None;
    for (index, time) in times.enumerate() {
        if span.contains(&time) {
            let range = inside.get_or_insert(index..index + 1);
            range.start = range.start.min(index);
            range.end = range.end.max(index + 1);
        } else if time < *span.start() {
            if before.is_none_or(|(_, later)| time > later) {
                before = Some((index, time));
            }
        } else if after.is_none_or(|(_, earlier)| time < earlier) {
            after = Some((index, time));
        }
    }
    inside.or_else(|| {
        let (before_index, _) = before?;
        let (after_index, _) = after?;
        Some(before_index.min(after_index)..before_index.max(after_index) + 1)
    })
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Reply {
    Error {
        code: ErrorCode,
    },
    FilesOpened {
        files: Vec<OpenedFile>,
    },
    HistoryOpen {
        operation: HistoryOpenStatus,
    },
    HistoryRecordings {
        page: HistoryRecordings,
    },
    MapPointOpened(OpenPoint),
    MapRangeFramed {
        track: TrackReference,
        start: usize,
        end: usize,
    },
    Metrics {
        page: Metrics,
    },
    PanelOpen {
        panel: SessionPanel,
        state: PanelOpenState,
    },
    PlotFramed {
        track: TrackReference,
        time_range: TimeRange,
    },
    ProcessingApplied,
    QueryCheck {
        validation: QueryValidation,
    },
    QueryDraftOpened,
    QueryJob {
        job: QueryJobStatus,
    },
    QueryResults {
        results: QueryResults,
    },
    Range {
        details: RangeDetails,
    },
    Recording {
        details: RecordingDetails,
    },
    Recordings {
        page: Recordings,
    },
    RecordingsUnloaded {
        unloaded_recordings: usize,
    },
    SessionState {
        state: SessionState,
    },
    Setting {
        setting: SettingInfo,
    },
    SettingOpened {
        key: SettingKey,
    },
    Settings {
        settings: Vec<SettingInfo>,
    },
    Track {
        details: TrackDetails,
    },
    TrackVisibility(TrackVisibilityResult),
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TrackVisibilityResult {
    pub action: TrackVisibilityAction,
    pub targeted_tracks: usize,
    pub changed_tracks: usize,
}

impl From<ErrorCode> for Reply {
    fn from(code: ErrorCode) -> Self {
        Self::Error { code }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    AmbiguousPlotSeries,
    Busy,
    ChannelMatchOutsideTrack,
    DataSpaceTargetOutsideTrack,
    DuplicateDisplayCategory,
    EmptyLogFile,
    FileNotFound,
    HistoryListingFailed,
    HistoryNotReady,
    HistoryOpenFailed,
    HistoryOpenNotFound,
    HistorySelectionExpired,
    HistorySelectionRequiresDesktop,
    HistoryTrackLayoutUnavailable,
    HistoryUnavailable,
    InactiveSetting,
    InvalidDataSpaceTarget,
    InvalidHistoryCursor,
    InvalidHistoryDateRange,
    InvalidLocalFilePath,
    InvalidPlotMetric,
    InvalidPoint,
    InvalidQueryCursor,
    InvalidRange,
    InvalidRequest,
    InvalidSettingType,
    InvalidSettingValue,
    InvalidTimeFilter,
    MapboxTokenRequired,
    MapPresentationStale,
    MapPresentationSuperseded,
    MapPresentationTimedOut,
    NoLoadedNavPoints,
    NoPlotSeriesInTrack,
    NoPlotSeriesSamples,
    NoSkyTrailReports,
    NoVisibleMapGeometry,
    NoVisiblePlotTime,
    PlotPresentationStale,
    PlotPresentationSuperseded,
    PlotPresentationTimedOut,
    PlotTimeUnrepresentable,
    QueryColumnsTooLarge,
    QueryHighlightsDisabled,
    QueryJobNotFound,
    QueryNotComplete,
    QueryResultsUnavailable,
    RecordingNotFound,
    ReplyTooLarge,
    RequestTooLarge,
    ShuttingDown,
    StaleQueryResults,
    StaleSession,
    StaleTrack,
    UnknownPlotComponent,
    UnknownPlotSeries,
    UnreadableFile,
    UnrecognizedLogFormat,
    UnsupportedFileExtension,
    UnsupportedMapTarget,
    UnsupportedRecording,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum NumericObservation {
    Finite { value: f64 },
    Missing,
    NonFinite,
}

impl From<Option<f64>> for NumericObservation {
    fn from(value: Option<f64>) -> Self {
        match value {
            Some(value) if value.is_finite() => Self::Finite { value },
            Some(_) => Self::NonFinite,
            None => Self::Missing,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Recordings {
    pub recordings: Vec<Recording>,
    pub next_after: Option<RecordingReference>,
}

impl Recordings {
    pub(crate) fn new(page: &RecordingPage<'_>, session: Uuid, name_template: &str) -> Self {
        Self {
            recordings: page
                .recordings
                .iter()
                .map(|summary| Recording::new(summary, session, name_template))
                .collect(),
            next_after: page.next_after.map(|number| RecordingReference {
                session,
                number: number.into(),
            }),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Recording {
    pub id: RecordingReference,
    pub display_name: String,
    pub filename: String,
    pub title: Option<String>,
    pub device: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub metadata_truncated: bool,
    pub time_range: Option<TimeRange>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub time_range_unrepresentable: bool,
    pub track_count: usize,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TimeRange {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

impl From<LoadedTimeRange> for TimeRange {
    fn from(LoadedTimeRange { start, end }: LoadedTimeRange) -> Self {
        Self { start, end }
    }
}

impl TimeRange {
    pub fn rfc3339(self) -> Option<Self> {
        Some(Self {
            start: self::rfc3339_bound(self.start)?,
            end: self::rfc3339_bound(self.end)?,
        })
    }

    pub fn from_unix_seconds(range: &RangeInclusive<f64>) -> Option<Self> {
        if range.is_empty() {
            return None;
        }
        let from_seconds = |seconds: f64| {
            let elapsed =
                TimeDelta::from_std(Duration::try_from_secs_f64(seconds.abs()).ok()?).ok()?;
            let offset = if seconds.is_sign_negative() {
                -elapsed
            } else {
                elapsed
            };
            DateTime::UNIX_EPOCH.checked_add_signed(offset)
        };
        Self {
            start: from_seconds(*range.start())?,
            end: from_seconds(*range.end())?,
        }
        .rfc3339()
    }
}

pub(crate) fn rfc3339_bound(time: DateTime<Utc>) -> Option<DateTime<Utc>> {
    const RFC3339_YEARS: RangeInclusive<i32> = 0..=9_999;
    RFC3339_YEARS.contains(&time.year()).then_some(time)
}

impl Recording {
    pub(crate) fn new(
        recording: &RecordingSummary<'_>,
        session: Uuid,
        name_template: &str,
    ) -> Self {
        let fields = recording.name_fields;
        let (name, truncated) = gt_fmt::render_name_template_prefix(
            name_template,
            &fields,
            MAX_METADATA_JSON_BYTES - JSON_QUOTE_BYTES,
        );
        let mut metadata = MetadataPreview { truncated };
        let display_name = metadata.prefix(&name).to_owned();
        let filename = metadata.prefix(fields.filename).to_owned();
        let title = fields.title.map(|value| metadata.prefix(value).to_owned());
        let device = fields.device.map(|value| metadata.prefix(value).to_owned());
        let time_range = recording
            .time_range
            .map(TimeRange::from)
            .and_then(TimeRange::rfc3339);
        Self {
            id: RecordingReference {
                session,
                number: recording.id.into(),
            },
            display_name,
            filename,
            title,
            device,
            metadata_truncated: metadata.truncated,
            time_range,
            time_range_unrepresentable: recording.time_range.is_some() && time_range.is_none(),
            track_count: recording.track_count,
        }
    }
}

struct MetadataPreview {
    truncated: bool,
}

impl MetadataPreview {
    fn prefix<'a>(&mut self, text: &'a str) -> &'a str {
        let mut upper = text.len().min(MAX_METADATA_JSON_BYTES - JSON_QUOTE_BYTES);
        let candidate = text
            .get(..text.floor_char_boundary(upper))
            .unwrap_or_default();
        let prefix = if Frame::encode(&candidate, MAX_METADATA_JSON_BYTES).is_ok() {
            candidate
        } else {
            let mut lower = 0;
            while lower < upper {
                let middle = lower + (upper - lower).div_ceil(2);
                let candidate = text
                    .get(..text.floor_char_boundary(middle))
                    .unwrap_or_default();
                if Frame::encode(&candidate, MAX_METADATA_JSON_BYTES).is_ok() {
                    lower = middle;
                } else {
                    upper = middle - 1;
                }
            }
            text.get(..text.floor_char_boundary(lower))
                .unwrap_or_default()
        };
        self.truncated |= prefix.len() < text.len();
        prefix
    }
}

const JSON_QUOTE_BYTES: usize = 2;
// Four strings use one fifth each. The remaining fifth covers the row and page structure.
const MAX_METADATA_JSON_BYTES: usize = MAX_REPLY_BYTES / MAX_RECORDINGS_PER_PAGE / 5;
pub const MAX_VISIBILITY_TRACKS: usize = 24;

#[cfg(test)]
mod tests {
    use chrono::{DateTime, TimeDelta, Utc};
    use uuid::Uuid;

    use super::{
        DataSpaceSpan, DataSpaceTarget, ErrorCode, RecordingReference, TimeRange, TrackReference,
    };

    #[test]
    fn fractional_unix_seconds_on_either_side_of_the_epoch_serialize_as_utc() {
        let range = TimeRange::from_unix_seconds(&(-0.125..=0.25)).unwrap();
        assert_eq!(
            serde_json::to_value(range).unwrap(),
            serde_json::json!({
                "start": "1969-12-31T23:59:59.875Z",
                "end": "1970-01-01T00:00:00.250Z"
            })
        );
    }

    #[test]
    fn unix_seconds_outside_the_rfc3339_years_or_numeric_range_are_rejected() {
        for range in [0.0..=1e12, -1e12..=0.0, 0.0..=f64::INFINITY, f64::NAN..=0.0] {
            assert_eq!(TimeRange::from_unix_seconds(&range), None);
        }
    }

    fn track() -> TrackReference {
        TrackReference {
            recording: RecordingReference {
                session: Uuid::nil(),
                number: 1,
            },
            index: 0,
            revision: 0,
        }
    }

    fn base() -> DateTime<Utc> {
        DateTime::from_timestamp(1_705_320_000, 0).unwrap()
    }

    #[test]
    fn a_data_space_target_covers_a_moment_or_a_span() {
        let moment = base() + TimeDelta::seconds(2);
        let later = base() + TimeDelta::seconds(4);
        let target = |time, start, end| DataSpaceTarget {
            track: track(),
            time,
            start,
            end,
            series: None,
        };

        assert_eq!(
            target(Some(moment), None, None).span(),
            Ok(DataSpaceSpan::Time(moment))
        );
        assert_eq!(
            target(None, Some(moment), Some(later)).span(),
            Ok(DataSpaceSpan::Range {
                start: moment,
                end: later,
            })
        );
    }

    #[test]
    fn a_data_space_target_without_one_span_is_rejected() {
        let moment = base() + TimeDelta::seconds(2);
        let later = base() + TimeDelta::seconds(4);
        let target = |time, start, end| DataSpaceTarget {
            track: track(),
            time,
            start,
            end,
            series: None,
        };

        for target in [
            target(None, None, None),
            target(Some(moment), Some(moment), None),
            target(None, Some(moment), None),
            target(None, None, Some(later)),
            target(None, Some(later), Some(moment)),
        ] {
            assert_eq!(target.span(), Err(ErrorCode::InvalidDataSpaceTarget));
        }
    }

    #[test]
    fn the_points_that_cover_a_span_are_the_points_within_it() {
        let times: Vec<_> = (0..5)
            .map(|index| base() + TimeDelta::seconds(index))
            .collect();

        assert_eq!(
            super::points_covering(
                times.iter().copied(),
                base() + TimeDelta::seconds(1)..=base() + TimeDelta::seconds(3),
            ),
            Some(1..4)
        );
        assert_eq!(
            super::points_covering(
                times.iter().copied(),
                base() + TimeDelta::seconds(2)..=base() + TimeDelta::seconds(2),
            ),
            Some(2..3)
        );
    }

    #[test]
    fn the_points_that_cover_a_span_without_any_enclose_it() {
        let times: Vec<_> = (0..5)
            .map(|index| base() + TimeDelta::seconds(index))
            .collect();

        assert_eq!(
            super::points_covering(
                times.iter().copied(),
                base() + TimeDelta::milliseconds(1_500)..=base() + TimeDelta::milliseconds(1_600),
            ),
            Some(1..3)
        );
    }

    #[test]
    fn a_span_outside_the_points_covers_none() {
        let times: Vec<_> = (0..5)
            .map(|index| base() + TimeDelta::seconds(index))
            .collect();

        assert_eq!(
            super::points_covering(
                times.iter().copied(),
                base() - TimeDelta::seconds(1)..=base() - TimeDelta::seconds(1),
            ),
            None
        );
        assert_eq!(
            super::points_covering(
                times.iter().copied(),
                base() + TimeDelta::seconds(9)..=base() + TimeDelta::seconds(9),
            ),
            None
        );
    }

    #[test]
    fn the_points_that_enclose_a_span_are_the_ones_nearest_it_in_time() {
        // A track holds its fixes in recording order, so a backward time step
        // leaves a fix out of time order.
        let times = [
            base(),
            base() + TimeDelta::seconds(10),
            base() + TimeDelta::seconds(5),
        ];

        assert_eq!(
            super::points_covering(
                times.into_iter(),
                base() + TimeDelta::seconds(6)..=base() + TimeDelta::seconds(9),
            ),
            Some(1..3)
        );
    }

    #[test]
    fn the_points_of_a_channel_match_follow_its_sample_times() {
        let first = base().timestamp() as f64;
        let fixes = [first, first + 1.0];

        assert_eq!(
            super::points_within_channel_times(fixes.into_iter(), &[first + 0.5]),
            Ok(0..2)
        );
        assert_eq!(
            super::points_within_channel_times(fixes.into_iter(), &[first + 500.0]),
            Err(ErrorCode::ChannelMatchOutsideTrack)
        );
        assert_eq!(
            super::points_within_channel_times(fixes.into_iter(), &[]),
            Err(ErrorCode::ChannelMatchOutsideTrack)
        );
    }
}
