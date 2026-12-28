//! The manager owns subscriptions and the links between episodes and jobs.
//! Workers only fetch feed data or verify already retired output files.
#[cfg(test)]
mod tests;
use std::collections::{
    HashMap,
    HashSet,
};
use std::sync::Arc;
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
    watch,
};
use tokio::task::JoinSet;
use uuid::Uuid;

use super::{
    Core,
    Download,
    Downloads,
    Job,
    Status,
    files,
    http,
    podcast,
};
use crate::podcast::{
    Action,
    Episode,
    Feed,
    Initial,
    Library,
    Options,
    Overrides,
    Show,
};

pub(super) enum Report {
    Feed(Target, Result<Feed>),
    Cleanup(Result<(Vec<Uuid>, usize)>),
}
pub(super) enum Target {
    Subscribe(Initial, Overrides),
    Refresh(Uuid),
}

pub(super) struct Tasks {
    pub tasks: JoinSet<Report>,
    pub client: reqwest::Client,
    slots: Arc<Semaphore>,
    disk: Arc<Semaphore>,
    stop: watch::Sender<bool>,
    next: Instant,
}
impl Tasks {
    pub fn new() -> Result<Self> {
        Ok(Self {
            tasks: JoinSet::new(),
            client: http::podcast_client()?,
            slots: Arc::new(Semaphore::new(4)),
            disk: Arc::new(Semaphore::new(1)),
            stop: watch::channel(false).0,
            next: Instant::now(),
        })
    }

    pub fn stop(&mut self) {
        self.stop.send_replace(true);
        self.tasks.abort_all();
    }

    pub fn due(&self) -> bool {
        Instant::now() >= self.next
    }

    fn schedule(&mut self, minutes: u32) {
        self.next = Instant::now() + Duration::from_secs(u64::from(minutes) * 60);
    }

    fn fetch(&mut self, target: Target, url: String) {
        let client = self.client.clone();
        let slots = self.slots.clone();
        self.tasks.spawn(async move {
            let _slot = slots.acquire().await.unwrap();
            Report::Feed(target, podcast::fetch(&client, &url).await)
        });
    }

    fn cleanup(&mut self, files: Vec<(Uuid, files::PodcastFile)>) {
        if files.is_empty() {
            return;
        }
        let disk = self.disk.clone();
        let stop = self.stop.subscribe();
        self.tasks.spawn(async move {
            let _slot = disk.acquire().await.unwrap();
            Report::Cleanup(
                tokio::task::spawn_blocking(move || {
                    let mut skipped = 0;
                    let mut done = Vec::new();
                    for (id, file) in files {
                        if *stop.borrow() {
                            break;
                        }
                        if file.discard(&stop).is_err() {
                            skipped += 1;
                        }
                        done.push(id);
                    }
                    (done, skipped)
                })
                .await
                .map_err(Into::into),
            )
        });
    }
}

fn validate(options: Options) -> Result<()> {
    ensure!(
        options.keep.is_none_or(|n| (1..=100_000).contains(&n)),
        "Choose a limit between 1 and 100000 episodes"
    );
    Ok(())
}

fn show_mut(library: &mut Library, id: Uuid) -> Result<&mut Show> {
    library
        .shows
        .iter_mut()
        .find(|s| s.id == id)
        .context("Subscription no longer exists")
}

impl Core {
    pub(super) fn restore_podcasts(&mut self) {
        match self.db.retired_podcasts() {
            Ok(files) => self.podcasts.cleanup(files),
            Err(e) => self.notice(&e.to_string()),
        }
        if !self.snapshot.podcasts.shows.is_empty() {
            // A crash between publishing the replacement and retiring the old
            // episode can leave one more finished file than the chosen limit.
            self.check_files();
            let rows = Downloads::new(&self.jobs);
            let library = &self.snapshot.podcasts;
            let ids: Vec<_> = library
                .shows
                .iter()
                .flat_map(|show| show.excess(show.options.resolve(library.defaults), &rows))
                .collect();
            if !ids.is_empty()
                && let Err(e) =
                    self.commit_podcasts((**library).clone(), Vec::new(), HashSet::new(), ids)
            {
                self.notice(&e.to_string());
            }
        }
        self.refresh_podcasts(None);
    }

