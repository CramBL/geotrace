use std::time::Duration;

use gt_session_bridge::{
    ApplyProcessing, ErrorCode, Inspection, InspectionRequest, OpenPanel, QueryJobId,
    QueryJobState, QueryJobStatus, QueryPreparation, QueryResults, Reply, Request, SessionRequest,
    ShowOnMap, ShowOnPlot, TrackTreeState,
};
use gt_side_panel::{CheckState, NodeKey};
use gt_types::TrackRef;
use gt_ui_types::CalloutPane;
use uuid::Uuid;

use super::App;
use super::mcp_action_notice::McpActionNotice;
use super::query_run::QueryPhase;
use super::session_callout::CalloutOptions;
use super::session_map::MapPresentation;
use super::session_operations::{INITIAL_OPERATION_WAIT, SessionOperationStatus};
use super::session_plot::PlotPresentation;

pub(super) enum SessionCommand {
    Completed(Reply),
    Map {
        presentation: MapPresentation,
        callout: CalloutOptions,
    },
    Operation {
        status: SessionOperationStatus,
        wait: Duration,
    },
    Panel {
        session: Uuid,
        args: OpenPanel,
    },
    Plot {
        presentation: PlotPresentation,
        callout: CalloutOptions,
    },
}

impl App {
    fn open_session_query_draft(&mut self, text: String) -> Result<Reply, ErrorCode> {
        if self.shutdown_requested() {
            return Err(ErrorCode::ShuttingDown);
        }
        let opened = self.query_window.reveal_editor(&self.ctx);
        let edited = self.editor_query.session().text() != text;
        if edited {
            self.editor_query.session_mut().set_text(text);
            self.query_window.invalidate_editor_assistance();
        }
        if opened {
            McpActionNotice::OpenQueryEditor.enqueue(&mut self.toasts);
        } else if edited {
            McpActionNotice::UpdateQueryDraft.enqueue(&mut self.toasts);
        }
        self.ctx.request_repaint();
        Ok(Reply::QueryDraftOpened)
    }

    fn submit_session_query(
        &mut self,
        scope: Uuid,
        text: String,
    ) -> Result<SessionCommand, ErrorCode> {
        if self.shutdown_requested() {
            return Err(ErrorCode::ShuttingDown);
        }
        if let Some(job) = self.editor_query.active_job(scope)? {
            return Ok(SessionCommand::Completed(Reply::QueryJob {
                job: QueryJobStatus {
                    job,
                    state: QueryJobState::Busy,
                },
            }));
        }
        let (schema, generation) = {
            let shared = self.shared.borrow();
            let files = shared.loaded_files.view();
            (
                gt_query_run::schema_from_files(files.files()),
                files.data_generation(),
            )
        };
        let checked = match QueryPreparation::check(text, schema)? {
            QueryPreparation::Rejected(validation) => {
                return Ok(SessionCommand::Completed(Reply::QueryCheck { validation }));
            }
            QueryPreparation::Ready(checked) => checked,
        };
        let job = self.editor_query.queue(scope, checked, generation);
        self.query_window.reveal_editor(&self.ctx);
        self.query_window.invalidate_editor_assistance();
        self.query_window
            .record_run(self.editor_query.session().text());
        self.sync_settings_autosave();
        McpActionNotice::QueueQuery.enqueue(&mut self.toasts);
        Ok(SessionCommand::Operation {
            status: SessionOperationStatus::Query(QueryJobStatus {
                job,
                state: QueryJobState::Preparing,
            }),
            wait: INITIAL_OPERATION_WAIT,
        })
    }

    pub(super) fn require_completed_query(
        &mut self,
        session: Uuid,
        job: QueryJobId,
    ) -> Result<(), ErrorCode> {
        match self.editor_query.phase_for_job(session, job)? {
            QueryPhase::Completed => self.refresh_query_results(),
            QueryPhase::Cancelled | QueryPhase::Failed => Err(ErrorCode::QueryResultsUnavailable),
            QueryPhase::Cancelling | QueryPhase::Preparing(_) | QueryPhase::Running => {
                Err(ErrorCode::QueryNotComplete)
            }
            QueryPhase::Stale => Err(ErrorCode::StaleQueryResults),
        }
    }

