use super::*;

impl DownloadsView {
    pub(super) fn library(&self, t: Theme, cx: &mut Context<Self>) -> Div {
        let rows = self.rows();
        let can_clear = rows.iter().any(|d| d.can_clear_history());
        let mut toolbar = div()
            .flex()
            .flex_none()
            .h(px(40.))
            .items_center()
            .gap_1()
            .px_2()
            .bg(rgb(t.face))
            .border_b_1()
            .border_color(rgb(t.line));
        for (act, label, enabled) in [
            (Act::Back, "Back", !self.library.back.is_empty()),
            (Act::Forward, "Forward", !self.library.forward.is_empty()),
        ] {
            let arrow = svg()
                .path("arrow-left")
                .size(px(16.))
                .text_color(rgb(t.text))
                .when(act == Act::Forward, |s| {
                    s.with_transformation(Transformation::scale(size(-1., 1.)))
                });
            toolbar = if enabled {
                toolbar.child(
                    button(act, label, t, cx)
                        .size(px(28.))
                        .child(arrow)
                        .tooltip(move |_, cx| cx.new(|_| Tip(label.into())).into()),
                )
            } else {
                toolbar.child(
                    div()
                        .flex()
                        .size(px(28.))
                        .items_center()
                        .justify_center()
                        .opacity(0.35)
                        .child(arrow),
                )
            };
        }
        let toolbar = toolbar
            .child(tool(Act::Add, "plus", "New download", t, cx))
            .child(tool(Act::AppMenu, "ellipsis", "Brook menu", t, cx))
            .child(div().h(px(18.)).w(px(1.)).bg(rgb(t.line)))
            .child(if can_clear {
                button(Act::ClearHistory, "Clear Downloads", t, cx)
                    .px_2()
                    .child("Clear Downloads")
                    .into_any_element()
            } else {
                div()
                    .px_2()
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(t.muted))
                    .child("Clear Downloads")
                    .into_any_element()
            })
            .child(div().flex_1())
            .child(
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
                    }),
            );
        let mut sidebar = div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(160.))
            .pt_2()
            .bg(rgb(t.face))
            .border_r_1()
            .border_color(rgb(t.line));
        for (filter, title, glyph) in [
            (Filter::Downloads, "Downloads", "download"),
            (Filter::Active, "Active", "play"),
            (Filter::Paused, "Paused", "pause"),
            (Filter::Completed, "Completed", "folder-open"),
            (Filter::Failed, "Failed", "rotate-ccw"),
            (Filter::Canceled, "Canceled", "x"),
        ] {
            let selected = self.library.filter == filter;
            sidebar = sidebar.child(
                button(Act::Filter(filter), title, t, cx)
                    .aria_selected(selected)
                    .justify_start()
                    .pl_3()
                    .mx_1()
                    .h(px(29.))
                    .when(selected, |b| {
                        b.bg(rgb(t.selected)).text_color(rgb(t.accent))
                    })
                    .child(icon(glyph, 16., if selected { t.accent } else { t.muted }))
                    .child(title),
            );
        }
        let results = if rows.is_empty() {
            let searching = !self.search.is_empty();
            let filtered = self.library.filter != Filter::Downloads;
            div()
                .id("empty-library")
                .flex_1()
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
        div().size_full().flex().flex_col().child(toolbar).child(
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .child(sidebar)
                .child(results),
        )
    }
}