    pub(super) fn refresh_podcasts(&mut self, which: Option<Uuid>) {
        if which.is_none() {
            self.podcasts
                .schedule(self.snapshot.podcasts.interval_minutes);
        }
        for show in &mut Arc::make_mut(&mut self.snapshot.podcasts).shows {
            if which.is_none_or(|id| id == show.id) && !show.refreshing {
                show.refreshing = true;
                show.error = None;
                self.podcasts
                    .fetch(Target::Refresh(show.id), show.url.clone());
                self.dirty = true;
            }
        }
    }

    pub(super) fn podcast_event(&mut self, report: Report) -> Result<()> {
        self.dirty = true;
        match report {
            Report::Cleanup(result) => {
                let (done, skipped) = result?;
                self.db.finish_retirement(&done)?;
                if skipped > 0 {
                    self.notice(&format!(
                        "Kept {skipped} changed or inaccessible podcast files"
                    ));
                }
                Ok(())
            }
            Report::Feed(target, feed) => {
                let id = match target {
                    Target::Subscribe(..) => None,
                    Target::Refresh(id) => {
                        let Ok(show) = show_mut(Arc::make_mut(&mut self.snapshot.podcasts), id)
                        else {
                            // Removed while its request was in flight.
                            return Ok(());
                        };
                        show.refreshing = false;
                        Some(id)
                    }
                };
                if self.pausing || self.snapshot.paused_all {
                    return Ok(());
                }
                let result = feed.and_then(|feed| self.update_feed(target, feed));
                if let Err(e) = &result
                    && let Some(id) = id
                {
                    show_mut(Arc::make_mut(&mut self.snapshot.podcasts), id)?.error =
                        Some(e.to_string());
                    return Ok(());
                }
                result
            }
        }
    }

    fn update_feed(&mut self, target: Target, feed: Feed) -> Result<()> {
        let mut library = (*self.snapshot.podcasts).clone();
        let defaults = library.defaults;
        let mut jobs = Vec::new();
        match target {
            Target::Subscribe(initial, options) => {
                ensure!(
                    !library.shows.iter().any(|s| s.url == feed.url),
                    "Already subscribed to this podcast"
                );
                let limit = match initial {
                    Initial::None => 0,
                    Initial::Latest(n) => n as usize,
                    Initial::All => usize::MAX,
                };
                ensure!(
                    options
                        .resolve(defaults)
                        .keep
                        .is_none_or(|n| limit <= n as usize),
                    "Download count exceeds storage limit"
                );
                let id = Uuid::new_v4();
                let folder = files::podcast_folder(&self.settings.folder, &feed.title, id)?;
                let mut show = Show {
                    id,
                    folder,
                    title: feed.title,
                    url: feed.url,
                    artwork: feed.artwork,
                    episodes: feed.episodes,
                    options,
                    refreshing: false,
                    error: None,
                };
                for episode in show.episodes.iter_mut().take(limit) {
                    jobs.push(episode_job(id, &show.folder, episode, false)?);
                }
                library.shows.push(show);
            }
            Target::Refresh(id) => {
                let show = show_mut(&mut library, id)?;
                let opts = show.options.resolve(defaults);
                let fresh = merge(show, feed);
                if opts.auto && fresh > 0 {
                    ensure!(
                        files::folder(&show.folder)? == show.folder,
                        "The podcast folder has changed"
                    );
                    let count = fresh.min(opts.keep.map_or(usize::MAX, |n| n as usize));
                    for e in show.episodes.iter_mut().take(count) {
                        jobs.push(episode_job(id, &show.folder, e, false)?);
                    }
                }
            }
        }
        self.commit_podcasts(library, jobs, HashSet::new(), Vec::new())
    }