    pub(super) fn session_query_status(
        &mut self,
        session: Uuid,
        job: QueryJobId,
    ) -> Result<QueryJobStatus, ErrorCode> {
        let state =
            match self.editor_query.phase_for_job(session, job)? {
                QueryPhase::Cancelled => QueryJobState::Cancelled,
                QueryPhase::Cancelling => QueryJobState::Cancelling,
                QueryPhase::Completed => match self.refresh_query_results() {
                    Ok(()) => self
                        .editor_query
                        .session()
                        .results()
                        .map_or(QueryJobState::Failed, QueryJobState::of_results),
                    Err(ErrorCode::StaleQueryResults) => QueryJobState::Stale,
                    Err(error) => return Err(error),
                },
                QueryPhase::Failed => QueryJobState::Failed,
                QueryPhase::Preparing(_) => QueryJobState::Preparing,
                QueryPhase::Running => self.editor_query.session().progress().map_or(
                    QueryJobState::Failed,
                    |progress| QueryJobState::Running {
                        tracks_prepared: progress.tracks_prepared,
                        track_total: progress.track_total,
                    },
                ),
                QueryPhase::Stale => QueryJobState::Stale,
            };
        Ok(QueryJobStatus { job, state })
    }

    pub(super) fn execute_session_request(
        &mut self,
        SessionRequest { request, session }: SessionRequest,
    ) -> Result<SessionCommand, ErrorCode> {
        let reply = match request {
            Request::ApplyProcessing(ApplyProcessing {}) => {
                if self.shutdown_requested() {
                    return Err(ErrorCode::ShuttingDown);
                }
                if !self.has_loaded_nav_points() {
                    return Err(ErrorCode::NoLoadedNavPoints);
                }
                self.apply_resegmentation();
                McpActionNotice::ReprocessRecordings.enqueue(&mut self.toasts);
                Ok(Reply::ProcessingApplied)
            }
            Request::CancelQuery(args) => {
                let phase = self.editor_query.phase_for_job(session, args.job)?;
                self.editor_query.cancel();
                match phase {
                    QueryPhase::Preparing(_) => {
                        McpActionNotice::CancelQueuedQuery.enqueue(&mut self.toasts)
                    }
                    QueryPhase::Running => {
                        McpActionNotice::RequestQueryCancellation.enqueue(&mut self.toasts)
                    }
                    _ => {}
                }
                self.session_query_status(session, args.job)
                    .map(|job| Reply::QueryJob { job })
            }
            Request::CheckQuery(args) => {
                self.inspect_session_request(session, InspectionRequest::CheckQuery(args))
            }
            Request::ClearCallouts(args) => self.session_clear_callouts(args),
            Request::DescribeSetting(args) => Ok(Reply::Setting {
                setting: self.describe_setting(args.key),
            }),
            Request::GetHistoryOpenStatus(args) => {
                let status = self.history_open_status(session, args.operation)?;
                return Ok(SessionCommand::Operation {
                    status: SessionOperationStatus::History(status),
                    wait: args.wait_ms.into(),
                });
            }
            Request::GetQueryResults(args) => {
                self.require_completed_query(session, args.job)?;
                let shared = self.shared.borrow();
                let results = self
                    .editor_query
                    .session()
                    .retained_results(shared.loaded_files.view())?;
                QueryResults::project(&results, args).map(|results| Reply::QueryResults { results })
            }
            Request::GetQueryStatus(args) => {
                let status = self.session_query_status(session, args.job)?;
                return Ok(SessionCommand::Operation {
                    status: SessionOperationStatus::Query(status),
                    wait: args.wait_ms.into(),
                });
            }
            Request::GetRangeDetails(args) => {
                self.inspect_session_request(session, InspectionRequest::GetRangeDetails(args))
            }
            Request::GetRecording(args) => {
                self.inspect_session_request(session, InspectionRequest::GetRecording(args))
            }
            Request::GetSessionState => Ok(Reply::SessionState {
                state: self.session_state(session),
            }),
            Request::GetSettings => Ok(Reply::Settings {
                settings: self.get_settings(),
            }),
            Request::GetTrack(args) => {
                self.inspect_session_request(session, InspectionRequest::GetTrack(args))
            }
            Request::ListHistoryRecordings(args) => {
                return self.list_history_recordings(session, args);
            }
            Request::ListMetrics(args) => {
                self.inspect_session_request(session, InspectionRequest::ListMetrics(args))
            }
            Request::ListRecordings(args) => {
                self.inspect_session_request(session, InspectionRequest::ListRecordings(args))
            }
            Request::ManageRecordings(args) => return self.manage_recordings(session, args),
            Request::OpenHistoryRecording(args) => {
                let status = self.open_session_history_recording(session, args)?;
                return Ok(SessionCommand::Operation {
                    status: SessionOperationStatus::History(status),
                    wait: INITIAL_OPERATION_WAIT,
                });
            }
            Request::OpenPanel(args) => return Ok(SessionCommand::Panel { session, args }),
            Request::OpenPoint(args) => {
                let presentation = self.session_open_point(session, args)?;
                return Ok(SessionCommand::Map {
                    presentation,
                    callout: CalloutOptions::framing(),
                });
            }
            Request::OpenQuery(args) => self.open_session_query_draft(args.text),
            Request::OpenSetting(args) => self.open_session_setting(args.key),
            Request::Ping(args) => self.session_ping(session, args),
            Request::RunQuery(args) => return self.submit_session_query(session, args.text),
            Request::SetSessionView(args) => self.set_session_view(session, args),
            Request::SetSetting(args) => self
                .set_session_setting(args)
                .map(|setting| Reply::Setting { setting }),
            Request::SetTrackVisibility(args) => self.set_session_track_visibility(session, &args),
            Request::ShowOnMap(args) => return self.session_show_on_map_command(session, args),
            Request::ShowOnPlot(args) => return self.session_show_on_plot_command(session, args),
        }?;
        Ok(SessionCommand::Completed(reply))
    }

