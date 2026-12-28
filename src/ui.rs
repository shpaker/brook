mod input;
mod library;
mod media_form;
mod media_tools;
mod notifications;
mod podcasts;
mod preferences;
mod presentation;
mod render;
mod session;
mod settings;
mod shell;
mod tray;
mod update;

use std::time::Duration;

use brook::media::Kind;
use brook::{
    Command,
    Download,
    DownloadManager,
    Snapshot,
    Status,
    Uuid,
};
use gpui::prelude::*;
use gpui::*;
use input::TextInput;
pub use input::bind;
use library::{
    Filter,
    Library,
    Section,
};
use media_form::{
    Picker,
    Stage,
};
use podcasts::{
    PodcastAct,
    PodcastSheet,
    PodcastView,
};
use session::{
    Exit as ExitMode,
    Session,
    Submission,
};
use shell::Surface;
pub(crate) use shell::{
    regular_options,
    reopen,
    start,
};
use update::State as Update;

use crate::desktop;

const AFTER_UPDATE: &str = "--after-update";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Act {
    Add,
    History,
    AppMenu,
    About,
    Dispatch(tray::Event),
    Dismiss,
    Browse,
    ToggleFolder,
    SetDefault,
    Submit,
    SubmitMedia,
    AnalyzeMedia,
    InstallMedia,
    CancelMedia,
    MediaMode(bool),
    MediaAdvanced,
    MediaPicker(Picker),
    MediaPick(Picker, usize),
    Clear,
    LibrarySection(Section),
    Inspector,
    Podcast(PodcastAct),
    Filter(Filter),
    Back,
    Forward,
    ClearHistory,
    ConfirmClear,
    Row(Uuid),
    Main(Uuid),
    Menu(Uuid),
    Details(Uuid),
    Copy(Uuid),
    CopyPath(Uuid),
    Delete(Uuid),
    Confirm(Uuid, Decision),
    Minimize,
    Exit,
    Updates,
    CheckUpdates,
    CheckMediaUpdates,
    Releases,
    Install,
    ToggleUpdates,
}
#[derive(Clone, Copy, Debug, PartialEq)]
enum Decision {
    Pause,
    Restart,
    Cancel,
    Remove,
}
#[derive(Clone, Copy, PartialEq)]
enum Sheet {
    ClearHistory,
    Add,
    AppMenu,
    Details(Uuid),
    Podcast(PodcastSheet),
    Menu(Uuid, Point<Pixels>),
    Confirm(Uuid, Decision),
    Quit(bool),
    Updates,
}
struct DownloadsView {
    session: Entity<Session>,
    surface: Surface,
    state: Snapshot,
    focus: FocusHandle,
    modal: FocusHandle,
    selected: Option<Uuid>,
    sheet: Option<Sheet>,
    draft_id: Option<Uuid>,
    url: Entity<TextInput>,
    url_pastes: usize,
    folder: Entity<TextInput>,
    file_action: FocusHandle,
    quality_action: FocusHandle,
    variant_action: FocusHandle,
    panel_height: Option<Pixels>,
    requested_panel_height: Option<Pixels>,
    query: Entity<TextInput>,
    search: String,
    library: Library,
    podcast: PodcastView,
    list: ScrollHandle,
    message: Option<String>,
    message_id: usize,
}