    pub(super) fn podcast_command(&mut self, action: Action) -> Result<Option<Uuid>> {
        match action {
            Action::Subscribe {
                url,
                initial,
                mut options,
            } => {
                let url = http::parse_url(&url)?.to_string();
                if initial == Initial::All {
                    options.keep = Some(None);
                }
                let opts = options.resolve(self.snapshot.podcasts.defaults);
                validate(opts)?;
                if let Initial::Latest(n) = initial {
                    ensure!(
                        (1..=100_000).contains(&n) && opts.keep.is_none_or(|keep| n <= keep),
                        "Download count exceeds storage limit"
                    );
                }
                self.podcasts
                    .fetch(Target::Subscribe(initial, options), url);
            }
            Action::Refresh(which) => self.refresh_podcasts(which),
            Action::Download { show, key } => return self.download_episode(show, &key).map(Some),
            _ => self.change_settings(action)?,
        }
        Ok(None)
    }

    fn change_settings(&mut self, action: Action) -> Result<()> {
        let mut library = (*self.snapshot.podcasts).clone();
        let mut forget = HashSet::new();
        let rows = Downloads::new(&self.jobs);
        let mut delete = library.removals(&action, &rows);
        let confirmed = match action {
            Action::Configure {
                show,
                options,
                confirmed,
            } => {
                validate(options.resolve(library.defaults))?;
                show_mut(&mut library, show)?.options = options;
                confirmed
            }
            Action::Defaults {
                options,
                interval_minutes,
                confirmed,
            } => {
                validate(options)?;
                ensure!(
                    (1..=1440).contains(&interval_minutes),
                    "Choose a refresh interval between 1 and 1440 minutes"
                );
                library.defaults = options;
                library.interval_minutes = interval_minutes;
                confirmed
            }
            Action::Unsubscribe {
                show,
                delete: confirmed,
            } => {
                show_mut(&mut library, show)?;
                library.shows.retain(|s| s.id != show);
                if confirmed.is_empty() {
                    delete.clear();
                }
                for job in self.jobs.iter().filter(|j| j.view.podcast == Some(show)) {
                    ensure!(
                        !job.view.status.queued() && job.partial.is_none() && !job.view.unsaved,
                        "Finish or cancel this podcast's pending downloads before unsubscribing"
                    );
                    forget.insert(job.view.id);
                }
                confirmed
            }
            _ => unreachable!(),
        };
        ensure!(
            delete == confirmed,
            "Podcast files changed. Check the deletion count and confirm again."
        );
        // An offline file cannot be in the confirmation preview. Protect it
        // durably so restoring the volume cannot broaden that confirmation.
        let previous = &self.snapshot.podcasts;
        if previous.shows.len() == library.shows.len() {
            for (show, old) in library.shows.iter_mut().zip(&previous.shows) {
                if show
                    .options
                    .resolve(library.defaults)
                    .reduces(old.options.resolve(previous.defaults))
                {
                    for episode in &mut show.episodes {
                        if let Some(i) = episode.download.and_then(|id| rows.position(id))
                            && rows[i].status == Status::Completed
                            && (rows[i].missing || rows[i].inaccessible)
                        {
                            episode.manual = true;
                        }
                    }
                }
            }
        }
        self.commit_podcasts(library, Vec::new(), forget, delete)
    }

    fn download_episode(&mut self, id: Uuid, key: &str) -> Result<Uuid> {
        let mut library = (*self.snapshot.podcasts).clone();
        let show = show_mut(&mut library, id)?;
        let episode = show
            .episodes
            .iter_mut()
            .find(|e| e.key == key)
            .context("Episode no longer exists")?;
        let mut forget = HashSet::new();
        if let Some(old) = episode.download {
            let job = &self.jobs[self.index(old)?];
            if job.view.status.queued() || job.view.status == Status::Completed && !job.view.missing
            {
                episode.manual = true;
                self.commit_podcasts(library, Vec::new(), forget, Vec::new())?;
                return Ok(old);
            }
            ensure!(
                job.partial.is_none() && !job.view.unsaved,
                "Retry the existing episode download to keep its progress"
            );
            forget.insert(old);
        }
        ensure!(
            files::folder(&show.folder)? == show.folder,
            "The podcast folder has changed"
        );
        let job = episode_job(id, &show.folder, episode, true)?;
        let download = job.view.id;
        self.commit_podcasts(library, vec![job], forget, Vec::new())?;
        Ok(download)
    }

