use std::time::Instant;

use tray::{
    Anchor,
    Event,
    Tray,
};

use super::preferences::{
    PreferencesView,
    PreferencesWindow,
};
use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Surface {
    Panel,
    Main,
    History,
}

#[derive(Default)]
enum Slot<V: 'static> {
    #[default]
    Closed,
    Opening,
    Open(WindowHandle<V>),
}

impl<V: Render + 'static> Slot<V> {
    fn active(&self, cx: &mut App) -> bool {
        matches!(self, Self::Open(handle) if handle.is_active(cx) == Some(true))
    }

    fn closed(&mut self, id: WindowId) {
        if matches!(self, Self::Open(handle) if handle.window_id() == id) {
            *self = Self::Closed;
        }
    }

    fn remove(&mut self, cx: &mut App) -> bool {
        if let Self::Open(handle) = self {
            let removed = handle.update(cx, |_, w, _| w.remove_window()).is_ok();
            *self = Self::Closed;
            removed
        } else {
            false
        }
    }
}

struct Shell {
    session: Entity<Session>,
    queue: Slot<DownloadsView>,
    history: Slot<DownloadsView>,
    pending_reveal: Option<Uuid>,
    settings: Slot<PreferencesView>,
    about: Slot<PreferencesView>,
    tray: Option<Tray>,
    last_status: Option<(Instant, tray::Status)>,
}
impl Global for Shell {}

pub(super) fn downloads_active(cx: &mut App) -> bool {
    cx.update_global::<Shell, _>(|shell, cx| shell.queue.active(cx) || shell.history.active(cx))
}

// Only active transfers guarantee another progress tick. An idle update may
// be the final one, even if its icon did not change.
fn status_due(
    previous: &tray::Status,
    current: &tray::Status,
    busy: bool,
    elapsed: Duration,
) -> bool {
    previous != current
        && (!busy || previous.icon != current.icon || elapsed >= Duration::from_secs(1))
}

pub(crate) fn start(engine: DownloadManager, cx: &mut App) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let tray = Tray::new(tx)
        .map_err(|error| eprintln!("System tray unavailable: {error:#}"))
        .ok();
    let session = cx.new(|cx| Session::new(engine, cx));
    cx.observe(&session, |_, cx| {
        cx.update_global::<Shell, _>(Shell::update_tray)
    })
    .detach();
    cx.set_global(Shell {
        session,
        tray,
        queue: Slot::Closed,
        history: Slot::Closed,
        pending_reveal: None,
        settings: Slot::Closed,
        about: Slot::Closed,
        last_status: None,
    });
    cx.on_system_notification_response(|response, cx| {
        if response.action_id.is_none()
            && let Some(id) = notifications::target(&response.tag)
        {
            let session = cx.global::<Shell>().session.clone();
            session.update(cx, |s, cx| s.notification_clicked(id, cx));
        }
    });
    cx.on_action(|_: &crate::NewDownload, cx| dispatch(Event::Add, cx))
        .on_action(|_: &crate::Search, cx| dispatch(Event::History, cx))
        .on_action(|_: &crate::ShowDownloads, cx| dispatch(Event::History, cx))
        .on_action(|_: &crate::OpenSettings, cx| dispatch(Event::Settings, cx))
        .on_action(|_: &crate::About, cx| dispatch(Event::About, cx))
        .on_action(|_: &crate::CheckUpdates, cx| dispatch(Event::Updates, cx))
        .on_action(|_: &crate::Quit, cx| dispatch(Event::Quit, cx));
    cx.on_window_closed(|cx, id| {
        cx.defer(move |cx| {
            let shell = cx.global_mut::<Shell>();
            shell.queue.closed(id);
            shell.history.closed(id);
            shell.settings.closed(id);
            shell.about.closed(id);
        });
    })
    .detach();
    cx.on_app_quit(|cx| {
        cx.global_mut::<Shell>().tray.take();
        async {}
    })
    .detach();
    cx.spawn(async move |cx| {
        while let Some(event) = rx.recv().await {
            cx.update(|cx| dispatch(event, cx));
        }
    })
    .detach();
    cx.update_global::<Shell, _>(|shell, cx| {
        if shell.tray.is_some() {
            shell.update_tray(cx);
            if std::env::args_os().skip(1).any(|arg| arg == AFTER_UPDATE) {
                shell.show(Surface::Main, None, cx);
            }
        } else {
            shell.fallback(cx);
        }
    });
}

