#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]
mod desktop;
mod ui;

use brook::DownloadManager;
use gpui::prelude::*;
use gpui::*;

actions!(
    brook,
    [
        Quit,
        NewDownload,
        Close,
        Search,
        ShowDownloads,
        OpenSettings,
        About,
        CheckUpdates
    ]
);

fn main() {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--version")) {
        println!("Brook {}", env!("CARGO_PKG_VERSION"));
        return;
    }

    let app = gpui_platform::application().with_assets(desktop::Icons);
    #[cfg(target_os = "macos")]
    let app = app.with_windowing(WindowingRequest::Headless);
    app.on_reopen(ui::reopen);
    app.with_quit_mode(QuitMode::Explicit).run(|cx| {
        cx.set_app_identity("org.shpaker.brook", "Brook");
        ui::bind(cx);

        cx.bind_keys([
            KeyBinding::new(
                if cfg!(target_os = "macos") {
                    "cmd-,"
                } else {
                    "ctrl-,"
                },
                OpenSettings,
                None,
            ),
            KeyBinding::new(
                if cfg!(target_os = "macos") {
                    "cmd-n"
                } else {
                    "ctrl-n"
                },
                NewDownload,
                None,
            ),
            KeyBinding::new(
                if cfg!(target_os = "macos") {
                    "cmd-f"
                } else {
                    "ctrl-f"
                },
                Search,
                None,
            ),
            KeyBinding::new(
                if cfg!(target_os = "macos") {
                    "cmd-j"
                } else {
                    "ctrl-j"
                },
                ShowDownloads,
                None,
            ),
            KeyBinding::new(
                if cfg!(target_os = "macos") {
                    "cmd-w"
                } else {
                    "ctrl-w"
                },
                Close,
                None,
            ),
            KeyBinding::new(
                if cfg!(target_os = "macos") {
                    "cmd-q"
                } else {
                    "ctrl-q"
                },
                Quit,
                None,
            ),
        ]);
        cx.set_menus([Menu::new("Brook").items([
            MenuItem::action("About Brook", About),
            MenuItem::separator(),
            MenuItem::action("Settings…", OpenSettings),
            MenuItem::action("Check for Updates…", CheckUpdates),
            MenuItem::separator(),
            MenuItem::action("New Download", NewDownload),
            MenuItem::action("Show All Downloads", ShowDownloads),
            MenuItem::action("Search Downloads", Search),
            MenuItem::separator(),
            MenuItem::action("Close Window", Close),
            MenuItem::action("Quit Brook", Quit),
        ])]);
        match DownloadManager::open() {
            Ok(engine) => ui::start(engine, cx),
            Err(error) => {
                eprintln!("{error:#}");
                cx.set_activation_policy(ActivationPolicy::Regular);
                cx.set_quit_mode(QuitMode::LastWindowClosed);
                cx.open_window(ui::regular_options(None, cx), move |window, cx| {
                    window.set_window_title("Brook");
                    cx.new(|_| StartupError(error.to_string()))
                })
                .detach_and_log_err(cx);
                cx.activate(true);
            }
        }
    })
}

struct StartupError(String);
impl Render for StartupError {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_4()
            .justify_center()
            .items_center()
            .p_6()
            .bg(white())
            .text_color(black())
            .child(self.0.clone())
            .child(
                div()
                    .id("close")
                    .p_2()
                    .rounded_md()
                    .bg(rgb(0x086cde))
                    .text_color(white())
                    .cursor_pointer()
                    .child("Close")
                    .on_click(|_, _, cx| cx.quit()),
            )
    }
}