    pub(super) fn automatic_episode(&self, d: &Download) -> bool {
        d.podcast
            .and_then(|id| self.snapshot.podcasts.shows.iter().find(|s| s.id == id))
            .is_some_and(|s| {
                s.episodes
                    .iter()
                    .any(|e| e.download == Some(d.id) && !e.manual)
            })
    }

    pub(super) fn prune_podcast(&mut self, index: usize) -> Result<()> {
        let d = &self.jobs[index].view;
        let Some(id) = d.podcast else {
            return Ok(());
        };
        if !self.automatic_episode(d) {
            return Ok(());
        }
        let library = &self.snapshot.podcasts;
        let show = library.shows.iter().find(|s| s.id == id).unwrap();
        let opts = show.options.resolve(library.defaults);
        if opts.keep.is_none() {
            return Ok(());
        }
        let delete = show.excess(opts, &Downloads::new(&self.jobs));
        if !delete.is_empty() {
            self.commit_podcasts((**library).clone(), Vec::new(), HashSet::new(), delete)?;
        }
        Ok(())
    }

    // Only completed, previously selected automatic jobs can supply deletion
    // proofs. Retire the links before handing the worker one-shot permission.
    fn commit_podcasts(
        &mut self,
        mut library: Library,
        jobs: Vec<Job>,
        mut forget: HashSet<Uuid>,
        delete: Vec<Uuid>,
    ) -> Result<()> {
        let mut retired = Vec::new();
        for &id in &delete {
            let job = &self.jobs[self.index(id)?];
            ensure!(
                job.view.status == Status::Completed
                    && job.partial.is_none()
                    && !job.view.unsaved
                    && self.automatic_episode(&job.view),
                "Cannot remove this podcast file"
            );
            retired.push((id, self.db.podcast_file(&job.view)?));
            forget.insert(id);
        }
        if !forget.is_empty() {
            for episode in library.shows.iter_mut().flat_map(|s| &mut s.episodes) {
                if episode.download.is_some_and(|id| forget.contains(&id)) {
                    episode.download = None;
                }
            }
        }
        self.db.save_podcasts(&library, &jobs, &forget, &delete)?;
        if library.interval_minutes != self.snapshot.podcasts.interval_minutes {
            self.podcasts.schedule(library.interval_minutes);
        }
        self.snapshot.podcasts = Arc::new(library);
        self.jobs.retain(|j| !forget.contains(&j.view.id));
        let count = jobs.len();
        self.jobs.splice(0..0, jobs);
        self.rebuild = true;
        self.dirty = true;
        for i in 0..count {
            self.launch(i, false);
        }
        self.podcasts.cleanup(retired);
        Ok(())
    }
}

fn episode_job(
    id: Uuid,
    folder: &std::path::Path,
    episode: &mut Episode,
    manual: bool,
) -> Result<Job> {
    let mut view = Download::new(http::parse_url(&episode.url)?, folder.to_owned());
    view.podcast = Some(id);
    view.name = episode.filename();
    episode.download = Some(view.id);
    episode.manual = manual;
    Ok(Job {
        view,
        partial: None,
    })
}

// A publisher may shorten its archive or rotate signed enclosure links.
// Keep seen keys even after an episode falls out of the current feed.
fn merge(show: &mut Show, feed: Feed) -> usize {
    let newest = show.episodes.iter().filter_map(|e| e.published).max();
    let previous: HashMap<_, _> = show
        .episodes
        .iter()
        .enumerate()
        .map(|(i, e)| (e.key.clone(), i))
        .collect();
    let mut episodes = Vec::new();
    let mut archive = Vec::new();
    let mut at_head = true;
    for mut e in feed.episodes {
        if let Some(&i) = previous.get(&e.key) {
            let old = &mut show.episodes[i];
            e.download = old.download;
            e.manual = old.manual;
            e.published = old.published.or(e.published);
            *old = e;
            at_head = false;
        } else if e
            .published
            .zip(newest)
            .map_or(at_head, |(date, last)| date >= last)
        {
            episodes.push(e);
        } else {
            archive.push(e);
        }
    }
    let fresh = episodes.len();
    episodes.append(&mut show.episodes);
    episodes.append(&mut archive);
    show.episodes = episodes;
    show.title = feed.title;
    show.artwork = feed.artwork;
    fresh
}
