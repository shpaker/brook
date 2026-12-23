use chrono::{
    DateTime,
    Local,
};

use super::*;
use crate::{
    Close,
    NewDownload,
    Quit,
    Search,
};

#[derive(Clone, Copy)]
struct Theme {
    surface: u32,
    face: u32,
    text: u32,
    muted: u32,
    line: u32,
    hover: u32,
    selected: u32,
    accent: u32,
    blue: u32,
    danger: u32,
}
impl Theme {
    fn new(w: &Window) -> Self {
        if matches!(
            w.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        ) {
            Self {
                surface: 0x242427,
                face: 0x2c2c30,
                text: 0xf7f7fb,
                muted: 0xb6b8c2,
                line: 0x404048,
                hover: 0x393941,
                selected: 0x253d59,
                accent: 0x70b6ff,
                blue: 0x126ed5,
                danger: 0xff8681,
            }
        } else {
            Self {
                surface: 0xffffff,
                face: 0xf8f9fb,
                text: 0x202125,
                muted: 0x636672,
                line: 0xe4e6eb,
                hover: 0xf0f2f6,
                selected: 0xe9f3ff,
                accent: 0x086cde,
                blue: 0x096ce5,
                danger: 0xc23836,
            }
        }
    }
}

fn bytes(n: u64) -> String {
    let mut v = n as f64;
    let mut units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"].into_iter();
    let mut unit = units.next().unwrap();
    for u in units {
        if v < 1024. {
            break;
        }
        v /= 1024.;
        unit = u;
    }
    if v >= 100. || v.fract() < 0.05 {
        format!("{v:.0} {unit}")
    } else {
        format!("{v:.1} {unit}")
    }
}
fn time(sec: u64) -> String {
    match sec {
        0..60 => format!("{sec}s"),
        60..3600 => format!("{}m {}s", sec / 60, sec % 60),
        _ => format!("{}h {}m", sec / 3600, (sec / 60) % 60),
    }
}
fn date(ts: u64, full: bool) -> String {
    DateTime::from_timestamp(ts as i64, 0)
        .map(|d| {
            d.with_timezone(&Local)
                .format(if full { "%b %e, %Y · %H:%M" } else { "%b %e" })
                .to_string()
        })
        .unwrap_or_default()
}
fn verifying(d: &Download) -> bool {
    d.status == Status::Downloading && d.parts > 0 && d.saved == d.parts
}