impl DownloadsView {
    fn new(
        session: Entity<Session>,
        surface: Surface,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let state = session.read(cx).state.clone();
        let weak = cx.weak_entity();
        w.on_window_should_close(cx, move |w, cx| {
            weak.update(cx, |this, cx| this.close(w, cx))
                .unwrap_or(true)
        });
        if surface == Surface::Panel {
            cx.observe_window_activation(w, |_, w, cx| {
                if !w.is_window_active() {
                    // A click on the icon can deactivate the panel before the
                    // tray delivers the toggle. Let the toggle take precedence.
                    cx.spawn_in(w, async move |this, cx| {
                        cx.background_executor()
                            .timer(Duration::from_millis(150))
                            .await;
                        let _ = this.update_in(cx, |view, w, cx| {
                            if !w.is_window_active()
                                && !view
                                    .session
                                    .read(cx)
                                    .draft
                                    .as_ref()
                                    .is_some_and(|d| d.picking)
                            {
                                w.remove_window();
                            }
                        });
                    })
                    .detach();
                }
            })
            .detach();
        }
        let query = input::search(cx);
        cx.observe(&query, |view, field, cx| {
            let text = field.read(cx).content.trim().to_lowercase();
            if view.search != text {
                view.search = text;
                view.reset_results(cx);
            }
            cx.notify();
        })
        .detach();
        let url = input::field("Paste a link", cx);
        let folder = input::field("Download folder", cx);
        cx.observe(&url, |view, field, cx| {
            let pastes = field.read(cx).pastes;
            let pasted = std::mem::replace(&mut view.url_pastes, pastes) != pastes;
            view.save_draft(pasted, cx);
        })
        .detach();
        cx.observe(&folder, |view, _, cx| view.save_draft(false, cx))
            .detach();
        cx.observe_in(&session, w, |view, session, w, cx| {
            let state = session.read(cx).state.clone();
            view.refresh(state, w, cx);
        })
        .detach();
        let mut view = Self {
            state,
            session,
            surface,
            focus: cx.focus_handle(),
            modal: cx.focus_handle(),
            selected: None,
            sheet: None,
            draft_id: None,
            url,
            url_pastes: 0,
            folder,
            file_action: cx.focus_handle(),
            quality_action: cx.focus_handle(),
            variant_action: cx.focus_handle(),
            panel_height: (surface == Surface::Panel).then(|| w.viewport_size().height),
            requested_panel_height: None,
            query,
            search: String::new(),
            library: Library::default(),
            podcast: PodcastView::new(cx),
            list: ScrollHandle::new(),
            message: None,
            message_id: 0,
        };
        view.activate(w, cx);
        view
    }

    fn history(&self) -> bool {
        self.surface == Surface::History
    }

    fn podcasts(&self) -> bool {
        self.history() && self.library.section == Section::Podcasts
    }

    fn activate(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.history() {
            if self.sheet.is_none() {
                self.query.read(cx).focus_handle(cx).focus(w, cx);
            }
        } else {
            self.focus.focus(w, cx);
            self.sync_sheet(w, cx);
            if self.sheet == Some(Sheet::Add) {
                self.url.read(cx).focus_handle(cx).focus(w, cx);
            }
        }
        cx.notify();
    }

    fn save_draft(&self, pasted: bool, cx: &mut Context<Self>) {
        if self.sheet != Some(Sheet::Add) {
            return;
        }
        let url = self.url.read(cx).content.to_string();
        let folder = self.folder.read(cx).content.to_string();
        self.session.update(cx, |s, cx| {
            if s.draft
                .as_ref()
                .is_some_and(|d| Some(d.id) == self.draft_id)
            {
                s.edit_draft(url, folder, pasted, cx);
            }
        });
    }

    fn sync_sheet(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.history() {
            return;
        }
        let session = self.session.read(cx);
        let next = session.sheet();
        if next.is_none()
            && !matches!(
                self.sheet,
                Some(Sheet::Add | Sheet::Updates | Sheet::Quit(_))
            )
        {
            return;
        }
        let changed = self.sheet != next;
        self.sheet = next;
        if next == Some(Sheet::Add)
            && let Some(draft) = &session.draft
        {
            let url = (changed || self.draft_id != Some(draft.id)).then(|| draft.url.clone());
            let folder = (self.folder.read(cx).content.as_str() != draft.folder)
                .then(|| draft.folder.clone());
            self.draft_id = Some(draft.id);
            if let Some(url) = url {
                self.url.update(cx, |field, cx| field.set(url, w, cx));
                self.url.read(cx).focus_handle(cx).focus(w, cx);
            }
            if let Some(folder) = folder {
                self.folder.update(cx, |field, cx| field.set(folder, w, cx));
            }
        } else if changed {
            self.draft_id = None;
            if next.is_some() {
                self.focus_modal(w, cx);
            } else {
                self.focus.focus(w, cx);
            }
        }
        self.resize_media_panel(w, cx);
    }

