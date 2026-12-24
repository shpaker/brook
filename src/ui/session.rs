use presentation::Summary;

use super::*;

pub(super) struct Draft {
    id: Uuid,
    pub url: String,
    pub folder: String,
    pub error: Option<String>,
    pub picking: bool,
    pub submitting: bool,
}

impl Draft {
    fn new(url: String, folder: String) -> Self {
        Self {
            id: Uuid::new_v4(),
            url,
            folder,
            error: None,
            picking: false,
            submitting: false,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Exit {
    Quit,
    Install,
}

/// Lives for the application lifetime, even when GPUI has no windows.
pub(super) struct Session {
    engine: Option<DownloadManager>,
    pub state: Snapshot,
    pub summary: Summary,
    pub draft: Option<Draft>,
    pub update: Update,
    pub automatic: bool,
    installation: Option<file_id::FileId>,
    pub exit: Option<Exit>,
    checking_exit: bool,
    prompt: Option<Sheet>,
}

impl Session {
    pub fn new(engine: DownloadManager, cx: &mut Context<Self>) -> Self {
        let mut updates = engine.updates.clone();
        let state = updates.borrow_and_update().clone();
        cx.spawn(async move |this, cx| {
            while updates.changed().await.is_ok() {
                let next = updates.borrow_and_update().clone();
                if this.update(cx, |this, cx| this.refresh(next, cx)).is_err() {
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

        cx.on_app_quit(|this, _| {
            // Close the command queue and join the manager before platform teardown.
            this.engine.take();
            async {}
        })
        .detach();
        Self {
            engine: Some(engine),
            summary: Summary::from_snapshot(&state),
            state,
            draft: None,
            update: Update::Idle,
            automatic: update::automatic(),
            installation: update::installation().ok(),
            exit: None,
            checking_exit: false,
            prompt: None,
        }
    }

    fn engine(&self) -> &DownloadManager {
        self.engine
            .as_ref()
            .expect("manager available until shutdown")
    }

    pub fn send(&self, command: Command) -> anyhow::Result<()> {
        self.engine().send(command)
    }

    pub fn locked(&self) -> bool {
        self.exit.is_some() || self.checking_exit
    }

    pub fn sheet(&self) -> Option<Sheet> {
        self.prompt
            .or_else(|| self.draft.as_ref().map(|_| Sheet::Add))
    }

    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        if self.locked() {
            return;
        }
        if self.prompt.take().is_none() {
            if self.draft.as_ref().is_some_and(|d| d.submitting) {
                return;
            }
            self.draft = None;
        }
        cx.notify();
    }

    pub fn new_download(&mut self, initial: Option<(String, String)>, cx: &mut Context<Self>) {
        if self.locked() {
            return;
        }
        self.prompt = None;
        self.draft.get_or_insert_with(|| {
            let (url, folder) = initial.unwrap_or_else(|| {
                let link = cx
                    .read_from_clipboard()
                    .and_then(|i| i.text())
                    .filter(|s| brook::parse_url(s).is_ok())
                    .unwrap_or_default();
                (link.trim().into(), self.state.folder.display().to_string())
            });
            Draft::new(url, folder)
        });
        cx.notify();
    }

    pub fn browse(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.draft.as_mut().filter(|d| !d.picking && !d.submitting) else {
            return;
        };
        draft.picking = true;
        let id = draft.id;
        let pick = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose folder".into()),
        });
        cx.spawn(async move |this, cx| {
            let result = pick.await;
            let _ = this.update(cx, |s, cx| {
                let Some(draft) = s.draft.as_mut().filter(|d| d.id == id) else {
                    return;
                };
                draft.picking = false;
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.first() {
                            draft.folder = path.display().to_string();
                            draft.error = None;
                        }
                    }
                    Ok(Ok(None)) => {}
                    _ => draft.error = Some("Could not open folder picker".into()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn submit(&mut self, set_folder: bool, cx: &mut Context<Self>) {
        let Some(draft) = self.draft.as_mut().filter(|d| !d.submitting && !d.picking) else {
            return;
        };
        let id = draft.id;
        let command = if set_folder {
            Command::SetFolder(draft.folder.as_str().into())
        } else {
            Command::Add {
                url: draft.url.clone(),
                folder: draft.folder.as_str().into(),
                set_default: false,
            }
        };
        draft.submitting = true;
        draft.error = None;
        cx.notify();
        let reply = self.engine().send_form(command);
        cx.spawn(async move |this, cx| {
            let result = match reply {
                Ok(rx) => rx
                    .await
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("Download manager stopped"))),
                Err(e) => Err(e),
            };
            let _ = this.update(cx, |s, cx| {
                let Some(draft) = s.draft.as_mut().filter(|d| d.id == id) else {
                    return;
                };
                draft.submitting = false;
                match result {
                    Ok(Some(_)) => s.draft = None,
                    Ok(None) => {}
                    Err(error) => draft.error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn request_quit(&mut self, explicit: bool, cx: &mut Context<Self>) {
        self.check_exit(None, explicit, cx);
    }

    pub fn finish(&mut self, exit: Exit, cx: &mut Context<Self>) {
        self.check_exit(Some(exit), true, cx);
    }

    // Before deciding whether an exit is safe, include every command already
    // queued by any window. A retry or resume can precede its next watch tick.
    fn check_exit(&mut self, confirmed: Option<Exit>, explicit: bool, cx: &mut Context<Self>) {
        if self.locked() {
            return;
        }
        self.checking_exit = true;
        let shown = self.state.clone();
        let reply = self.engine().flush_commands();
        cx.spawn(async move |this, cx| {
            let ready = match reply {
                Ok(rx) => rx.await.is_ok(),
                Err(_) => false,
            };
            let _ = this.update(cx, |s, cx| {
                s.checking_exit = false;
                let Some(engine) = s.engine.as_ref() else {
                    return;
                };
                let latest = engine.updates.borrow().clone();
                s.refresh(latest, cx);
                let unconfirmed = s.state.downloads.queued().any(|d| {
                    d.status.busy() && shown.get(d.id).is_none_or(|old| !old.status.busy())
                });
                if !ready {
                    s.prompt = Some(Sheet::Quit(true));
                } else if let Some(exit) = confirmed {
                    // A newly active download must appear in the confirmation first.
                    if !unconfirmed && s.send(Command::PauseAll).is_ok() {
                        s.exit = Some(exit);
                        return;
                    }
                } else if s.state.busy() || s.state.unsaved() {
                    s.prompt = Some(Sheet::Quit(explicit));
                } else {
                    cx.quit();
                    return;
                }
                shell::dispatch(tray::Event::Show, cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn refresh(&mut self, state: Snapshot, cx: &mut Context<Self>) {
        let notice = state.notice != self.state.notice;
        self.summary = Summary::from_snapshot(&state);
        self.state = state;
        if let Some(exit) = self.exit
            && !matches!(self.update, Update::Installing)
        {
            if self.state.paused_all && !self.state.busy() && !self.state.unsaved() {
                match exit {
                    Exit::Install => self.install(cx),
                    Exit::Quit => cx.quit(),
                }
            } else if notice {
                self.exit = None;
                shell::dispatch(tray::Event::Show, cx);
            }
        }
        cx.notify();
    }

    pub fn updates(&mut self, check: bool, cx: &mut Context<Self>) {
        if self.locked() {
            return;
        }
        self.prompt = Some(Sheet::Updates);
        if check {
            self.check_updates(cx);
        }
        cx.notify();
    }

    fn check_updates(&mut self, cx: &mut Context<Self>) {
        if self.locked()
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
                    this.exit = None;
                    shell::dispatch(tray::Event::Show, cx);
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
}
