use gpui::prelude::*;
use gpui::*;

use super::render::{
    Theme,
    icon,
};
use super::session::Session;
use super::{
    Command,
    shell,
    tray,
};
use crate::Close;

const REPOSITORY: &str = "https://github.com/shpaker/brook";

#[derive(Clone, Copy)]
pub(super) enum PreferencesWindow {
    Settings,
    About,
}

impl PreferencesWindow {
    pub fn title(self) -> &'static str {
        match self {
            Self::Settings => "Settings",
            Self::About => "About Brook",
        }
    }

    pub fn options(self, cx: &mut App) -> WindowOptions {
        let (width, height) = match self {
            Self::Settings => (510., 380.),
            Self::About => (380., 270.),
        };
        let mut size = size(px(width), px(height));
        let display = cx
            .active_window()
            .and_then(|window| window.update(cx, |_, w, cx| w.display(cx)).ok().flatten())
            .or_else(|| cx.primary_display());
        if let Some(display) = &display {
            let available = display.visible_bounds().size;
            size.width = size.width.min(available.width);
            size.height = size.height.min((available.height - px(36.)).max(px(1.)));
        }
        let bounds = display
            .as_ref()
            .map(|display| Bounds::centered_at(display.visible_bounds().center(), size))
            .unwrap_or_else(|| Bounds::centered(None, size, cx));
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            display_id: display.map(|display| display.id()),
            is_resizable: false,
            is_minimizable: false,
            app_id: Some("brook".into()),
            ..Default::default()
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FolderTask {
    Idle,
    Choosing,
    Saving,
}

#[derive(Clone, Copy, Debug)]
enum Action {
    ChooseFolder,
    ToggleNotifications,
    ToggleUpdates,
    CheckUpdates,
    Repository,
}

pub(super) struct PreferencesView {
    kind: PreferencesWindow,
    session: Entity<Session>,
    focus: FocusHandle,
    folder_task: FolderTask,
    folder_error: Option<String>,
    notifications_error: Option<String>,
    updates_error: Option<String>,
}

impl PreferencesView {
    pub fn new(
        kind: PreferencesWindow,
        session: Entity<Session>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        if matches!(kind, PreferencesWindow::Settings) {
            cx.observe(&session, |_, _, cx| cx.notify()).detach();
        }
        let focus = cx.focus_handle();
        focus.focus(w, cx);
        Self {
            kind,
            session,
            focus,
            folder_task: FolderTask::Idle,
            folder_error: None,
            notifications_error: None,
            updates_error: None,
        }
    }

    fn act(&mut self, action: Action, cx: &mut Context<Self>) {
        if !matches!(action, Action::Repository) && self.session.read(cx).locked() {
            return;
        }
        match action {
            Action::ChooseFolder => self.choose_folder(cx),
            Action::ToggleNotifications => {
                self.notifications_error = self.session.update(cx, |s, cx| {
                    s.set_notifications(!s.notifications, cx)
                        .err()
                        .map(|_| "Could not save notification preferences.".into())
                });
                cx.notify();
            }
            Action::ToggleUpdates => {
                self.updates_error = self.session.update(cx, |s, cx| {
                    s.set_automatic(!s.automatic, cx)
                        .err()
                        .map(|_| "Could not save update preferences.".into())
                });
                cx.notify();
            }
            Action::CheckUpdates => shell::dispatch(tray::Event::Updates, cx),
            Action::Repository => cx.open_url(REPOSITORY),
        }
    }

    fn choose_folder(&mut self, cx: &mut Context<Self>) {
        if self.folder_task != FolderTask::Idle {
            return;
        }
        self.folder_task = FolderTask::Choosing;
        self.folder_error = None;
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose default download folder".into()),
        });
        cx.spawn(async move |this, cx| {
            let selection = selection.await;
            let Ok(Some(reply)) = this.update(cx, |view, cx| {
                view.folder_task = FolderTask::Idle;
                cx.notify();
                let path = match selection {
                    Ok(Ok(Some(paths))) => paths.into_iter().next()?,
                    Ok(Ok(None)) => return None,
                    _ => {
                        view.folder_error = Some("Could not open the folder picker.".into());
                        return None;
                    }
                };
                let session = view.session.read(cx);
                if session.locked() {
                    view.folder_error = Some("Brook is saving progress. Try again shortly.".into());
                    return None;
                }
                view.folder_task = FolderTask::Saving;
                Some(session.submit_form(Command::SetFolder(path)))
            }) else {
                return;
            };
            let result = reply.await;
            let _ = this.update(cx, |view, cx| {
                view.folder_task = FolderTask::Idle;
                if let Err(error) = result {
                    view.folder_error =
                        Some(format!("Could not change the download folder. {error}"));
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn settings(&self, theme: Theme, cx: &mut Context<Self>) -> Div {
        let session = self.session.read(cx);
        let folder = session.state.folder.display().to_string();
        let automatic = session.automatic;
        let notifications = session.notifications;
        let (choose_label, choose_description) = match self.folder_task {
            FolderTask::Idle => ("Choose…", "Choose default download folder"),
            FolderTask::Choosing => ("Choosing…", "Choosing a download folder"),
            FolderTask::Saving => ("Saving…", "Saving the default download folder"),
        };
        let folder_controls = div()
            .px_2()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child("Default download folder")
                    .child(
                        div()
                            .id("default-folder")
                            .role(Role::Label)
                            .aria_label(SharedString::from(folder.clone()))
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis_middle()
                            .text_size(px(13.))
                            .text_color(rgb(theme.muted))
                            .child(folder),
                    ),
            )
            .child(
                outlined(
                    control(
                        Action::ChooseFolder,
                        choose_description,
                        Role::Button,
                        theme,
                        cx,
                    ),
                    theme,
                )
                .when(
                    self.folder_task != FolderTask::Idle || session.locked(),
                    |v| v.text_color(rgb(theme.muted)).cursor_default(),
                )
                .child(choose_label),
            );
        let notification_control = setting_switch(
            Action::ToggleNotifications,
            "Download notifications",
            "Show results when the queue and Library are out of focus.",
            notifications,
            theme,
            cx,
        );
        let update_control = setting_switch(
            Action::ToggleUpdates,
            "Check for updates automatically",
            "Applies to Brook and installed media tools.",
            automatic,
            theme,
            cx,
        );
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                section("Downloads", theme)
                    .child(folder_controls)
                    .when_some(self.folder_error.as_ref(), |v, error| {
                        v.child(error_message("folder-error", error, theme))
                    })
                    .child(notification_control)
                    .when_some(self.notifications_error.as_ref(), |v, error| {
                        v.child(error_message("notifications-error", error, theme))
                    }),
            )
            .child(
                section("Updates", theme)
                    .child(update_control)
                    .child(
                        div().px_2().flex().child(
                            outlined(
                                control(
                                    Action::CheckUpdates,
                                    "Check for updates now",
                                    Role::Button,
                                    theme,
                                    cx,
                                ),
                                theme,
                            )
                            .child("Check for updates now"),
                        ),
                    )
                    .when_some(self.updates_error.as_ref(), |v, error| {
                        v.child(error_message("updates-error", error, theme))
                    }),
            )
    }

    fn about(theme: Theme, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .items_center()
            .text_center()
            .gap_2()
            .pt_2()
            .child(
                div()
                    .size(px(56.))
                    .rounded_xl()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(rgb(theme.blue))
                    .child(icon("download", 32., 0xffffff)),
            )
            .child(
                div()
                    .text_size(px(24.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Brook"),
            )
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(rgb(theme.muted))
                    .child(concat!("Version ", env!("CARGO_PKG_VERSION"))),
            )
            .child(div().mt_1().child("Download files, video and audio."))
            .child(
                control(Action::Repository, "Brook on GitHub", Role::Link, theme, cx)
                    .px_2()
                    .text_color(rgb(theme.accent))
                    .underline()
                    .child("Brook on GitHub"),
            )
    }
}

fn section(label: &'static str, theme: Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .rounded_lg()
        .bg(rgb(theme.surface))
        .border_1()
        .border_color(rgb(theme.line))
        .p_3()
        .child(
            div()
                .id(label)
                .role(Role::Heading)
                .aria_label(label)
                .font_weight(FontWeight::SEMIBOLD)
                .child(label),
        )
}

fn error_message(id: &'static str, message: &str, theme: Theme) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Alert)
        .aria_label(SharedString::from(message.to_owned()))
        .text_size(px(13.))
        .text_color(rgb(theme.danger))
        .child(message.to_owned())
}

fn control(
    action: Action,
    label: &'static str,
    role: Role,
    theme: Theme,
    cx: &Context<PreferencesView>,
) -> Stateful<Div> {
    div()
        .id(SharedString::from(format!("{action:?}")))
        .role(role)
        .aria_label(label)
        .focusable()
        .tab_stop(true)
        .cursor_pointer()
        .flex_none()
        .flex()
        .items_center()
        .min_h(px(32.))
        .rounded_md()
        .border_2()
        .border_color(transparent_black())
        .focus_visible(|v| v.border_color(rgb(theme.accent)))
        .hover(move |v| v.bg(rgb(theme.hover)))
        .on_click(cx.listener(move |view, _, _, cx| view.act(action, cx)))
}

fn setting_switch(
    action: Action,
    label: &'static str,
    description: &'static str,
    enabled: bool,
    theme: Theme,
    cx: &Context<PreferencesView>,
) -> Stateful<Div> {
    let toggle = div()
        .flex_none()
        .flex()
        .items_center()
        .w(px(36.))
        .h(px(20.))
        .px(px(3.))
        .rounded_full()
        .justify_start()
        .border_1()
        .border_color(rgb(theme.muted))
        .when(enabled, |toggle| {
            toggle
                .justify_end()
                .border_color(rgb(theme.blue))
                .bg(rgb(theme.blue))
        })
        .child(div().size(px(12.)).rounded_full().bg(rgb(if enabled {
            0xffffff
        } else {
            theme.muted
        })));
    control(action, label, Role::Switch, theme, cx)
        .aria_description(description)
        .aria_toggled(if enabled {
            Toggled::True
        } else {
            Toggled::False
        })
        .w_full()
        .justify_between()
        .gap_3()
        .px_2()
        .py_1()
        .child(
            div()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(label)
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(rgb(theme.muted))
                        .child(description),
                ),
        )
        .child(toggle)
}

fn outlined(control: Stateful<Div>, theme: Theme) -> Stateful<Div> {
    control
        .px_2()
        .text_size(px(13.))
        .bg(rgb(theme.face))
        .border_color(rgb(theme.line))
}

impl Render for PreferencesView {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::new(w);
        let (background, content) = match self.kind {
            PreferencesWindow::Settings => (theme.face, self.settings(theme, cx)),
            PreferencesWindow::About => (theme.surface, Self::about(theme, cx)),
        };
        div()
            .id("preferences")
            .track_focus(&self.focus)
            .size_full()
            .overflow_y_scroll()
            .bg(rgb(background))
            .text_color(rgb(theme.text))
            .text_size(px(14.))
            .p_4()
            .on_action(cx.listener(|_, _: &Close, w, _| w.remove_window()))
            .on_key_down(cx.listener(|_, event: &KeyDownEvent, w, cx| {
                match event.keystroke.key.as_str() {
                    "escape" => w.remove_window(),
                    "tab" if event.keystroke.modifiers.shift => w.focus_prev(cx),
                    "tab" => w.focus_next(cx),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(content)
    }
}
