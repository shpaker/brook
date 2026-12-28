use super::*;

impl DownloadsView {
    pub(super) fn library(&self, w: &Window, t: Theme, cx: &mut Context<Self>) -> Div {
        let podcast = self.podcasts();
        let sidebar = div()
            .flex()
            .flex_col()
            .flex_none()
            .items_center()
            .gap_3()
            .w(px(72.))
            .py_3()
            .bg(rgb(
                if matches!(
                    w.appearance(),
                    WindowAppearance::Dark | WindowAppearance::VibrantDark
                ) {
                    0x171c25
                } else {
                    0x192b42
                },
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(30.))
                    .rounded_lg()
                    .bg(rgb(t.blue))
                    .child(icon("download", 19., 0xffffff)),
            )
            .children(
                [
                    (Section::Files, "Files", "folder-open"),
                    (Section::Podcasts, "Podcasts", "file-music"),
                ]
                .into_iter()
                .map(|(section, label, glyph)| {
                    let active = section == self.library.section;
                    let rail = Theme {
                        hover: 0x344c6b,
                        text: 0xd0dceb,
                        ..t
                    };
                    button(Act::LibrarySection(section), label, rail, cx)
                        .flex_col()
                        .gap_1()
                        .w(px(62.))
                        .h(px(52.))
                        .text_size(px(11.))
                        .text_color(rgb(0xd0dceb))
                        .aria_selected(active)
                        .when(active, |v| v.bg(rgb(0x344c6b)).text_color(white()))
                        .child(icon(glyph, 18., if active { 0x98cbff } else { 0xd0dceb }))
                        .child(label)
                }),
            );

        let toolbar = div()
            .id("library-toolbar")
            .flex()
            .items_center()
            .gap_1()
            .h(px(46.))
            .px_3()
            .flex_none()
            .bg(rgb(t.face))
            .border_b_1()
            .border_color(rgb(t.line))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(17.))
                    .child(if podcast { "Podcasts" } else { "Files" }),
            )
            .child(div().flex_1().min_w_2())
            .child(self.query_box(t, cx))
            .child(if podcast {
                tool(
                    Act::Podcast(PodcastAct::Subscribe),
                    "plus",
                    "Subscribe",
                    t,
                    cx,
                )
            } else {
                tool(Act::Add, "plus", "New download", t, cx)
            })
            .child(tool(
                Act::Inspector,
                "sidebar-right",
                if self.library.inspector {
                    "Hide inspector"
                } else {
                    "Show inspector"
                },
                t,
                cx,
            ))
            .child(tool(Act::AppMenu, "ellipsis", "Brook menu", t, cx));

        let list = if podcast {
            self.podcast_list(t, cx)
        } else {
            self.files(t, cx)
        };
        let mut main = div().flex().flex_1().min_h_0().min_w_0().child(list);
        if self.library.inspector {
            let width = (f32::from(w.viewport_size().width) * 0.41).clamp(210., 390.);
            let inspector = if podcast {
                self.podcast_details(t, cx)
            } else {
                self.file_inspector(t, cx)
            };
            main = main.child(
                div()
                    .id("library-inspector")
                    .min_h_0()
                    .flex_none()
                    .w(px(width))
                    .overflow_y_scroll()
                    .border_l_1()
                    .border_color(rgb(t.line))
                    .p_4()
                    .child(inspector),
            );
        }
        div().size_full().flex().child(sidebar).child(
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .flex_col()
                .child(toolbar)
                .child(main),
        )
    }

    fn query_box(&self, t: Theme, cx: &mut Context<Self>) -> Div {
        div()
            .w(px(220.))
            .min_w_0()
            .relative()
            .child(self.query.clone())
            .when(!self.query.read(cx).content.is_empty(), |bar| {
                bar.child(
                    tool(Act::Clear, "x", "Clear search", t, cx)
                        .absolute()
                        .top(px(2.))
                        .right(px(2.))
                        .size(px(26.)),
                )
            })
    }

    fn files(&self, t: Theme, cx: &mut Context<Self>) -> Div {
        let rows = self.rows();
        let can_clear = rows.iter().any(|d| d.can_clear_history());
        let mut controls = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap_1()
            .px(px(6.))
            .py_1()
            .border_b_1()
            .border_color(rgb(t.line));
        for (act, label, enabled) in [
            (Act::Back, "Back", !self.library.back.is_empty()),
            (Act::Forward, "Forward", !self.library.forward.is_empty()),
        ] {
            let arrow = svg()
                .path("arrow-left")
                .size(px(15.))
                .text_color(rgb(t.text))
                .when(act == Act::Forward, |s| {
                    s.with_transformation(Transformation::scale(size(-1., 1.)))
                });
            controls = if enabled {
                controls.child(
                    button(act, label, t, cx)
                        .size(px(25.))
                        .child(arrow)
                        .tooltip(move |_, cx| cx.new(|_| Tip(label.into())).into()),
                )
            } else {
                controls.child(
                    div()
                        .flex()
                        .size(px(25.))
                        .items_center()
                        .justify_center()
                        .opacity(0.35)
                        .child(arrow),
                )
            };
        }
        for (filter, title) in [
            (Filter::Downloads, "All"),
            (Filter::Active, "Active"),
            (Filter::Paused, "Paused"),
            (Filter::Completed, "Completed"),
            (Filter::Failed, "Failed"),
            (Filter::Canceled, "Canceled"),
        ] {
            let selected = self.library.filter == filter;
            controls = controls.child(
                button(Act::Filter(filter), title, t, cx)
                    .aria_selected(selected)
                    .h(px(25.))
                    .px(px(6.))
                    .text_size(px(12.))
                    .when(selected, |b| {
                        b.bg(rgb(t.selected)).text_color(rgb(t.accent))
                    })
                    .child(title),
            );
        }
        if can_clear {
            controls = controls
                .child(div().flex_1().min_w_0())
                .child(tool(Act::ClearHistory, "trash-2", "Clear Downloads", t, cx).size(px(25.)));
        }
        let results = if rows.is_empty() {
            let searching = !self.search.is_empty();
            let filtered = self.library.filter != Filter::Downloads;
            div()
                .id("empty-library")
                .flex_1()
                .p_3()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .text_color(rgb(t.muted))
                .text_size(px(13.))
                .child(if searching {
                    "No matching downloads"
                } else if filtered {
                    "No downloads in this view"
                } else {
                    "No downloads yet"
                })
                .when(filtered && !searching, |v| {
                    v.child(text_button(
                        Act::Filter(Filter::Downloads),
                        "Show all downloads",
                        t,
                        cx,
                    ))
                })
                .when(!filtered && !searching, |v| {
                    v.child(text_button(Act::Add, "New download", t, cx))
                })
                .into_any_element()
        } else {
            let ids: Vec<_> = rows.iter().map(|d| d.id).collect();
            uniform_list(
                "history",
                ids.len(),
                cx.processor(move |view, range: std::ops::Range<usize>, _, cx| {
                    ids[range]
                        .iter()
                        .filter_map(|id| view.state.get(*id))
                        .map(|d| view.row(d, t, cx))
                        .collect()
                }),
            )
            .track_scroll(&self.library.list)
            .flex_1()
            .min_w_0()
            .h_full()
            .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(controls)
            .child(results)
    }

    fn file_inspector(&self, t: Theme, cx: &mut Context<Self>) -> Div {
        let Some(d) = self.selected.and_then(|id| self.state.get(id)) else {
            return empty_inspector("Select a download to see its details.", t);
        };
        let (glyph, tint) = desktop::icon(&d.path());
        let (action, title) = primary(d);
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(icon(glyph, 34., tint))
            .child(self.download_details(d, t, cx))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .when(d.status != Status::Pausing, |v| {
                        v.child(
                            blue(Act::Main(d.id), title, t, cx).child(icon(action, 15., 0xffffff)),
                        )
                    })
                    .child(tool(Act::Menu(d.id), "ellipsis", "More actions", t, cx)),
            )
    }
}

pub(super) fn empty_inspector(message: &'static str, t: Theme) -> Div {
    div()
        .size_full()
        .flex()
        .flex_col()
        .justify_center()
        .items_center()
        .gap_3()
        .text_size(px(13.))
        .text_color(rgb(t.muted))
        .child(icon("sidebar-right", 27., t.muted))
        .child(message)
}
