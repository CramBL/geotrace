use std::ops::Range;

use gt_plot::PlotViewRequest;
use gt_session_bridge::{
    ClearCallouts, DataSpaceTarget, ErrorCode, Ping, PingTarget, QueryJobId, QueryMatchPosition,
    RangeTarget, Reply, TrackReference,
};
use gt_types::{
    FixRef, GeoBounds, Latitude, Longitude, PointIdx, TimeRange as LoadedTimeRange, TrackRef,
};
use gt_ui_types::{
    CalloutBadge, CalloutLifetime, CalloutPane, CalloutStore, CalloutTarget, MapElementRef,
};
use uuid::Uuid;

use super::mcp_action_notice::McpActionNotice;
use super::session_plot::PlotPresentation;
use super::{App, SharedAppState};

/// The options a session request gives for the callout it places in a pane.
#[derive(Clone)]
pub(super) struct CalloutOptions {
    badge: CalloutBadge,
    keep_existing: bool,
}

impl CalloutOptions {
    /// The badge of the callout a request places, and whether the pane keeps
    /// the callouts it holds.
    pub(super) fn of_request(label: Option<String>, keep_existing: bool) -> Self {
        Self {
            badge: CalloutBadge::of_label(label),
            keep_existing,
        }
    }

    /// The options of a request that frames its target.
    pub(super) fn framing() -> Self {
        Self {
            badge: CalloutBadge::DismissOnly,
            keep_existing: false,
        }
    }

    /// Places the callout of the request in the pane.
    ///
    /// The callout an earlier request placed in the pane gives way to the new
    /// one, unless the request keeps it. A request with no callout to place
    /// removes the framing callout of the pane.
    pub(super) fn place(
        &self,
        target: Option<CalloutTarget>,
        pane: CalloutPane,
        callouts: &mut CalloutStore,
    ) {
        match target {
            Some(target) if self.keep_existing => {
                callouts.add_keeping_the_others(
                    target,
                    self.badge.clone(),
                    CalloutLifetime::Framing,
                );
            }
            Some(target) => {
                callouts.add(target, self.badge.clone(), CalloutLifetime::Framing);
            }
            None if !self.keep_existing => callouts.clear_framing_callout(pane),
            None => {}
        }
    }
}

struct PingPlacement {
    callout: CalloutTarget,
    camera: PingCamera,
}

/// The camera move a ping makes.
enum PingCamera {
    /// The map centers on a position.
    MapCenter {
        latitude: Latitude,
        longitude: Longitude,
    },
    /// The map frames a stretch of a track.
    MapBounds(GeoBounds),
    /// The plot frames a span of time.
    PlotView(PlotViewRequest),
}

impl App {
    pub(super) fn session_ping(&mut self, session: Uuid, ping: Ping) -> Result<Reply, ErrorCode> {
        if self.shutdown_requested() {
            return Err(ErrorCode::ShuttingDown);
        }
        let PingPlacement { callout, camera } = self.resolve_ping_target(session, ping.target)?;
        let pane = callout.pane();
        let lifetime = if ping.persistent.unwrap_or(ping.label.is_some()) {
            CalloutLifetime::Persistent
        } else {
            CalloutLifetime::Transient
        };
        {
            let mut shared = self.shared.borrow_mut();
            if !ping.keep_existing.unwrap_or(true) {
                shared.callouts.clear_non_framing_callouts(pane);
            }
            shared.callouts.add_keeping_the_others(
                callout,
                CalloutBadge::of_label(ping.label),
                lifetime,
            );
        }
        if pane == CalloutPane::Plot {
            self.tiles_tree.tiles.set_visible(self.plot_tile_id, true);
        }
        if ping.move_camera {
            self.apply_ping_camera(camera);
        }
        McpActionNotice::PlaceCallout.enqueue(&mut self.toasts);
        Ok(Reply::CalloutPlaced { pane })
    }