fn label(d: &Download) -> &'static str {
    if d.missing {
        return "File not found";
    }
    if d.inaccessible {
        return "File unavailable";
    }
    match d.status {
        Status::Queued => "Queued",
        Status::Downloading if verifying(d) => "Verifying",
        Status::Downloading => "Downloading",
        Status::Waiting if d.retry_after.is_some() => "Rate limited",
        Status::Waiting => "Waiting to retry",
        Status::Pausing => "Pausing…",
        Status::Paused => "Paused",
        Status::Interrupted => "Interrupted",
        Status::Completed => "Completed",
        Status::Failed => "Failed",
        Status::Canceled => "Canceled",
    }
}
fn primary(d: &Download) -> (&'static str, &'static str) {
    match d.status {
        Status::Canceled | Status::Completed if d.missing || d.status == Status::Canceled => {
            ("rotate-ccw", "Download again")
        }
        Status::Completed => ("folder-open", "Show in folder"),
        Status::Paused | Status::Interrupted => ("play", "Resume"),
        Status::Failed => ("rotate-ccw", "Retry"),
        Status::Pausing => ("pause", "Pausing…"),
        _ => ("pause", "Pause"),
    }
}
fn percent(d: &Download) -> Option<f32> {
    d.total
        .filter(|&n| n > 0)
        .map(|n| (d.bytes as f32 / n as f32).min(1.))
}
fn wrappable(value: &str) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    value.graphemes(true).collect::<Vec<_>>().join("\u{200b}")
}
fn meta(d: &Download) -> String {
    let size = d.total.map(bytes).unwrap_or_else(|| "Unknown size".into());
    if verifying(d) {
        return format!("{size}  ·  Checking saved chunks");
    }
    let mut fields = Vec::new();
    if d.status.queued() && d.status != Status::Queued {
        if let Some(seconds) = d.retry_after {
            fields.push(format!(
                "Retry in {}:{:02}:{:02}",
                seconds / 3600,
                seconds / 60 % 60,
                seconds % 60
            ));
        } else if d.status == Status::Downloading && d.speed > 0 {
            if let Some(total) = d.total {
                fields.push(format!(
                    "{} left",
                    time(total.saturating_sub(d.bytes).div_ceil(d.speed))
                ));
            }
        } else if let Some(reason) = &d.error {
            fields.push(reason.clone())
        } else if d.status == Status::Paused && d.needs_restart {
            fields.push("Restart required".into())
        } else if d.status == Status::Paused && d.parallel() && d.saved == 0 {
            fields.push("No complete chunks yet".into())
        } else if d.status != Status::Downloading
            && let Some(p) = percent(d)
        {
            fields.push(format!("{:.0}%", p * 100.))
        }
        fields.push(format!("{} of {size}", bytes(d.bytes)));
        if d.speed > 0 && d.status == Status::Downloading {
            fields.push(format!("{}/s", bytes(d.speed)))
        }
    } else {
        if d.status != Status::Completed || d.missing || d.inaccessible {
            fields.push(label(d).into())
        }
        if d.status == Status::Failed {
            if let Some(e) = &d.error {
                fields.push(e.clone())
            }
            if d.bytes > 0 {
                fields.push(format!("{} saved", bytes(d.bytes)))
            }
        } else {
            if d.status != Status::Canceled {
                fields.push(size)
            }
            fields.push(d.domain.clone());
            fields.push(date(d.finished.unwrap_or(d.created), false));
        }
    }
    fields.join("  ·  ")
}

fn icon(name: &'static str, size: f32, color: u32) -> impl IntoElement {
    svg()
        .path(name)
        .size(px(size))
        .flex_none()
        .text_color(rgb(color))
}
struct Tip(String);
impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .rounded_md()
            .px_2()
            .py_1()
            .bg(rgb(0x282933))
            .text_color(white())
            .text_size(px(12.))
            .max_w(px(360.))
            .child(self.0.clone())
    }
}
fn button(action: Act, title: &'static str, t: Theme, cx: &mut Context<Brook>) -> Stateful<Div> {
    div()
        .id(SharedString::from(format!("{action:?}")))
        .role(Role::Button)
        .aria_label(title)
        .cursor_pointer()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .h(px(32.))
        .gap_2()
        .text_size(px(13.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(t.text))
        .focusable()
        .tab_stop(true)
        .focus_visible(|s| s.border_2().border_color(rgb(t.accent)))
        .hover(move |s| s.bg(rgb(t.hover)).text_color(rgb(t.text)))
        .on_click(cx.listener(move |s, e: &ClickEvent, w, cx| {
            cx.stop_propagation();
            s.act(action, e.position().y.into(), w, cx)
        }))
        .on_key_down(cx.listener(move |s, e: &KeyDownEvent, w, cx| {
            if matches!(e.keystroke.key.as_str(), "enter" | "space") {
                cx.stop_propagation();
                s.act(action, 80., w, cx)
            }
        }))
}
fn tool(
    action: Act,
    name: &'static str,
    title: &'static str,
    t: Theme,
    cx: &mut Context<Brook>,
) -> Stateful<Div> {
    button(action, title, t, cx)
        .w(px(32.))
        .child(icon(name, 18., t.text))
        .tooltip(move |_, cx| cx.new(|_| Tip(title.into())).into())
}
fn text_button(
    action: Act,
    title: &'static str,
    t: Theme,
    cx: &mut Context<Brook>,
) -> Stateful<Div> {
    button(action, title, t, cx)
        .px_3()
        .bg(rgb(t.face))
        .border_1()
        .border_color(rgb(t.line))
        .child(title)
}
fn blue(action: Act, title: &'static str, t: Theme, cx: &mut Context<Brook>) -> Stateful<Div> {
    button(action, title, t, cx)
        .px_3()
        .bg(rgb(t.blue))
        .text_color(white())
        .child(title)
}
fn bar(f: f32, t: Theme, active: bool) -> Div {
    div()
        .h(px(5.))
        .rounded_full()
        .overflow_hidden()
        .bg(rgb(t.line))
        .child(
            div()
                .h_full()
                .rounded_full()
                .bg(rgb(if active { t.accent } else { t.muted }))
                .w(relative(f)),
        )
}
fn group(title: &'static str, count: usize, t: Theme) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .h(px(32.))
        .px_3()
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(t.muted))
        .child(title)
        .child(
            div()
                .rounded_full()
                .px(px(6.))
                .bg(rgb(t.hover))
                .text_size(px(11.))
                .child(count.to_string()),
        )
}

