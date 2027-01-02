use std::ops::Deref;

use gt_types::{
    CustomMarkerIdx, CustomMarkerRef, DataCategory, EventMarkerIdx, EventMarkerRef, FileIdx,
    FixRef, GeneratedMarkerIdx, GeneratedMarkerRef, SpatialPoint, TrackRef,
};
use jiff::Timestamp;

use crate::visibility::{MapPresence, MapPresenceResult, PointVisibility, PresentElementRef};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MapElementRef {
    Fix(FixRef),
    SatelliteReport(FixRef),
    CustomMarker(CustomMarkerRef),
    GeneratedMarker(GeneratedMarkerRef),
    EventMarker(EventMarkerRef),
}

impl MapElementRef {
    pub fn track(self) -> TrackRef {
        match self {
            Self::Fix(point) | Self::SatelliteReport(point) => point.track,
            Self::CustomMarker(marker) => marker.track,
            Self::GeneratedMarker(marker) => marker.track,
            Self::EventMarker(marker) => marker.track,
        }
    }

    pub fn category(self) -> DataCategory {
        match self {
            Self::Fix(_) => DataCategory::Tpv,
            Self::SatelliteReport(_) => DataCategory::SatelliteReport,
            Self::CustomMarker(_) => DataCategory::CustomMarker,
            Self::GeneratedMarker(_) => DataCategory::GeneratedMarker,
            Self::EventMarker(_) => DataCategory::EventMarker,
        }
    }

    pub fn fix(self) -> Option<FixRef> {
        match self {
            Self::Fix(point) | Self::SatelliteReport(point) => Some(point),
            Self::CustomMarker(_) | Self::GeneratedMarker(_) | Self::EventMarker(_) => None,
        }
    }

    pub fn from_spatial_point(point: &SpatialPoint) -> Option<Self> {
        let track = point.track_ref();
        let index = point.point_index.as_usize();
        match point.category {
            DataCategory::Track | DataCategory::SatelliteReport => None,
            DataCategory::Tpv => Some(Self::Fix(FixRef::new(track, point.point_index))),
            DataCategory::CustomMarker => Some(Self::CustomMarker(CustomMarkerRef::new(
                track,
                CustomMarkerIdx::new(index),
            ))),
            DataCategory::GeneratedMarker => Some(Self::GeneratedMarker(GeneratedMarkerRef::new(
                track,
                GeneratedMarkerIdx::new(index),
            ))),
            DataCategory::EventMarker => Some(Self::EventMarker(EventMarkerRef::new(
                track,
                EventMarkerIdx::new(index),
            ))),
        }
    }
}

/// The map uses this range for hovered query matches and session presentations.
/// The plot shades the time span of a hovered query match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatchHighlight {
    pub track: TrackRef,
    /// First matched point index.
    pub start: usize,
    /// One past the last matched point index.
    pub end: usize,
}

impl MatchHighlight {
    pub fn new(track: TrackRef, range: &std::ops::Range<usize>) -> Self {
        Self {
            track,
            start: range.start,
            end: range.end,
        }
    }

