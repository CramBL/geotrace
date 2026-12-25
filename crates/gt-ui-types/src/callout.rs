use std::str::FromStr;

use gt_filter::GlobalFilter;
use gt_types::{FixRef, Latitude, LoadedFile, Longitude, TimeRange, TrackRef};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::series_value::SeriesValue;
use crate::visibility::TrackDataVisibility;

#[derive(
    Debug,
    Clone,
    Copy,
    Eq,
    Hash,
    PartialEq,
    strum::Display,
    strum::EnumString,
    serde::Serialize,
    serde::Deserialize,
)]
#[strum(serialize_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum CalloutPane {
    Map,
    Plot,
}

impl CalloutPane {
    const MAP_NAME: &'static str = "map";
    const PLOT_NAME: &'static str = "plot";
}

/// The panes a callout operation applies to.
///
/// A request uses the pane names of the map and the plot: `both`, `map` or
/// `plot`.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum CalloutScope {
    Both,
    Pane(CalloutPane),
}

impl CalloutScope {
    /// The panes the scope covers.
    pub fn panes(self) -> Vec<CalloutPane> {
        match self {
            Self::Both => vec![CalloutPane::Map, CalloutPane::Plot],
            Self::Pane(pane) => vec![pane],
        }
    }
}

impl Serialize for CalloutScope {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Both => serializer.serialize_str(BOTH_PANES_NAME),
            Self::Pane(pane) => serializer.collect_str(pane),
        }
    }
}

impl<'de> Deserialize<'de> for CalloutScope {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        if name == BOTH_PANES_NAME {
            return Ok(Self::Both);
        }
        match CalloutPane::from_str(&name) {
            Ok(pane) => Ok(Self::Pane(pane)),
            Err(_) => Err(<D::Error as serde::de::Error>::unknown_variant(
                &name,
                &SCOPE_NAMES,
            )),
        }
    }
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for CalloutScope {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "CalloutScope".into()
    }

    fn json_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        let names: Vec<&str> = SCOPE_NAMES.to_vec();
        schemars::json_schema!({
            "type": "string",
            "enum": names,
        })
    }
}

/// A callout's identity within a session.
///
/// The ids rise with the order the callouts were added, so the callouts a
/// pane draws keep that order between frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CalloutId(u64);

