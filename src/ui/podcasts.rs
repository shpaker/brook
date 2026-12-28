use std::collections::VecDeque;
use std::sync::Arc;

use brook::podcast::{
    Action,
    Episode,
    Initial,
    Options,
    Overrides,
    Show,
};

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PodcastAct {
    Subscribe,
    Defaults,
    Configure(Uuid),
    ToggleShows,
    Filter(Option<Uuid>),
    Manage(Uuid),
    Refresh,
    Unsubscribe(Uuid),
    DeleteOnUnsubscribe,
    Submit,
    Confirm,
    Keep,
    Primary,
    SetAuto(Option<bool>),
    SetStorage(Storage),
    SetInitial(FirstDownload),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Storage {
    Default,
    Limit,
    Unlimited,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FirstDownload {
    None,
    Latest,
    Several,
    All,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PodcastSheet {
    Subscribe,
    Defaults,
    Configure(Uuid),
    Unsubscribe(Uuid),
    Confirm,
}

pub(super) struct PodcastView {
    pub show: Option<Uuid>,
    pub shows_menu: bool,
    selection: Option<(Uuid, String)>,
    pub list: UniformListScrollHandle,
    pub url: Entity<TextInput>,
    pub limit: Entity<TextInput>,
    pub first_count: Entity<TextInput>,
    pub interval: Entity<TextInput>,
    pub auto: Option<bool>,
    pub storage: Storage,
    pub initial: FirstDownload,
    pub pending: Option<(Action, Vec<Uuid>)>,
    pub unsubscribe_candidates: Vec<Uuid>,
    pub delete_on_unsubscribe: bool,
    artwork: VecDeque<(String, Option<Arc<Image>>)>,
    artwork_pending: bool,
}

impl PodcastView {
    pub fn new(cx: &mut App) -> Self {
        Self {
            show: None,
            shows_menu: false,
            selection: None,
            list: UniformListScrollHandle::new(),
            url: input::field("RSS or Apple Podcasts link", cx),
            limit: input::field("Number of episodes", cx),
            first_count: input::field("Number to download", cx),
            interval: input::field("Minutes", cx),
            auto: None,
            storage: Storage::Default,
            initial: FirstDownload::Latest,
            pending: None,
            unsubscribe_candidates: Vec::new(),
            delete_on_unsubscribe: false,
            artwork: VecDeque::new(),
            artwork_pending: false,
        }
    }

    pub fn selects(&self, show: Uuid, key: &str) -> bool {
        self.selection
            .as_ref()
            .is_some_and(|(id, selected)| *id == show && selected == key)
    }

    pub fn cover(&self, url: Option<&str>) -> Option<Arc<Image>> {
        self.artwork
            .iter()
            .find(|(record, _)| Some(record.as_str()) == url)
            .and_then(|(_, data)| data.clone())
    }

    pub fn field_focused(&self, w: &Window, cx: &App) -> bool {
        [&self.url, &self.limit, &self.first_count, &self.interval]
            .into_iter()
            .any(|field| field.read(cx).focus_handle(cx).is_focused(w))
    }

    pub fn ready_for_enter(&self, w: &Window, cx: &App) -> bool {
        [&self.url, &self.limit, &self.first_count, &self.interval]
            .into_iter()
            .any(|field| {
                let field = field.read(cx);
                field.focus_handle(cx).is_focused(w) && !field.composing()
            })
    }
}

impl DownloadsView {
    pub fn podcast_show(&self, id: Uuid) -> Option<&Show> {
        self.state.podcasts.shows.iter().find(|s| s.id == id)
    }

    pub fn podcast_rows(&self) -> Vec<(usize, usize)> {
        let shows = &self.state.podcasts.shows;
        let mut rows: Vec<_> = shows
            .iter()
            .enumerate()
            .filter(|(_, s)| self.podcast.show.is_none_or(|id| id == s.id))
            .flat_map(|(i, s)| {
                let matches_show =
                    self.search.is_empty() || s.title.to_lowercase().contains(&self.search);
                s.episodes
                    .iter()
                    .enumerate()
                    .filter(move |(_, e)| {
                        matches_show || e.title.to_lowercase().contains(&self.search)
                    })
                    .map(move |(j, _)| (i, j))
            })
            .collect();
        if self.podcast.show.is_none() {
            rows.sort_unstable_by_key(|&(i, j)| {
                (std::cmp::Reverse(shows[i].episodes[j].published), i, j)
            });
        }
        rows
    }

    pub fn podcast_pair(&self, (i, j): (usize, usize)) -> Option<(&Show, &Episode)> {
        let show = self.state.podcasts.shows.get(i)?;
        Some((show, show.episodes.get(j)?))
    }

    pub fn podcast_selection(&self) -> Option<(&Show, &Episode)> {
        let (id, key) = self.podcast.selection.as_ref()?;
        let show = self.podcast_show(*id)?;
        let episode = show.episodes.iter().find(|e| e.key == *key)?;
        (self.podcast.show.is_none_or(|filter| filter == *id)
            && library::matches_search(&self.search, &episode.title, &show.title))
        .then_some((show, episode))
    }

    pub fn podcast_job(&self, id: Uuid) -> Option<(Uuid, String)> {
        let show = self.podcast_show(self.state.get(id)?.podcast?)?;
        let episode = show.episodes.iter().find(|e| e.download == Some(id))?;
        Some((show.id, episode.key.clone()))
    }

    pub fn reset_podcasts(&mut self, cx: &mut Context<Self>) {
        self.podcast.selection = None;
        self.podcast
            .list
            .scroll_to_item_strict(0, ScrollStrategy::Top);
        self.ensure_episode(cx);
    }

    pub fn ensure_episode(&mut self, cx: &mut Context<Self>) {
        if !self.podcasts() {
            return;
        }
        if self
            .podcast
            .show
            .is_some_and(|id| self.podcast_show(id).is_none())
        {
            self.podcast.show = None;
            self.podcast.selection = None;
        }
        if self.podcast_selection().is_none() {
            self.podcast.selection = self
                .podcast_rows()
                .first()
                .and_then(|&pair| self.podcast_pair(pair))
                .map(|(show, ep)| (show.id, ep.key.clone()));
        }
        self.load_cover(cx);
    }

    pub fn pick_episode(
        &mut self,
        show: Uuid,
        key: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.podcast.selection = Some((show, key));
        self.focus.focus(w, cx);
        self.load_cover(cx);
        cx.notify();
    }

    pub fn step_episode(&mut self, up: bool, w: &mut Window, cx: &mut Context<Self>) {
        let rows = self.podcast_rows();
        let pos = rows.iter().position(|&pair| {
            self.podcast_pair(pair)
                .is_some_and(|(s, e)| self.podcast.selects(s.id, &e.key))
        });
        let index = match pos {
            None => 0,
            Some(i) if up => i.saturating_sub(1),
            Some(i) => (i + 1).min(rows.len() - 1),
        };
        if let Some((show, ep)) = rows.get(index).and_then(|&pair| self.podcast_pair(pair)) {
            self.pick_episode(show.id, ep.key.clone(), w, cx);
            self.podcast
                .list
                .scroll_to_item(index, ScrollStrategy::Nearest);
        }
    }

    pub fn reveal_episode(
        &mut self,
        show: Uuid,
        key: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss(w, cx);
        self.podcast.show = Some(show);
        self.podcast.shows_menu = false;
        self.show_library_section(Section::Podcasts, w, cx);
        self.search.clear();
        self.query.update(cx, |q, cx| q.set(String::new(), w, cx));
        let index = self
            .podcast_show(show)
            .and_then(|s| s.episodes.iter().position(|e| e.key == key));
        self.library.inspector = true;
        self.pick_episode(show, key, w, cx);
        if let Some(i) = index {
            self.podcast.list.scroll_to_item(i, ScrollStrategy::Nearest);
        }
    }

    pub fn load_cover(&mut self, cx: &mut Context<Self>) {
        if !self.podcasts() || !self.library.inspector || self.podcast.artwork_pending {
            return;
        }
        let url = self
            .podcast_selection()
            .and_then(|(show, _)| show.artwork.clone());
        let Some(url) = url.filter(|url| !self.podcast.artwork.iter().any(|(s, _)| s == url))
        else {
            return;
        };
        self.podcast.artwork_pending = true;
        let source = url.clone();
        let task = cx
            .background_executor()
            .spawn(async move { media_form::cover(&source).ok() });
        cx.spawn(async move |this, cx| {
            let cover = task.await;
            let _ = this.update(cx, |view, cx| {
                view.podcast.artwork_pending = false;
                view.podcast.artwork.push_back((url, cover));
                if view.podcast.artwork.len() > 16 {
                    view.podcast.artwork.pop_front();
                }
                view.load_cover(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn podcast_act(&mut self, action: PodcastAct, w: &mut Window, cx: &mut Context<Self>) {
        use PodcastAct::*;
        match action {
            Subscribe => self.edit_podcast(PodcastSheet::Subscribe, w, cx),
            Defaults => self.edit_podcast(PodcastSheet::Defaults, w, cx),
            Configure(id) => self.edit_podcast(PodcastSheet::Configure(id), w, cx),
            Unsubscribe(id) => {
                if self.podcast_show(id).is_some() {
                    self.edit_podcast(PodcastSheet::Unsubscribe(id), w, cx);
                }
            }
            DeleteOnUnsubscribe => {
                if matches!(
                    self.sheet,
                    Some(Sheet::Podcast(PodcastSheet::Unsubscribe(_)))
                ) {
                    self.podcast.delete_on_unsubscribe = !self.podcast.delete_on_unsubscribe;
                }
            }
            ToggleShows => self.podcast.shows_menu = !self.podcast.shows_menu,
            Filter(show) => {
                self.podcast.show = show;
                self.podcast.shows_menu = false;
                self.reset_podcasts(cx);
                self.focus.focus(w, cx);
            }
            Manage(show) => {
                self.podcast.show = Some(show);
                self.podcast.shows_menu = false;
                self.search.clear();
                self.query.update(cx, |q, cx| q.set(String::new(), w, cx));
                self.reset_podcasts(cx);
                self.focus.focus(w, cx);
            }
            Refresh => self.send(Command::Podcast(Action::Refresh(self.podcast.show)), cx),
            SetAuto(value) => self.podcast.auto = value,
            SetStorage(value) => self.podcast.storage = value,
            SetInitial(value) => self.podcast.initial = value,
            Submit => {
                if let Err(error) = self.submit_podcast(w, cx) {
                    self.toast(error.to_string(), cx);
                }
            }
            Confirm if self.sheet == Some(Sheet::Podcast(PodcastSheet::Confirm)) => {
                if let Some((action, _)) = self.podcast.pending.take() {
                    self.dismiss(w, cx);
                    self.send(Command::Podcast(action), cx);
                }
            }
            Primary | Keep => {
                let Some((show, ep)) = self.podcast_selection() else {
                    return;
                };
                if action == Primary
                    && let Some(download) = ep.download.and_then(|id| self.state.get(id))
                    && download.status != Status::Canceled
                    && !download.missing
                {
                    self.act(Act::Main(download.id), 0., w, cx);
                    return;
                }
                let command = Action::Download {
                    show: show.id,
                    key: ep.key.clone(),
                };
                self.send(Command::Podcast(command), cx);
            }
            Confirm => {}
        }
        cx.notify();
    }

    fn edit_podcast(&mut self, kind: PodcastSheet, w: &mut Window, cx: &mut Context<Self>) {
        let defaults = self.state.podcasts.defaults;
        let overrides = match kind {
            PodcastSheet::Defaults => Overrides {
                auto: Some(defaults.auto),
                keep: Some(defaults.keep),
            },
            PodcastSheet::Configure(id) => {
                let Some(show) = self.podcast_show(id) else {
                    return;
                };
                show.options
            }
            _ => Overrides::default(),
        };
        let limit = overrides.keep.flatten().or(defaults.keep).unwrap_or(5);
        self.podcast.auto = overrides.auto;
        self.podcast.storage = match overrides.keep {
            None => Storage::Default,
            Some(None) => Storage::Unlimited,
            Some(Some(_)) => Storage::Limit,
        };
        self.podcast.initial = FirstDownload::Latest;
        self.podcast.delete_on_unsubscribe = false;
        self.podcast.unsubscribe_candidates = if let PodcastSheet::Unsubscribe(show) = kind {
            self.state.podcasts.removals(
                &Action::Unsubscribe {
                    show,
                    delete: Vec::new(),
                },
                &self.state.downloads,
            )
        } else {
            Vec::new()
        };
        self.podcast
            .limit
            .update(cx, |q, cx| q.set(limit.to_string(), w, cx));
        self.podcast
            .first_count
            .update(cx, |q, cx| q.set(limit.to_string(), w, cx));
        if kind == PodcastSheet::Defaults {
            let interval = self.state.podcasts.interval_minutes.to_string();
            self.podcast
                .interval
                .update(cx, |q, cx| q.set(interval, w, cx));
        }
        self.sheet = Some(Sheet::Podcast(kind));
        self.focus_modal(w, cx);
    }

    fn submit_podcast(&mut self, w: &mut Window, cx: &mut Context<Self>) -> anyhow::Result<()> {
        let Some(Sheet::Podcast(kind)) = self.sheet else {
            return Ok(());
        };
        let pod = &self.podcast;
        let all_episodes = kind == PodcastSheet::Subscribe && pod.initial == FirstDownload::All;
        let keep = if all_episodes {
            Some(None)
        } else {
            match pod.storage {
                Storage::Default => None,
                Storage::Unlimited => Some(None),
                Storage::Limit => Some(Some(number(&pod.limit, 100_000, "episode limit", cx)?)),
            }
        };
        let options = Overrides {
            auto: pod.auto,
            keep,
        };
        let mut action = match kind {
            PodcastSheet::Subscribe => {
                let url = pod.url.read(cx).content.trim().to_owned();
                brook::parse_url(&url)?;
                let initial = match pod.initial {
                    FirstDownload::None => Initial::None,
                    FirstDownload::Latest => Initial::Latest(1),
                    FirstDownload::Several => {
                        let n = number(&pod.first_count, 100_000, "episode count", cx)?;
                        anyhow::ensure!(
                            options
                                .resolve(self.state.podcasts.defaults)
                                .keep
                                .is_none_or(|limit| n <= limit),
                            "Choose an initial episode count within the storage limit"
                        );
                        Initial::Latest(n)
                    }
                    FirstDownload::All => Initial::All,
                };
                Action::Subscribe {
                    url,
                    initial,
                    options,
                }
            }
            PodcastSheet::Configure(show) => Action::Configure {
                show,
                options,
                confirmed: Vec::new(),
            },
            PodcastSheet::Defaults => Action::Defaults {
                options: Options {
                    auto: options.auto.unwrap_or(self.state.podcasts.defaults.auto),
                    keep: options.keep.unwrap_or(self.state.podcasts.defaults.keep),
                },
                interval_minutes: number(&pod.interval, 1440, "refresh interval", cx)?,
                confirmed: Vec::new(),
            },
            PodcastSheet::Unsubscribe(show) => Action::Unsubscribe {
                show,
                delete: Vec::new(),
            },
            PodcastSheet::Confirm => return Ok(()),
        };
        let ids = self.state.podcasts.removals(&action, &self.state.downloads);
        match &mut action {
            Action::Configure { confirmed, .. } | Action::Defaults { confirmed, .. }
                if !ids.is_empty() =>
            {
                *confirmed = ids.clone();
                self.podcast.pending = Some((action, ids));
                self.sheet = Some(Sheet::Podcast(PodcastSheet::Confirm));
                self.focus_modal(w, cx);
                return Ok(());
            }
            Action::Unsubscribe { delete, .. } if pod.delete_on_unsubscribe => {
                *delete = pod.unsubscribe_candidates.clone();
            }
            _ => {}
        }
        let adding = matches!(action, Action::Subscribe { .. });
        self.session.read(cx).send(Command::Podcast(action))?;
        self.dismiss(w, cx);
        if adding {
            self.toast("Checking the podcast feed…", cx);
        }
        Ok(())
    }

    pub fn podcast_size(&self, ids: &[Uuid]) -> String {
        let total = ids
            .iter()
            .filter_map(|&id| self.state.get(id))
            .fold(0u64, |sum, d| {
                sum.saturating_add(d.total.unwrap_or(d.bytes))
            });
        presentation::bytes(total)
    }
}

fn number(field: &Entity<TextInput>, max: u32, name: &str, cx: &App) -> anyhow::Result<u32> {
    field
        .read(cx)
        .content
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|&n| (1..=max).contains(&n))
        .ok_or_else(|| anyhow::anyhow!("Enter a {name} between 1 and {max}"))
}
