mod library;

use session::MediaTask;

use super::presentation::*;
use super::*;
use crate::Close;

#[derive(Clone, Copy)]
pub(super) struct Theme {
    pub(super) surface: u32,
    pub(super) face: u32,
    pub(super) text: u32,
    pub(super) muted: u32,
    pub(super) line: u32,
    pub(super) hover: u32,
    pub(super) selected: u32,
    pub(super) accent: u32,
    pub(super) blue: u32,
    pub(super) danger: u32,
}
impl Theme {
    pub(super) fn new(w: &Window) -> Self {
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
                accent: 0x075fc3,
                blue: 0x096ce5,
                danger: 0xc23836,
            }
        }
    }
}

pub(super) fn icon(name: &'static str, size: f32, color: u32) -> impl IntoElement {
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
fn button(
    action: Act,
    title: impl Into<SharedString>,
    t: Theme,
    cx: &Context<DownloadsView>,
) -> Stateful<Div> {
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
}
fn tool(
    action: Act,
    name: &'static str,
    title: &'static str,
    t: Theme,
    cx: &mut Context<DownloadsView>,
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
    cx: &Context<DownloadsView>,
) -> Stateful<Div> {
    button(action, title, t, cx)
        .px_3()
        .bg(rgb(t.face))
        .border_1()
        .border_color(rgb(t.line))
        .child(title)
}
fn blue(action: Act, title: &'static str, t: Theme, cx: &Context<DownloadsView>) -> Stateful<Div> {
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

impl DownloadsView {
    fn picker(
        &self,
        picker: Picker,
        options: &media_form::Options,
        t: Theme,
        cx: &Context<Self>,
    ) -> Div {
        let (choice, variant) = options.picked();
        let (title, labels, selected): (&str, Vec<_>, usize) = match picker {
            Picker::Quality => (
                if options.audio { "Format" } else { "Quality" },
                options.choices().iter().map(|c| c.label.as_str()).collect(),
                choice,
            ),
            Picker::Variant => (
                if options.audio {
                    "Audio settings"
                } else {
                    "Video format"
                },
                options.choices()[choice]
                    .variants
                    .iter()
                    .map(|v| v.label.as_str())
                    .collect(),
                variant,
            ),
        };
        let expanded = options.picker == Some(picker);
        let current = labels.get(selected).copied().unwrap_or("Automatic");
        let mut field = div().flex().flex_col().gap_1().child(
            button(
                Act::MediaPicker(picker),
                format!("{title}, {current}"),
                t,
                cx,
            )
            .track_focus(match picker {
                Picker::Quality => &self.quality_action,
                Picker::Variant => &self.variant_action,
            })
            .aria_expanded(expanded)
            .w_full()
            .px_2()
            .justify_start()
            .border_1()
            .border_color(rgb(t.line))
            .child(div().text_color(rgb(t.muted)).child(title))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .truncate()
                    .text_right()
                    .child(current.to_owned()),
            )
            .child(if expanded { "▴" } else { "▾" }),
        );
        if expanded {
            let mut list = div()
                .id(match picker {
                    Picker::Quality => "media-quality",
                    Picker::Variant => "media-variant",
                })
                .role(Role::ListBox)
                .aria_label(title)
                .max_h(px(128.))
                .overflow_y_scroll()
                .rounded_md()
                .bg(rgb(t.face));
            for (index, label) in labels.into_iter().enumerate() {
                let active = index == selected;
                list = list.child(
                    button(Act::MediaPick(picker, index), label.to_owned(), t, cx)
                        .role(Role::ListBoxOption)
                        .aria_selected(active)
                        .w_full()
                        .justify_start()
                        .px_2()
                        .when(active, |b| b.bg(rgb(t.selected)).text_color(rgb(t.accent)))
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .truncate()
                                .child(label.to_owned()),
                        ),
                );
            }
            field = field.child(list);
        }
        field
    }

    fn media_options(&self, options: &media_form::Options, t: Theme, cx: &Context<Self>) -> Div {
        let info = &options.info;
        let mut preview = div().flex().items_center().gap_2();
        if let Some(thumbnail) = &options.thumbnail {
            preview = preview.child(
                div()
                    .flex_none()
                    .rounded_md()
                    .overflow_hidden()
                    .bg(rgb(t.face))
                    .child(
                        img(thumbnail.clone())
                            .w(px(media_form::PREVIEW_WIDTH as f32))
                            .h(px(media_form::PREVIEW_HEIGHT as f32))
                            .object_fit(ObjectFit::Fill),
                    ),
            );
        }
        preview = preview.child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .flex_1()
                .child(
                    div()
                        .overflow_hidden()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(t.text))
                        .child(info.title.clone()),
                )
                .when_some(info.duration, |column, seconds| column.child(time(seconds))),
        );

        let mut modes = div().flex().gap_1().rounded_md().bg(rgb(t.face)).p_1();
        for (audio, available, title) in [
            (false, !info.video.is_empty(), "Video"),
            (true, !info.audio.is_empty(), "Audio"),
        ] {
            if available {
                let selected = options.audio == audio;
                modes = modes.child(
                    button(Act::MediaMode(audio), title, t, cx)
                        .role(Role::RadioButton)
                        .aria_selected(selected)
                        .flex_1()
                        .h(px(28.))
                        .when(selected, |b| {
                            b.bg(rgb(t.selected)).text_color(rgb(t.accent))
                        })
                        .child(title),
                );
            }
        }
        let choices = options.choices();
        let (choice, variant) = options.picked();
        let mut body = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(preview)
            .child(modes)
            .child(self.picker(Picker::Quality, options, t, cx));
        if let Some(selected) = choices.get(choice) {
            body = body.child(
                button(Act::MediaAdvanced, "Advanced", t, cx)
                    .aria_expanded(options.advanced)
                    .justify_start()
                    .text_color(rgb(t.accent))
                    .child(if options.advanced { "▾" } else { "▸" })
                    .child("Advanced"),
            );
            if options.advanced {
                body = if selected.variants.len() > 1 {
                    body.child(self.picker(Picker::Variant, options, t, cx))
                } else if let Some(format) = selected.variants.get(variant) {
                    body.child(wrappable(&format.label))
                } else {
                    body
                };
            }
        }
        body
    }

    fn row(&self, d: &Download, t: Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let id = d.id;
        let (glyph, tint) = desktop::icon(&d.path());
        let (action, hint) = primary(d);
        let metadata = meta(d);
        let accessible_name = format!("{} · {}", d.name, description(d, &metadata));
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
                    .when(!self.history(), |s| s.font_weight(FontWeight::MEDIUM))
                    .text_size(px(if self.history() { 13. } else { 14. }))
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
            .gap(px(if self.history() { 2. } else { 5. }))
            .child(filename)
            .when_some(percent.filter(|_| busy), |v, p| {
                v.child(bar(p, t, d.status == Status::Downloading))
            })
            .child(
                div()
                    .text_size(px(12.))
                    .truncate()
                    .text_color(rgb(if warning { t.danger } else { t.muted }))
                    .child(metadata),
            );
        let mut row = div()
            .id(SharedString::from(id.to_string()))
            .flex()
            .items_center()
            .when(self.history(), |s| s.w_full().h(px(60.)).px_3())
            .when(!self.history(), |s| s.rounded_lg().px_2().py(px(9.)))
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
                    .aria_label(SharedString::from(accessible_name))
                    .aria_selected(selected)
                    .when(self.history() && self.sheet.is_none(), |row| {
                        let view = cx.entity().downgrade();
                        row.on_a11y_action(AccessibleAction::Click, move |_, w, cx| {
                            let _ = view.update(cx, |s, cx| s.act(Act::Row(id), 0., w, cx));
                        })
                    })
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .gap_3()
                    .when(!self.history(), |s| s.cursor_pointer())
                    .when(self.history(), |s| s.h_full())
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
                    .on_click(cx.listener(move |s, e: &ClickEvent, w, cx| {
                        if s.history() && e.click_count() == 1 {
                            s.selected = Some(id);
                            s.focus.focus(w, cx);
                            cx.notify();
                        } else {
                            s.act(Act::Row(id), 0., w, cx);
                        }
                    })),
            );
        if d.status != Status::Pausing {
            row = row.child(tool(Act::Main(id), action, hint, t, cx))
        }
        if self.history() {
            row
        } else {
            row.child(tool(Act::Menu(id), "ellipsis", "More actions", t, cx))
        }
    }
    fn content(&self, t: Theme, cx: &mut Context<Self>) -> Div {
        if self.history() {
            return self.library(t, cx);
        }
        let header = div()
            .id("header")
            .flex()
            .items_center()
            .gap_3()
            .h(px(49.))
            .flex_none()
            .px(px(16.))
            .border_b_1()
            .border_color(rgb(t.line))
            .bg(rgb(t.face))
            .child(
                div()
                    .size(px(26.))
                    .rounded(px(7.))
                    .bg(rgb(t.blue))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon("download", 18., 0xffffff)),
            )
            .child(
                div()
                    .flex_1()
                    .text_size(px(16.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Brook"),
            )
            .when_some(self.session.read(cx).summary.speed(), |header, speed| {
                header.child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(t.muted))
                        .child(speed),
                )
            })
            .child(match self.session.read(cx).update {
                Update::Ready(_) => blue(Act::Updates, "Update", t, cx),
                Update::CheckFailed(_) | Update::Error(_) => {
                    button(Act::Updates, "View update error", t, cx)
                        .px_2()
                        .text_color(rgb(t.danger))
                        .child("Updates")
                        .tooltip(|_, cx| cx.new(|_| Tip("View update error".into())).into())
                }
                Update::RestartRequired => text_button(Act::Updates, "Updated", t, cx),
                _ => tool(Act::About, "info", "About Brook", t, cx),
            })
            .child(tool(Act::Add, "plus", "New download", t, cx))
            .child(tool(Act::AppMenu, "ellipsis", "Brook menu", t, cx));
        let mut base = div().size_full().flex().flex_col().child(header);
        let mut entries = Vec::new();
        let queue: Vec<_> = self.state.downloads.queued().collect();
        for (name, items) in [("Queue", queue), ("Recent", self.state.recent())] {
            if !items.is_empty() {
                entries.push(group(name, items.len(), t).into_any_element());
                for d in items {
                    entries.push(self.row(d, t, cx).into_any_element())
                }
            }
        }
        if entries.is_empty() {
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
                            .child(icon("download", 27., t.accent)),
                    )
                    .child(
                        div()
                            .text_size(px(16.))
                            .font_weight(FontWeight::MEDIUM)
                            .child("No downloads yet"),
                    )
                    .child(blue(Act::Add, "New download", t, cx)),
            );
        } else {
            base = base.child(
                div()
                    .id("queue")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.list)
                    .p_2()
                    .children(entries),
            );
        }
        base.child(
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
        )
    }
    fn menu_box(&self, top: f32, title: String, w: &Window, t: Theme) -> Stateful<Div> {
        div()
            .id("options")
            .track_focus(&self.modal)
            .tab_group()
            .absolute()
            .top(px(top))
            .max_h(w.viewport_size().height - px(top + 6.))
            .overflow_y_scroll()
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
                    .child(title),
            )
    }

    fn app_menu(&self, w: &Window, t: Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let mut menu = self
            .menu_box(
                if self.history() { 38. } else { 44. },
                self.session.read(cx).summary.status().text,
                w,
                t,
            )
            .when(self.history(), |m| m.left(px(100.)))
            .when(!self.history(), |m| m.right(px(14.)));
        for &(event, title) in tray::MENU {
            menu = menu.child(
                button(Act::Dispatch(event), title, t, cx)
                    .w_full()
                    .justify_start()
                    .pl_2()
                    .child(title),
            );
        }
        menu.on_mouse_down_out(cx.listener(|s, _, w, cx| s.dismiss(w, cx)))
    }

    pub(super) fn menu_items(&self, d: &Download) -> Vec<(Act, &'static str, &'static str)> {
        let id = d.id;
        let cancel = d.status.queued();
        let open = d.status == Status::Completed
            && !d.missing
            && !d.inaccessible
            && desktop::openable_type(&d.path());
        let mut items = Vec::new();
        if self.history() {
            if open {
                items.push((Act::Row(id), "Open", "file"));
            }
            if d.status != Status::Pausing {
                let (glyph, title) = primary(d);
                items.push((Act::Main(id), title, glyph));
            }
        }
        items.extend([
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
        ]);
        items
    }

    fn menu(
        &self,
        d: &Download,
        position: Point<Pixels>,
        w: &Window,
        t: Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let id = d.id;
        let items = self.menu_items(d);
        let height = 50. + 32. * items.len() as f32;
        let top = f32::from(position.y)
            .min(f32::from(w.viewport_size().height) - height)
            .max(5.);
        let left = position
            .x
            .min(w.viewport_size().width - px(228.))
            .max(px(5.));
        let mut menu = self.menu_box(top, d.name.clone(), w, t).left(left);
        for (act, title, glyph) in items {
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
        let session = self.session.read(cx);
        let exiting = session.locked();
        let can_cancel = sheet == Sheet::Add
            && !exiting
            && session.draft.as_ref().is_some_and(|d| !d.submitting);
        let media_ready = sheet == Sheet::Add
            && session
                .draft
                .as_ref()
                .is_some_and(|d| matches!(d.media, Stage::Ready(_)));
        if media_ready {
            body = body.gap_2();
        }
        let title = match sheet {
            Sheet::Add => {
                body = body.child(self.url.clone());
                let session = self.session.read(cx);
                if let Some(draft) = &session.draft {
                    let media_install = matches!(draft.media, Stage::Install(_))
                        || matches!(draft.media, Stage::Replay(_)) && !session.media_installed;
                    match &draft.media {
                        Stage::Ready(options) => {
                            body = body.child(self.media_options(options, t, cx))
                        }
                        Stage::Replay(selection) => {
                            body = body.child(wrappable(&selection.filename()));
                        }
                        Stage::Analyze(_) => body = body.child("Analyzing media…"),
                        _ => {}
                    }
                    if media_install {
                        body = body.child(
                            "Brook needs additional components to download video and audio.",
                        );
                        if let Some((download, installed)) = media_tools::estimate() {
                            body = body.child(format!(
                                "{} to download · {} on disk",
                                bytes(download),
                                bytes(installed)
                            ));
                        }
                    }
                    if draft.kind != Kind::Invalid {
                        let label = if draft.folder.is_empty() {
                            "Choose a folder"
                        } else {
                            &draft.folder
                        };
                        body =
                            body.child(
                                button(
                                    Act::ToggleFolder,
                                    format!("Download folder, {label}"),
                                    t,
                                    cx,
                                )
                                .aria_expanded(draft.folder_open)
                                .justify_start()
                                .w_full()
                                .px_2()
                                .child(icon("folder-open", 16., t.muted))
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .overflow_hidden()
                                        .truncate()
                                        .child(label.to_owned()),
                                )
                                .child(if draft.folder_open { "▴" } else { "▾" }),
                            );
                        if draft.folder_open {
                            body = body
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
                        }
                    } else if !draft.url.trim().is_empty() {
                        body = body.child("Enter an HTTP or HTTPS URL");
                    }
                    if let Some(error) = &draft.error {
                        body = body.child(div().text_color(rgb(t.danger)).child(wrappable(error)));
                    }
                    if exiting || draft.submitting {
                        actions = actions.child("Saving…");
                    } else if media_install {
                        actions = actions.child(text_button(Act::CancelMedia, "Back", t, cx));
                        match session.media_task {
                            Some(MediaTask::Checking) => {
                                actions = actions.child("Checking media tools…")
                            }
                            Some(MediaTask::Installing) => {
                                body = body.child("Media tools will finish installing even if you cancel this download.");
                                actions = actions.child("Installing media tools…")
                            }
                            Some(MediaTask::Updating) => {
                                actions = actions.child("Updating media tools…")
                            }
                            None if media_tools::estimate().is_some() => {
                                actions = actions.child(blue(
                                    Act::InstallMedia,
                                    "Install media tools",
                                    t,
                                    cx,
                                ));
                            }
                            None => {
                                body = body.child("Media tools are unavailable on this platform.")
                            }
                        }
                    } else {
                        actions = match (&draft.media, draft.kind) {
                            (Stage::Analyze(_), _) => {
                                actions.child(text_button(Act::CancelMedia, "Stop analysis", t, cx))
                            }
                            (Stage::Ready(_) | Stage::Replay(_), _) => actions
                                .when(media_ready, |a| {
                                    a.child(text_button(Act::CancelMedia, "Back", t, cx))
                                })
                                .child(blue(Act::SubmitMedia, "Download", t, cx)),
                            (Stage::Address, Kind::Media) => actions
                                .child(text_button(Act::Submit, "Download file", t, cx))
                                .child(blue(Act::AnalyzeMedia, "Analyze media", t, cx)),
                            (Stage::Address, Kind::Unknown) => actions
                                .child(
                                    text_button(Act::Submit, "Download file", t, cx)
                                        .track_focus(&self.file_action),
                                )
                                .child(text_button(Act::AnalyzeMedia, "Analyze media", t, cx)),
                            (Stage::Address, Kind::File) => {
                                actions.child(blue(Act::Submit, "Download", t, cx))
                            }
                            _ => actions,
                        };
                    }
                }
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
                        .child(description(d, &meta(d)));
                    if let Some(percent) = percent(d) {
                        body = body.child(bar(percent, t, d.status == Status::Downloading))
                    }
                    let mut fields = vec![
                        ("Added", date(d.created, true)),
                        (
                            "Mode",
                            if let Some(media) = &d.media {
                                if media.is_audio() {
                                    "Media audio".into()
                                } else {
                                    "Media video".into()
                                }
                            } else if d.parallel() {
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
                            if d.media.is_some() && !d.needs_restart {
                                "Checks source before resuming".into()
                            } else if d.parallel() && !d.needs_restart {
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
            Sheet::ClearHistory => {
                let count = self.library.pending_clear.len();
                let noun = if count == 1 { "entry" } else { "entries" };
                body = body.child(format!(
                    "Remove {count} completed or canceled {noun} from history? Only matching entries will be removed. Files on disk and unfinished downloads will be kept."
                ));
                actions = actions
                    .child(text_button(Act::Dismiss, "Cancel", t, cx))
                    .child(blue(Act::ConfirmClear, "Clear Downloads", t, cx).bg(rgb(0xba302e)));
                "Clear downloads?"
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
                    body = body.child(format!("{} · {}", wrappable(&d.name), bytes(d.bytes)))
                }
                body = body.child(description);
                actions = actions
                    .child(text_button(Act::Dismiss, keep, t, cx))
                    .child(blue(Act::Confirm(id, dec), confirm, t, cx).bg(rgb(0xba302e)));
                title
            }
            Sheet::Updates => {
                body = body.child(format!("Installed version {}", env!("CARGO_PKG_VERSION")));
                if let Update::Ready(package) = &self.session.read(cx).update {
                    body = body.child(format!(
                        "Brook {} is ready. The app will restart after installation.",
                        package.version
                    ));
                    let busy = self.state.busy();
                    if busy {
                        body=body.child("Pausing saves completed chunks. Single-stream downloads may have to start over.");
                    }
                    if !exiting {
                        actions = actions
                            .child(text_button(Act::Dismiss, "Later", t, cx))
                            .child(blue(
                                Act::Install,
                                if busy {
                                    "Pause all and update"
                                } else {
                                    "Update and restart"
                                },
                                t,
                                cx,
                            ));
                    }
                } else {
                    let update = &self.session.read(cx).update;
                    match update {
                        Update::Idle => {}
                        Update::Checking => body = body.child("Checking and downloading updates…"),
                        Update::Current => body = body.child("Brook is up to date."),
                        Update::CheckFailed(error) => body = body.child(error.message()),
                        Update::Error(message) => body = body.child(wrappable(message)),
                        Update::Installing => body = body.child("Installing update…"),
                        Update::RestartRequired => {
                            body = body.child(
                                "Update installed. If Brook doesn't restart, quit and reopen it.",
                            );
                        }
                        Update::Ready(_) => unreachable!(),
                    }
                    if matches!(update, Update::CheckFailed(_) | Update::Error(_)) {
                        body = body.child(div().flex().child(text_button(
                            Act::Releases,
                            "Open releases",
                            t,
                            cx,
                        )));
                    }
                    if !exiting {
                        actions = actions.child(text_button(Act::Dismiss, "Close", t, cx));
                        let button = match update {
                            Update::Checking => None,
                            Update::CheckFailed(_) => Some((Act::CheckUpdates, "Retry")),
                            Update::RestartRequired => {
                                Some((Act::Dispatch(tray::Event::Quit), "Quit Brook"))
                            }
                            _ => Some((Act::CheckUpdates, "Check for Updates")),
                        };
                        if let Some((action, label)) = button {
                            actions = actions.child(blue(action, label, t, cx));
                        }
                    }
                }
                let session = self.session.read(cx);
                if session.media_installed {
                    let message = if session.media_task == Some(MediaTask::Updating) {
                        "Updating media tools…"
                    } else if session.media_update_error {
                        "Could not retrieve a verified media update. Try again later."
                    } else {
                        "Media tools installed"
                    };
                    body = body.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .items_center()
                            .justify_between()
                            .child(message)
                            .when(
                                matches!(session.update, Update::Ready(_))
                                    && session.media_task.is_none()
                                    && !exiting,
                                |row| {
                                    row.child(text_button(
                                        Act::CheckMediaUpdates,
                                        "Check media updates",
                                        t,
                                        cx,
                                    ))
                                },
                            ),
                    );
                }
                if !exiting && !cfg!(debug_assertions) {
                    body = body.child(div().flex().child(text_button(
                        Act::ToggleUpdates,
                        if self.session.read(cx).automatic {
                            "Disable automatic updates"
                        } else {
                            "Enable automatic updates"
                        },
                        t,
                        cx,
                    )));
                }
                if self.session.read(cx).exit == Some(ExitMode::Install)
                    && !matches!(self.session.read(cx).update, Update::Installing)
                {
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
                    .filter(|d| d.status.busy() && d.media.is_none() && !d.parallel())
                    .count();
                let unsaved = self.state.unsaved();
                body = body.child(if unsaved {
                    "Could not save progress. Check available disk space and folder permissions, then try again."
                } else {
                    "Pausing saves progress and stops all downloads."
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
                if exiting {
                    "Saving progress…"
                } else if unsaved {
                    "Progress not saved"
                } else {
                    "Downloads in progress"
                }
            }
            Sheet::Menu(..) | Sheet::AppMenu => unreachable!(),
        };
        let available = f32::from(w.viewport_size().width) - 26.;
        div()
            .id("sheet")
            .role(Role::Dialog)
            .aria_label(title)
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
            .when(media_ready, |dialog| dialog.p_3().gap_3())
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(17.))
                    .child(title)
                    .when(can_cancel, |header| {
                        header.child(tool(Act::Dismiss, "x", "Cancel download", t, cx))
                    }),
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

impl Render for DownloadsView {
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
            .on_action(cx.listener(|s, _: &Close, w, cx| {
                if s.close(w, cx) {
                    w.remove_window()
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
            if sheet == Sheet::AppMenu {
                overlay = overlay.child(self.app_menu(w, t, cx));
            } else if let Sheet::Menu(id, y) = sheet {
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
                            .id("notification")
                            .role(Role::Status)
                            .aria_label(SharedString::from(msg.clone()))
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