    /// Whether the match covers `point_index` of its track.
    pub fn contains(&self, point_index: usize) -> bool {
        (self.start..self.end).contains(&point_index)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HighlightScope {
    File {
        file_index: FileIdx,
    },
    Point(MapElementRef),
    Track(TrackRef),
    TrackCategory {
        track: TrackRef,
        category: DataCategory,
    },
}

#[derive(Debug, Clone)]
pub struct MapHighlight {
    pub hover: Option<HighlightScope>,
    pin: PinSelection,
    last_pin_revision: PinRevision,
    /// Time of the selected plot sample, or the cursor time between samples.
    /// `None` when the plot cursor is inactive.
    pub plot_hover_time: Option<Timestamp>,
    /// Resolve this persistent identity through the consuming frame's presence.
    pub plot_hover_point: Option<FixRef>,
    /// Unsnapped fixes highlighted together without changing track focus.
    pub plot_hover_points: Vec<FixRef>,
    /// The map draws the ring for a present unsnapped target without changing track focus.
    pub plot_hover_snapped: bool,
    /// The sky-trails scrubber's current instant, cross-highlighted on the
    /// track plot as a vertical time line. `None` when the sky-trails window is
    /// not driving a scrub. Set by that window and read one frame behind (it
    /// draws after the plot), the same way [`Self::hover_match`] is.
    pub scrub_time: Option<Timestamp>,
    /// When `true`, the map leaves the recorded element under the pointer
    /// unlabelled.
    ///
    /// Set by `NavMap` in two situations: while the disambiguation popup is
    /// open, which occupies that screen region, and while several elements
    /// were under the pointer on the previous frame, which the compound label
    /// states together.
    pub suppress_hover_labels: bool,
    /// When `false`, the track/map fading animation and background dimming are
    /// disabled.
    pub fading_enabled: bool,
    /// The match hovered in the query results table, cross-highlighted on the
    /// map and plot. Cleared by the app each frame before the query window
    /// renders. The map and plot read it one frame behind (the query window
    /// draws after both).
    pub hover_match: Option<MatchHighlight>,
    pub presented_match: Option<MatchHighlight>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PinRevision(u64);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PinSelection {
    element: Option<MapElementRef>,
    revision: PinRevision,
}

impl PinSelection {
    pub fn element(self) -> Option<MapElementRef> {
        self.element
    }

    pub fn revision(self) -> PinRevision {
        self.revision
    }
}

impl MapHighlight {
    pub fn map_match(&self) -> Option<MatchHighlight> {
        self.hover_match.or(self.presented_match)
    }

    pub fn resolve<'a>(&'a self, presence: MapPresence<'a>) -> ResolvedMapHighlight<'a> {
        let plot_hover =
            self.plot_hover_point
                .and_then(|fix| match presence.resolve(MapElementRef::Fix(fix)) {
                    MapPresenceResult::Present(present) => Some(present),
                    MapPresenceResult::Missing | MapPresenceResult::Withheld(_) => None,
                });
        let plot_hover_points = self
            .plot_hover_points
            .iter()
            .copied()
            .filter_map(|fix| match presence.resolve(MapElementRef::Fix(fix)) {
                MapPresenceResult::Present(present) => Some(present),
                MapPresenceResult::Missing | MapPresenceResult::Withheld(_) => None,
            })
            .collect();
        ResolvedMapHighlight {
            highlight: self,
            plot_hover,
            plot_hover_points,
        }
    }

    /// The raw identity currently pinned across frames.
    pub fn sticky(&self) -> Option<MapElementRef> {
        self.pin.element
    }

    /// Whether `candidate` is the currently pinned element.
    pub fn is_sticky(&self, candidate: MapElementRef) -> bool {
        self.pin.element == Some(candidate)
    }

    pub fn pin_revision(&self) -> PinRevision {
        self.pin.revision
    }

    pub fn pin_selection(&self) -> PinSelection {
        self.pin
    }

    /// Dismiss the current pin.
    pub fn clear_sticky(&mut self) {
        self.set_sticky(None);
    }

    pub fn clear_plot_hover(&mut self) {
        self.plot_hover_time = None;
        self.plot_hover_point = None;
        self.plot_hover_points.clear();
        self.plot_hover_snapped = false;
    }

    pub fn clear_recording_targets(&mut self) {
        self.clear_sticky();
        self.hover = None;
        self.clear_plot_hover();
        self.scrub_time = None;
        self.suppress_hover_labels = false;
        self.hover_match = None;
        self.presented_match = None;
    }

    pub fn pin(&mut self, present: PresentElementRef<'_>) {
        self.set_sticky(Some(present.element_ref()));
    }

    pub fn restore_pin(&mut self, pin: PinSelection, presence: MapPresence<'_>) {
        if pin.element.is_none_or(|element| presence.draws(element)) {
            self.pin = pin;
        } else {
            self.clear_sticky();
        }
    }

    fn set_sticky(&mut self, sticky: Option<MapElementRef>) {
        if self.pin.element != sticky {
            self.last_pin_revision.0 = self.last_pin_revision.0.wrapping_add(1);
            self.pin = PinSelection {
                element: sticky,
                revision: self.last_pin_revision,
            };
        }
    }

    #[cfg(test)]
    pub(crate) fn set_sticky_for_test(&mut self, sticky: Option<MapElementRef>) {
        self.set_sticky(sticky);
    }

    /// Pin a map-present element's popup, or unpin it when it is already the
    /// sticky point. Returns whether it ended up pinned: the caller places the
    /// popup only for one that opened.
    pub fn toggle_sticky(&mut self, present: PresentElementRef<'_>) -> bool {
        let point_ref = present.element_ref();
        if self.is_sticky(point_ref) {
            self.clear_sticky();
            false
        } else {
            self.pin(present);
            true
        }
    }

    /// [`Self::toggle_sticky`] for a point the map draws, and nothing at all for
    /// one it does not, reporting whether the popup ended up pinned.
    pub fn toggle_sticky_if_drawn(
        &mut self,
        presence: MapPresence<'_>,
        point_ref: MapElementRef,
    ) -> bool {
        match presence.resolve(point_ref) {
            crate::visibility::MapPresenceResult::Present(present) => self.toggle_sticky(present),
            crate::visibility::MapPresenceResult::Missing
            | crate::visibility::MapPresenceResult::Withheld(_) => false,
        }
    }

    /// Whether the map stacks `candidate`'s own hover label at the pointer.
    /// The pinned point's window, any open popup, and the compound label each
    /// take that label's place.
    pub fn shows_hover_label(&self, candidate: MapElementRef, any_popup_open: bool) -> bool {
        !self.is_sticky(candidate) && !any_popup_open && !self.suppress_hover_labels
    }

    /// Whether the hover is on `track` as a whole, and not on one of its
    /// points or categories.
    pub fn hovers_the_whole_track(&self, track: TrackRef) -> bool {
        self.hover.is_some_and(
            |scope| matches!(scope, HighlightScope::Track(hovered) if hovered == track),
        )
    }

    /// What the pinned popup does this frame, dropping a pin whose element is
    /// gone. Called once per frame by the map, and by the headless tests.
    pub fn pin_this_frame(&mut self, presence: MapPresence<'_>) -> Option<PinnedPopup> {
        let pinned = self.sticky()?;
        let withheld = |reason| Some(PinnedPopup::Withheld { pinned, reason });
        match presence.point_visibility(pinned) {
            PointVisibility::Shown => Some(PinnedPopup::Drawn(pinned)),
            // The element itself is gone (its file unloaded, or the array it
            // indexed shrank), so the pin is dropped before whatever later
            // occupies that index can rebind it.
            PointVisibility::NoSuchElement => {
                self.clear_sticky();
                None
            }
            PointVisibility::TrackNotShown => withheld(PinWithheld::TrackNotShown),
            PointVisibility::CategoryHidden => withheld(PinWithheld::CategoryHidden),
            PointVisibility::MarkerTypeHidden => withheld(PinWithheld::MarkerTypeHidden),
            PointVisibility::HiddenByQuery => withheld(PinWithheld::HiddenByQuery),
            PointVisibility::OutsideTimeFilter => withheld(PinWithheld::OutsideTimeFilter),
        }
    }
}

#[derive(Clone)]
pub struct ResolvedMapHighlight<'a> {
    highlight: &'a MapHighlight,
    plot_hover: Option<PresentElementRef<'a>>,
    plot_hover_points: Vec<PresentElementRef<'a>>,
}

impl Deref for ResolvedMapHighlight<'_> {
    type Target = MapHighlight;

    fn deref(&self) -> &Self::Target {
        self.highlight
    }
}

impl<'a> ResolvedMapHighlight<'a> {
    pub fn plot_hover(&self) -> Option<PresentElementRef<'a>> {
        self.plot_hover
    }