    /// The command for a request that frames a target on the map.
    fn session_show_on_map_command(
        &mut self,
        session: Uuid,
        ShowOnMap {
            target,
            label,
            move_camera,
            keep_existing,
        }: ShowOnMap,
    ) -> Result<SessionCommand, ErrorCode> {
        let presentation = self.session_show_on_map(session, &target)?;
        let callout = CalloutOptions::of_request(label, keep_existing);
        if !move_camera {
            self.place_map_callout(&presentation, &callout);
            return Ok(SessionCommand::Completed(Reply::CalloutPlaced {
                pane: CalloutPane::Map,
            }));
        }
        Ok(SessionCommand::Map {
            presentation,
            callout,
        })
    }

    /// The command for a request that frames a target on the plot.
    fn session_show_on_plot_command(
        &mut self,
        session: Uuid,
        ShowOnPlot {
            target,
            metrics,
            label,
            move_camera,
            keep_existing,
        }: ShowOnPlot,
    ) -> Result<SessionCommand, ErrorCode> {
        let presentation = self.resolve_show_on_plot(session, &target, &metrics)?;
        let callout = CalloutOptions::of_request(label, keep_existing);
        if !move_camera {
            self.place_plot_callout(&presentation, &callout);
            return Ok(SessionCommand::Completed(Reply::CalloutPlaced {
                pane: CalloutPane::Plot,
            }));
        }
        Ok(SessionCommand::Plot {
            presentation,
            callout,
        })
    }

    fn inspect_session_request(
        &self,
        session: Uuid,
        request: InspectionRequest,
    ) -> Result<Reply, ErrorCode> {
        let shared = self.shared.borrow();
        let track_tree = |track: TrackRef| {
            Some(TrackTreeState {
                enabled: shared.tree.track_node(track)?.check == CheckState::On,
                selected: shared.tree.selection.contains(&NodeKey::Track(track)),
            })
        };
        Inspection::new(
            shared.loaded_files.view(),
            &shared.recording_name_template,
            session,
        )
        .with_track_tree(&track_tree)
        .execute(request)
    }
}
