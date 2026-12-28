mod podcasts;
pub(crate) mod requests;

use std::collections::{
    HashMap,
    HashSet,
};
use std::path::PathBuf;
use std::sync::Arc;
mod views;
use std::time::{
    Duration,
    Instant,
};

use anyhow::{
    Context,
    Result,
    ensure,
};
use tokio::sync::{
    Semaphore,
    mpsc,
    oneshot,
    watch,
};
use uuid::Uuid;
pub use views::Downloads;

use crate::db::{
    Db,
    Settings,
};
use crate::download::Job;
use crate::transfer::{
    Event,
    Transfer,
};
use crate::{
    Download,
    Status,
    files,
    http,
    podcast,
};

#[derive(Debug)]
pub enum Command {
    Podcast(podcast::Action),
    Add {
        url: String,
        folder: PathBuf,
        set_default: bool,
    },
    AddMedia {
        url: String,
        folder: PathBuf,
        selection: crate::media::Selection,
    },
    Pause(Uuid),
    Resume(Uuid),
    Retry(Uuid),
    Restart(Uuid),
    Cancel(Uuid),
    Remove(Uuid),
    /// Only clear finished entries included in the user's confirmation.
    ClearHistory(Vec<Uuid>),
    SetFolder(PathBuf),
    WindowSize(u32, u32),
    PauseAll,
}
impl Command {
    fn is_form(&self) -> bool {
        matches!(
            self,
            Self::Add { .. } | Self::AddMedia { .. } | Self::SetFolder(_)
        )
    }
}

/// The result of one download attempt that completed or needs user action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadOutcome {
    pub id: Uuid,
    pub podcast: Option<Uuid>,
    pub podcast_automatic: bool,
    pub status: Status,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub downloads: Downloads,
    pub podcasts: Arc<podcast::Library>,
    pub folder: PathBuf,
    pub window: Option<(u32, u32)>,
    pub selection: Option<(u64, Uuid)>,
    pub notice: Option<(u64, String)>,
    pub paused_all: bool,
    settings_unsaved: bool,
    pub form_error: Option<(u64, String)>,
}
impl Snapshot {
    pub fn get(&self, id: Uuid) -> Option<&Download> {
        self.downloads.position(id).map(|i| &self.downloads[i])
    }
    pub fn busy(&self) -> bool {
        self.downloads.queued().any(|d| d.status.busy())
    }
    pub fn unsaved(&self) -> bool {
        self.settings_unsaved || self.downloads.iter().any(|d| d.unsaved)
    }
    pub fn recent(&self) -> Vec<&Download> {
        self.downloads.recent()
    }
}

enum Request {
    Command {
        command: Box<Command>,
        reply: Option<oneshot::Sender<Result<Option<Uuid>>>>,
    },
    Flush(oneshot::Sender<()>),
    Subscribe(mpsc::UnboundedSender<DownloadOutcome>),
}