    fn resize_media_panel(&mut self, w: &mut Window, cx: &App) {
        let Some(base) = self.panel_height.filter(|height| *height > px(0.)) else {
            return;
        };
        let mut height = base;
        if self.sheet == Some(Sheet::Add)
            && let Some(draft) = &self.session.read(cx).draft
            && let Stage::Ready(options) = &draft.media
        {
            let (choice, _) = options.picked();
            let variants = options
                .choices()
                .get(choice)
                .map_or(0, |c| c.variants.len());
            let visible_choices = match options.picker {
                Some(Picker::Quality) => options.choices().len(),
                Some(Picker::Variant) => variants,
                None => 0,
            };
            let list = if visible_choices > 0 {
                4 + 32 * visible_choices.min(4)
            } else {
                0
            };
            let required = 438
                + list
                + 40 * usize::from(options.advanced)
                + 84 * usize::from(draft.folder_open);
            height = height.max(px(required as f32));
            if let Some(display) = w.display(cx) {
                let area = display.visible_bounds();
                let available = area.bottom() - w.bounds().top().max(area.top()) - px(6.);
                height = height.min(available.max(base));
            }
        }
        if self.requested_panel_height != Some(height) {
            self.requested_panel_height = Some(height);
            let width = w.viewport_size().width;
            if w.viewport_size().height != height {
                w.resize(size(width, height));
            }
        }
    }

    fn refresh(&mut self, state: Snapshot, w: &mut Window, cx: &mut Context<Self>) {
        let selected = !self.history() && state.selection != self.state.selection;
        let notice = state.notice != self.state.notice;
        let removed = self
            .selected
            .filter(|id| state.get(*id).is_none())
            .and_then(|id| self.rows().iter().position(|row| row.id == id));
        let previous = std::mem::replace(&mut self.state, state);
        if !std::sync::Arc::ptr_eq(&previous.podcasts, &self.state.podcasts) {
            self.ensure_episode(cx);
        }
        if self.history()
            && self
                .selected
                .is_some_and(|id| self.state.get(id).is_some_and(|d| !self.matches(d)))
        {
            self.selected = None;
        }
        if let Some(index) = removed {
            let rows = self.rows();
            self.selected = rows.get(index).or_else(|| rows.last()).map(|row| row.id);
        }
        if selected {
            self.selected = self.state.selection.map(|s| s.1);
            if let Some(id) = self.selected {
                self.scroll(id)
            }
        }
        if notice
            && w.is_window_active()
            && let Some((_, msg)) = self.state.notice.clone()
        {
            self.toast(msg, cx);
        }
        self.sync_sheet(w, cx);
        let stale = match self.sheet {
            Some(Sheet::Menu(id, _)) => {
                // A live update must not replace the command under the pointer.
                previous
                    .get(id)
                    .zip(self.state.get(id))
                    .is_none_or(|(old, new)| {
                        self.history() && !self.matches(new)
                            || self.menu_items(old) != self.menu_items(new)
                    })
            }
            Some(Sheet::Details(id)) => self.state.get(id).is_none(),
            Some(Sheet::Confirm(id, dec)) => {
                self.state.get(id).is_none_or(|d| !decision_applies(d, dec))
            }
            _ => false,
        };
        if stale {
            self.dismiss(w, cx)
        }
        cx.notify();
    }
    fn reset_results(&mut self, cx: &mut Context<Self>) {
        if self.podcasts() {
            self.reset_podcasts(cx);
            return;
        }
        self.selected = None;
        self.library
            .list
            .scroll_to_item_strict(0, ScrollStrategy::Top);
    }

    fn matches(&self, d: &Download) -> bool {
        d.podcast.is_none()
            && self.library.filter.includes(d.status)
            && library::matches_search(&self.search, &d.name, &d.domain)
    }