impl Brook {
    fn row(&self, d: &Download, t: Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let id = d.id;
        let (glyph, tint) = desktop::icon(&d.path());
        let (action, hint) = primary(d);
        let busy = d.status.queued();
        let name = d.name.clone();
        let percent = percent(d);
        let status = if d.status == Status::Downloading
            && !verifying(d)
            && let Some(p) = percent
        {
            format!("{:.0}%", p * 100.)
        } else {
            label(d).to_owned()
        };
        let warning = d.missing || d.inaccessible || d.status == Status::Failed;
        let selected = self.selected == Some(id);
        let filename = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis_middle()
                    .font_weight(FontWeight::MEDIUM)
                    .text_size(px(14.))
                    .child(name.clone()),
            )
            .when(busy, |v| {
                v.child(
                    div()
                        .flex_none()
                        .text_size(px(12.))
                        .text_color(rgb(if d.status == Status::Downloading {
                            t.accent
                        } else {
                            t.muted
                        }))
                        .child(status),
                )
            });
        let contents = div()
            .min_w_0()
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(5.))
            .child(filename)
            .when_some(percent.filter(|_| busy), |v, p| {
                v.child(bar(p, t, d.status == Status::Downloading))
            })
            .child(
                div()
                    .text_size(px(12.))
                    .truncate()
                    .text_color(rgb(if warning { t.danger } else { t.muted }))
                    .child(meta(d)),
            );
        let mut row = div()
            .id(SharedString::from(id.to_string()))
            .flex()
            .items_center()
            .rounded_lg()
            .px_2()
            .py(px(9.))
            .gap_1()
            .when(selected, |s| s.bg(rgb(t.selected)))
            .hover(move |s| s.bg(rgb(if selected { t.selected } else { t.hover })))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |s, e: &MouseDownEvent, w, cx| {
                    s.act(Act::Menu(id), e.position.y.into(), w, cx)
                }),
            )
            .child(
                div()
                    .id("file")
                    .role(Role::Button)
                    .aria_label(SharedString::from(name.clone()))
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .gap_3()
                    .cursor_pointer()
                    .items_center()
                    .px_1()
                    .child(
                        div()
                            .size(px(34.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon(glyph, 28., tint)),
                    )
                    .child(contents)
                    .tooltip(move |_, cx| cx.new(|_| Tip(name.clone())).into())
                    .on_click(cx.listener(move |s, _, w, cx| s.act(Act::Row(id), 0., w, cx))),
            );
        if d.status != Status::Pausing {
            row = row.child(tool(Act::Main(id), action, hint, t, cx))
        }
        row.child(tool(Act::Menu(id), "ellipsis", "More actions", t, cx))
    }
    fn content(&self, t: Theme, cx: &mut Context<Self>) -> Div {
        let mut header = div()
            .id("header")
            .flex()
            .items_center()
            .gap_3()
            .h(px(49.))
            .flex_none()
            .px(px(16.))
            .border_b_1()
            .border_color(rgb(t.line))
            .bg(rgb(t.face));
        if self.history {
            header = header.child(tool(Act::Back, "arrow-left", "Back", t, cx));
        } else {
            header = header.child(
                div()
                    .size(px(26.))
                    .rounded(px(7.))
                    .bg(rgb(t.blue))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon("download", 18., 0xffffff)),
            );
        }
        header = header
            .child(
                div()
                    .flex_1()
                    .text_size(px(16.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(if self.history { "History" } else { "Brook" }),
            )
            .child(if matches!(self.update, Update::Ready(_)) {
                blue(Act::Updates, "Update", t, cx)
            } else {
                tool(Act::Updates, "info", "Brook updates", t, cx)
            })
            .child(tool(Act::Add, "plus", "New download", t, cx));
        let mut base = div().size_full().flex().flex_col().child(header);
        if self.history {
            base = base.child(div().flex_none().px_4().pt_3().child(self.query.clone()));
        }
        let mut entries = Vec::new();
        if self.history {
            for d in self.rows(cx) {
                entries.push(self.row(d, t, cx).into_any_element())
            }
        } else {
            let queue: Vec<_> = self.state.downloads.queued().collect();
            for (name, items) in [("Queue", queue), ("Recent", self.state.recent())] {
                if !items.is_empty() {
                    entries.push(group(name, items.len(), t).into_any_element());
                    for d in items {
                        entries.push(self.row(d, t, cx).into_any_element())
                    }
                }
            }
        }
        if entries.is_empty() {
            let no_match = self.history && !self.query.read(cx).content.is_empty();
            base = base.child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .child(
                        div()
                            .size(px(54.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .bg(rgb(t.selected))
                            .child(icon(
                                if no_match { "search" } else { "download" },
                                27.,
                                t.accent,
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(16.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(if no_match {
                                "No matching downloads"
                            } else {
                                "No downloads yet"
                            }),
                    )
                    .child(if no_match {
                        text_button(Act::Clear, "Clear search", t, cx)
                    } else {
                        blue(Act::Add, "New download", t, cx)
                    }),
            );
        } else {
            base = base.child(
                div()
                    .id(if self.history { "history" } else { "queue" })
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(if self.history { &self.all } else { &self.list })
                    .p_2()
                    .children(entries),
            );
        }
        if !self.history {
            base = base.child(
                div()
                    .flex_none()
                    .border_t_1()
                    .border_color(rgb(t.line))
                    .bg(rgb(t.face))
                    .child(
                        button(Act::History, "Show all downloads", t, cx)
                            .w_full()
                            .h(px(42.))
                            .text_color(rgb(t.accent))
                            .child("Show all downloads"),
                    ),
            );
        }
        base
    }
    fn menu(
        &self,
        d: &Download,
        y: f32,
        w: &Window,
        t: Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let id = d.id;
        let cancel = d.status.queued();
        let top = (y + 15.)
            .min(f32::from(w.viewport_size().height) - 150.)
            .max(5.);
        let mut menu = div()
            .id("options")
            .track_focus(&self.modal)
            .tab_group()
            .absolute()
            .top(px(top))
            .right(px(14.))
            .w(px(220.))
            .rounded_lg()
            .shadow_lg()
            .occlude()
            .border_1()
            .border_color(rgb(t.line))
            .bg(rgb(t.surface))
            .p_1()
            .child(
                div()
                    .text_size(px(12.))
                    .truncate()
                    .px_2()
                    .py_1()
                    .text_color(rgb(t.muted))
                    .child(d.name.clone()),
            );
        for (act, title, glyph) in [
            (Act::Details(id), "Download details", "info"),
            (Act::Copy(id), "Copy download link", "copy"),
            (
                Act::Delete(id),
                if cancel {
                    "Cancel download"
                } else {
                    "Remove from history"
                },
                if cancel { "x" } else { "trash-2" },
            ),
        ] {
            let color = if act == Act::Delete(id) {
                t.danger
            } else {
                t.text
            };
            menu = menu.child(
                button(act, title, t, cx)
                    .w_full()
                    .justify_start()
                    .pl_2()
                    .text_color(rgb(color))
                    .child(icon(glyph, 15., color))
                    .child(title),
            );
        }
        menu.on_mouse_down_out(cx.listener(|s, _, w, cx| s.dismiss(w, cx)))
    }
    fn dialog(&self, sheet: Sheet, t: Theme, w: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(if matches!(sheet, Sheet::Details(_)) {
                7.
            } else {
                12.
            }))
            .text_size(px(13.))
            .text_color(rgb(t.muted));
        let mut actions = div()
            .flex()
            .flex_wrap()
            .justify_end()
            .items_center()
            .gap_2();
        let title = match sheet {
            Sheet::Add => {
                body = body
                    .child("URL")
                    .child(self.url.clone())
                    .child("Folder")
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().min_w_0().child(self.folder.clone()))
                            .child(text_button(Act::Browse, "Browse…", t, cx)),
                    )
                    .child(
                        div().flex().justify_start().child(
                            button(Act::SetDefault, "Set as default", t, cx)
                                .px_2()
                                .text_color(rgb(t.accent))
                                .child("Set as default"),
                        ),
                    );
                actions = actions
                    .child(text_button(Act::Dismiss, "Cancel", t, cx))
                    .child(blue(Act::Submit, "Download", t, cx));
                "New download"
            }
            Sheet::Details(id) => {
                if let Some(d) = self.state.get(id) {
                    body = body
                        .child(
                            div()
                                .text_color(rgb(t.text))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(wrappable(&d.name)),
                        )
                        .child(format!("{}  ·  {}", label(d), meta(d)));
                    if let Some(percent) = percent(d) {
                        body = body.child(bar(percent, t, d.status == Status::Downloading))
                    }
                    let mut fields = vec![
                        ("Added", date(d.created, true)),
                        (
                            "Mode",
                            if d.parallel() {
                                "Parallel".into()
                            } else {
                                "Single stream".into()
                            },
                        ),
                    ];
                    if d.parallel() {
                        fields.push(("Active requests", d.active.to_string()));
                        fields.push(("Chunks saved", format!("{} of {}", d.saved, d.parts)));
                    }
                    if d.status.queued() || d.status == Status::Failed {
                        fields.push((
                            "Resume",
                            if d.parallel() && !d.needs_restart {
                                "Available".into()
                            } else if d.status == Status::Queued || d.retry_after.is_some() {
                                "Checking…".into()
                            } else {
                                "Restart required".into()
                            },
                        ));
                    }
                    fields.push((
                        "Duration",
                        if d.elapsed_ms > 0 {
                            time(d.elapsed_ms.div_ceil(1000))
                        } else {
                            "—".into()
                        },
                    ));
                    fields.push((
                        "Avg. speed",
                        if d.elapsed_ms > 0 {
                            format!(
                                "{}/s",
                                bytes((d.bytes as f64 * 1000. / d.elapsed_ms as f64) as u64)
                            )
                        } else {
                            "—".into()
                        },
                    ));
                    fields.push(("Attempts", d.attempts.map_or("—".into(), |n| n.to_string())));
                    let mut stats = div().flex().flex_col().gap(px(2.));
                    for (key, value) in fields {
                        stats = stats.child(
                            div()
                                .flex()
                                .child(div().flex_1().child(key))
                                .child(div().text_color(rgb(t.text)).child(value)),
                        );
                    }
                    body = body.child(stats);
                    for (action, title, value) in [
                        (Act::Copy(id), "Copy download link", d.url.clone()),
                        (
                            Act::CopyPath(id),
                            "Copy path",
                            d.path().display().to_string(),
                        ),
                    ] {
                        body = body.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(12.))
                                        .child(wrappable(&value)),
                                )
                                .child(tool(action, "copy", title, t, cx)),
                        );
                    }
                    actions = actions.child(text_button(Act::Dismiss, "Close", t, cx));
                    let (_, title) = primary(d);
                    if d.status != Status::Pausing {
                        actions = actions.child(blue(Act::Main(id), title, t, cx))
                    }
                }
                "Download details"
            }
            Sheet::Confirm(id, dec) => {
                let (title, keep, confirm, description) = match dec {
                    Decision::Pause => (
                        "Pause download?",
                        "Keep downloading",
                        "Pause",
                        "This source cannot resume. Continuing later requires starting over.",
                    ),
                    Decision::Restart => (
                        "Restart download?",
                        "Keep progress",
                        "Restart download",
                        "Brook cannot safely resume this file. Restarting will discard the previous progress.",
                    ),
                    Decision::Cancel => (
                        "Cancel download?",
                        "Keep download",
                        "Cancel download",
                        "Brook will discard the partially downloaded data.",
                    ),
                    Decision::Remove => (
                        "Remove from history?",
                        "Keep progress",
                        "Remove and discard",
                        "Brook will remove the record and discard the partially downloaded data.",
                    ),
                };
                if let Some(d) = self.state.get(id) {
                    body = body.child(format!("{} · {}", d.name, bytes(d.bytes)))
                }
                body = body.child(description);
                actions = actions
                    .child(text_button(Act::Dismiss, keep, t, cx))
                    .child(blue(Act::Confirm(id, dec), confirm, t, cx).bg(rgb(t.danger)));
                title
            }
            Sheet::Updates => {
                body = body.child(format!("Installed version {}", env!("CARGO_PKG_VERSION")));
                if let Update::Ready(package) = &self.update {
                    body = body.child(format!(
                        "Brook {} is ready to install. Open Brook again after it quits.",
                        package.version
                    ));
                    let busy = self.state.busy();
                    if busy {
                        body=body.child("Pausing saves completed chunks. Single-stream downloads may have to start over.");
                    }
                    if !self.exiting {
                        actions = actions
                            .child(text_button(Act::Dismiss, "Later", t, cx))
                            .child(blue(
                                Act::Install,
                                if busy {
                                    "Pause all and update"
                                } else {
                                    "Update and quit"
                                },
                                t,
                                cx,
                            ));
                    }
                } else {
                    match &self.update {
                        Update::Idle => {}
                        Update::Checking => body = body.child("Checking and downloading updates…"),
                        Update::Current => body = body.child("Brook is up to date."),
                        Update::Error(message) => {
                            body = body.child(wrappable(message)).child(
                                div().flex().child(text_button(
                                    Act::Releases,
                                    "Open releases",
                                    t,
                                    cx,
                                )),
                            );
                        }
                        Update::Installing => body = body.child("Installing update…"),
                        Update::Ready(_) => unreachable!(),
                    }
                    if !self.exiting {
                        actions = actions.child(text_button(Act::Dismiss, "Close", t, cx));
                        if !matches!(self.update, Update::Checking) {
                            actions =
                                actions.child(blue(Act::CheckUpdates, "Check for Updates", t, cx));
                        }
                    }
                }
                if !self.exiting && !cfg!(debug_assertions) {
                    body = body.child(div().flex().child(text_button(
                        Act::ToggleUpdates,
                        if self.automatic {
                            "Disable automatic updates"
                        } else {
                            "Enable automatic updates"
                        },
                        t,
                        cx,
                    )));
                }
                if self.install_on_exit {
                    "Saving progress…"
                } else {
                    "Brook updates"
                }
            }
            Sheet::Quit(explicit) => {
                let count = self
                    .state
                    .downloads
                    .iter()
                    .filter(|d| d.status.busy() && !d.parallel())
                    .count();
                let unsaved = self.state.unsaved();
                body = body.child(if unsaved {
                    "Could not save progress. Check available disk space and folder permissions, then try again."
                } else {
                    "Pausing saves completed chunks and stops all downloads."
                });
                if count > 0 {
                    body = body.child(format!("Downloads that may need to start over: {count}"))
                }
                actions = actions.child(text_button(Act::Dismiss, "Cancel", t, cx));
                if !explicit && !unsaved {
                    actions = actions.child(text_button(Act::Minimize, "Keep downloading", t, cx))
                }
                actions = actions.child(blue(
                    Act::Exit,
                    if unsaved {
                        "Retry"
                    } else {
                        "Pause all and quit"
                    },
                    t,
                    cx,
                ));
                if self.exiting {
                    "Saving progress…"
                } else if unsaved {
                    "Progress not saved"
                } else {
                    "Downloads in progress"
                }
            }
            Sheet::Menu(..) => unreachable!(),
        };
        let available = f32::from(w.viewport_size().width) - 26.;
        div()
            .id("sheet")
            .track_focus(&self.modal)
            .tab_group()
            .occlude()
            .bg(rgb(t.surface))
            .rounded_xl()
            .shadow_lg()
            .border_1()
            .border_color(rgb(t.line))
            .flex()
            .flex_col()
            .w(px(available.min(466.)))
            .max_h(w.viewport_size().height - px(24.))
            .p_4()
            .gap_4()
            .child(
                div()
                    .flex_none()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(17.))
                    .child(title),
            )
            .child(
                div()
                    .id("dialog-body")
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(body),
            )
            .child(actions.flex_none())
    }
}

