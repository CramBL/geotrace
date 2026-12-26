use gt_store::{DatabaseRef, DbError, HistoryEntries, NavPointTimeRange, RecordingEntry};

use super::history_db::{
    HistoryWorker, ListGeneration, ListRequestId, UNAVAILABLE_DATABASE_MESSAGE,
};

#[derive(Default)]
pub(super) struct HistoryListCache {
    generation: ListGeneration,
    revision: u64,
    state: ListingState,
}

impl HistoryListCache {
    pub(super) fn request_if_needed(&mut self, worker: &HistoryWorker) {
        if !worker.available() {
            return;
        }
        match &mut self.state {
            ListingState::Initial(initial @ InitialListingState::Unrequested) => {
                *initial = InitialListingState::request(self.generation, worker);
            }
            ListingState::Loaded {
                refresh: refresh @ RefreshState::NeedsRefresh,
                ..
            } => {
                *refresh = RefreshState::request(self.generation, worker);
            }
            ListingState::Initial(
                InitialListingState::Failed(_) | InitialListingState::Loading(_),
            )
            | ListingState::Loaded {
                refresh: RefreshState::Failed(_) | RefreshState::Idle | RefreshState::Refreshing(_),
                ..
            } => {}
        }
    }

    pub(super) fn retry(&mut self, worker: &HistoryWorker) {
        self.generation = self.generation.next();
        match &mut self.state {
            ListingState::Initial(initial) => {
                *initial = InitialListingState::request(self.generation, worker);
            }
            ListingState::Loaded { refresh, .. } => {
                *refresh = RefreshState::request(self.generation, worker);
            }
        }
    }

    pub(super) fn invalidate(&mut self) {
        self.generation = self.generation.next();
        match &mut self.state {
            ListingState::Initial(initial) => *initial = InitialListingState::Unrequested,
            ListingState::Loaded { refresh, .. } => *refresh = RefreshState::NeedsRefresh,
        }
    }

    pub(super) fn reset(&mut self) {
        self.generation = self.generation.next();
        self.state = ListingState::Initial(InitialListingState::Unrequested);
    }

    pub(super) fn accept_response(
        &mut self,
        request: ListRequestId,
        entries: Result<HistoryEntries, DbError>,
    ) -> Option<&[RecordingEntry]> {
        if request.generation() != self.generation || self.active_request_id() != Some(request) {
            return None;
        }
        match entries {
            Ok(entries) => {
                self.replace_entries(entries);
                self.cached_entries()
            }
            Err(error) => {
                let message = format!("{error:#}");
                match &mut self.state {
                    ListingState::Initial(initial) => {
                        log::error!("Failed to load history: {error:#}");
                        *initial = InitialListingState::Failed(message);
                    }
                    ListingState::Loaded { refresh, .. } => {
                        log::error!("Failed to refresh history: {error:#}");
                        *refresh = RefreshState::Failed(message);
                    }
                }
                None
            }
        }
    }

    #[cfg(test)]
    pub(super) fn set_entries_for_test(
        &mut self,
        entries: Vec<RecordingEntry>,
    ) -> &[RecordingEntry] {
        self.generation = self.generation.next();
        self.replace_entries(HistoryEntries::new(entries));
        self.cached_entries().unwrap_or(&[])
    }