    pub(super) fn session_clear_callouts(
        &mut self,
        ClearCallouts { pane }: ClearCallouts,
    ) -> Result<Reply, ErrorCode> {
        if self.shutdown_requested() {
            return Err(ErrorCode::ShuttingDown);
        }
        let mut shared = self.shared.borrow_mut();
        let cleared = pane
            .panes()
            .into_iter()
            .map(|pane| shared.callouts.clear(pane))
            .sum();
        McpActionNotice::RemoveCallouts.enqueue(&mut self.toasts);
        Ok(Reply::CalloutsCleared { pane, cleared })
    }

    fn resolve_ping_target(
        &mut self,
        session: Uuid,
        target: PingTarget,
    ) -> Result<PingPlacement, ErrorCode> {
        match target {
            PingTarget::MapPoint { track, point } => self.resolve_map_point(session, track, point),
            PingTarget::MapPointRange { track, start, end } => {
                self.resolve_map_point_range(session, track, start, end)
            }
            PingTarget::MapPosition {
                latitude_deg,
                longitude_deg,
            } => {
                let (Ok(latitude), Ok(longitude)) = (
                    Latitude::try_new(latitude_deg),
                    Longitude::try_new(longitude_deg),
                ) else {
                    return Err(ErrorCode::InvalidPosition);
                };
                Ok(Self::resolve_map_position(latitude, longitude))
            }
            PingTarget::MapQueryMatch {
                job,
                query,
                matched,
            } => self.resolve_map_query_match(session, job, query, matched),
            PingTarget::PlotTime {
                track,
                time,
                series,
            } => self.resolve_plot_data_space(
                session,
                DataSpaceTarget {
                    track,
                    time: Some(time),
                    start: None,
                    end: None,
                    series,
                },
            ),
            PingTarget::PlotTimeRange {
                track,
                start,
                end,
                series,
            } => self.resolve_plot_data_space(
                session,
                DataSpaceTarget {
                    track,
                    time: None,
                    start: Some(start),
                    end: Some(end),
                    series,
                },
            ),
            PingTarget::PlotQueryMatch {
                job,
                query,
                matched,
            } => self.resolve_plot_query_match(session, job, query, matched),
        }
    }

    fn resolve_map_point(
        &self,
        session: Uuid,
        track: TrackReference,
        point: usize,
    ) -> Result<PingPlacement, ErrorCode> {
        let shared = self.shared.borrow();
        let files = shared.loaded_files.view();
        let track = track.resolve(files, session)?;
        let loaded = track.resolve(files.files()).ok_or(ErrorCode::StaleTrack)?;
        if point >= loaded.points.len() {
            return Err(ErrorCode::InvalidPoint);
        }
        let fix = FixRef::new(track, PointIdx::new(point));
        let query_matches = self.editor_query.session().map_matches(files);
        if !shared
            .map_presence(query_matches)
            .draws(MapElementRef::Fix(fix))
        {
            return Err(ErrorCode::NoVisibleMapGeometry);
        }
        let (latitude, longitude) = loaded
            .resolved_position_at(point)
            .ok_or(ErrorCode::NoVisibleMapGeometry)?;
        Ok(PingPlacement {
            callout: CalloutTarget::MapPoint(fix),
            camera: PingCamera::MapCenter {
                latitude,
                longitude,
            },
        })
    }

    fn resolve_map_point_range(
        &self,
        session: Uuid,
        track: TrackReference,
        start: Option<usize>,
        end: Option<usize>,
    ) -> Result<PingPlacement, ErrorCode> {
        let shared = self.shared.borrow();
        let files = shared.loaded_files.view();
        let (track, points) = track.resolve_range(files, session, start..end)?;
        let bounds = self.track_range_bounds(&shared, track, &points)?;
        Ok(PingPlacement {
            callout: CalloutTarget::MapRange {
                track,
                start: points.start,
                end: points.end,
            },
            camera: PingCamera::MapBounds(bounds),
        })
    }