    fn reveal_download(&mut self, id: Uuid, w: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = self.state.get(id) else { return };
        if d.podcast.is_some() {
            if let Some((show, key)) = self.podcast_job(id) {
                self.reveal_episode(show, key, w, cx);
            }
            return;
        }
        self.library.reveal_status(d.status);
        let matches = library::matches_search(&self.search, &d.name, &d.domain);
        self.dismiss(w, cx);
        self.show_library_section(Section::Files, w, cx);
        self.library.inspector = true;
        if !matches {
            // Keep the search observer from resetting the new selection.
            self.search.clear();
            self.query.update(cx, |q, cx| q.set(String::new(), w, cx));
        }
        self.selected = Some(id);
        self.scroll(id);
    }

    fn rows(&self) -> Vec<&Download> {
        if self.history() {
            if self.podcasts() {
                return Vec::new();
            }
            return self
                .state
                .downloads
                .iter()
                .filter(|d| self.matches(d))
                .collect();
        }
        self.state
            .downloads
            .queued()
            .chain(self.state.recent())
            .collect()
    }
    fn scroll(&self, id: Uuid) {
        let rows = self.rows();
        if let Some(index) = rows.iter().position(|d| d.id == id) {
            if self.history() {
                self.library
                    .list
                    .scroll_to_item(index, ScrollStrategy::Nearest)
            } else {
                let groups =
                    1 + usize::from(rows[0].status.queued() && !rows[index].status.queued());
                self.list.scroll_to_item(index + groups)
            }
        }
    }
    fn send(&mut self, cmd: Command, cx: &mut Context<Self>) {
        if let Err(e) = self.session.read(cx).send(cmd) {
            self.toast(e.to_string(), cx)
        }
    }

