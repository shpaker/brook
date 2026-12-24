mod input;
mod presentation;
mod render;
mod session;
mod shell;
mod tray;
mod update;

use std::time::Duration;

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
use session::{
    Exit as ExitMode,
    Session,
};
use shell::Surface;
pub(crate) use shell::{
    regular_options,
    reopen,
    start,
};
use update::State as Update;

use crate::desktop;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Act {
    Add,
    History,
    AppMenu,
    Dispatch(tray::Event),
    Dismiss,
    Browse,
    SetDefault,
    Submit,
    Clear,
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
    Add,
    AppMenu,
    Details(Uuid),
    Menu(Uuid, f32),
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
    url: Entity<TextInput>,
    folder: Entity<TextInput>,
    query: Entity<TextInput>,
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
        let query = input::field("Search downloads", cx);
        cx.observe(&query, |_, _, cx| cx.notify()).detach();
        let url = input::field("https://", cx);
        let folder = input::field("Download folder", cx);
        for field in [&url, &folder] {
            cx.observe(field, |view, _, cx| view.save_draft(cx))
                .detach();
        }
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
            url,
            folder,
            query,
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

    fn save_draft(&self, cx: &mut Context<Self>) {
        if self.sheet != Some(Sheet::Add) {
            return;
        }
        self.session.update(cx, |s, cx| {
            if let Some(draft) = &mut s.draft
                && !draft.submitting
            {
                draft.url = self.url.read(cx).content.to_string();
                draft.folder = self.folder.read(cx).content.to_string();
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
            let url = changed.then(|| draft.url.clone());
            let folder = (self.folder.read(cx).content.as_str() != draft.folder)
                .then(|| draft.folder.clone());
            if let Some(url) = url {
                self.url.update(cx, |field, cx| field.set(url, w, cx));
                self.url.read(cx).focus_handle(cx).focus(w, cx);
            }
            if let Some(folder) = folder {
                self.folder.update(cx, |field, cx| field.set(folder, w, cx));
            }
        } else if changed {
            if next.is_some() {
                self.focus_modal(w, cx);
            } else {
                self.focus.focus(w, cx);
            }
        }
    }

    fn refresh(&mut self, state: Snapshot, w: &mut Window, cx: &mut Context<Self>) {
        let selected = !self.history() && state.selection != self.state.selection;
        let notice = state.notice != self.state.notice;
        let removed = self
            .selected
            .filter(|id| state.get(*id).is_none())
            .and_then(|id| self.rows(cx).iter().position(|row| row.id == id));
        self.state = state;
        if let Some(index) = removed {
            let rows = self.rows(cx);
            self.selected = rows.get(index).or_else(|| rows.last()).map(|row| row.id);
        }
        if selected {
            self.selected = self.state.selection.map(|s| s.1);
            if let Some(id) = self.selected {
                self.scroll(id, cx)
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
            Some(Sheet::Menu(id, _) | Sheet::Details(id)) => self.state.get(id).is_none(),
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
    fn rows(&self, cx: &App) -> Vec<&Download> {
        if self.history() {
            let q = self.query.read(cx).content.trim().to_lowercase();
            return self
                .state
                .downloads
                .iter()
                .filter(|d| {
                    d.name.to_lowercase().contains(&q) || d.domain.to_lowercase().contains(&q)
                })
                .collect();
        }
        self.state
            .downloads
            .queued()
            .chain(self.state.recent())
            .collect()
    }
    fn scroll(&self, id: Uuid, cx: &App) {
        let rows = self.rows(cx);
        if let Some(index) = rows.iter().position(|d| d.id == id) {
            if self.history() {
                self.list.scroll_to_item(index)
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
        self.save_draft(cx);
        if self.surface != Surface::Panel {
            let size = w.viewport_size();
            self.send(
                Command::WindowSize(f32::from(size.width) as u32, f32::from(size.height) as u32),
                cx,
            );
        }
        if self.surface == Surface::Main {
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
            AppMenu => {
                self.sheet = Some(Sheet::AppMenu);
                self.focus_modal(w, cx);
            }
            Dispatch(event) => {
                self.dismiss(w, cx);
                shell::dispatch(event, cx);
            }
            Clear => {
                self.query.update(cx, |q, cx| q.set(String::new(), w, cx));
                self.query.read(cx).focus_handle(cx).focus(w, cx)
            }
            Dismiss => self.dismiss(w, cx),
            Browse => self.session.update(cx, Session::browse),
            Submit | SetDefault if self.sheet == Some(Sheet::Add) => {
                self.save_draft(cx);
                if a == Submit && brook::parse_url(self.url.read(cx).content.as_str()).is_err() {
                    self.url.read(cx).focus_handle(cx).focus(w, cx);
                    self.toast("Enter an HTTP or HTTPS URL", cx);
                    return;
                }
                self.session
                    .update(cx, |s, cx| s.submit(a == SetDefault, cx));
            }
            Menu(id) => {
                self.selected = Some(id);
                self.sheet = Some(Sheet::Menu(id, y));
                self.focus.focus(w, cx);
            }
            Details(id) => {
                self.selected = Some(id);
                self.sheet = Some(Sheet::Details(id));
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
                        self.sheet = Some(Sheet::Details(id));
                        None
                    }
                    Delete(_) => Some(if d.status.queued() {
                        Decision::Cancel
                    } else {
                        Decision::Remove
                    }),
                    Main(_) if d.status == Status::Canceled || d.missing => {
                        if !d.folder.is_dir() {
                            self.session.update(cx, |s, cx| {
                                s.new_download(
                                    Some((d.url.clone(), d.folder.display().to_string())),
                                    cx,
                                )
                            });
                            shell::dispatch(tray::Event::Show, cx);
                        } else {
                            self.send(
                                Command::Add {
                                    url: d.url.clone(),
                                    folder: d.folder.clone(),
                                    set_default: false,
                                },
                                cx,
                            )
                        }
                        None
                    }
                    _ if d.status == Status::Completed => {
                        if let Err(e) = desktop::open(&d.path(), matches!(a, Main(_)), cx) {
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
                            !d.parallel() && d.status != Status::Queued && d.retry_after.is_none()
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
            Releases if self.sheet == Some(Sheet::Updates) => {
                cx.open_url("https://github.com/shpaker/brook/releases")
            }
            ToggleUpdates if self.sheet == Some(Sheet::Updates) => {
                let enabled = !self.session.read(cx).automatic;
                if update::set_automatic(enabled).is_ok() {
                    self.session.update(cx, |s, cx| {
                        s.automatic = enabled;
                        cx.notify();
                    });
                } else {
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
        let editing = [&self.url, &self.folder, &self.query]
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
            "escape"
                if self.surface == Surface::Panel
                    && matches!(self.sheet, None | Some(Sheet::Add)) =>
            {
                self.save_draft(cx);
                w.remove_window();
                return;
            }
            "escape" if self.sheet.is_some() => Act::Dismiss,
            "escape" if self.history() => {
                if self.query.read(cx).content.is_empty() {
                    self.close(w, cx);
                    w.remove_window();
                    return;
                } else {
                    Act::Clear
                }
            }
            "enter" if self.sheet == Some(Sheet::Add) && editing => Act::Submit,
            _ if self.sheet.is_some() => return,
            "up" | "down" => {
                let rows = self.rows(cx);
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
                self.scroll(id, cx);
                cx.notify();
                cx.stop_propagation();
                return;
            }
            _ if editing => return,
            _ => {
                let Some(id) = self.selected else { return };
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
