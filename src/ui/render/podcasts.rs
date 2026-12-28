use brook::podcast::{
    Episode,
    Show,
};

use super::super::podcasts::{
    FirstDownload,
    Storage,
};
use super::library::empty_inspector;
use super::*;

impl DownloadsView {
    pub(super) fn podcast_list(&self, t: Theme, cx: &mut Context<Self>) -> Div {
        use PodcastAct::*;
        let current = self.podcast.show.and_then(|id| self.podcast_show(id));
        let shows = &self.state.podcasts.shows;
        let filter = current.map_or("All subscriptions", |s| s.title.as_str());
        let updating = current.map_or_else(|| shows.iter().any(|s| s.refreshing), |s| s.refreshing);
        let mut list = div().flex().flex_col().flex_1().min_w_0().min_h_0().child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .p_2()
                .border_b_1()
                .border_color(rgb(t.line))
                .child(
                    button(Act::Podcast(ToggleShows), format!("Show {filter}"), t, cx)
                        .aria_expanded(self.podcast.shows_menu)
                        .flex_1()
                        .min_w_0()
                        .justify_start()
                        .px_2()
                        .bg(rgb(t.face))
                        .child(div().truncate().flex_1().min_w_0().child(filter.to_owned()))
                        .child(if self.podcast.shows_menu {
                            "▴"
                        } else {
                            "▾"
                        }),
                )
                .when_some(current, |v, s| {
                    v.child(tool(
                        Act::Podcast(Configure(s.id)),
                        "ellipsis",
                        "Subscription settings",
                        t,
                        cx,
                    ))
                })
                .when(!shows.is_empty(), |v| {
                    v.child(tool(
                        Act::Podcast(Refresh),
                        "rotate-ccw",
                        "Refresh subscriptions",
                        t,
                        cx,
                    ))
                })
                .child(tool(
                    Act::Podcast(Defaults),
                    "sliders",
                    "Podcast defaults",
                    t,
                    cx,
                )),
        );
        if self.podcast.shows_menu {
            let mut menu = div()
                .id("podcast-shows")
                .max_h(px(144.))
                .overflow_y_scroll()
                .bg(rgb(t.face))
                .border_b_1()
                .border_color(rgb(t.line))
                .p_1()
                .child(
                    button(Act::Podcast(Filter(None)), "All subscriptions", t, cx)
                        .w_full()
                        .justify_start()
                        .px_2()
                        .aria_selected(current.is_none())
                        .child("All subscriptions"),
                );
            for show in shows {
                let active = Some(show.id) == self.podcast.show;
                menu = menu.child(
                    button(
                        Act::Podcast(Filter(Some(show.id))),
                        show.title.clone(),
                        t,
                        cx,
                    )
                    .w_full()
                    .justify_start()
                    .px_2()
                    .aria_selected(active)
                    .when(active, |v| v.bg(rgb(t.selected)).text_color(rgb(t.accent)))
                    .child(
                        div()
                            .truncate()
                            .flex_1()
                            .min_w_0()
                            .child(show.title.clone()),
                    )
                    .when(show.error.is_some(), |v| {
                        v.child(icon("info", 14., t.danger))
                    }),
                );
            }
            list = list.child(menu);
        }
        if let Some(message) = current.and_then(|s| s.error.clone()).or_else(|| {
            (current.is_none() && shows.iter().any(|s| s.error.is_some())).then(|| {
                "Some subscriptions could not refresh. Choose a show to see the error.".into()
            })
        }) {
            list = list.child(
                div()
                    .px_3()
                    .py_2()
                    .text_size(px(12.))
                    .text_color(rgb(t.danger))
                    .child(message),
            );
        }
        if updating {
            list = list.child(
                div()
                    .px_3()
                    .py_1()
                    .text_size(px(12.))
                    .text_color(rgb(t.muted))
                    .child("Refreshing subscriptions…"),
            );
        }
        let rows = self.podcast_rows();
        if rows.is_empty() {
            return list.child(
                div()
                    .id("empty-podcast-list")
                    .flex_1()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .items_center()
                    .p_3()
                    .gap_3()
                    .text_color(rgb(t.muted))
                    .child(if shows.is_empty() {
                        "No subscriptions yet"
                    } else if self.search.is_empty() {
                        "No episodes in this feed"
                    } else {
                        "No matching episodes"
                    })
                    .when(shows.is_empty(), |v| {
                        v.child(blue(Act::Podcast(Subscribe), "Subscribe", t, cx))
                    }),
            );
        }
        list.child(
            uniform_list(
                "episodes",
                rows.len(),
                cx.processor(move |view, range: std::ops::Range<usize>, _, cx| {
                    rows[range]
                        .iter()
                        .filter_map(|&pair| view.podcast_pair(pair))
                        .map(|(show, ep)| view.episode_row(show, ep, t, cx))
                        .collect()
                }),
            )
            .track_scroll(&self.podcast.list)
            .flex_1()
            .min_h_0()
            .min_w_0(),
        )
    }

    fn episode_row(
        &self,
        show: &Show,
        ep: &Episode,
        t: Theme,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let job = ep.download.and_then(|id| self.state.get(id));
        let active = self.podcast.selects(show.id, &ep.key);
        let status = job.map(|d| {
            if d.status == Status::Completed && !d.missing && !d.inaccessible {
                if ep.manual { "Kept" } else { "Downloaded" }
            } else {
                label(d)
            }
        });
        let mut parts = vec![show.title.clone()];
        if let Some(value) = episode_date(ep) {
            parts.push(value);
        }
        if let Some(status) = status {
            parts.push(status.into());
        }
        let subtitle = parts.join(" · ");
        let id = show.id;
        let key = ep.key.clone();
        let name = ep.title.clone();
        div()
            .id(SharedString::from(format!("{id}:{}", ep.key)))
            .role(Role::Button)
            .aria_label(format!("{name} · {subtitle}"))
            .aria_selected(active)
            .focusable()
            .tab_stop(true)
            .focus_visible(|v| v.border_2().border_color(rgb(t.accent)))
            .cursor_pointer()
            .flex()
            .h(px(58.))
            .px_3()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(rgb(t.line))
            .when(active, |v| v.bg(rgb(t.selected)))
            .hover(move |v| v.bg(rgb(if active { t.selected } else { t.hover })))
            .on_click(cx.listener(move |view, event: &ClickEvent, w, cx| {
                view.pick_episode(id, key.clone(), w, cx);
                if event.click_count() == 2
                    && let Some((_, episode)) = view.podcast_selection()
                    && let Some(download) = episode.download.and_then(|id| view.state.get(id))
                    && download.status == Status::Completed
                    && !download.missing
                    && !download.inaccessible
                {
                    view.act(Act::Row(download.id), 0., w, cx);
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(28.))
                    .rounded_md()
                    .bg(rgb(t.face))
                    .child(icon("file-music", 16., t.accent)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(div().font_weight(FontWeight::MEDIUM).truncate().child(name))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(t.muted))
                            .truncate()
                            .child(subtitle),
                    ),
            )
    }

    pub(super) fn podcast_details(&self, t: Theme, cx: &mut Context<Self>) -> Div {
        use PodcastAct::*;
        let Some((show, ep)) = self.podcast_selection() else {
            return empty_inspector("Select an episode to see its details.", t);
        };
        let job = ep.download.and_then(|id| self.state.get(id));
        let action = match job {
            Some(d) if d.status != Status::Canceled && !d.missing => primary(d).1,
            _ => "Download episode",
        };
        let cover = if let Some(image) = self.podcast.cover(show.artwork.as_deref()) {
            img(image)
                .size(px(128.))
                .rounded_lg()
                .object_fit(ObjectFit::Contain)
                .into_any_element()
        } else {
            div()
                .size(px(108.))
                .bg(rgb(t.face))
                .rounded_lg()
                .flex()
                .items_center()
                .justify_center()
                .child(icon("file-music", 38., t.accent))
                .into_any_element()
        };
        let meta = [episode_date(ep).unwrap_or_default(), ep.duration.clone()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        button(Act::Podcast(Manage(show.id)), show.title.clone(), t, cx)
                            .flex_1()
                            .min_w_0()
                            .justify_start()
                            .text_color(rgb(t.accent))
                            .child(div().truncate().child(show.title.clone())),
                    )
                    .child(tool(
                        Act::Podcast(Configure(show.id)),
                        "ellipsis",
                        "Subscription settings",
                        t,
                        cx,
                    )),
            )
            .child(cover)
            .child(
                div()
                    .text_size(px(21.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(wrappable(&ep.title)),
            )
            .when(!meta.is_empty(), |v| {
                v.child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(t.muted))
                        .child(meta),
                )
            })
            .when(!ep.description.is_empty(), |v| {
                v.child(div().text_size(px(13.)).child(wrappable(&ep.description)))
            })
            .when_some(job, |v, d| {
                v.child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(t.muted))
                        .child(description(d, &super::meta(d))),
                )
                .when_some(percent(d).filter(|_| d.status.queued()), |v, p| {
                    v.child(bar(p, t, d.status == Status::Downloading))
                })
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .items_center()
                    .when(job.is_none_or(|d| d.status != Status::Pausing), |v| {
                        v.child(blue(Act::Podcast(Primary), action, t, cx))
                    })
                    .when(
                        !ep.manual
                            && job.is_some_and(|d| {
                                d.status == Status::Completed && !d.missing && !d.inaccessible
                            }),
                        |v| v.child(text_button(Act::Podcast(Keep), "Keep episode", t, cx)),
                    )
                    .when_some(
                        job.filter(|d| d.status.queued() || d.status == Status::Failed),
                        |v, d| v.child(tool(Act::Delete(d.id), "x", "Cancel download", t, cx)),
                    ),
            )
    }

    pub(super) fn podcast_form(
        &self,
        sheet: PodcastSheet,
        t: Theme,
        cx: &mut Context<Self>,
    ) -> (&'static str, Div, Div) {
        use PodcastAct::*;
        let pod = &self.podcast;
        let body = div()
            .flex()
            .flex_col()
            .gap_3()
            .text_size(px(13.))
            .text_color(rgb(t.muted));
        let actions = div()
            .flex()
            .flex_wrap()
            .justify_end()
            .items_center()
            .gap_2()
            .child(text_button(Act::Dismiss, "Cancel", t, cx));
        match sheet {
            PodcastSheet::Unsubscribe(id) => {
                let ids = &pod.unsubscribe_candidates;
                let name = self.podcast_show(id).map_or("this podcast", |s| &s.title);
                let unfinished = self.state.downloads.iter().any(|d| {
                    d.podcast == Some(id) && (d.status.queued() || d.would_lose_progress())
                });
                let caption = format!(
                    "Delete {} automatically downloaded {} ({})",
                    ids.len(),
                    file_noun(ids.len()),
                    self.podcast_size(ids)
                );
                let body = body
                    .child(format!("Stop checking for new episodes of {name}?"))
                    .child(if unfinished {
                        "Finish or cancel the pending downloads before unsubscribing."
                    } else {
                        "Downloaded files are kept by default. Episodes you kept or downloaded manually will stay on disk."
                    })
                    .when(!ids.is_empty() && !unfinished, |v| {
                        v.child(
                            button(Act::Podcast(DeleteOnUnsubscribe), caption.clone(), t, cx)
                                .aria_selected(pod.delete_on_unsubscribe)
                                .h_auto()
                                .py_2()
                                .px_3()
                                .justify_start()
                                .when(pod.delete_on_unsubscribe, |v| v.bg(rgb(t.selected)))
                                .child(if pod.delete_on_unsubscribe { "☑" } else { "☐" })
                                .child(div().min_w_0().child(caption)),
                        )
                    });
                let actions = actions.when(!unfinished, |v| {
                    v.child(
                        blue(Act::Podcast(Submit), "Unsubscribe", t, cx)
                            .when(pod.delete_on_unsubscribe, |v| v.bg(rgb(0xba302e))),
                    )
                });
                ("Unsubscribe?", body, actions)
            }
            PodcastSheet::Confirm => {
                let body = if let Some((_, ids)) = &pod.pending {
                    body.child(format!("Apply this storage limit and delete {} automatically downloaded {} ({})? Kept and manually downloaded episodes stay on disk.", ids.len(), file_noun(ids.len()), self.podcast_size(ids)))
                } else {
                    body
                };
                (
                    "Reduce the storage limit?",
                    body,
                    actions.child(
                        blue(Act::Podcast(Confirm), "Apply and delete", t, cx).bg(rgb(0xba302e)),
                    ),
                )
            }
            _ => {
                let adding = sheet == PodcastSheet::Subscribe;
                let defaults = sheet == PodcastSheet::Defaults;
                let mut body = body;
                if adding {
                    body = body
                        .child(pod.url.clone())
                        .child("Download now")
                        .child(form_choices(
                            [
                                (SetInitial(FirstDownload::None), "Nothing"),
                                (SetInitial(FirstDownload::Latest), "Latest"),
                                (SetInitial(FirstDownload::Several), "Several"),
                                (SetInitial(FirstDownload::All), "All episodes"),
                            ],
                            SetInitial(pod.initial),
                            t,
                            cx,
                        ))
                        .when(pod.initial == FirstDownload::Several, |v| {
                            v.child(pod.first_count.clone())
                        });
                }
                let mut auto = vec![(SetAuto(Some(true)), "On"), (SetAuto(Some(false)), "Off")];
                if !defaults {
                    auto.insert(0, (SetAuto(None), "Use default"));
                }
                let mut storage = vec![
                    (SetStorage(Storage::Limit), "Latest N"),
                    (SetStorage(Storage::Unlimited), "Unlimited"),
                ];
                if !defaults {
                    storage.insert(0, (SetStorage(Storage::Default), "Use default"));
                }
                body = body.child("Auto-download new episodes").child(form_choices(
                    auto,
                    SetAuto(pod.auto),
                    t,
                    cx,
                ));
                if adding && pod.initial == FirstDownload::All {
                    body = body.child(
                        "Downloading all episodes sets this subscription to unlimited storage.",
                    );
                } else {
                    body = body
                        .child("Storage limit")
                        .child(form_choices(storage, SetStorage(pod.storage), t, cx))
                        .when(pod.storage == Storage::Limit, |v| {
                            v.child(pod.limit.clone())
                        });
                }
                let mut actions = actions;
                if defaults {
                    body = body
                        .child("Feed refresh interval in minutes")
                        .child(pod.interval.clone());
                }
                if let PodcastSheet::Configure(id) = sheet {
                    if let Some(show) = self.podcast_show(id) {
                        body = body.child(wrappable(&show.title));
                        body = body.child(
                            div()
                                .text_size(px(12.))
                                .child(wrappable(&show.folder.display().to_string())),
                        );
                    }
                    actions = actions.child(text_button(
                        Act::Podcast(Unsubscribe(id)),
                        "Unsubscribe…",
                        t,
                        cx,
                    ));
                }
                (
                    if adding {
                        "Subscribe to a podcast"
                    } else if defaults {
                        "Podcast defaults"
                    } else {
                        "Subscription settings"
                    },
                    body,
                    actions.child(blue(
                        Act::Podcast(Submit),
                        if adding { "Subscribe" } else { "Save" },
                        t,
                        cx,
                    )),
                )
            }
        }
    }
}

fn form_choices(
    choices: impl IntoIterator<Item = (PodcastAct, &'static str)>,
    selected: PodcastAct,
    t: Theme,
    cx: &Context<DownloadsView>,
) -> Div {
    div()
        .flex()
        .flex_wrap()
        .gap_1()
        .children(choices.into_iter().map(|(action, title)| {
            text_button(Act::Podcast(action), title, t, cx)
                .aria_selected(action == selected)
                .when(action == selected, |v| {
                    v.bg(rgb(t.selected))
                        .text_color(rgb(t.accent))
                        .border_color(rgb(t.accent))
                })
        }))
}

fn episode_date(ep: &Episode) -> Option<String> {
    ep.published
        .map(|seconds| date(seconds as u64, false))
        .filter(|s| !s.is_empty())
}

fn file_noun(count: usize) -> &'static str {
    if count == 1 { "file" } else { "files" }
}
