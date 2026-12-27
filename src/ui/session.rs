use std::sync::Arc;
use std::sync::atomic::{
    AtomicBool,
    Ordering,
};

use brook::media::{
    self,
    Kind,
};
use media_form::{
    Options,
    Stage,
};
use presentation::Summary;
use settings::Preference;

use super::*;

pub(super) struct Draft {
    pub id: Uuid,
    pub url: String,
    pub folder: String,
    pub kind: Kind,
    pub folder_open: bool,
    pub media: Stage,
    pub error: Option<String>,
    pub picking: bool,
    pub submitting: bool,
}

impl Draft {
    fn new(url: String, folder: String) -> Self {
        Self {
            id: Uuid::new_v4(),
            kind: media::classify(&url),
            url,
            folder,
            folder_open: false,
            media: Stage::Address,
            error: None,
            picking: false,
            submitting: false,
        }
    }

    fn set_url(&mut self, url: String) -> bool {
        if self.url == url {
            return false;
        }
        self.kind = media::classify(&url);
        self.url = url;
        self.error = None;
        matches!(
            std::mem::replace(&mut self.media, Stage::Address),
            Stage::Analyze(_)
        )
    }

    pub fn primary(&self) -> Option<Act> {
        if self.submitting || self.picking {
            return None;
        }
        match self.media {
            Stage::Ready(_) | Stage::Replay(_) => Some(Act::SubmitMedia),
            Stage::Install(_) | Stage::Analyze(_) => None,
            Stage::Address => match self.kind {
                Kind::Media => Some(Act::AnalyzeMedia),
                Kind::File => Some(Act::Submit),
                Kind::Unknown | Kind::Invalid => None,
            },
        }
    }