pub(crate) fn reopen(cx: &mut App) {
    if cx.has_global::<Shell>() {
        dispatch(Event::Show, cx);
    } else if let Some(window) = cx.windows().first().copied() {
        let _ = window.update(cx, |_, w, cx| {
            cx.activate(true);
            w.activate_window();
        });
    }
}

// Release the originating window/entity borrow before activating another window.
pub(super) fn dispatch(event: Event, cx: &mut App) {
    cx.defer(move |cx| cx.update_global::<Shell, _>(|shell, cx| shell.handle(event, cx)));
}

impl Shell {
    fn update_tray(&mut self, cx: &mut App) {
        let Some(tray) = &mut self.tray else { return };
        let session = self.session.read(cx);
        let status = session.summary.status();
        if let Some((time, previous)) = &self.last_status
            && !status_due(previous, &status, session.state.busy(), time.elapsed())
        {
            return;
        }
        tray.update(&status);
        self.last_status = Some((Instant::now(), status));
    }

    fn fallback(&mut self, cx: &mut App) {
        self.tray = None;
        self.queue.remove(cx);
        cx.set_activation_policy(ActivationPolicy::Regular);
        self.show(Surface::Main, None, cx);
    }

    fn handle(&mut self, event: Event, cx: &mut App) {
        let mut anchor = None;
        match event {
            Event::Unavailable => {
                if self.tray.is_some() {
                    self.fallback(cx);
                }
                return;
            }
            Event::Toggle(at) => {
                if self.tray.is_some() && self.queue.remove(cx) {
                    return;
                }
                anchor = at;
            }
            Event::History | Event::Reveal(_) => {
                if let Event::Reveal(id) = event {
                    self.pending_reveal = Some(id);
                }
                self.show(Surface::History, None, cx);
                return;
            }
            Event::Settings => return self.show_preferences(PreferencesWindow::Settings, cx),
            Event::About => return self.show_preferences(PreferencesWindow::About, cx),
            Event::Add => self.session.update(cx, |s, cx| s.new_download(None, cx)),
            Event::Updates => self.session.update(cx, |s, cx| s.updates(true, cx)),
            Event::Quit => {
                self.session.update(cx, |s, cx| s.request_quit(true, cx));
                return;
            }
            Event::Show => {}
        }
        if let Some(tray) = &self.tray {
            self.show(Surface::Panel, anchor.or_else(|| tray.anchor()), cx);
        } else {
            self.show(Surface::Main, None, cx);
        }
    }

    fn slot(&mut self, surface: Surface) -> &mut Slot<DownloadsView> {
        if surface == Surface::History {
            &mut self.history
        } else {
            &mut self.queue
        }
    }

    fn reveal_pending(&mut self, cx: &mut App) {
        if let Some(id) = self.pending_reveal.take()
            && let Slot::Open(handle) = self.history
        {
            let _ = handle.update(cx, |view, w, cx| view.reveal_download(id, w, cx));
        }
    }

