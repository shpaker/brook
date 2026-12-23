#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]
mod desktop;
mod ui;

use brook::DownloadManager;
use gpui::prelude::*;
use gpui::*;

actions!(brook, [Quit, NewDownload, Close, Search, CheckUpdates]);

fn main() {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--version")) {
        println!("Brook {}", env!("CARGO_PKG_VERSION"));
        return;
    }

    let app = gpui_platform::application().with_assets(desktop::Icons);
    app.on_reopen(|cx| {
        if let Some(handle) = cx.windows().first().cloned() {
            let _ = handle.update(cx, |_, window, cx| {
                window.activate_window();
                cx.activate(true)
            });
        }
    });
    app.run(|cx| {
        ui::bind(cx);

        cx.bind_keys([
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
            MenuItem::action("New Download", NewDownload),
            MenuItem::action("Search Downloads", Search),
            MenuItem::action("Check for Updates…", CheckUpdates),
            MenuItem::separator(),
            MenuItem::action("Close Window", Close),
            MenuItem::action("Quit Brook", Quit),
        ])]);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit()
            }
        })
        .detach();
        let engine = DownloadManager::open();
        let (w, h) = engine
            .as_ref()
            .ok()
            .and_then(|m| m.updates.borrow().window)
            .unwrap_or((510, 500));
        let mut initial = size(px(w.max(380) as f32), px(h.max(370) as f32));
        if let Some(display) = cx.primary_display() {
            let b = display.visible_bounds().size;
            initial.width = initial.width.min(b.width);
            initial.height = initial.height.min(b.height - px(36.));
        }
        let bounds = Bounds::centered(None, initial, cx);
        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(380.), px(370.))),
            app_id: Some("brook".into()),
            ..Default::default()
        };
        match engine {
            Ok(engine) => cx
                .open_window(opts, move |window, cx| {
                    window.set_window_title("Brook");
                    cx.new(|cx| ui::Brook::new(engine, window, cx))
                })
                .detach_and_log_err(cx),
            Err(error) => {
                eprintln!("{error:#}");
                cx.open_window(opts, move |window, cx| {
                    window.set_window_title("Brook");
                    cx.new(|_| StartupError(error.to_string()))
                })
                .detach_and_log_err(cx)
            }
        }
        cx.activate(true);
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
