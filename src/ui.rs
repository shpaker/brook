mod input;
mod render;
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
use update::State as Update;

use crate::desktop;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Act {
    Add,
    History,
    Back,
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
    Details(Uuid),
    Menu(Uuid, f32),
    Confirm(Uuid, Decision),
    Quit(bool),
    Updates,
}
pub struct Brook {
    engine: DownloadManager,
    state: Snapshot,
    focus: FocusHandle,
    modal: FocusHandle,
    history: bool,
    selected: Option<Uuid>,
    previous: Option<Uuid>,
    sheet: Option<Sheet>,
    url: Entity<TextInput>,
    folder: Entity<TextInput>,
    query: Entity<TextInput>,
    list: ScrollHandle,
    all: ScrollHandle,
    message: Option<String>,
    message_id: usize,
    submitting: bool,
    exiting: bool,
    install_on_exit: bool,
    update: Update,
    automatic: bool,
    installation: Option<file_id::FileId>,
}

impl Brook {
    pub fn new(engine: DownloadManager, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let mut updates = engine.updates.clone();
        let state = updates.borrow_and_update().clone();
        cx.spawn_in(window, async move |this, cx| {
            while updates.changed().await.is_ok() {
                let next = updates.borrow_and_update().clone();
                if this
                    .update_in(cx, |this, window, cx| this.refresh(next, window, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        if !cfg!(debug_assertions) {
            cx.spawn(async move |this, cx| {
                let mut wait = 5;
                loop {
                    cx.background_executor()
                        .timer(Duration::from_secs(wait))
                        .await;
                    let Ok(next) = this.update(cx, |this, cx| {
                        if this.state.busy() || !this.automatic {
                            return 60;
                        }
                        this.check_updates(cx);
                        24 * 60 * 60
                    }) else {
                        break;
                    };
                    wait = next;
                }
            })
            .detach();
        }
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |w, cx| {
            weak.update(cx, |this, cx| this.close(false, w, cx))
                .unwrap_or(true)
        });
        let query = input::field("Search downloads", cx);
        cx.observe(&query, |_, _, cx| cx.notify()).detach();
        Self {
            state,
            engine,
            focus,
            modal: cx.focus_handle(),
            history: false,
            selected: None,
            previous: None,
            sheet: None,
            url: input::field("https://", cx),
            folder: input::field("Download folder", cx),
            query,
            list: ScrollHandle::new(),
            all: ScrollHandle::new(),
            message: None,
            message_id: 0,
            submitting: false,
            exiting: false,
            update: Update::Idle,
            install_on_exit: false,
            automatic: update::automatic(),
            installation: update::installation().ok(),
        }
    }
    fn check_updates(&mut self, cx: &mut Context<Self>) {
        if self.exiting
            || matches!(
                self.update,
                Update::Ready(_) | Update::Installing | Update::Checking
            )
        {
            return;
        }
        self.update = Update::Checking;
        cx.notify();
        let task = cx.background_executor().spawn(async { update::check() });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.update = match result {
                    Ok(Some(pkg)) => Update::Ready(pkg),
                    Ok(None) => Update::Current,
                    Err(_) => Update::Error(
                        "Could not retrieve a verified update. Try again later.".into(),
                    ),
                };
                cx.notify()
            });
        })
        .detach();
    }
    fn install(&mut self, cx: &mut Context<Self>) {
        self.install_on_exit = false;
        let Update::Ready(pkg) = std::mem::replace(&mut self.update, Update::Installing) else {
            unreachable!()
        };
        let installation = self.installation;
        let task = cx
            .background_executor()
            .spawn(async move { update::install(pkg, installation) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = result {
                    this.exiting = false;
                    this.update = Update::Error(match error.downcast_ref::<update::Restore>() {
                        Some(backup) => backup.to_string(),
                        None => "Could not install Brook. Check folder permissions or download the release manually.".into(),
                    });
                    cx.notify()
                } else {
                    cx.quit()
                }
            });
        })
        .detach();
    }
    fn refresh(&mut self, state: Snapshot, w: &mut Window, cx: &mut Context<Self>) {
        let selected = state.selection != self.state.selection;
        let error = state.form_error != self.state.form_error;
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
            if self.submitting {
                self.dismiss(w, cx);
            }
            self.history = false;
            if let Some(id) = self.selected {
                self.scroll(id, cx)
            }
        }
        if notice
            && !matches!(self.update, Update::Installing)
            && let Some((_, msg)) = self.state.notice.clone()
        {
            if self.exiting {
                self.install_on_exit = false;
                self.exiting = false;
            }
            self.toast(msg, cx);
        }
        if error {
            self.submitting = false;
            if self.sheet == Some(Sheet::Add) {
                self.folder.read(cx).focus_handle(cx).focus(w, cx);
            }
        }
        if let Some(Sheet::Confirm(id, dec)) = self.sheet
            && self.state.get(id).is_none_or(|d| !decision_applies(d, dec))
        {
            self.dismiss(w, cx)
        }
        if self.exiting
            && self.state.paused_all
            && !self.state.busy()
            && !self.state.unsaved()
            && !matches!(self.update, Update::Installing)
        {
            if self.install_on_exit {
                self.install(cx)
            } else {
                cx.quit()
            }
        }
        cx.notify();
    }
    fn rows(&self, cx: &App) -> Vec<&Download> {
        if self.history {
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
            if self.history {
                self.all.scroll_to_item(index)
            } else {
                let groups =
                    1 + usize::from(rows[0].status.queued() && !rows[index].status.queued());
                self.list.scroll_to_item(index + groups)
            }
        }
    }
    fn send(&mut self, cmd: Command, cx: &mut Context<Self>) {
        if let Err(e) = self.engine.send(cmd) {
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
        self.sheet = None;
        self.submitting = false;
        self.focus.focus(w, cx);
        cx.notify()
    }
    fn form(&mut self, url: String, folder: String, w: &mut Window, cx: &mut Context<Self>) {
        self.sheet = Some(Sheet::Add);
        self.url.update(cx, |field, cx| field.set(url, w, cx));
        self.folder.update(cx, |field, cx| field.set(folder, w, cx));
        self.url.read(cx).focus_handle(cx).focus(w, cx);
    }
    fn close(&mut self, explicit: bool, w: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.exiting {
            return false;
        }
        let size = w.viewport_size();
        self.send(
            Command::WindowSize(f32::from(size.width) as u32, f32::from(size.height) as u32),
            cx,
        );
        if self.state.busy() || self.state.unsaved() || self.submitting {
            self.sheet = Some(Sheet::Quit(explicit));
            self.focus_modal(w, cx);
            cx.notify();
            false
        } else {
            true
        }
    }
    fn act(&mut self, a: Act, y: f32, w: &mut Window, cx: &mut Context<Self>) {
        if self.exiting {
            return;
        }
        use Act::*;
        match a {
            Add if self.sheet.is_none() => {
                let link = cx
                    .read_from_clipboard()
                    .and_then(|i| i.text())
                    .filter(|s| brook::parse_url(s).is_ok())
                    .unwrap_or_default();
                self.form(
                    link.trim().into(),
                    self.state.folder.display().to_string(),
                    w,
                    cx,
                );
            }
            History if self.sheet.is_none() => {
                if !self.history {
                    self.previous = self.selected;
                    self.history = true
                }
                self.query.read(cx).focus_handle(cx).focus(w, cx);
            }
            Back => {
                self.selected = self.previous;
                self.history = false;
                self.query.update(cx, |q, cx| q.set(String::new(), w, cx));
                self.dismiss(w, cx)
            }
            Clear => {
                self.query.update(cx, |q, cx| q.set(String::new(), w, cx));
                self.query.read(cx).focus_handle(cx).focus(w, cx)
            }
            Dismiss => self.dismiss(w, cx),
            Browse => {
                let pick = cx.prompt_for_paths(PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some("Choose folder".into()),
                });
                cx.spawn_in(w, async move |this, cx| {
                    let res = pick.await;
                    let _ = this.update_in(cx, |s, w, cx| match res {
                        Ok(Ok(Some(paths))) => {
                            if let Some(path) = paths.first() {
                                s.folder
                                    .update(cx, |t, cx| t.set(path.display().to_string(), w, cx));
                            }
                        }
                        Ok(Ok(None)) => {}
                        _ => s.toast("Could not open folder picker", cx),
                    });
                })
                .detach();
            }
            SetDefault => self.send(
                Command::SetFolder(self.folder.read(cx).content.as_str().into()),
                cx,
            ),
            Submit if !self.submitting => {
                let url = self.url.read(cx).content.to_string();
                if brook::parse_url(&url).is_err() {
                    self.url.read(cx).focus_handle(cx).focus(w, cx);
                    self.toast("Enter an HTTP or HTTPS URL", cx);
                    return;
                }
                let folder = self.folder.read(cx).content.as_str().into();
                self.submitting = true;
                self.send(
                    Command::Add {
                        url,
                        folder,
                        set_default: false,
                    },
                    cx,
                )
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
                            self.form(d.url.clone(), d.folder.display().to_string(), w, cx);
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
            Updates if self.sheet.is_none() => {
                self.sheet = Some(Sheet::Updates);
                self.focus_modal(w, cx);
            }
            Releases if self.sheet == Some(Sheet::Updates) => {
                cx.open_url("https://github.com/shpaker/brook/releases")
            }
            CheckUpdates if self.sheet == Some(Sheet::Updates) => self.check_updates(cx),
            ToggleUpdates if self.sheet == Some(Sheet::Updates) => {
                if update::set_automatic(!self.automatic).is_ok() {
                    self.automatic = !self.automatic
                } else {
                    self.toast("Could not save update preferences", cx)
                }
            }
            Install
                if self.sheet == Some(Sheet::Updates)
                    && matches!(self.update, Update::Ready(_)) =>
            {
                if self.engine.send(Command::PauseAll).is_ok() {
                    self.exiting = true;
                    self.install_on_exit = true;
                } else {
                    self.toast("Could not save progress", cx)
                }
            }
            Exit => {
                self.exiting = true;
                self.send(Command::PauseAll, cx)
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
            "escape" if self.sheet.is_some() => Act::Dismiss,
            "escape" if self.history => {
                if self.query.read(cx).content.is_empty() {
                    Act::Back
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