    fn show(&mut self, surface: Surface, anchor: Option<Anchor>, cx: &mut App) {
        match self.slot(surface) {
            Slot::Opening => return,
            Slot::Open(handle)
                if handle
                    .update(cx, |view, w, cx| {
                        cx.activate(true);
                        w.activate_window();
                        view.activate(w, cx);
                    })
                    .is_ok() =>
            {
                if surface == Surface::History {
                    self.reveal_pending(cx);
                }
                return;
            }
            _ => {}
        }
        *self.slot(surface) = Slot::Opening;
        let session = self.session.clone();
        let state = &session.read(cx).state;
        let options = if surface == Surface::Panel {
            panel_options(anchor, state, cx)
        } else if surface == Surface::History {
            window_options((800, 500), size(px(550.), px(370.)), cx)
        } else {
            regular_options(state.window, cx)
        };
        cx.activate(true);
        let opening = cx.open_window(options, move |w, cx| {
            w.set_window_title(if surface == Surface::History {
                "Library"
            } else {
                "Brook"
            });
            cx.new(|cx| DownloadsView::new(session, surface, w, cx))
        });
        cx.spawn(async move |cx| {
            let result = opening.await;
            cx.update_global::<Self, _>(|shell, cx| {
                *shell.slot(surface) = Slot::Closed;
                match result {
                    Ok(handle) => {
                        *shell.slot(surface) = Slot::Open(handle);
                        if surface == Surface::Panel && shell.tray.is_none() {
                            shell.fallback(cx);
                        }
                        if surface == Surface::History {
                            shell.reveal_pending(cx);
                        }
                    }
                    Err(error) => {
                        eprintln!("Could not open Brook window: {error:#}");
                        // The tray may have disappeared while this slot was opening.
                        if surface == Surface::Panel {
                            shell.fallback(cx);
                        } else if surface == Surface::Main {
                            cx.quit();
                        } else {
                            shell.pending_reveal = None;
                        }
                    }
                }
            });
        })
        .detach();
    }

    fn preferences_slot(&mut self, kind: PreferencesWindow) -> &mut Slot<PreferencesView> {
        match kind {
            PreferencesWindow::Settings => &mut self.settings,
            PreferencesWindow::About => &mut self.about,
        }
    }

    fn show_preferences(&mut self, kind: PreferencesWindow, cx: &mut App) {
        let slot = self.preferences_slot(kind);
        match slot {
            Slot::Opening => return,
            Slot::Open(handle)
                if handle
                    .update(cx, |_, w, cx| {
                        cx.activate(true);
                        w.activate_window();
                    })
                    .is_ok() =>
            {
                return;
            }
            _ => {}
        }
        *slot = Slot::Opening;
        let session = self.session.clone();
        let options = kind.options(cx);
        cx.activate(true);
        let opening = cx.open_window(options, move |w, cx| {
            w.set_window_title(kind.title());
            cx.new(|cx| PreferencesView::new(kind, session, w, cx))
        });
        cx.spawn(async move |cx| {
            let result = opening.await;
            cx.update_global::<Self, _>(|shell, _| {
                *shell.preferences_slot(kind) = match result {
                    Ok(handle) => Slot::Open(handle),
                    Err(error) => {
                        eprintln!("Could not open {}: {error:#}", kind.title());
                        Slot::Closed
                    }
                };
            });
        })
        .detach();
    }
}

pub(crate) fn regular_options(saved: Option<(u32, u32)>, cx: &App) -> WindowOptions {
    window_options(saved.unwrap_or((510, 500)), size(px(380.), px(370.)), cx)
}

fn window_options(
    (width, height): (u32, u32),
    mut minimum: Size<Pixels>,
    cx: &App,
) -> WindowOptions {
    let mut initial = size(
        px(width as f32).max(minimum.width),
        px(height as f32).max(minimum.height),
    );
    if let Some(display) = cx.primary_display() {
        let area = display.visible_bounds().size;
        initial.width = initial.width.min(area.width);
        initial.height = initial.height.min((area.height - px(36.)).max(px(1.)));
        minimum.width = minimum.width.min(initial.width);
        minimum.height = minimum.height.min(initial.height);
    }
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, initial, cx))),
        window_min_size: Some(minimum),
        app_id: Some("brook".into()),
        ..Default::default()
    }
}

