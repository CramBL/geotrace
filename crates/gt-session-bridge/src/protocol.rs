use std::num::NonZeroUsize;
use std::ops::{Range, RangeInclusive};

use gt_loaded_files::{
    LoadedFileEntry, LoadedFilesView, MAX_RECORDINGS_PER_PAGE, RecordingPage, RecordingSummary,
    SessionTrackRef,
};
use gt_types::{TimeRange as LoadedTimeRange, TrackIdx, TrackRef};
use gt_ui_types::{CalloutPane, CalloutScope};
use jiff::{SignedDuration, Timestamp};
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
use crate::rfc3339;
use crate::session_state::{OpenPanel, PanelOpenState, SessionPanel, SessionState};
use crate::session_view::SetSessionView;
use crate::settings::{SetSetting, SettingInfo, SettingKey, SettingSelection};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "method", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    ApplyProcessing(ApplyProcessing),
    CancelQuery(QueryJobRequest),
    CheckQuery(QueryText),
    ClearCallouts(ClearCallouts),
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
    Ping(Ping),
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
    /// The label the badge of the callout shows.
    #[serde(default)]
    pub label: Option<String>,
    /// Whether the map moves its camera to the target. The camera moves
    /// unless the request says otherwise.
    #[serde(default = "the_camera_moves")]
    pub move_camera: bool,
    /// Whether the callouts the map holds stay when the new one is placed.
    #[serde(default)]
    pub keep_existing: bool,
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
    /// The label the badge of the callout shows.
    #[serde(default)]
    pub label: Option<String>,
    /// Whether the plot moves its viewport to the target. The viewport moves
    /// unless the request says otherwise.
    #[serde(default = "the_camera_moves")]
    pub move_camera: bool,
    /// Whether the callouts the plot holds stay when the new one is placed.
    #[serde(default)]
    pub keep_existing: bool,
}

/// A request to place a callout on a pane.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Ping {
    pub target: PingTarget,
    /// The label the badge of the callout shows.
    #[serde(default)]
    pub label: Option<String>,
    /// Whether the pane moves its camera to the target. The camera stays
    /// unless the request says otherwise.
    #[serde(default)]
    pub move_camera: bool,
    /// Whether the callout stays until it is dismissed. A ping with a label
    /// stays, and a ping without one is an arrival ping alone.
    #[serde(default)]
    pub persistent: Option<bool>,
    /// Whether the pings of the pane stay when the new one is placed. They
    /// stay unless the request names otherwise.
    #[serde(default)]
    pub keep_existing: Option<bool>,
}

/// What a ping marks, and the pane that draws it.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PingTarget {
    /// A recorded point of a track on the map.
    MapPoint { track: TrackReference, point: usize },
    /// A range of the recorded points of a track on the map. The range covers
    /// the whole track when it gives no bound.
    MapPointRange {
        track: TrackReference,
        start: Option<usize>,
        end: Option<usize>,
    },
    /// A position on the map that no track owns.
    MapPosition {
        latitude_deg: f64,
        longitude_deg: f64,
    },
    /// A retained query match on the map.
    MapQueryMatch {
        job: QueryJobId,
        query: usize,
        matched: QueryMatchPosition,
    },
    /// A retained query match on the plot.
    PlotQueryMatch {
        job: QueryJobId,
        query: usize,
        matched: QueryMatchPosition,
    },
    /// A moment of a track on the plot.
    PlotTime {
        track: TrackReference,
        #[serde(with = "rfc3339")]
        #[cfg_attr(feature = "schema", schemars(with = "rfc3339::TimestampSchema"))]
        time: Timestamp,
        /// The series the moment points at.
        series: Option<String>,
    },
    /// A span of the time of a track on the plot.
    PlotTimeRange {
        track: TrackReference,
        #[serde(with = "rfc3339")]
        #[cfg_attr(feature = "schema", schemars(with = "rfc3339::TimestampSchema"))]
        start: Timestamp,
        #[serde(with = "rfc3339")]
        #[cfg_attr(feature = "schema", schemars(with = "rfc3339::TimestampSchema"))]
        end: Timestamp,
        /// The series the span points at.
        series: Option<String>,
    },
}

/// A request to remove the callouts of a pane.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ClearCallouts {
    /// The panes the callouts are removed from.
    pub pane: CalloutScope,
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
    #[serde(
        default,
        serialize_with = "rfc3339::serialize_option",
        deserialize_with = "rfc3339::deserialize_option"
    )]
    #[cfg_attr(
        feature = "schema",
        schemars(with = "Option<rfc3339::TimestampSchema>")
    )]
    pub time: Option<Timestamp>,
    /// The first moment of the span.
    #[serde(
        default,
        serialize_with = "rfc3339::serialize_option",
        deserialize_with = "rfc3339::deserialize_option"
    )]
    #[cfg_attr(
        feature = "schema",
        schemars(with = "Option<rfc3339::TimestampSchema>")
    )]
    pub start: Option<Timestamp>,
    /// The last moment of the span.
    #[serde(
        default,
        serialize_with = "rfc3339::serialize_option",
        deserialize_with = "rfc3339::deserialize_option"
    )]
    #[cfg_attr(
        feature = "schema",
        schemars(with = "Option<rfc3339::TimestampSchema>")
    )]
    pub end: Option<Timestamp>,
    /// The series the target points at.
    /// The plot enables it beside the metrics the request lists.
    #[serde(default)]
    pub series: Option<String>,
}