    pub(super) fn view(&self) -> RecordingListing<'_> {
        match &self.state {
            ListingState::Initial(
                InitialListingState::Unrequested | InitialListingState::Loading(_),
            ) => RecordingListing::Pending,
            ListingState::Initial(InitialListingState::Failed(message)) => {
                RecordingListing::Failed { message }
            }
            ListingState::Loaded { cached, refresh } => match refresh {
                RefreshState::Idle => RecordingListing::Ready {
                    revision: cached.revision,
                    entries: &cached.entries,
                },
                RefreshState::NeedsRefresh | RefreshState::Refreshing(_) => {
                    RecordingListing::Refreshing {
                        revision: cached.revision,
                        entries: &cached.entries,
                    }
                }
                RefreshState::Failed(message) => RecordingListing::RefreshFailed {
                    revision: cached.revision,
                    entries: &cached.entries,
                    message,
                },
            },
        }
    }

    pub(super) fn cached_entries(&self) -> Option<&[RecordingEntry]> {
        match &self.state {
            ListingState::Loaded { cached, .. } => Some(&cached.entries),
            ListingState::Initial(_) => None,
        }
    }

    pub(super) fn entry_for(&self, db_ref: &DatabaseRef) -> Option<&RecordingEntry> {
        self.cached_entries()?
            .iter()
            .find(|entry| entry.db_ref == *db_ref)
    }

    pub(super) fn latest_recording(&self) -> Option<&RecordingEntry> {
        self.cached_entries()?.iter().max_by(|a, b| {
            a.meta
                .time_range
                .map(NavPointTimeRange::start_us)
                .cmp(&b.meta.time_range.map(NavPointTimeRange::start_us))
                .then_with(|| a.db_ref.identity.cmp(&b.db_ref.identity))
                .then_with(|| a.db_ref.group_name.cmp(&b.db_ref.group_name))
        })
    }

    #[cfg(test)]
    pub(super) fn active_request(&self) -> Option<ListRequestId> {
        self.active_request_id()
    }

    fn replace_entries(&mut self, entries: HistoryEntries) {
        self.revision = self.revision.wrapping_add(1);
        self.state = ListingState::Loaded {
            cached: CachedListing {
                revision: self.revision,
                entries,
            },
            refresh: RefreshState::Idle,
        };
    }

    fn active_request_id(&self) -> Option<ListRequestId> {
        match &self.state {
            ListingState::Initial(InitialListingState::Loading(request))
            | ListingState::Loaded {
                refresh: RefreshState::Refreshing(request),
                ..
            } => Some(*request),
            ListingState::Initial(
                InitialListingState::Failed(_) | InitialListingState::Unrequested,
            )
            | ListingState::Loaded {
                refresh: RefreshState::Failed(_) | RefreshState::Idle | RefreshState::NeedsRefresh,
                ..
            } => None,
        }
    }
}

pub(super) enum RecordingListing<'a> {
    Failed {
        message: &'a str,
    },
    Pending,
    Ready {
        revision: u64,
        entries: &'a HistoryEntries,
    },
    RefreshFailed {
        revision: u64,
        entries: &'a HistoryEntries,
        message: &'a str,
    },
    Refreshing {
        revision: u64,
        entries: &'a HistoryEntries,
    },
}

impl<'a> RecordingListing<'a> {
    pub(super) fn snapshot(&self) -> Option<(u64, &'a [RecordingEntry])> {
        match self {
            Self::Ready { revision, entries }
            | Self::Refreshing { revision, entries }
            | Self::RefreshFailed {
                revision, entries, ..
            } => Some((*revision, entries)),
            Self::Failed { .. } | Self::Pending => None,
        }
    }

    pub(super) fn is_refreshing(&self) -> bool {
        matches!(self, Self::Pending | Self::Refreshing { .. })
    }
}

enum ListingState {
    Initial(InitialListingState),
    Loaded {
        cached: CachedListing,
        refresh: RefreshState,
    },
}

impl Default for ListingState {
    fn default() -> Self {
        Self::Initial(InitialListingState::Unrequested)
    }
}

enum InitialListingState {
    Failed(String),
    Loading(ListRequestId),
    Unrequested,
}

impl InitialListingState {
    fn request(generation: ListGeneration, worker: &HistoryWorker) -> Self {
        match worker.list(generation) {
            Some(request) => Self::Loading(request),
            None => {
                log::error!("Failed to load history: history database is unavailable");
                Self::Failed(UNAVAILABLE_DATABASE_MESSAGE.to_owned())
            }
        }
    }
}

struct CachedListing {
    revision: u64,
    entries: HistoryEntries,
}

enum RefreshState {
    Failed(String),
    Idle,
    NeedsRefresh,
    Refreshing(ListRequestId),
}

impl RefreshState {
    fn request(generation: ListGeneration, worker: &HistoryWorker) -> Self {
        match worker.list(generation) {
            Some(request) => Self::Refreshing(request),
            None => {
                log::error!("Failed to refresh history: history database is unavailable");
                Self::Failed(UNAVAILABLE_DATABASE_MESSAGE.to_owned())
            }
        }
    }
}
