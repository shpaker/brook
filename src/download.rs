use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{
    SystemTime,
    UNIX_EPOCH,
};

use serde::{
    Deserialize,
    Serialize,
};
use uuid::Uuid;

use crate::chunks::Plan;

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Status {
    Queued,
    Downloading,
    Waiting,
    Pausing,
    Paused,
    Interrupted,
    Completed,
    Failed,
    Canceled,
}
impl Status {
    pub fn busy(self) -> bool {
        matches!(
            self,
            Self::Downloading | Self::Queued | Self::Waiting | Self::Pausing
        )
    }
    pub fn queued(self) -> bool {
        self.busy() || matches!(self, Self::Paused | Self::Interrupted)
    }
    pub fn resumable(self) -> bool {
        matches!(self, Self::Paused | Self::Interrupted | Self::Failed)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Download {
    pub id: Uuid,
    /// Subscription that owns this queue entry, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub podcast: Option<Uuid>,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<crate::media::Selection>,
    pub domain: String,
    pub folder: PathBuf,
    pub name: String,
    pub status: Status,
    pub created: u64,
    pub finished: Option<u64>,
    pub total: Option<u64>,
    pub bytes: u64,
    pub parts: u32,
    pub saved: u32,
    pub attempts: u32,
    pub elapsed_ms: u64,
    pub error: Option<String>,
    pub needs_restart: bool,
    #[serde(skip)]
    pub active: usize,
    #[serde(skip)]
    pub speed: u64,
    #[serde(skip)]
    pub missing: bool,
    #[serde(skip)]
    pub inaccessible: bool,
    #[serde(skip)]
    pub unsaved: bool,
    /// Seconds remaining in a server-wide rate limit, for live snapshots only.
    #[serde(skip)]
    pub retry_after: Option<u64>,
}
impl Download {
    pub fn path(&self) -> PathBuf {
        self.folder.join(&self.name)
    }
    pub fn parallel(&self) -> bool {
        self.parts > 1
    }
    pub fn would_lose_progress(&self) -> bool {
        self.status != Status::Completed
            && (self.bytes > 0 || self.media.is_some() && self.needs_restart)
    }
    pub fn can_clear_history(&self) -> bool {
        self.podcast.is_none()
            && matches!(self.status, Status::Completed | Status::Canceled)
            && !self.unsaved
            && !self.would_lose_progress()
    }
    pub(crate) fn new(url: url::Url, folder: PathBuf) -> Self {
        Self {
            id: Uuid::new_v4(),
            podcast: None,
            domain: url.host_str().unwrap_or_default().into(),
            name: crate::files::filename(&url, None),
            url: url.into(),
            media: None,
            folder,
            status: Status::Queued,
            created: now(),
            finished: None,
            total: None,
            bytes: 0,
            parts: 0,
            saved: 0,
            attempts: 1,
            elapsed_ms: 0,
            error: None,
            needs_restart: false,
            active: 0,
            speed: 0,
            missing: false,
            inaccessible: false,
            unsaved: false,
            retry_after: None,
        }
    }
    pub(crate) fn set_status(&mut self, status: Status) {
        self.status = status;
        self.finished = (!status.queued()).then(now);
        self.error = None;
        self.active = 0;
        self.speed = 0;
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct PartialFile {
    pub path: PathBuf,
    pub identity: file_id::FileId,
    pub source: String,
    pub etag: Option<String>,
    pub plan: Option<Plan>,
    // A part is recorded only after the data is synced.
    pub saved: BTreeMap<u32, String>,
    pub complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    // Identity of the exclusively created target and whether its copy was synced.
    pub copy_id: Option<(file_id::FileId, bool)>,
    pub single_on_restart: bool,
}
impl PartialFile {
    pub fn valid_map(&self, total: Option<u64>) -> bool {
        match self.plan {
            Some(plan) => {
                total == Some(plan.total)
                    && Plan::from_saved(plan.total, plan.size).is_ok()
                    && self
                        .saved
                        .iter()
                        .all(|(&i, hash)| i < plan.count() && !hash.is_empty())
            }
            None => {
                self.saved.is_empty()
                    && (!self.complete
                        || total.is_some()
                            && self.stream_hash.as_ref().is_some_and(|h| !h.is_empty()))
            }
        }
    }

    pub fn is_complete(&self) -> bool {
        match self.plan {
            Some(plan) => {
                self.saved.len() == plan.count() as usize
                    && self.saved.keys().copied().eq(0..plan.count())
            }
            None => self.complete,
        }
    }

    pub fn saved_bytes(&self) -> u64 {
        self.plan.map_or(0, |p| {
            self.saved
                .keys()
                .filter_map(|&i| p.range(i))
                .map(|r| r.end - r.start)
                .sum()
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Job {
    pub view: Download,
    pub partial: Option<PartialFile>,
}
impl Job {
    pub fn detach_partial(&mut self, reason: &str) {
        self.partial = None;
        self.view.needs_restart = true;
        self.view.saved = 0;
        self.view.bytes = 0;
        self.view.parts = 0;
        self.view.error = Some(reason.into());
    }

    pub fn checkpoint(&mut self) {
        if let Some(p) = &self.partial
            && let Some(plan) = p.plan
        {
            self.view.parts = plan.count();
            self.view.saved = p.saved.len() as u32;
            self.view.bytes = p.saved_bytes();
        }
    }
}