pub struct DownloadManager {
    tx: Option<mpsc::UnboundedSender<Request>>,
    pub updates: watch::Receiver<Snapshot>,
    owner: Option<std::thread::JoinHandle<()>>,
}
impl DownloadManager {
    pub fn open() -> Result<Self> {
        Self::start(
            std::env::var_os("BROOK_APP_DIR")
                .filter(|p| !p.is_empty())
                .map(PathBuf::from),
        )
    }
    pub fn open_in(folder: impl Into<PathBuf>) -> Result<Self> {
        Self::start(Some(folder.into()))
    }
    fn start(root: Option<PathBuf>) -> Result<Self> {
        let (db, settings, jobs) = Db::open(root)?;
        let (tx, rx) = mpsc::unbounded_channel();
        let (events, reports) = mpsc::unbounded_channel();
        let snapshot = Snapshot {
            podcasts: Arc::new(db.podcasts(&jobs)?),
            downloads: Downloads::new(&jobs),
            folder: settings.folder.clone(),
            window: settings.window,
            selection: None,
            notice: None,
            form_error: None,
            paused_all: false,
            settings_unsaved: false,
        };
        let (output, updates) = watch::channel(snapshot.clone());
        let core = Core {
            db,
            podcasts: podcasts::Tasks::new()?,
            media_slot: Arc::new(Semaphore::new(1)),
            requests: requests::Queue::restore(&settings.cooldowns),
            settings,
            jobs,
            running: HashMap::new(),
            events,
            subscribers: Vec::new(),
            client: http::client()?,
            snapshot,
            seq: 0,
            pausing: false,
            dirty: true,
            rebuild: false,
        };
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(3)
            .enable_all()
            .build()?;
        let owner = std::thread::Builder::new()
            .name("brook".into())
            .spawn(move || rt.block_on(core.run(rx, reports, output)))?;
        Ok(Self {
            tx: Some(tx),
            owner: Some(owner),
            updates,
        })
    }
    pub fn send(&self, cmd: Command) -> Result<()> {
        self.enqueue(Request::Command {
            command: Box::new(cmd),
            reply: None,
        })
    }

    /// Receive live Completed, Failed and Interrupted outcomes in manager order.
    /// Subscribe before submitting commands. History is never replayed and an
    /// outcome can arrive before the corresponding snapshot is published.
    pub fn subscribe_outcomes(&self) -> Result<mpsc::UnboundedReceiver<DownloadOutcome>> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.enqueue(Request::Subscribe(tx))?;
        Ok(rx)
    }

    /// Submit Add, AddMedia or SetFolder on the same queue as `send`. The reply
    /// follows snapshot publication and contains the new or duplicate ID for additions.
    /// Form errors go to the caller alone. Dropping the receiver does not cancel the command.
    pub fn send_form(&self, command: Command) -> Result<oneshot::Receiver<Result<Option<Uuid>>>> {
        ensure!(command.is_form(), "Expected Add, AddMedia or SetFolder");
        let (reply, result) = oneshot::channel();
        self.enqueue(Request::Command {
            command: Box::new(command),
            reply: Some(reply),
        })?;
        Ok(result)
    }

    /// Publish all commands queued before this call, including ordinary
    /// retries and resumes. Read the watch channel after the reply.
    pub fn flush_commands(&self) -> Result<oneshot::Receiver<()>> {
        let (reply, result) = oneshot::channel();
        self.enqueue(Request::Flush(reply))?;
        Ok(result)
    }

    fn enqueue(&self, request: Request) -> Result<()> {
        self.tx
            .as_ref()
            .unwrap()
            .send(request)
            .map_err(|_| anyhow::anyhow!("Download manager stopped"))
    }
}
impl Drop for DownloadManager {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(t) = self.owner.take() {
            let _ = t.join();
        }
    }
}

struct Running {
    failures: requests::Failures,
    stop: watch::Sender<bool>,
    cancel: bool,
    restart: bool,
    live: HashMap<u32, u64>,
    last: Instant,
    sample: Instant,
    previous: u64,
    failed: Option<String>,
    reserved: Option<(PathBuf, file_id::FileId)>,
}
impl Running {
    fn tick(&mut self, d: &mut Download) {
        let now = Instant::now();
        if !self.live.is_empty() {
            d.elapsed_ms += (now - self.last).as_millis() as u64;
        }
        self.last = now;
        if now - self.sample >= Duration::from_millis(500) {
            d.speed = (d.bytes.saturating_sub(self.previous) as f64
                / (now - self.sample).as_secs_f64()) as u64;
            self.sample = now;
            self.previous = d.bytes;
        }
    }
}