    fn resolve_map_position(latitude: Latitude, longitude: Longitude) -> PingPlacement {
        PingPlacement {
            callout: CalloutTarget::MapPosition {
                latitude,
                longitude,
            },
            camera: PingCamera::MapCenter {
                latitude,
                longitude,
            },
        }
    }

    fn resolve_map_query_match(
        &mut self,
        session: Uuid,
        job: QueryJobId,
        query: usize,
        matched: QueryMatchPosition,
    ) -> Result<PingPlacement, ErrorCode> {
        let (track, points) = self.resolve_query_match_points(session, job, query, matched)?;
        let shared = self.shared.borrow();
        let bounds = self.track_range_bounds(&shared, track, &points)?;
        Ok(PingPlacement {
            callout: CalloutTarget::MapRange {
                track,
                start: points.start,
                end: points.end,
            },
            camera: PingCamera::MapBounds(bounds),
        })
    }

    /// The bounds of the points of a stretch of a track, when the map draws
    /// any of them.
    fn track_range_bounds(
        &self,
        shared: &SharedAppState,
        track: TrackRef,
        points: &Range<usize>,
    ) -> Result<GeoBounds, ErrorCode> {
        let query_matches = self
            .editor_query
            .session()
            .map_matches(shared.loaded_files.view());
        let scope = shared.map_presence(query_matches);
        gt_map::track_range_bounds(scope, track, points).ok_or(ErrorCode::NoVisibleMapGeometry)
    }

    fn resolve_plot_data_space(
        &mut self,
        session: Uuid,
        target: DataSpaceTarget,
    ) -> Result<PingPlacement, ErrorCode> {
        let track = {
            let shared = self.shared.borrow();
            target.track.resolve(shared.loaded_files.view(), session)?
        };
        self.require_track_on_show(track)?;
        let presentation =
            self.resolve_show_on_plot(session, &RangeTarget::DataSpace(target), &[])?;
        Ok(Self::plot_placement(presentation))
    }

    fn resolve_plot_query_match(
        &mut self,
        session: Uuid,
        job: QueryJobId,
        query: usize,
        matched: QueryMatchPosition,
    ) -> Result<PingPlacement, ErrorCode> {
        let (track, _) = self.resolve_query_match_points(session, job, query, matched)?;
        self.require_track_on_show(track)?;
        let presentation = self.resolve_show_on_plot(
            session,
            &RangeTarget::QueryMatch {
                job,
                query,
                matched,
            },
            &[],
        )?;
        Ok(Self::plot_placement(presentation))
    }

    /// The error a target on a track that is off in the tree reports.
    fn require_track_on_show(&self, track: TrackRef) -> Result<(), ErrorCode> {
        let shared = self.shared.borrow();
        let on_show = gt_ui_types::visibility::track_in_scope(
            shared.loaded_files.files(),
            shared.tree.visibility(),
            &shared.filter,
            track,
        )
        .is_some();
        if !on_show {
            return Err(ErrorCode::TrackNotOnShow);
        }
        Ok(())
    }

    fn plot_placement(presentation: PlotPresentation) -> PingPlacement {
        let track = presentation.target.track;
        let series_value = presentation.view.target().copied();
        let callout = match series_value {
            Some(series_value) => CalloutTarget::PlotPoint {
                track,
                series_value,
            },
            None => CalloutTarget::PlotRange {
                track,
                time: LoadedTimeRange::new(
                    presentation.time_range.start,
                    presentation.time_range.end,
                ),
            },
        };
        PingPlacement {
            callout,
            camera: PingCamera::PlotView(presentation.view),
        }
    }

    fn apply_ping_camera(&self, camera: PingCamera) {
        let mut shared = self.shared.borrow_mut();
        match camera {
            PingCamera::MapCenter {
                latitude,
                longitude,
            } => {
                shared.map_center_request = Some((latitude.as_degrees(), longitude.as_degrees()));
            }
            PingCamera::MapBounds(bounds) => {
                shared.frame_bounds_request = Some(bounds);
            }
            PingCamera::PlotView(view) => {
                shared.pending_plot_view = Some(view);
            }
        }
    }
}