    pub fn plot_hover_points(&self) -> &[PresentElementRef<'a>] {
        &self.plot_hover_points
    }

    pub fn snapped_plot_hover_track(&self) -> Option<TrackRef> {
        self.highlight
            .plot_hover_snapped
            .then_some(self.plot_hover)??
            .element_ref()
            .fix()
            .map(|fix| fix.track)
    }

    pub fn hover_is_active(&self) -> bool {
        self.hover.is_some() || self.snapped_plot_hover_track().is_some()
    }

    pub fn focuses_track(&self, track: TrackRef) -> bool {
        let from_map_hover = match self.hover {
            Some(HighlightScope::File { file_index }) => file_index == track.fi,
            Some(HighlightScope::Track(hovered))
            | Some(HighlightScope::TrackCategory { track: hovered, .. }) => hovered == track,
            Some(HighlightScope::Point(point)) => point.track() == track,
            None => false,
        };
        from_map_hover || self.snapped_plot_hover_track() == Some(track)
    }

    pub fn focused_track(&self) -> Option<TrackRef> {
        match self.hover {
            Some(HighlightScope::Track(track))
            | Some(HighlightScope::TrackCategory { track, .. }) => Some(track),
            Some(HighlightScope::Point(point)) => Some(point.track()),
            Some(HighlightScope::File { .. }) | None => self.snapped_plot_hover_track(),
        }
    }