struct Core {
    db: Db,
    podcasts: podcasts::Tasks,
    media_slot: Arc<Semaphore>,
    settings: Settings,
    jobs: Vec<Job>,
    running: HashMap<Uuid, Running>,
    events: mpsc::UnboundedSender<(Uuid, Event)>,
    subscribers: Vec<mpsc::UnboundedSender<DownloadOutcome>>,
    client: reqwest::Client,
    requests: requests::Queue,
    snapshot: Snapshot,
    seq: u64,
    pausing: bool,
    dirty: bool,
    rebuild: bool,
}
impl Core {
    async fn run(
        mut self,
        mut commands: mpsc::UnboundedReceiver<Request>,
        mut events: mpsc::UnboundedReceiver<(Uuid, Event)>,
        out: watch::Sender<Snapshot>,
    ) {
        let mut tick = tokio::time::interval(Duration::from_millis(80));
        let mut audit = tokio::time::interval(Duration::from_secs(3));
        let mut closing = false;
        self.restore_podcasts();
        loop {
            let result = tokio::select! {
                cmd = commands.recv(), if !closing => match cmd {
                    Some(request) => self.handle_command(request, &out),
                    None => {
                        closing = true;
                        self.podcasts.stop();
                        self.pause_all();
                        Ok(())
                    }
                },
                Some((id, event)) = events.recv() => self.handle_event(id, event),
                Some(result) = self.podcasts.tasks.join_next(), if !closing && !self.podcasts.tasks.is_empty() => {
                    result.map_err(Into::into).and_then(|event| self.podcast_event(event))
                }
                _ = audit.tick() => {
                    if !closing && !self.pausing && !self.snapshot.paused_all && self.podcasts.due() {
                        self.refresh_podcasts(None);
                    }
                    self.check_files();
                    self.save_limits()
                }
                _ = tick.tick() => {
                    let expired = self.requests.expire(&mut self.settings.cooldowns);
                    self.requests.dispatch(&self.running, &self.events);
                    self.publish(&out);
                    if expired {
                        self.snapshot.settings_unsaved = true;
                        self.save_limits()
                    } else {
                        Ok(())
                    }
                }
            };
            if let Err(e) = result {
                self.pausing = false;
                self.snapshot.paused_all = false;
                self.notice(&e.to_string());
            }
            if self.running.is_empty() {
                if closing {
                    break;
                }
                if self.pausing {
                    self.pausing = false;
                    self.snapshot.paused_all = true;
                    self.dirty = true;
                }
            }
        }
    }

    fn handle_command(&mut self, request: Request, out: &watch::Sender<Snapshot>) -> Result<()> {
        let (command, reply) = match request {
            Request::Subscribe(tx) => {
                self.subscribers.retain(|s| !s.is_closed());
                self.subscribers.push(tx);
                return Ok(());
            }
            Request::Flush(reply) => {
                self.publish(out);
                let _ = reply.send(());
                return Ok(());
            }
            Request::Command { command, reply } => (*command, reply),
        };
        self.seq += 1;
        self.rebuild = true;
        self.dirty = true;
        let form = command.is_form();
        let result = self.command(command);
        if let Some(reply) = reply {
            // A quit request immediately after submission must see the new queue.
            self.publish(out);
            let _ = reply.send(result);
            return Ok(());
        }
        if form && let Err(e) = &result {
            self.snapshot.form_error = Some((self.seq, e.to_string()));
        }
        result.map(|_| ())
    }

    fn handle_event(&mut self, id: Uuid, event: Event) -> Result<()> {
        self.dirty = true;
        match event {
            Event::Acquire(origin, reply) => {
                self.requests.push(id, origin, reply);
                self.requests.dispatch(&self.running, &self.events);
                return Ok(());
            }
            Event::Release(release) => {
                let changed = self.requests.release(
                    release,
                    self.running.get_mut(&id),
                    &mut self.settings.cooldowns,
                );
                self.requests.dispatch(&self.running, &self.events);
                if changed {
                    self.snapshot.settings_unsaved = true;
                    self.save_limits()?;
                }
                return Ok(());
            }
            _ => {}
        }
        self.rebuild |= matches!(event, Event::End(_));
        let result = self.report(id, event);
        if let Err(e) = &result
            && let Some(run) = self.running.get_mut(&id)
        {
            run.failed = Some(e.to_string());
            run.stop.send_replace(true);
        }
        result
    }