impl Render for Brook {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::new(w);
        let mut root = div()
            .id("brook")
            .size_full()
            .relative()
            .track_focus(&self.focus)
            .bg(rgb(t.surface))
            .text_color(rgb(t.text))
            .text_size(px(14.))
            .on_key_down(cx.listener(Self::key))
            .on_action(cx.listener(|s, _: &crate::CheckUpdates, w, cx| {
                s.act(Act::Updates, 0., w, cx);
                s.act(Act::CheckUpdates, 0., w, cx);
            }))
            .on_action(cx.listener(|s, _: &NewDownload, w, cx| s.act(Act::Add, 0., w, cx)))
            .on_action(cx.listener(|s, _: &Search, w, cx| s.act(Act::History, 0., w, cx)))
            .on_action(cx.listener(|s, _: &Close, w, cx| {
                if s.close(false, w, cx) {
                    w.remove_window()
                }
            }))
            .on_action(cx.listener(|s, _: &Quit, w, cx| {
                if s.close(true, w, cx) {
                    cx.quit()
                }
            }))
            .child(self.content(t, cx));
        if let Some(sheet) = self.sheet {
            let mut overlay = div()
                .id("overlay")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .occlude();
            if let Sheet::Menu(id, y) = sheet {
                if let Some(d) = self.state.get(id) {
                    overlay = overlay.child(self.menu(d, y, w, t, cx))
                }
            } else {
                overlay = overlay
                    .bg(rgba(0x14182659))
                    .child(self.dialog(sheet, t, w, cx))
            }
            root = root.child(overlay);
        }
        if let Some(msg) = self.message.clone() {
            root = root.child(
                div()
                    .absolute()
                    .bottom(px(13.))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .max_w(relative(0.94))
                            .rounded_lg()
                            .shadow_md()
                            .bg(rgb(0x252936))
                            .text_color(white())
                            .px_3()
                            .py_2()
                            .text_size(px(13.))
                            .child(msg),
                    ),
            );
        }
        root
    }
}