    pub fn hovers_a_point_of_track(&self, track: TrackRef) -> bool {
        self.hover.is_some_and(
            |scope| matches!(scope, HighlightScope::Point(point) if point.track() == track),
        ) || self.snapped_plot_hover_track() == Some(track)
    }

    pub fn hovers_anything_in_file(&self, file: FileIdx) -> bool {
        self.hover.is_some_and(|scope| match scope {
            HighlightScope::Point(point) => point.track().fi == file,
            HighlightScope::Track(track) | HighlightScope::TrackCategory { track, .. } => {
                track.fi == file
            }
            HighlightScope::File { file_index } => file_index == file,
        }) || self
            .snapped_plot_hover_track()
            .is_some_and(|track| track.fi == file)
    }
}

/// What the pin does while a point is pinned, from
/// [`MapHighlight::pin_this_frame`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinnedPopup {
    /// The map draws the element, so its popup opens.
    Drawn(MapElementRef),
    /// The pin is remembered but shows nothing, because the map does not draw
    /// the point. Widening the filter or clearing the query brings the popup
    /// back.
    Withheld {
        pinned: MapElementRef,
        reason: PinWithheld,
    },
}

/// Why a pinned popup shows nothing: the ways the map can withhold a point that
/// still exists.
///
/// [`PointVisibility`] additionally covers "drawn" and "no such element".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinWithheld {
    /// The element's category is off in the tree or in the display mask.
    CategoryHidden,
    /// A `keep` or `hide` query removed the point.
    HiddenByQuery,
    /// The marker's type is off in the tree: the kind of a generated marker,
    /// or the variant path of an event marker or a parent path of it.
    MarkerTypeHidden,
    /// Outside the global time filter's window.
    OutsideTimeFilter,
    /// The file or track is off in the tree, or the track fails the filter.
    TrackNotShown,
}