    fn save_limits(&mut self) -> Result<()> {
        if self.snapshot.settings_unsaved {
            self.db
                .settings(&self.settings)
                .context("Could not save server wait times")?;
            self.snapshot.settings_unsaved = false;
            self.dirty = true;
        }
        Ok(())
    }

    fn check_files(&mut self) {
        for job in &mut self.jobs {
            let d = &mut job.view;
            if d.status != Status::Completed {
                continue;
            }
            let (missing, inaccessible) = match d.path().symlink_metadata() {
                Ok(m) => (false, !m.is_file()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && d.folder.is_dir() => {
                    (true, false)
                }
                Err(_) => (false, true),
            };
            self.rebuild |= (d.missing, d.inaccessible) != (missing, inaccessible);
            self.dirty |= self.rebuild;
            d.missing = missing;
            d.inaccessible = inaccessible;
        }
    }

    fn publish(&mut self, out: &watch::Sender<Snapshot>) {
        if !self.dirty && self.running.is_empty() {
            return;
        }
        if self.rebuild {
            self.snapshot.downloads = Downloads::new(&self.jobs);
            self.rebuild = false;
        }
        let rows = &mut self.snapshot.downloads;
        for (&id, run) in &mut self.running {
            if let Some(i) = rows.position(id) {
                run.tick(&mut self.jobs[i].view);
            }
        }
        rows.refresh(
            &self.jobs,
            self.running.keys().copied(),
            &self.requests.waits(),
        );
        out.send_replace(self.snapshot.clone());
        self.dirty = false;
    }

    fn emit_outcome(&mut self, idx: usize) {
        let d = &self.jobs[idx].view;
        if matches!(
            d.status,
            Status::Completed | Status::Failed | Status::Interrupted
        ) {
            let podcast_automatic = self.automatic_episode(d);
            self.subscribers.retain(|tx| {
                tx.send(DownloadOutcome {
                    id: d.id,
                    podcast: d.podcast,
                    podcast_automatic,
                    status: d.status,
                    name: d.name.clone(),
                })
                .is_ok()
            });
        }
    }

    fn notice(&mut self, msg: &str) {
        self.seq += 1;
        self.snapshot.notice = Some((self.seq, msg.into()));
        self.dirty = true;
    }
    fn index(&self, id: Uuid) -> Result<usize> {
        if !self.rebuild {
            return self
                .snapshot
                .downloads
                .position(id)
                .context("Download no longer exists");
        }
        self.jobs
            .iter()
            .position(|j| j.view.id == id)
            .context("Download no longer exists")
    }
    fn pause_all(&mut self) {
        self.pausing = true;
        for job in &mut self.jobs {
            if let Some(r) = self.running.get_mut(&job.view.id) {
                job.view.status = Status::Pausing;
                r.stop.send_replace(true);
            }
        }
    }
    fn command(&mut self, cmd: Command) -> Result<Option<Uuid>> {
        use Command::*;
        if let WindowSize(w, h) = cmd {
            self.settings.window = Some((w, h));
            self.snapshot.window = self.settings.window;
            self.db.settings(&self.settings)?;
            return Ok(None);
        }
        ensure!(!self.pausing, "Pausing downloads");
        self.snapshot.paused_all = false;
        let id = match cmd {
            Podcast(action) => return self.podcast_command(action),
            PauseAll => {
                self.save_limits()?;
                for job in self.jobs.iter_mut().filter(|j| j.view.unsaved) {
                    self.db.save(job)?;
                    job.view.unsaved = false;
                }
                self.pause_all();
                return Ok(None);
            }
            SetFolder(folder) => {
                self.folder(files::folder(&folder)?)?;
                return Ok(None);
            }
            ClearHistory(ids) => {
                let confirmed: HashSet<_> = ids.into_iter().collect();
                let clear = |job: &Job| {
                    job.view.can_clear_history()
                        && job.partial.is_none()
                        && confirmed.contains(&job.view.id)
                };
                self.db.remove(self.jobs.iter().filter(|job| clear(job)))?;
                self.jobs.retain(|job| !clear(job));
                return Ok(None);
            }
            Add {
                url,
                folder,
                set_default,
            } => {
                let url = http::parse_url(&url)?;
                let folder = files::folder(&folder)?;
                if set_default {
                    self.folder(folder.clone())?;
                }
                return self.add(Download::new(url, folder)).map(Some);
            }
            AddMedia {
                url,
                folder,
                selection,
            } => {
                selection.validate()?;
                let mut view = Download::new(http::media_url(&url)?, files::folder(&folder)?);
                view.name = selection.filename();
                view.media = Some(selection);
                return self.add(view).map(Some);
            }
            Pause(id) | Cancel(id) | Remove(id) | Resume(id) | Retry(id) | Restart(id) => id,
            WindowSize(..) => unreachable!(),
        };
        let idx = self.index(id)?;
        let d = self.jobs[idx].view.clone();
        if d.status.resumable() && matches!(cmd, Resume(_) | Retry(_) | Restart(_)) {
            if let Some(id) = self.duplicate(&d) {
                return Ok(Some(id));
            }
            let reset = matches!(cmd, Restart(_));
            ensure!(!d.needs_restart || reset, "Restart confirmation required");
            if matches!(cmd, Retry(_)) {
                self.jobs[idx].view.attempts = self.jobs[idx].view.attempts.map(|n| n + 1);
            }
            self.start(id, reset)?;
        } else if matches!(cmd, Pause(_) | Cancel(_)) && d.status.queued() {
            if let Some(run) = self.running.get_mut(&id) {
                run.cancel |= matches!(cmd, Cancel(_));
                self.jobs[idx].view.status = Status::Pausing;
                run.stop.send_replace(true);
            } else if matches!(cmd, Cancel(_)) {
                self.cancel(idx)?
            }
        } else if matches!(cmd, Remove(_)) && !d.status.queued() {
            if d.podcast.is_some() && d.status == Status::Failed {
                self.cancel(idx)?;
                return Ok(None);
            }
            ensure!(d.podcast.is_none(), "Manage this episode in Podcasts");
            files::clean_copy(&mut self.jobs[idx])?;
            self.db.remove([&self.jobs[idx]])?;
            if let Some(p) = self.jobs.remove(idx).partial {
                self.cleanup(&p);
            }
        }
        Ok(None)
    }
    fn add(&mut self, view: Download) -> Result<Uuid> {
        if let Some(id) = self.duplicate(&view) {
            return Ok(id);
        }
        let id = view.id;
        self.jobs.insert(
            0,
            Job {
                view,
                partial: None,
            },
        );
        if let Err(e) = self.start(id, false) {
            self.jobs.remove(0);
            return Err(e);
        }
        self.snapshot.selection = Some((self.seq, id));
        Ok(id)
    }
    fn folder(&mut self, folder: PathBuf) -> Result<()> {
        let mut settings = self.settings.clone();
        settings.folder = folder.clone();
        self.db.settings(&settings)?;
        self.settings = settings;
        self.snapshot.folder = folder;
        self.notice("Default folder updated");
        Ok(())
    }
    fn duplicate(&mut self, d: &Download) -> Option<Uuid> {
        let job = self.jobs.iter().find(|j| {
            j.view.id != d.id
                && j.view.status.queued()
                && j.view.url == d.url
                && j.view.folder == d.folder
                && j.view.podcast == d.podcast
                && match (&j.view.media, &d.media) {
                    (None, None) => true,
                    (Some(a), Some(b)) => a.same_output(b),
                    _ => false,
                }
        })?;
        let id = job.view.id;
        self.snapshot.selection = Some((self.seq, id));
        self.notice("Already in queue");
        Some(id)
    }
    fn cleanup(&mut self, p: &crate::download::PartialFile) {
        if let Err(e) = self.db.cleanup(&p.path, p.identity) {
            self.notice(&format!("Temporary file left in place: {e}"));
        }
    }

    fn cancel(&mut self, idx: usize) -> Result<()> {
        files::clean_copy(&mut self.jobs[idx])?;
        let mut view = self.jobs[idx].view.clone();
        view.set_status(Status::Canceled);
        view.saved = 0;
        view.bytes = 0;
        view.needs_restart = false;
        view.unsaved = false;
        let canceled = Job {
            view,
            partial: None,
        };
        self.db
            .replace(&canceled, self.jobs[idx].partial.as_ref())?;
        #[cfg(test)]
        crate::db::fault("canceled");
        let old = std::mem::replace(&mut self.jobs[idx], canceled);
        if let Some(p) = old.partial {
            self.cleanup(&p);
        }
        Ok(())
    }
    fn start(&mut self, id: Uuid, restart: bool) -> Result<()> {
        let i = self.index(id)?;
        let job = &mut self.jobs[i];
        files::clean_copy(job)?;
        // A failed Completed transaction may leave only the final name
        // after an exclusive move, or a verified copy beside its source.
        if !restart && files::recover_published(job).unwrap_or(false) {
            let part = self.db.complete(job);
            self.emit_outcome(i);
            self.cleanup(&part?);
            self.prune_podcast(i)?;
            return Ok(());
        }
        let previous = job.view.clone();
        // Publishers rotate signed links. Never switch sources underneath a
        // checkpoint unless the user has explicitly requested a restart.
        if (job.partial.is_none() || restart)
            && let Some(show) = job.view.podcast
            && let Some(episode) = self
                .snapshot
                .podcasts
                .shows
                .iter()
                .find(|s| s.id == show)
                .and_then(|s| s.episodes.iter().find(|e| e.download == Some(id)))
            && episode.url != job.view.url
        {
            let url = http::parse_url(&episode.url)?;
            job.view.domain = url.host_str().unwrap_or_default().into();
            job.view.url = url.into();
            job.view.name = episode.filename();
        }
        job.view.set_status(Status::Queued);
        if let Err(e) = self.db.save(job) {
            job.view = previous;
            return Err(e);
        }
        job.view.unsaved = false;
        self.launch(i, restart);
        Ok(())
    }

    fn launch(&mut self, i: usize, restart: bool) {
        let job = &self.jobs[i];
        let id = job.view.id;
        let (stop, _) = watch::channel(false);
        let feed = job.view.podcast.map(|id| {
            self.snapshot
                .podcasts
                .shows
                .iter()
                .find(|show| show.id == id)
                .expect("Podcast job without a subscription")
                .url
                .clone()
        });
        let work = Transfer {
            client: if feed.is_some() {
                self.podcasts.client.clone()
            } else {
                self.client.clone()
            },
            feed,
            tx: self.events.clone(),
            id,
            stop: stop.clone(),
        };
        let now = Instant::now();
        self.running.insert(
            id,
            Running {
                failures: requests::Failures::default(),
                stop,
                cancel: false,
                restart,
                live: HashMap::new(),
                last: now,
                sample: now,
                previous: job.view.bytes,
                failed: None,
                reserved: None,
            },
        );
        if job.view.media.is_some() {
            tokio::spawn(work.run_media(
                job.clone(),
                restart,
                self.db.root.clone(),
                self.media_slot.clone(),
            ));
        } else {
            tokio::spawn(work.run(job.clone(), self.settings.policy, restart));
        }
    }
    fn report(&mut self, id: Uuid, event: Event) -> Result<()> {
        let idx = self.index(id)?;
        if let Event::End(res) = event {
            let result = self.finish(idx, res);
            self.jobs[idx].view.unsaved = result.is_err();
            // Publication and automatic fallback can temporarily mark a job interrupted.
            self.emit_outcome(idx);
            if result.is_ok() && self.jobs[idx].view.status == Status::Completed {
                self.prune_podcast(idx)?;
            }
            return result;
        }
        let r = self.running.get_mut(&id).context("Download has stopped")?;
        if let Event::Create(nonempty, ack) = event {
            if !*r.stop.borrow() {
                let reserved = self.db.create(&self.jobs[idx], nonempty)?;
                r.reserved = Some(reserved.clone());
                let _ = ack.send(reserved);
            }
            return Ok(());
        }
        if let Event::Ready(part, base, total, ack) = event {
            if *r.stop.borrow() {
                return Ok(());
            }
            let mut j = self.jobs[idx].clone();
            let d = &mut j.view;
            // A feed's enclosure server must not select an executable filename.
            let base = if d.podcast.is_some() { &d.name } else { &base };
            let name = files::available(&d.folder, base, |path| {
                self.jobs.iter().any(|x| {
                    x.view.id != id
                        && (x.view.status.queued() || x.partial.is_some())
                        && x.view.path() == path
                })
            })?;
            d.name = name;
            d.total = total;
            if r.restart {
                d.bytes = 0;
                d.saved = 0;
                d.parts = 0;
                d.elapsed_ms = 0;
                d.attempts = d.attempts.map(|n| n + 1);
                r.previous = 0;
                r.restart = false;
            }
            d.needs_restart = false;
            d.status = Status::Downloading;
            d.error = None;
            if part.complete {
                d.bytes = total.context("Missing assembled file size")?;
            }
            let old = j.partial.take().filter(|p| p.path != part.path);
            j.partial = Some(*part);
            j.checkpoint();
            self.db.replace(&j, old.as_ref())?;
            r.reserved = None;
            self.jobs[idx] = j;
            if let Some(p) = old {
                self.cleanup(&p);
            }
            let _ = ack.send(());
            return Ok(());
        }
        let job = &mut self.jobs[idx];
        let d = &mut job.view;
        r.tick(d);
        match event {
            Event::MediaSaved {
                bytes,
                digest,
                identity,
                validator,
                ack,
            } => {
                let p = job.partial.as_mut().context("Missing media file")?;
                p.identity = identity;
                p.stream_hash = Some(digest);
                p.etag = validator;
                d.bytes = bytes;
                self.db.save(job)?;
                let _ = ack.send(());
                return Ok(());
            }
            Event::StreamHash(hash, identity) => {
                let p = job.partial.as_mut().context("Missing partial file")?;
                p.stream_hash = Some(hash);
                p.identity = identity;
            }
            Event::Progress(i, n) => {
                let old = r.live.insert(i, n).unwrap_or_default();
                d.bytes = if d.media.is_some() {
                    n
                } else {
                    d.bytes.saturating_sub(old) + n
                };
                if d.status != Status::Pausing {
                    d.status = Status::Downloading;
                    d.error = None;
                }
            }
            Event::Waiting(i) => {
                d.bytes = d
                    .bytes
                    .saturating_sub(r.live.remove(&i).unwrap_or_default());
                if r.live.is_empty() && d.status != Status::Pausing {
                    d.status = Status::Waiting;
                    d.error = Some("Connection interrupted".into());
                    d.speed = 0;
                }
            }
            Event::Saved(i, digest, ack) => {
                let p = job.partial.as_mut().context("Missing partial file")?;
                let range = p
                    .plan
                    .and_then(|plan| plan.range(i))
                    .context("Invalid chunk")?;
                ensure!(p.saved.insert(i, digest).is_none(), "Duplicate chunk");
                d.saved += 1;
                d.bytes = d
                    .bytes
                    .saturating_sub(r.live.remove(&i).unwrap_or_default())
                    + (range.end - range.start);
                d.active = r.live.len();
                self.db.save(job)?;
                #[cfg(test)]
                crate::db::fault("saved");
                let _ = ack.send(());
                return Ok(());
            }
            _ => unreachable!(),
        }
        d.active = r.live.len();
        Ok(())
    }
    fn finish(&mut self, idx: usize, result: Result<u64>) -> Result<()> {
        let job = &mut self.jobs[idx];
        let mut run = self
            .running
            .remove(&job.view.id)
            .context("Download stopped")?;
        run.tick(&mut job.view);
        if let Some((path, identity)) = run.reserved {
            // A pause or failed conversion can leave a newly reserved file
            // outside the job. The journal retries cleanup if it is in use.
            let _ = self.db.cleanup(&path, identity);
        }
        job.checkpoint();
        let d = &mut job.view;
        if run.cancel {
            d.set_status(Status::Paused);
            return self.cancel(idx);
        }
        if let Some(message) = run.failed {
            d.set_status(Status::Failed);
            d.error = Some(message);
            self.db.save(job)?;
            anyhow::bail!("Could not save download state")
        }
        let result = result.and_then(|total| {
            ensure!(d.podcast.is_none() || total > 0, "Empty podcast episode");
            Ok(total)
        });
        match result {
            Ok(total) => {
                d.bytes = total;
                d.total = Some(total);
                job.partial
                    .as_mut()
                    .context("Missing partial file")?
                    .complete = true;
                d.set_status(Status::Interrupted);
                let base = job.view.name.clone();
                let publication = loop {
                    self.db.save(job)?;
                    #[cfg(test)]
                    crate::db::fault("before_publish");
                    match files::publish(job, |job| self.db.save(job)) {
                        Ok(false) => {
                            job.view.name = files::available(&job.view.folder, &base, |_| false)?
                        }
                        result => break result,
                    }
                };
                match publication {
                    Ok(_) => {
                        #[cfg(test)]
                        crate::db::fault("published");
                        let p = self.db.complete(job)?;
                        #[cfg(test)]
                        crate::db::fault("completed");
                        self.cleanup(&p);
                        return Ok(());
                    }
                    Err(e) => {
                        job.view.set_status(Status::Failed);
                        job.view.error = Some(e.to_string());
                    }
                }
            }
            Err(e) => {
                let paused = d.status == Status::Pausing;
                let changed = e.is::<http::Changed>() || e.is::<files::InvalidPartial>();
                if d.media.is_none()
                    && let Some(reason) = e.downcast_ref::<http::Changed>()
                    && let Some(part) = &mut job.partial
                {
                    part.single_on_restart = true;
                    // All range writers have stopped and their Saved events have been processed.
                    if matches!(reason, http::Changed::IfMatchFailed)
                        && !paused
                        && part.saved.is_empty()
                    {
                        d.set_status(Status::Interrupted);
                        let id = d.id;
                        return self.start(id, true);
                    }
                }
                let stream = d.media.is_none()
                    && job
                        .partial
                        .as_ref()
                        .is_some_and(|p| p.plan.is_none() && !p.complete);
                d.needs_restart |=
                    ((!paused || d.media.is_some()) && changed && job.partial.is_some())
                        || (stream && d.bytes > 0);
                let discard = stream && d.bytes == 0;
                let exhausted = run.failures.exhausted();
                d.set_status(if paused {
                    Status::Paused
                } else if exhausted
                    || d.parallel() && (changed || http::transient(&e))
                    || d.media.is_some() && (d.bytes > 0 || d.needs_restart)
                {
                    Status::Interrupted
                } else {
                    Status::Failed
                });
                if !paused {
                    d.error = Some(if exhausted {
                        "Server rate limit (HTTP 429) after 10 attempts".into()
                    } else {
                        e.to_string()
                    });
                }
                if discard && let Some(p) = job.partial.take() {
                    if let Err(e) = self.db.replace(job, Some(&p)) {
                        job.partial = Some(p);
                        return Err(e);
                    }
                    self.cleanup(&p);
                    return Ok(());
                }
            }
        }
        self.db.save(job)
    }
}

#[cfg(test)]
mod measure;
#[cfg(test)]
mod media_tests;