/// The span of a data-space target: one moment, or a span of moments.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DataSpaceSpan {
    Range { start: Timestamp, end: Timestamp },
    Time(Timestamp),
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

    /// The points of the track that cover a data-space target's span.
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
        let points = loaded
            .points_covering_instant_span(
                gt_types::chrono_timestamp(start)..=gt_types::chrono_timestamp(end),
            )
            .ok_or(ErrorCode::DataSpaceTargetOutsideTrack)?;
        Ok((track, points))
    }

    /// The points of the track that cover a channel match's sample times.
    pub fn resolve_channel_times(
        self,
        files: LoadedFilesView<'_>,
        session: Uuid,
        times: &[f64],
    ) -> Result<(TrackRef, Range<usize>), ErrorCode> {
        let track = self.resolve(files, session)?;
        let loaded = track.resolve(files.files()).ok_or(ErrorCode::StaleTrack)?;
        let points = loaded
            .points_covering_channel_times(times)
            .ok_or(ErrorCode::ChannelMatchOutsideTrack)?;
        Ok((track, points))
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Reply {
    CalloutPlaced {
        pane: CalloutPane,
    },
    CalloutsCleared {
        pane: CalloutScope,
        cleared: usize,
    },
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
    InvalidPosition,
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
    TrackNotOnShow,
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
    #[serde(with = "rfc3339")]
    pub start: Timestamp,
    #[serde(with = "rfc3339")]
    pub end: Timestamp,
}

impl From<LoadedTimeRange> for TimeRange {
    fn from(LoadedTimeRange { start, end }: LoadedTimeRange) -> Self {
        Self {
            start: gt_types::jiff_timestamp(start),
            end: gt_types::jiff_timestamp(end),
        }
    }
}

impl TimeRange {
    pub fn from_loaded_rfc3339(LoadedTimeRange { start, end }: LoadedTimeRange) -> Option<Self> {
        Self {
            start: gt_types::try_jiff_timestamp(start)?,
            end: gt_types::try_jiff_timestamp(end)?,
        }
        .rfc3339()
    }

    pub fn rfc3339(self) -> Option<Self> {
        Some(Self {
            start: rfc3339::rfc3339_bound(self.start)?,
            end: rfc3339::rfc3339_bound(self.end)?,
        })
    }

    pub fn from_unix_seconds(range: &RangeInclusive<f64>) -> Option<Self> {
        if range.is_empty() {
            return None;
        }
        let from_seconds = |seconds: f64| {
            let offset = SignedDuration::try_from_secs_f64(seconds).ok()?;
            Timestamp::UNIX_EPOCH.checked_add(offset).ok()
        };
        Self {
            start: from_seconds(*range.start())?,
            end: from_seconds(*range.end())?,
        }
        .rfc3339()
    }
}

/// The camera of a pane moves to the target of a request that does not say
/// otherwise.
fn the_camera_moves() -> bool {
    true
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
            .and_then(TimeRange::from_loaded_rfc3339);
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
    use gt_loaded_files::{FileHistory, LoadedFiles};
    use gt_test_utils::{fixtures, track_fixtures};
    use gt_types::{FileIdx, TrackIdx, TrackRef};
    use jiff::{SignedDuration, Timestamp};
    use uuid::Uuid;

    use super::{
        DataSpaceSpan, DataSpaceTarget, ErrorCode, PingTarget, RecordingReference, TimeRange,
        TrackReference,
    };

    #[test]
    fn a_ping_target_leaves_its_optional_fields_out() {
        let track = serde_json::json!({
            "recording": {"session": Uuid::nil(), "number": 0},
            "index": 0,
            "revision": 0,
        });
        let range: PingTarget = serde_json::from_value(serde_json::json!({
            "kind": "map_point_range",
            "track": track,
        }))
        .unwrap();
        assert!(matches!(
            range,
            PingTarget::MapPointRange {
                start: None,
                end: None,
                ..
            }
        ));

        let moment: PingTarget = serde_json::from_value(serde_json::json!({
            "kind": "plot_time",
            "track": track,
            "time": "2026-02-01T14:00:00Z",
        }))
        .unwrap();
        assert!(matches!(moment, PingTarget::PlotTime { series: None, .. }));
    }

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

    /// A channel match whose sample times lie outside the track's fixes
    /// returns `ErrorCode::ChannelMatchOutsideTrack`. The track builder
    /// slices every channel to the time range of the track that owns it, so a
    /// recording holds no such match, and the track here is built by hand.
    #[test]
    fn a_channel_match_outside_the_track_answers_that_the_track_holds_no_point() {
        let base = Timestamp::UNIX_EPOCH;
        let points = fixtures::nav_points_from(gt_types::chrono_timestamp(base), 4, 60);
        let track = track_fixtures::loaded_track_with_points(points);
        let mut files = LoadedFiles::new();
        files.push(
            track_fixtures::loaded_file_with_tracks(vec![track]),
            FileHistory::None,
        );

        let session = Uuid::nil();
        let track_ref = TrackRef::new(FileIdx::new(0), TrackIdx::new(0));
        let session_ref = files
            .view()
            .session_track_ref(track_ref)
            .expect("the loaded file holds the track");
        let reference = TrackReference::new(session, session_ref);
        let outside = (base + SignedDuration::from_hours(1)).as_second() as f64;

        assert_eq!(
            reference
                .resolve_channel_times(files.view(), session, &[outside])
                .err(),
            Some(ErrorCode::ChannelMatchOutsideTrack)
        );
    }

    fn base() -> Timestamp {
        Timestamp::from_second(1_705_320_000).unwrap()
    }

    #[test]
    fn a_data_space_target_covers_a_moment_or_a_span() {
        let moment = base() + SignedDuration::from_secs(2);
        let later = base() + SignedDuration::from_secs(4);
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
        let moment = base() + SignedDuration::from_secs(2);
        let later = base() + SignedDuration::from_secs(4);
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
}