fn panel_options(anchor: Option<Anchor>, state: &Snapshot, cx: &App) -> WindowOptions {
    let display = anchor
        .and_then(|a| {
            cx.displays().into_iter().find(|display| {
                if let Some(id) = a.display {
                    display.id() == id
                } else {
                    display.bounds().contains(&point(px(a.x), px(a.y)))
                }
            })
        })
        .or_else(|| cx.primary_display());
    let rows = state.downloads.queued().count() + state.recent().len();
    let height = (166. + rows as f32 * 76.).clamp(390., 560.);
    let mut options = WindowOptions {
        titlebar: None,
        is_resizable: false,
        is_minimizable: false,
        is_movable: false,
        kind: if cfg!(target_os = "linux") {
            WindowKind::Normal
        } else {
            WindowKind::PopUp
        },
        app_id: Some("brook".into()),
        ..Default::default()
    };
    if let Some(display) = display {
        let anchor = anchor.map(|a| {
            let position = point(px(a.x), px(a.y));
            if a.display.is_some() {
                position + display.bounds().origin
            } else {
                position
            }
        });
        let bounds = panel_bounds(display.visible_bounds(), anchor, height);
        options.display_id = Some(display.id());
        options.window_bounds = Some(WindowBounds::Windowed(bounds));
    }
    options
}

fn panel_bounds(
    work: Bounds<Pixels>,
    anchor: Option<Point<Pixels>>,
    height: f32,
) -> Bounds<Pixels> {
    let margin = px(6.).min(work.size.width / 4.).min(work.size.height / 4.);
    let width = px(406.).min(work.size.width - margin * 2.);
    let height = px(height).min(work.size.height - margin * 2.);
    let Some(anchor) = anchor else {
        return Bounds::centered_at(work.center(), size(width, height));
    };
    let x = anchor.x - width / 2.;
    let y = if anchor.y < work.center().y {
        anchor.y + px(16.)
    } else {
        anchor.y - height - px(16.)
    };
    Bounds::new(
        point(
            x.clamp(work.left() + margin, work.right() - width - margin),
            y.clamp(work.top() + margin, work.bottom() - height - margin),
        ),
        size(width, height),
    )
}

#[cfg(test)]
mod tests {
    use super::{
        Bounds,
        Duration,
        Point,
        panel_bounds,
        point,
        px,
        size,
        status_due,
        tray,
    };

    #[test]
    fn status_throttles_speed_but_never_skips_the_last_count() {
        let previous = tray::Status {
            icon: tray::IconState::Paused,
            text: "2 paused".into(),
        };
        let current = tray::Status {
            icon: tray::IconState::Paused,
            text: "1 paused".into(),
        };
        assert!(status_due(&previous, &current, false, Duration::ZERO));
        assert!(!status_due(&current, &current, false, Duration::ZERO));
        let active = tray::Status {
            icon: tray::IconState::Active,
            text: "1 active · 1 KiB/s".into(),
        };
        let faster = tray::Status {
            icon: active.icon,
            text: "1 active · 2 KiB/s".into(),
        };
        assert!(status_due(&current, &active, true, Duration::ZERO));
        assert!(!status_due(&active, &faster, true, Duration::ZERO));
        assert!(status_due(&active, &faster, true, Duration::from_secs(1)));
    }

    #[test]
    fn panel_avoids_edges_on_secondary_and_small_displays() {
        let work = Bounds::new(point(px(-1400.), px(32.)), size(px(1400.), px(810.)));
        assert_eq!(panel_bounds(work, None, 460.).center(), work.center());
        let top = panel_bounds(work, Some(point(px(-25.), px(14.))), 460.);
        assert_eq!(top.top(), px(38.));
        assert_eq!(top.right(), px(-6.));
        let bottom = panel_bounds(work, Some(point(px(-1394.), px(848.))), 460.);
        assert_eq!(bottom.bottom(), px(832.));
        assert_eq!(bottom.left(), px(-1394.));
        let small = Bounds::new(Point::default(), size(px(320.), px(300.)));
        assert_eq!(
            panel_bounds(small, None, 460.).size,
            size(px(308.), px(288.))
        );
    }
}