    fn show_library_section(&mut self, section: Section, w: &mut Window, cx: &mut Context<Self>) {
        if self.library.section == section {
            return;
        }
        self.library.section = section;
        self.search.clear();
        self.query.update(cx, |q, cx| {
            q.set_placeholder(
                if section == Section::Podcasts {
                    "Search Episodes"
                } else {
                    "Search Downloads"
                },
                cx,
            );
            q.set(String::new(), w, cx);
        });
        self.reset_results(cx);
    }
    fn toast(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.message = Some(text.into());
        self.message_id += 1;
        let n = self.message_id;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(4)).await;
            let _ = this.update(cx, |s, cx| {
                if s.message_id == n {
                    s.message = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }
    fn focus_modal(&self, w: &mut Window, cx: &mut Context<Self>) {
        let modal = self.modal.clone();
        cx.on_next_frame(w, move |s, w, cx| {
            if s.sheet.is_some() {
                modal.focus(w, cx);
                w.focus_next(cx)
            }
        });
    }
    fn dismiss(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.library.pending_clear.clear();
        self.podcast.pending = None;
        if matches!(
            self.sheet,
            Some(Sheet::Add | Sheet::Updates | Sheet::Quit(_))
        ) {
            self.session.update(cx, Session::dismiss);
            self.sync_sheet(w, cx);
        } else {
            self.sheet = None;
            self.focus.focus(w, cx);
        }
        cx.notify()
    }

    fn close(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        self.save_draft(false, cx);
        if self.surface == Surface::Main {
            let size = w.viewport_size();
            self.send(
                Command::WindowSize(f32::from(size.width) as u32, f32::from(size.height) as u32),
                cx,
            );
            self.session.update(cx, |s, cx| s.request_quit(false, cx));
            return false;
        }
        true
    }

    fn act(&mut self, a: Act, y: f32, w: &mut Window, cx: &mut Context<Self>) {
        if self.session.read(cx).locked() {
            return;
        }
        use Act::*;
        match a {
            Add => shell::dispatch(tray::Event::Add, cx),
            History => shell::dispatch(tray::Event::History, cx),
            About => shell::dispatch(tray::Event::About, cx),
            AppMenu => {
                self.sheet = Some(Sheet::AppMenu);
                self.focus_modal(w, cx);
            }
            Dispatch(event) => {
                self.dismiss(w, cx);
                shell::dispatch(event, cx);
            }
            LibrarySection(section) if self.history() => {
                self.show_library_section(section, w, cx);
                self.focus.focus(w, cx);
            }
            Inspector if self.history() => {
                self.library.inspector = !self.library.inspector;
                self.load_cover(cx);
            }
            Podcast(action) if self.podcasts() => self.podcast_act(action, w, cx),
            Filter(_) | Back | Forward if self.history() && !self.podcasts() => {
                self.library.navigate(a);
                self.reset_results(cx);
                self.focus.focus(w, cx);
            }
            ClearHistory if self.history() && !self.podcasts() && self.sheet.is_none() => {
                self.library.pending_clear = self
                    .rows()
                    .into_iter()
                    .filter(|d| d.can_clear_history())
                    .map(|d| d.id)
                    .collect();
                if !self.library.pending_clear.is_empty() {
                    self.sheet = Some(Sheet::ClearHistory);
                    self.focus_modal(w, cx);
                }
            }
            ConfirmClear if self.sheet == Some(Sheet::ClearHistory) => {
                let ids = std::mem::take(&mut self.library.pending_clear);
                self.dismiss(w, cx);
                self.send(Command::ClearHistory(ids), cx);
            }
            Clear => {
                self.query.update(cx, |q, cx| q.set(String::new(), w, cx));
                self.query.read(cx).focus_handle(cx).focus(w, cx)
            }
            Dismiss => self.dismiss(w, cx),
            Browse => self.session.update(cx, Session::browse),
            ToggleFolder if self.sheet == Some(Sheet::Add) => {
                let focus = self.session.update(cx, |s, cx| {
                    if let Some(draft) = &mut s.draft {
                        draft.folder_open = !draft.folder_open;
                        cx.notify();
                        draft.folder_open
                    } else {
                        false
                    }
                });
                if focus {
                    cx.on_next_frame(w, |view, w, cx| {
                        if view.sheet == Some(Sheet::Add) {
                            view.folder.read(cx).focus_handle(cx).focus(w, cx);
                        }
                    });
                }
            }
            Submit | SubmitMedia | SetDefault if self.sheet == Some(Sheet::Add) => {
                self.save_draft(false, cx);
                if a == Submit && brook::parse_url(self.url.read(cx).content.as_str()).is_err() {
                    self.url.read(cx).focus_handle(cx).focus(w, cx);
                    self.toast("Enter an HTTP or HTTPS URL", cx);
                    return;
                }
                let submission = match a {
                    Submit => Submission::File,
                    SubmitMedia => Submission::Media,
                    SetDefault => Submission::Folder,
                    _ => unreachable!(),
                };
                self.session.update(cx, |s, cx| s.submit(submission, cx));
            }
            AnalyzeMedia | InstallMedia | CancelMedia if self.sheet == Some(Sheet::Add) => {
                self.save_draft(false, cx);
                self.session.update(cx, |s, cx| match a {
                    AnalyzeMedia => s.analyze_media(cx),
                    InstallMedia => s.install_media(cx),
                    CancelMedia => s.cancel_media(cx),
                    _ => unreachable!(),
                });
                if a == CancelMedia {
                    self.url.read(cx).focus_handle(cx).focus(w, cx);
                }
            }
            MediaMode(_) | MediaAdvanced | MediaPicker(_) | MediaPick(..)
                if self.sheet == Some(Sheet::Add) =>
            {
                let changed = self.session.update(cx, |s, cx| {
                    let Some(draft) = s.draft.as_mut().filter(|d| !d.submitting) else {
                        return false;
                    };
                    let Stage::Ready(options) = &mut draft.media else {
                        return false;
                    };
                    match a {
                        MediaMode(audio) => options.set_mode(audio),
                        MediaAdvanced => {
                            options.advanced = !options.advanced;
                            options.picker = None;
                        }
                        MediaPicker(picker) => {
                            options.picker = (options.picker != Some(picker)).then_some(picker)
                        }
                        MediaPick(picker, index) => options.pick(picker, index),
                        _ => unreachable!(),
                    }
                    cx.notify();
                    true
                });
                if changed && let MediaPick(picker, _) | MediaPicker(picker) = a {
                    match picker {
                        Picker::Quality => &self.quality_action,
                        Picker::Variant => &self.variant_action,
                    }
                    .focus(w, cx);
                }
            }
            Menu(id) => {
                self.selected = Some(id);
                let x = if self.history() {
                    w.mouse_position().x.max(px(64.))
                } else {
                    w.viewport_size().width
                };
                self.sheet = Some(Sheet::Menu(id, point(x, px(y))));
                self.focus.focus(w, cx);
            }
            Details(id) => {
                self.selected = Some(id);
                if self.history() {
                    self.dismiss(w, cx);
                    self.library.inspector = true;
                } else {
                    self.sheet = Some(Sheet::Details(id));
                }
                self.focus.focus(w, cx);
            }
            Copy(id) | CopyPath(id) => {
                if let Some(d) = self.state.get(id) {
                    let path = matches!(a, CopyPath(_));
                    cx.write_to_clipboard(ClipboardItem::new_string(if path {
                        d.path().display().to_string()
                    } else {
                        d.url.clone()
                    }));
                    if matches!(self.sheet, Some(Sheet::Menu(..))) {
                        self.dismiss(w, cx)
                    }
                    self.toast(if path { "Path copied" } else { "Link copied" }, cx)
                }
            }
            Row(id) | Main(id) | Delete(id) => {
                self.selected = Some(id);
                self.dismiss(w, cx);
                let Some(d) = self.state.get(id).cloned() else {
                    return;
                };
                let decision = match a {
                    Row(_) if d.status != Status::Completed || d.missing => {
                        if self.history() {
                            self.library.inspector = true;
                        } else {
                            self.sheet = Some(Sheet::Details(id));
                        }
                        None
                    }
                    Delete(_) => Some(if d.status.queued() {
                        Decision::Cancel
                    } else {
                        Decision::Remove
                    }),
                    Main(_) if d.status == Status::Canceled || d.missing => {
                        if let Some((show, key)) = self.podcast_job(id) {
                            self.send(
                                Command::Podcast(brook::podcast::Action::Download { show, key }),
                                cx,
                            );
                        } else if d.podcast.is_some() {
                            self.toast("This episode is unavailable", cx);
                        } else if !d.folder.is_dir()
                            || d.media.is_some() && !self.session.read(cx).media_installed
                        {
                            self.session
                                .update(cx, |s, cx| s.new_download(Some(&d), cx));
                            shell::dispatch(tray::Event::Show, cx);
                        } else {
                            let command = match &d.media {
                                Some(selection) => Command::AddMedia {
                                    url: d.url.clone(),
                                    folder: d.folder.clone(),
                                    selection: selection.clone(),
                                },
                                None => Command::Add {
                                    url: d.url.clone(),
                                    folder: d.folder.clone(),
                                    set_default: false,
                                },
                            };
                            self.send(command, cx);
                        }
                        None
                    }
                    _ if d.status == Status::Completed => {
                        if let Err(e) = desktop::reveal(&d.path(), cx) {
                            self.toast(e, cx)
                        }
                        None
                    }
                    _ if d.status == Status::Pausing => None,
                    _ if d.status.busy() => Some(Decision::Pause),
                    _ if d.needs_restart => Some(Decision::Restart),
                    _ => {
                        self.send(
                            if d.status == Status::Failed {
                                Command::Retry(id)
                            } else {
                                Command::Resume(id)
                            },
                            cx,
                        );
                        None
                    }
                };
                if let Some(dec) = decision {
                    let ask = match dec {
                        Decision::Pause => {
                            d.media.is_none()
                                && !d.parallel()
                                && d.status != Status::Queued
                                && d.retry_after.is_none()
                        }
                        Decision::Restart => true,
                        _ => d.would_lose_progress() || d.status.busy(),
                    };
                    if ask {
                        self.sheet = Some(Sheet::Confirm(id, dec))
                    } else {
                        self.act(Confirm(id, dec), y, w, cx);
                    }
                }
            }
            Confirm(id, decision) => {
                self.dismiss(w, cx);
                if self
                    .state
                    .get(id)
                    .is_some_and(|d| decision_applies(d, decision))
                {
                    self.send(
                        match decision {
                            Decision::Cancel => Command::Cancel(id),
                            Decision::Remove => Command::Remove(id),
                            Decision::Pause => Command::Pause(id),
                            Decision::Restart => Command::Restart(id),
                        },
                        cx,
                    );
                }
            }
            Minimize => {
                self.dismiss(w, cx);
                w.minimize_window()
            }
            Updates | CheckUpdates => {
                self.session
                    .update(cx, |s, cx| s.updates(a == CheckUpdates, cx));
                shell::dispatch(tray::Event::Show, cx);
            }
            CheckMediaUpdates if self.sheet == Some(Sheet::Updates) => {
                self.session.update(cx, Session::check_media_updates);
            }
            Releases if self.sheet == Some(Sheet::Updates) => {
                cx.open_url("https://github.com/shpaker/brook/releases")
            }
            ToggleUpdates if self.sheet == Some(Sheet::Updates) => {
                let enabled = !self.session.read(cx).automatic;
                if self
                    .session
                    .update(cx, |s, cx| s.set_automatic(enabled, cx))
                    .is_err()
                {
                    self.toast("Could not save update preferences", cx)
                }
            }
            Install
                if self.sheet == Some(Sheet::Updates)
                    && matches!(self.session.read(cx).update, Update::Ready(_)) =>
            {
                self.session
                    .update(cx, |s, cx| s.finish(ExitMode::Install, cx));
            }
            Exit if matches!(self.sheet, Some(Sheet::Quit(_))) => {
                self.session
                    .update(cx, |s, cx| s.finish(ExitMode::Quit, cx));
            }
            _ => {}
        }
        if matches!(
            self.sheet,
            Some(Sheet::Menu(..) | Sheet::Confirm(..) | Sheet::Details(_))
        ) {
            self.focus_modal(w, cx)
        }
        cx.notify()
    }
    fn key(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        let k = e.keystroke.key.as_str();
        let m = e.keystroke.modifiers;
        let editing = self.podcast.field_focused(w, cx)
            || [&self.url, &self.folder, &self.query]
                .iter()
                .any(|t| t.read(cx).focus_handle(cx).is_focused(w));
        let modifier = if cfg!(target_os = "macos") {
            m.platform
        } else {
            m.control
        };
        let action = match k {
            "tab" => {
                let next = |w: &mut Window, cx: &mut App| {
                    if m.shift {
                        w.focus_prev(cx)
                    } else {
                        w.focus_next(cx)
                    }
                };
                next(w, cx);
                if self.sheet.is_some() && !self.modal.contains_focused(w, cx) {
                    self.modal.focus(w, cx);
                    if m.shift {
                        w.focus_prev(cx);
                        if !self.modal.contains_focused(w, cx) {
                            w.focus_next(cx)
                        }
                    } else {
                        w.focus_next(cx)
                    }
                }
                cx.stop_propagation();
                return;
            }
            "up" | "down" if matches!(self.sheet, Some(Sheet::Menu(..) | Sheet::AppMenu)) => {
                if k == "up" {
                    w.focus_prev(cx)
                } else {
                    w.focus_next(cx)
                }
                if !self.modal.contains_focused(w, cx) {
                    self.modal.focus(w, cx);
                    w.focus_next(cx);
                }
                cx.stop_propagation();
                return;
            }
            "escape"
                if self.sheet == Some(Sheet::Add)
                    && let Some(Stage::Ready(options)) =
                        self.session.read(cx).draft.as_ref().map(|d| &d.media)
                    && let Some(picker) = options.picker =>
            {
                Act::MediaPicker(picker)
            }
            "escape" if self.surface == Surface::Panel && self.sheet.is_none() => {
                w.remove_window();
                return;
            }
            "escape" if self.sheet.is_some() => Act::Dismiss,
            "escape" if self.podcasts() && self.podcast.shows_menu => {
                Act::Podcast(PodcastAct::ToggleShows)
            }
            "escape" if self.history() => {
                if self.query.read(cx).content.is_empty() {
                    self.close(w, cx);
                    w.remove_window();
                    return;
                } else {
                    Act::Clear
                }
            }
            "enter" if self.sheet == Some(Sheet::Add) && editing => {
                if [&self.url, &self.folder].into_iter().any(|field| {
                    let field = field.read(cx);
                    field.focus_handle(cx).is_focused(w) && field.composing()
                }) {
                    return;
                }
                let session = self.session.read(cx);
                let Some(draft) = &session.draft else { return };
                if let Some(action) = draft.primary() {
                    if action == Act::SubmitMedia && !session.media_installed {
                        return;
                    }
                    action
                } else {
                    if !draft.submitting
                        && !draft.picking
                        && draft.kind == Kind::Unknown
                        && matches!(draft.media, Stage::Address)
                    {
                        self.file_action.focus(w, cx);
                        cx.stop_propagation();
                    }
                    return;
                }
            }
            "enter"
                if matches!(
                    self.sheet,
                    Some(Sheet::Podcast(
                        PodcastSheet::Subscribe
                            | PodcastSheet::Defaults
                            | PodcastSheet::Configure(_)
                    ))
                ) && self.podcast.ready_for_enter(w, cx) =>
            {
                Act::Podcast(PodcastAct::Submit)
            }
            _ if self.sheet.is_some() => return,
            "up" | "down" if editing && self.query.read(cx).composing() => return,
            "up" | "down" if self.podcasts() => {
                self.step_episode(k == "up", w, cx);
                cx.stop_propagation();
                return;
            }
            "enter" if self.podcasts() && self.focus.is_focused(w) => {
                if self
                    .podcast_selection()
                    .and_then(|(_, e)| e.download)
                    .and_then(|id| self.state.get(id))
                    .is_some_and(|d| d.status == Status::Completed && !d.missing && !d.inaccessible)
                {
                    Act::Podcast(PodcastAct::Primary)
                } else if !self.library.inspector {
                    Act::Inspector
                } else {
                    return;
                }
            }
            "up" | "down" => {
                let rows = self.rows();
                if rows.is_empty() {
                    return;
                }
                let pos = rows.iter().position(|d| Some(d.id) == self.selected);
                let n = match pos {
                    None => 0,
                    Some(n) if k == "up" => n.saturating_sub(1),
                    Some(n) => (n + 1).min(rows.len() - 1),
                };
                let id = rows[n].id;
                self.selected = Some(id);
                self.focus.focus(w, cx);
                self.scroll(id);
                cx.notify();
                cx.stop_propagation();
                return;
            }
            _ if editing => return,
            "enter" | "space" if !self.focus.is_focused(w) => return,
            _ => {
                let Some(id) = self.selected else { return };
                if !self.rows().iter().any(|d| d.id == id) {
                    return;
                }
                match k {
                    "enter" => Act::Row(id),
                    "space" if self.state.get(id).is_some_and(|d| d.status.queued()) => {
                        Act::Main(id)
                    }
                    "f10" if m.shift => Act::Menu(id),
                    "c" if modifier => Act::Copy(id),
                    "i" if modifier => Act::Details(id),
                    _ => return,
                }
            }
        };
        cx.stop_propagation();
        self.act(action, 80., w, cx)
    }
}
fn decision_applies(d: &Download, decision: Decision) -> bool {
    match decision {
        Decision::Remove => !d.status.queued(),
        Decision::Pause => d.status.busy(),
        Decision::Restart => d.status.resumable() && d.needs_restart,
        Decision::Cancel => d.status.queued(),
    }
}