    fn should_analyze(&self, pasted: bool) -> bool {
        pasted && self.kind == Kind::Media && matches!(self.media, Stage::Address)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum MediaTask {
    Checking,
    Installing,
    Updating,
}

#[derive(Clone, Copy)]
pub(super) enum Submission {
    File,
    Folder,
    Media,
}

struct Analysis {
    stop: Arc<AtomicBool>,
    done: tokio::sync::oneshot::Receiver<()>,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Exit {
    Quit,
    Install,
}

fn can_check(update: &Update, manual: bool) -> bool {
    match update {
        Update::Idle | Update::Current => true,
        Update::CheckFailed(_) | Update::Error(_) => manual,
        Update::Ready(_) | Update::Checking | Update::Installing | Update::RestartRequired => false,
    }
}

/// Lives for the application lifetime, even when GPUI has no windows.
pub(super) struct Session {
    engine: Option<DownloadManager>,
    pub state: Snapshot,
    pub summary: Summary,
    pub draft: Option<Draft>,
    pub update: Update,
    pub automatic: bool,
    pub notifications: bool,
    pub media_installed: bool,
    pub media_task: Option<MediaTask>,
    pub media_update_error: bool,
    media_analysis: Option<Analysis>,
    installation: Option<file_id::FileId>,
    pub exit: Option<Exit>,
    checking_exit: bool,
    prompt: Option<Sheet>,
}

impl Session {
    pub fn new(engine: DownloadManager, cx: &mut Context<Self>) -> Self {
        if let Ok(mut outcomes) = engine.subscribe_outcomes() {
            cx.spawn(async move |this, cx| {
                #[cfg(target_os = "windows")]
                let mut recent = std::collections::VecDeque::new();
                while let Some(outcome) = outcomes.recv().await {
                    let Ok(enabled) = this.read_with(cx, |s, _| {
                        s.notifications && s.exit.is_none() && s.engine.is_some()
                    }) else {
                        break;
                    };
                    cx.update(|cx| {
                        if let Some(alert) = notifications::notification(
                            outcome,
                            enabled,
                            shell::downloads_active(cx),
                        ) {
                            #[cfg(target_os = "windows")]
                            if let Some(expired) =
                                notifications::track_toast(&mut recent, &alert.tag)
                            {
                                cx.dismiss_system_notification(&expired).detach();
                            }
                            cx.show_system_notification(alert);
                        }
                    });
                }
            })
            .detach();
        }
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
                        if this.state.busy() || this.media_analysis.is_some() || !this.automatic {
                            return 60;
                        }
                        this.check_updates(false, cx);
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
            this.stop_analysis();
            let analysis = this.media_analysis.take();
            // Close the command queue and join the manager before platform teardown.
            this.engine.take();
            async move {
                if let Some(analysis) = analysis {
                    let _ = analysis.done.await;
                }
            }
        })
        .detach();
        let task = cx
            .background_executor()
            .spawn(async { media_tools::installed() });
        cx.spawn(async move |this, cx| {
            let installed = task.await;
            let _ = this.update(cx, |s, cx| {
                s.media_task = None;
                s.media_installed = installed;
                s.start_analysis(cx);
                cx.notify();
            });
        })
        .detach();
        Self {
            engine: Some(engine),
            summary: Summary::from_snapshot(&state),
            state,
            draft: None,
            update: Update::Idle,
            automatic: Preference::AutomaticUpdates.enabled(),
            notifications: Preference::DownloadNotifications.enabled(),
            media_installed: false,
            media_task: Some(MediaTask::Checking),
            media_update_error: false,
            media_analysis: None,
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

    pub fn notification_clicked(&self, id: Uuid, cx: &mut Context<Self>) {
        let Some(engine) = self.engine.as_ref() else {
            return;
        };
        // The outcome can beat the next snapshot, and a removal can be queued
        // between the notification and the click.
        let pending = engine.flush_commands();
        cx.spawn(async move |this, cx| {
            if let Ok(reply) = pending {
                let _ = reply.await;
            }
            let _ = this.update(cx, |s, cx| {
                if let Some(engine) = &s.engine
                    && s.exit.is_none()
                {
                    let state = engine.updates.borrow().clone();
                    s.refresh(state, cx);
                    shell::dispatch(tray::Event::Reveal(id), cx);
                }
            });
        })
        .detach();
    }

    pub fn submit_form(
        &self,
        command: Command,
    ) -> impl Future<Output = anyhow::Result<Option<Uuid>>> + use<> {
        let reply = self.engine().send_form(command);
        async move {
            reply?
                .await
                .map_err(|_| anyhow::anyhow!("Download manager stopped"))?
        }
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
            self.stop_analysis();
            self.draft = None;
        }
        cx.notify();
    }

    pub fn new_download(&mut self, initial: Option<&Download>, cx: &mut Context<Self>) {
        if self.locked() {
            return;
        }
        self.prompt = None;
        self.draft.get_or_insert_with(|| {
            if let Some(d) = initial {
                let mut draft = Draft::new(d.url.clone(), d.folder.display().to_string());
                draft.folder_open = !d.folder.is_dir();
                if let Some(selection) = &d.media {
                    draft.media = Stage::Replay(selection.clone());
                }
                return draft;
            }
            let link = cx
                .read_from_clipboard()
                .and_then(|i| i.text())
                .filter(|s| brook::parse_url(s).is_ok())
                .unwrap_or_default();
            Draft::new(link.trim().into(), self.state.folder.display().to_string())
        });
        cx.notify();
    }

    pub fn edit_draft(
        &mut self,
        url: String,
        folder: String,
        pasted: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.draft.as_mut().filter(|d| !d.submitting) else {
            return;
        };
        let changed = draft.url != url || draft.folder != folder;
        let stop = draft.set_url(url);
        draft.folder = folder;
        let analyze = draft.should_analyze(pasted);
        if stop {
            self.stop_analysis();
        }
        if analyze {
            self.analyze_media(cx);
        } else if changed {
            cx.notify();
        }
    }

    pub fn analyze_media(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.draft.as_mut().filter(|d| {
            !d.submitting && d.kind != Kind::Invalid && matches!(d.media, Stage::Address)
        }) else {
            return;
        };
        draft.error = None;
        draft.media = Stage::Analyze(Uuid::new_v4());
        self.start_analysis(cx);
        cx.notify();
    }

    fn stop_analysis(&self) {
        if let Some(analysis) = &self.media_analysis {
            analysis.stop.store(true, Ordering::Relaxed);
        }
    }

    pub fn cancel_media(&mut self, cx: &mut Context<Self>) {
        self.stop_analysis();
        if let Some(draft) = &mut self.draft {
            draft.media = Stage::Address;
            draft.error = None;
        }
        cx.notify();
    }

    fn start_analysis(&mut self, cx: &mut Context<Self>) {
        if self.locked()
            || self.media_analysis.is_some()
            || self.media_task == Some(MediaTask::Checking)
        {
            return;
        }
        let Some(draft) = &mut self.draft else { return };
        let Stage::Analyze(id) = draft.media else {
            return;
        };
        if !self.media_installed {
            draft.media = Stage::Install(id);
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let (done, completion) = tokio::sync::oneshot::channel();
        self.media_analysis = Some(Analysis {
            stop: stop.clone(),
            done: completion,
        });
        let url = draft.url.trim().to_owned();
        let task = cx.background_executor().spawn(async move {
            let result = media::analyze(&url, &stop);
            let _ = done.send(());
            result
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                s.media_analysis = None;
                if let Some(draft) = &mut s.draft
                    && matches!(draft.media, Stage::Analyze(request) if request == id)
                {
                    match result {
                        Ok(mut info) if !info.video.is_empty() || !info.audio.is_empty() => {
                            let thumbnail = info.thumbnail.take();
                            draft.media = Stage::Ready(Box::new(Options::new(id, info)));
                            if let Some(url) = thumbnail {
                                s.load_thumbnail(id, url, cx);
                            }
                        }
                        Ok(_) => {
                            draft.media = Stage::Address;
                            draft.error =
                                Some("This link has no downloadable video or audio.".into());
                        }
                        Err(error) => {
                            draft.media = Stage::Address;
                            draft.error = Some(error.to_string());
                        }
                    }
                }
                s.start_analysis(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn load_thumbnail(&self, id: Uuid, url: String, cx: &mut Context<Self>) {
        let task = cx
            .background_executor()
            .spawn(async move { media_form::thumbnail(&url) });
        cx.spawn(async move |this, cx| {
            let Ok(image) = task.await else { return };
            let _ = this.update(cx, |s, cx| {
                if let Some(draft) = &mut s.draft
                    && let Stage::Ready(options) = &mut draft.media
                    && id == options.id
                {
                    options.thumbnail = Some(image);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn install_media(&mut self, cx: &mut Context<Self>) {
        if self.media_task.is_some() {
            return;
        }
        let Some(draft) = &mut self.draft else { return };
        let id = draft.id;
        let request = match draft.media {
            Stage::Install(request) => Some(request),
            Stage::Replay(_) if !self.media_installed => None,
            _ => return,
        };
        draft.error = None;
        self.media_task = Some(MediaTask::Installing);
        let task = cx
            .background_executor()
            .spawn(async { media_tools::install() });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                s.media_task = None;
                s.media_installed |= result.is_ok();
                if let Some(draft) = &mut s.draft
                    && draft.id == id
                    && match (&draft.media, request) {
                        (Stage::Install(current), Some(expected)) => *current == expected,
                        (Stage::Replay(_), None) => true,
                        _ => false,
                    }
                {
                    match result {
                        Ok(()) => {
                            if let Some(request) = request {
                                draft.media = Stage::Analyze(request);
                            }
                        }
                        Err(error) => draft.error = Some(error.to_string()),
                    }
                }
                if s.media_installed
                    && let Some(draft) = &mut s.draft
                    && let Stage::Install(request) = draft.media
                {
                    draft.media = Stage::Analyze(request);
                }
                s.start_analysis(cx);
                cx.notify();
            });
        })
        .detach();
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

    pub fn submit(&mut self, submission: Submission, cx: &mut Context<Self>) {
        let Some(draft) = self.draft.as_mut().filter(|d| !d.submitting && !d.picking) else {
            return;
        };
        let id = draft.id;
        let command = match submission {
            Submission::Folder => Command::SetFolder(draft.folder.as_str().into()),
            Submission::File => Command::Add {
                url: draft.url.clone(),
                folder: draft.folder.as_str().into(),
                set_default: false,
            },
            Submission::Media => {
                let Some(selection) = draft.media.selection() else {
                    return;
                };
                if !self.media_installed {
                    return;
                }
                Command::AddMedia {
                    url: draft.url.clone(),
                    folder: draft.folder.as_str().into(),
                    selection: selection.clone(),
                }
            }
        };
        if matches!(submission, Submission::File) && matches!(draft.media, Stage::Analyze(_)) {
            draft.media = Stage::Address;
        }
        draft.submitting = true;
        draft.error = None;
        if !matches!(submission, Submission::Folder) {
            self.stop_analysis();
        }
        cx.notify();
        let reply = self.submit_form(command);
        cx.spawn(async move |this, cx| {
            let result = reply.await;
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
            self.check_updates(true, cx);
        }
        cx.notify();
    }

    pub fn set_automatic(&mut self, enabled: bool, cx: &mut Context<Self>) -> anyhow::Result<()> {
        anyhow::ensure!(!self.locked(), "Brook is saving progress");
        Preference::AutomaticUpdates.set_enabled(enabled)?;
        self.automatic = enabled;
        cx.notify();
        Ok(())
    }

    pub fn set_notifications(
        &mut self,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(!self.locked(), "Brook is saving progress");
        Preference::DownloadNotifications.set_enabled(enabled)?;
        self.notifications = enabled;
        cx.notify();
        Ok(())
    }

    fn check_updates(&mut self, manual: bool, cx: &mut Context<Self>) {
        if self.locked() {
            return;
        }
        self.check_media_updates(cx);
        if !can_check(&self.update, manual) {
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
                    Err(error) => Update::CheckFailed(error),
                };
                cx.notify()
            });
        })
        .detach();
    }

    pub fn check_media_updates(&mut self, cx: &mut Context<Self>) {
        if !self.media_installed || self.media_task.is_some() || self.locked() {
            return;
        }
        self.media_task = Some(MediaTask::Updating);
        self.media_update_error = false;
        let task = cx
            .background_executor()
            .spawn(async { media_tools::update() });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                s.media_task = None;
                s.media_update_error = result.is_err();
                cx.notify();
            });
        })
        .detach();
        cx.notify();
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
                this.exit = None;
                match result {
                    Ok(target) => {
                        // GPUI only logs a failed restart request. Leave the old
                        // process usable if the platform cannot start its helper.
                        this.update = Update::RestartRequired;
                        cx.set_restart_path(target);
                        cx.set_restart_arguments(vec![AFTER_UPDATE.into()]);
                        cx.restart();
                    }
                    Err(error) => {
                        this.update = Update::Error(match error.downcast_ref::<update::Restore>() {
                            Some(backup) => backup.to_string(),
                            None => "Could not install Brook. Check folder permissions or download the release manually.".into(),
                        });
                        shell::dispatch(tray::Event::Show, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::update::CheckError;
    use super::{
        Act,
        Draft,
        Stage,
        Update,
        Uuid,
        can_check,
    };

    #[test]
    fn only_a_manual_check_retries_a_failed_update() {
        let failed = Update::CheckFailed(CheckError::Network);
        assert!(can_check(&Update::Idle, false));
        assert!(can_check(&Update::Current, false));
        assert!(!can_check(&failed, false));
        assert!(can_check(&failed, true));
        for state in [
            Update::Checking,
            Update::Installing,
            Update::RestartRequired,
        ] {
            assert!(!can_check(&state, false));
            assert!(!can_check(&state, true));
        }
    }

    #[test]
    fn only_a_paste_starts_analysis_for_a_known_link() {
        let draft = Draft::new("https://youtu.be/example".into(), "/downloads".into());
        assert_eq!(draft.primary(), Some(Act::AnalyzeMedia));
        assert!(draft.should_analyze(true));
        assert!(!draft.should_analyze(false));
    }

    #[test]
    fn editing_the_url_invalidates_analysis_and_removes_the_default_for_unknown_links() {
        let mut draft = Draft::new("https://youtu.be/example".into(), "/downloads".into());
        draft.media = Stage::Analyze(Uuid::new_v4());
        assert_eq!(draft.primary(), None);
        assert!(!draft.set_url(draft.url.clone()));
        assert!(draft.set_url("https://example.org/no-extension".into()));
        assert!(matches!(draft.media, Stage::Address));
        assert!(!draft.should_analyze(true));
        assert_eq!(draft.primary(), None);
        assert!(!draft.set_url("https://example.org/video.mp4?download=1".into()));
        assert_eq!(draft.primary(), Some(Act::Submit));
    }
}