impl CalloutId {
    fn new(value: u64) -> Self {
        Self(value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CalloutTarget {
    /// A recorded point on the map.
    MapPoint(FixRef),
    /// A position on the map that no track owns.
    MapPosition {
        latitude: Latitude,
        longitude: Longitude,
    },
    /// A stretch of a track's recorded points on the map.
    MapRange {
        track: TrackRef,
        /// First recorded point of the stretch.
        start: usize,
        /// One past the last recorded point of the stretch.
        end: usize,
    },
    /// A value of a track's series on the plot.
    PlotPoint {
        track: TrackRef,
        series_value: SeriesValue,
    },
    /// A span of a track's time on the plot.
    PlotRange { track: TrackRef, time: TimeRange },
}

impl CalloutTarget {
    pub fn pane(&self) -> CalloutPane {
        match self {
            Self::MapPoint(_) | Self::MapPosition { .. } | Self::MapRange { .. } => {
                CalloutPane::Map
            }
            Self::PlotPoint { .. } | Self::PlotRange { .. } => CalloutPane::Plot,
        }
    }

    /// The track the callout marks, or `None` for a position no track owns.
    pub fn track(&self) -> Option<TrackRef> {
        match self {
            Self::MapPoint(fix) => Some(fix.track),
            Self::MapPosition { .. } => None,
            Self::MapRange { track, .. }
            | Self::PlotPoint { track, .. }
            | Self::PlotRange { track, .. } => Some(*track),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalloutLifetime {
    /// The callout gives way to the next framing callout of its pane.
    Framing,
    /// The callout stays until it is dismissed.
    Persistent,
    /// The callout gives way to the next transient callout of its pane,
    /// unless the caller adds the new one beside it.
    Transient,
}

/// What the badge of a callout shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CalloutBadge {
    /// The callout draws its focus box alone, because the pane shows the
    /// information of its target elsewhere.
    Absent,
    /// The badge shows only the button that dismisses the callout.
    DismissOnly,
    /// The badge shows the label of the callout and the button that dismisses
    /// it.
    WithLabel(String),
}

impl CalloutBadge {
    /// The badge of a callout that a request names with a label.
    ///
    /// A request without a label gets the badge that shows only the dismiss
    /// button.
    pub fn of_label(label: Option<String>) -> Self {
        label.map_or(Self::DismissOnly, Self::WithLabel)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Callout {
    id: CalloutId,
    target: CalloutTarget,
    badge: CalloutBadge,
    lifetime: CalloutLifetime,
}

impl Callout {
    fn new(
        id: CalloutId,
        target: CalloutTarget,
        badge: CalloutBadge,
        lifetime: CalloutLifetime,
    ) -> Self {
        Self {
            id,
            target,
            badge,
            lifetime,
        }
    }

    pub fn id(&self) -> CalloutId {
        self.id
    }

    pub fn target(&self) -> &CalloutTarget {
        &self.target
    }

    pub fn badge(&self) -> &CalloutBadge {
        &self.badge
    }

    pub fn lifetime(&self) -> CalloutLifetime {
        self.lifetime
    }
}

#[derive(Debug, Default)]
pub struct CalloutStore {
    map: Vec<Callout>,
    plot: Vec<Callout>,
    last_id: u64,
}

impl CalloutStore {
    /// A transient callout gives way to the pane's previous transient callout,
    /// and a framing callout gives way to the pane's previous framing callout.
    /// A persistent callout keeps the other callouts of the pane.
    pub fn add(
        &mut self,
        target: CalloutTarget,
        badge: CalloutBadge,
        lifetime: CalloutLifetime,
    ) -> CalloutId {
        let pane = target.pane();
        let list = self.list_mut(pane);
        if lifetime != CalloutLifetime::Persistent {
            list.retain(|callout| callout.lifetime() != lifetime);
        }
        self.add_keeping_the_others(target, badge, lifetime)
    }

    /// Adds a callout and keeps every other callout of its pane.
    pub fn add_keeping_the_others(
        &mut self,
        target: CalloutTarget,
        badge: CalloutBadge,
        lifetime: CalloutLifetime,
    ) -> CalloutId {
        self.last_id += 1;
        let id = CalloutId::new(self.last_id);
        let pane = target.pane();
        self.list_mut(pane)
            .push(Callout::new(id, target, badge, lifetime));
        id
    }

    pub fn dismiss(&mut self, id: CalloutId) {
        self.map.retain(|callout| callout.id() != id);
        self.plot.retain(|callout| callout.id() != id);
    }

    /// Removes every callout of a pane and returns how many were there.
    pub fn clear(&mut self, pane: CalloutPane) -> usize {
        let list = self.list_mut(pane);
        let count = list.len();
        list.clear();
        count
    }

    /// Removes every callout of a pane except its framing callout.
    pub fn clear_non_framing_callouts(&mut self, pane: CalloutPane) {
        self.list_mut(pane)
            .retain(|callout| callout.lifetime() == CalloutLifetime::Framing);
    }

    pub fn clear_framing_callout(&mut self, pane: CalloutPane) {
        self.list_mut(pane)
            .retain(|callout| callout.lifetime() != CalloutLifetime::Framing);
    }

    /// The callouts of a pane whose track is loaded, on show, and within the
    /// global filter.
    pub fn visible<'a>(
        &'a self,
        pane: CalloutPane,
        files: &[LoadedFile],
        visibility: &TrackDataVisibility,
        filter: &GlobalFilter,
    ) -> impl Iterator<Item = &'a Callout> {
        self.list(pane).iter().filter(move |callout| {
            callout.target().track().is_none_or(|track| {
                crate::visibility::track_in_scope(files, visibility, filter, track).is_some()
            })
        })
    }

    fn list_mut(&mut self, pane: CalloutPane) -> &mut Vec<Callout> {
        match pane {
            CalloutPane::Map => &mut self.map,
            CalloutPane::Plot => &mut self.plot,
        }
    }

    fn list(&self, pane: CalloutPane) -> &[Callout] {
        match pane {
            CalloutPane::Map => &self.map,
            CalloutPane::Plot => &self.plot,
        }
    }
}

/// The name a scope covering both panes carries in a request.
const BOTH_PANES_NAME: &str = "both";

/// The scope of a request, with the names `both`, `map` and `plot`.
const SCOPE_NAMES: [&str; 3] = [
    BOTH_PANES_NAME,
    CalloutPane::MAP_NAME,
    CalloutPane::PLOT_NAME,
];

#[cfg(test)]
mod tests {
    use gt_types::{FileIdx, Latitude, LoadedFile, Longitude, PointIdx, TrackIdx};
    use jiff::SignedDuration;

    use super::*;
    use crate::test_util;

    fn fixture() -> (Vec<LoadedFile>, TrackDataVisibility, GlobalFilter) {
        let files = test_util::one_track_file();
        let visibility = TrackDataVisibility::from_loaded(&files);
        (files, visibility, GlobalFilter::default())
    }

    fn map_point() -> CalloutTarget {
        CalloutTarget::MapPoint(FixRef::new(test_util::track0(), PointIdx::new(0)))
    }

    fn plot_point() -> CalloutTarget {
        CalloutTarget::PlotPoint {
            track: test_util::track0(),
            series_value: SeriesValue {
                time: test_util::start(),
                value: 1.0,
            },
        }
    }

    #[test]
    fn a_callout_lands_in_the_pane_its_target_names() {
        let (files, visibility, filter) = fixture();
        let mut store = CalloutStore::default();
        store.add(
            map_point(),
            CalloutBadge::DismissOnly,
            CalloutLifetime::Persistent,
        );
        store.add(
            plot_point(),
            CalloutBadge::DismissOnly,
            CalloutLifetime::Persistent,
        );

        let map = store
            .visible(CalloutPane::Map, &files, &visibility, &filter)
            .collect::<Vec<_>>();
        let plot = store
            .visible(CalloutPane::Plot, &files, &visibility, &filter)
            .collect::<Vec<_>>();
        assert_eq!(map.len(), 1);
        assert_eq!(plot.len(), 1);
        assert_eq!(map[0].target(), &map_point());
        assert_eq!(plot[0].target(), &plot_point());
    }

    #[test]
    fn the_callouts_of_a_pane_keep_the_order_they_were_added_in() {
        let (files, visibility, filter) = fixture();
        let mut store = CalloutStore::default();
        let first = store.add(
            map_point(),
            CalloutBadge::DismissOnly,
            CalloutLifetime::Persistent,
        );
        let second = store.add(
            map_point(),
            CalloutBadge::DismissOnly,
            CalloutLifetime::Persistent,
        );

        let map = store
            .visible(CalloutPane::Map, &files, &visibility, &filter)
            .collect::<Vec<_>>();
        assert_eq!(
            map.iter().map(|callout| callout.id()).collect::<Vec<_>>(),
            vec![first, second]
        );
    }

    #[test]
    fn a_callout_keeps_the_badge_it_was_added_with() {
        let (files, visibility, filter) = fixture();
        let mut store = CalloutStore::default();
        store.add(
            map_point(),
            CalloutBadge::WithLabel(String::from("Fix 12")),
            CalloutLifetime::Persistent,
        );

        let map = store
            .visible(CalloutPane::Map, &files, &visibility, &filter)
            .collect::<Vec<_>>();
        assert_eq!(map.len(), 1);
        assert_eq!(
            map[0].badge(),
            &CalloutBadge::WithLabel(String::from("Fix 12"))
        );
    }

    #[test]
    fn a_transient_callout_gives_way_to_the_previous_one() {
        let (files, visibility, filter) = fixture();
        let mut store = CalloutStore::default();
        store.add(
            map_point(),
            CalloutBadge::DismissOnly,
            CalloutLifetime::Persistent,
        );
        store.add(
            map_point(),
            CalloutBadge::DismissOnly,
            CalloutLifetime::Transient,
        );
        store.add(
            map_point(),
            CalloutBadge::DismissOnly,
            CalloutLifetime::Transient,
        );

        let map = store
            .visible(CalloutPane::Map, &files, &visibility, &filter)
            .collect::<Vec<_>>();
        assert_eq!(map.len(), 2);
        assert_eq!(
            map.iter()
                .filter(|callout| callout.lifetime() == CalloutLifetime::Transient)
                .count(),
            1
        );
    }

    #[test]
    fn a_framing_callout_gives_way_to_the_previous_one() {
        let (files, visibility, filter) = fixture();
        let mut store = CalloutStore::default();
        store.add(
            map_point(),
            CalloutBadge::DismissOnly,
            CalloutLifetime::Persistent,
        );
        store.add(
            map_point(),
            CalloutBadge::DismissOnly,
            CalloutLifetime::Framing,
        );
        store.add(
            map_point(),
            CalloutBadge::DismissOnly,
            CalloutLifetime::Framing,
        );

        let map = store
            .visible(CalloutPane::Map, &files, &visibility, &filter)
            .collect::<Vec<_>>();
        assert_eq!(map.len(), 2);
        assert_eq!(
            map.iter()
                .filter(|callout| callout.lifetime() == CalloutLifetime::Framing)
                .count(),
            1
        );
    }

    #[test]
    fn dismissing_a_callout_leaves_the_others() {
        let (files, visibility, filter) = fixture();
        let mut store = CalloutStore::default();
        let dismissed = store.add(
            map_point(),
            CalloutBadge::DismissOnly,
            CalloutLifetime::Persistent,
        );
        store.add(
            map_point(),
            CalloutBadge::DismissOnly,
            CalloutLifetime::Persistent,
        );
        store.dismiss(dismissed);

        let map = store
            .visible(CalloutPane::Map, &files, &visibility, &filter)
            .collect::<Vec<_>>();
        assert_eq!(map.len(), 1);
        assert_ne!(map[0].id(), dismissed);
    }

    #[test]
    fn clearing_a_pane_leaves_the_other_pane() {
        let (files, visibility, filter) = fixture();
        let mut store = CalloutStore::default();
        store.add(
            map_point(),
            CalloutBadge::DismissOnly,
            CalloutLifetime::Persistent,
        );
        store.add(
            plot_point(),
            CalloutBadge::DismissOnly,
            CalloutLifetime::Persistent,
        );
        store.clear(CalloutPane::Map);

        assert_eq!(
            store
                .visible(CalloutPane::Map, &files, &visibility, &filter)
                .count(),
            0
        );
        assert_eq!(
            store
                .visible(CalloutPane::Plot, &files, &visibility, &filter)
                .count(),
            1
        );
    }

    #[test]
    fn clearing_the_framing_callout_leaves_the_other_callouts() {
        let (files, visibility, filter) = fixture();
        let mut store = CalloutStore::default();
        store.add(
            map_point(),
            CalloutBadge::DismissOnly,
            CalloutLifetime::Persistent,
        );
        store.add(
            map_point(),
            CalloutBadge::DismissOnly,
            CalloutLifetime::Framing,
        );
        store.clear_framing_callout(CalloutPane::Map);

        let map = store
            .visible(CalloutPane::Map, &files, &visibility, &filter)
            .collect::<Vec<_>>();
        assert_eq!(map.len(), 1);
        assert_eq!(map[0].lifetime(), CalloutLifetime::Persistent);
    }

    enum TrackOutOfScope {
        Hidden,
        Unloaded,
        FilteredOut,
    }

    #[rstest::rstest]
    #[case::hidden_track(TrackOutOfScope::Hidden)]
    #[case::unloaded_track(TrackOutOfScope::Unloaded)]
    #[case::filtered_out_track(TrackOutOfScope::FilteredOut)]
    fn a_callout_of_a_track_that_is_not_on_show_is_not_visible(#[case] scope: TrackOutOfScope) {
        let (files, mut visibility, mut filter) = fixture();
        let target = match scope {
            TrackOutOfScope::Hidden => {
                visibility.files[0].enabled = false;
                map_point()
            }
            TrackOutOfScope::Unloaded => CalloutTarget::MapPoint(FixRef::new(
                TrackRef::new(FileIdx::new(9), TrackIdx::new(0)),
                PointIdx::new(0),
            )),
            TrackOutOfScope::FilteredOut => {
                filter.set_time_bounds(
                    Some(test_util::start() + SignedDuration::from_hours(1)),
                    Some(test_util::start() + SignedDuration::from_hours(2)),
                );
                map_point()
            }
        };
        let mut store = CalloutStore::default();
        store.add(
            target,
            CalloutBadge::DismissOnly,
            CalloutLifetime::Persistent,
        );

        assert_eq!(
            store
                .visible(CalloutPane::Map, &files, &visibility, &filter)
                .count(),
            0
        );
    }

    #[test]
    fn the_scope_names_match_the_names_the_panes_serialize() {
        for (pane, name) in [
            (CalloutPane::Map, CalloutPane::MAP_NAME),
            (CalloutPane::Plot, CalloutPane::PLOT_NAME),
        ] {
            assert_eq!(pane.to_string(), name);
            assert!(
                SCOPE_NAMES.contains(&name),
                "the scope names {SCOPE_NAMES:?} hold no name for the pane {name:?}"
            );
        }
    }

    #[test]
    fn adding_a_callout_keeps_the_others() {
        let (files, visibility, filter) = fixture();
        let mut store = CalloutStore::default();
        store.add(
            map_point(),
            CalloutBadge::DismissOnly,
            CalloutLifetime::Transient,
        );
        store.add_keeping_the_others(
            map_point(),
            CalloutBadge::DismissOnly,
            CalloutLifetime::Transient,
        );

        let map = store
            .visible(CalloutPane::Map, &files, &visibility, &filter)
            .collect::<Vec<_>>();
        assert_eq!(map.len(), 2);
    }

    #[test]
    fn clearing_the_pings_leaves_the_framing_callout() {
        let (files, visibility, filter) = fixture();
        let mut store = CalloutStore::default();
        store.add(
            map_point(),
            CalloutBadge::DismissOnly,
            CalloutLifetime::Framing,
        );
        store.add(
            map_point(),
            CalloutBadge::DismissOnly,
            CalloutLifetime::Persistent,
        );
        store.add(
            map_point(),
            CalloutBadge::DismissOnly,
            CalloutLifetime::Transient,
        );
        store.clear_non_framing_callouts(CalloutPane::Map);

        let map = store
            .visible(CalloutPane::Map, &files, &visibility, &filter)
            .collect::<Vec<_>>();
        assert_eq!(map.len(), 1);
        assert_eq!(map[0].lifetime(), CalloutLifetime::Framing);
    }

    #[test]
    fn a_position_callout_is_visible_without_a_track() {
        let (files, visibility, filter) = fixture();
        let mut store = CalloutStore::default();
        store.add(
            CalloutTarget::MapPosition {
                latitude: Latitude::new(55.0),
                longitude: Longitude::new(12.0),
            },
            CalloutBadge::DismissOnly,
            CalloutLifetime::Persistent,
        );

        let map = store
            .visible(CalloutPane::Map, &files, &visibility, &filter)
            .collect::<Vec<_>>();
        assert_eq!(map.len(), 1);
    }
}