impl Default for MapHighlight {
    fn default() -> Self {
        Self {
            hover: None,
            pin: PinSelection::default(),
            last_pin_revision: PinRevision::default(),
            plot_hover_time: None,
            plot_hover_point: None,
            plot_hover_points: Vec::new(),
            plot_hover_snapped: false,
            scrub_time: None,
            suppress_hover_labels: false,
            fading_enabled: true,
            hover_match: None,
            presented_match: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use gt_types::{GeneratedMarkerKindTag, PointIdx, TrackIdx};
    use jiff::SignedDuration;

    use super::*;
    use crate::display_mask::DisplayCategory;
    use crate::test_util::{self, POINT_COUNT, ScopeFixture};

    /// Each way the map can stop drawing a pinned point: a point that still
    /// exists keeps its pin and shows nothing, one that does not loses the pin.
    #[rstest::rstest]
    #[case::drawn(|_: &mut ScopeFixture| {}, Some(PinnedPopup::Drawn(test_util::point(1))))]
    #[case::hidden_by_query(
        |fixture: &mut ScopeFixture| fixture.hide_point(1),
        Some(PinnedPopup::Withheld {
            pinned: test_util::point(1),
            reason: PinWithheld::HiddenByQuery,
        })
    )]
    #[case::outside_the_time_filter(
        |fixture: &mut ScopeFixture| {
            fixture.filter.set_time_bounds(
                Some(test_util::start() + SignedDuration::from_secs(2)),
                None,
            );
        },
        Some(PinnedPopup::Withheld {
            pinned: test_util::point(1),
            reason: PinWithheld::OutsideTimeFilter,
        })
    )]
    #[case::track_switched_off(
        |fixture: &mut ScopeFixture| fixture.visibility.files[0].tracks[0].enabled = false,
        Some(PinnedPopup::Withheld {
            pinned: test_util::point(1),
            reason: PinWithheld::TrackNotShown,
        })
    )]
    #[case::category_masked(
        |fixture: &mut ScopeFixture| {
            fixture
                .display_mask
                .set_visible(DisplayCategory::TrackPoints, false);
        },
        Some(PinnedPopup::Withheld {
            pinned: test_util::point(1),
            reason: PinWithheld::CategoryHidden,
        })
    )]
    fn a_pin_reports_what_the_map_does_with_its_point(
        #[case] withhold: fn(&mut ScopeFixture),
        #[case] expected: Option<PinnedPopup>,
    ) {
        let mut fixture = ScopeFixture::all_drawn();
        withhold(&mut fixture);
        let mut highlight = MapHighlight::default();
        highlight.set_sticky_for_test(Some(test_util::point(1)));
        assert_eq!(highlight.pin_this_frame(fixture.scope()), expected);
        assert_eq!(
            highlight.sticky(),
            Some(test_util::point(1)),
            "a point that still exists keeps its pin"
        );
    }

    /// A marker of a type the tree hides keeps its pin and shows nothing, and
    /// its popup opens again once the tree shows the type.
    #[rstest::rstest]
    #[case::generated_marker_of_a_hidden_kind(HiddenMarkerType::GeneratedMarkerKind)]
    #[case::event_marker_with_a_hidden_path(HiddenMarkerType::EventMarkerPath)]
    #[case::event_marker_under_a_hidden_parent_path(HiddenMarkerType::EventMarkerParentPath)]
    fn a_pin_on_a_marker_of_a_hidden_type_is_withheld_until_the_type_is_shown(
        #[case] hidden: HiddenMarkerType,
    ) {
        let mut fixture = ScopeFixture::all_drawn();
        hidden.hide(&mut fixture);
        let pinned = hidden.marker();
        let mut highlight = MapHighlight::default();
        highlight.set_sticky_for_test(Some(pinned));

        assert_eq!(
            highlight.pin_this_frame(fixture.scope()),
            Some(PinnedPopup::Withheld {
                pinned,
                reason: PinWithheld::MarkerTypeHidden,
            })
        );
        assert_eq!(highlight.sticky(), Some(pinned));
        fixture.show_every_marker_type();
        assert_eq!(
            highlight.pin_this_frame(fixture.scope()),
            Some(PinnedPopup::Drawn(pinned))
        );
    }

    /// The recording a hover belongs to, over every scope the map and the plot
    /// can report.
    #[rstest::rstest]
    #[case::point_of_the_file(Some(HighlightScope::Point(test_util::point(1))), false, true)]
    #[case::track_of_the_file(
        Some(HighlightScope::Track(TrackRef::new(FileIdx::new(0), TrackIdx::new(0)))),
        false,
        true
    )]
    #[case::category_of_a_track_of_the_file(
        Some(HighlightScope::TrackCategory {
            track: TrackRef::new(FileIdx::new(0), TrackIdx::new(0)),
            category: DataCategory::Tpv,
        }),
        false,
        true
    )]
    #[case::the_file_itself(Some(HighlightScope::File { file_index: FileIdx::new(0) }), false, true)]
    #[case::track_of_another_file(
        Some(HighlightScope::Track(TrackRef::new(FileIdx::new(1), TrackIdx::new(0)))),
        false,
        false
    )]
    #[case::another_file(Some(HighlightScope::File { file_index: FileIdx::new(1) }), false, false)]
    #[case::nothing_hovered(None, false, false)]
    #[case::plot_cursor_on_a_track_of_the_file(None, true, true)]
    fn hovers_anything_in_file_covers_every_hover_scope(
        #[case] hover: Option<HighlightScope>,
        #[case] plot_cursor_on_the_file: bool,
        #[case] expected: bool,
    ) {
        let highlight = MapHighlight {
            hover,
            plot_hover_point: plot_cursor_on_the_file
                .then_some(FixRef::new(test_util::track0(), PointIdx::new(1))),
            plot_hover_snapped: plot_cursor_on_the_file,
            ..MapHighlight::default()
        };
        let fixture = ScopeFixture::all_drawn();
        assert_eq!(
            highlight
                .resolve(fixture.scope())
                .hovers_anything_in_file(FileIdx::new(0)),
            expected
        );
    }

    /// A pin whose element is gone is dropped, so a later load cannot rebind it
    /// to whatever occupies that index next.
    #[test]
    fn a_pin_on_a_vanished_element_is_dropped() {
        let fixture = ScopeFixture::all_drawn();
        let stale = test_util::point(POINT_COUNT);
        let mut highlight = MapHighlight::default();
        highlight.set_sticky_for_test(Some(stale));
        assert_eq!(highlight.pin_this_frame(fixture.scope()), None);
        assert_eq!(highlight.sticky(), None);
    }

    #[test]
    fn no_pin_reports_nothing() {
        let fixture = ScopeFixture::all_drawn();
        let mut highlight = MapHighlight::default();
        assert_eq!(highlight.pin_this_frame(fixture.scope()), None);
    }

    /// A click pins only what the map draws - the rule every click site shares.
    #[test]
    fn a_click_on_a_withheld_point_pins_nothing() {
        let mut fixture = ScopeFixture::all_drawn();
        fixture.hide_point(1);
        let mut highlight = MapHighlight::default();
        assert!(
            !highlight.toggle_sticky_if_drawn(fixture.scope(), test_util::point(1)),
            "the hidden point does not pin"
        );
        assert_eq!(highlight.sticky(), None);
        assert!(
            highlight.toggle_sticky_if_drawn(fixture.scope(), test_util::point(0)),
            "the drawn point next to it does"
        );
        assert_eq!(highlight.sticky(), Some(test_util::point(0)));
    }

    /// A click pins a marker only while the tree shows its type.
    #[rstest::rstest]
    #[case::generated_marker_of_a_hidden_kind(HiddenMarkerType::GeneratedMarkerKind)]
    #[case::event_marker_with_a_hidden_path(HiddenMarkerType::EventMarkerPath)]
    #[case::event_marker_under_a_hidden_parent_path(HiddenMarkerType::EventMarkerParentPath)]
    fn a_click_on_a_marker_of_a_hidden_type_pins_nothing(#[case] hidden: HiddenMarkerType) {
        let mut fixture = ScopeFixture::all_drawn();
        hidden.hide(&mut fixture);
        let mut highlight = MapHighlight::default();

        assert!(
            !highlight.toggle_sticky_if_drawn(fixture.scope(), hidden.marker()),
            "the marker of a hidden type pinned"
        );
        assert_eq!(highlight.sticky(), None);
        fixture.show_every_marker_type();
        assert!(
            highlight.toggle_sticky_if_drawn(fixture.scope(), hidden.marker()),
            "the marker did not pin once its type was shown"
        );
        assert_eq!(highlight.sticky(), Some(hidden.marker()));
    }

    #[test]
    fn toggling_the_same_point_unpins_it_and_another_takes_over() {
        let fixture = ScopeFixture::all_drawn();
        let present = |point| match fixture.scope().resolve(point) {
            crate::visibility::MapPresenceResult::Present(present) => present,
            crate::visibility::MapPresenceResult::Missing
            | crate::visibility::MapPresenceResult::Withheld(_) => {
                panic!("test point should be map-present")
            }
        };
        let mut highlight = MapHighlight::default();
        assert!(
            highlight.toggle_sticky(present(test_util::point(3))),
            "a first click pins"
        );
        assert_eq!(highlight.sticky(), Some(test_util::point(3)));
        assert!(
            !highlight.toggle_sticky(present(test_util::point(3))),
            "clicking the pinned point unpins it"
        );
        assert_eq!(highlight.sticky(), None);
        highlight.toggle_sticky(present(test_util::point(3)));
        assert!(
            highlight.toggle_sticky(present(test_util::point(4))),
            "another point takes the pin over"
        );
        assert_eq!(highlight.sticky(), Some(test_util::point(4)));
    }

    /// Every way an element under the pointer loses its own hover label, and
    /// the plain hover that keeps it.
    #[rstest::rstest]
    #[case::plain_hover(None, false, false, true)]
    #[case::another_point_pinned(Some(test_util::point(1)), false, false, true)]
    #[case::hovered_point_pinned(Some(test_util::point(0)), false, false, false)]
    #[case::popup_open(None, true, false, false)]
    #[case::compound_label_took_over(None, false, true, false)]
    fn the_map_stacks_an_elements_hover_label_unless_something_else_shows_it(
        #[case] sticky: Option<MapElementRef>,
        #[case] any_popup_open: bool,
        #[case] suppress_hover_labels: bool,
        #[case] expected: bool,
    ) {
        let hovered = test_util::point(0);
        let mut highlight = MapHighlight {
            hover: Some(HighlightScope::Point(hovered)),
            suppress_hover_labels,
            ..MapHighlight::default()
        };
        highlight.set_sticky_for_test(sticky);

        assert_eq!(
            highlight.shows_hover_label(hovered, any_popup_open),
            expected
        );
    }

    #[test]
    fn match_highlight_contains_is_start_inclusive_end_exclusive() {
        let track = TrackRef::new(FileIdx::new(0), TrackIdx::new(0));
        let hm = MatchHighlight::new(track, &(150..300));
        assert!(hm.contains(150));
        assert!(hm.contains(299));
        assert!(!hm.contains(149));
        assert!(!hm.contains(300));
    }

    #[derive(Clone, Copy, Debug)]
    enum HiddenMarkerType {
        EventMarkerParentPath,
        EventMarkerPath,
        GeneratedMarkerKind,
    }

    impl HiddenMarkerType {
        fn marker(self) -> MapElementRef {
            match self {
                Self::EventMarkerParentPath | Self::EventMarkerPath => test_util::event_marker(),
                Self::GeneratedMarkerKind => test_util::generated_marker(),
            }
        }

        fn hide(self, fixture: &mut ScopeFixture) {
            match self {
                Self::EventMarkerParentPath => {
                    fixture.hide_event_marker_path(test_util::EVENT_MARKER_PARENT_PATH);
                }
                Self::EventMarkerPath => {
                    fixture.hide_event_marker_path(test_util::EVENT_MARKER_PATH)
                }
                Self::GeneratedMarkerKind => {
                    fixture.hide_generated_marker_kind(GeneratedMarkerKindTag::GnssFixLost);
                }
            }
        }
    }
}
