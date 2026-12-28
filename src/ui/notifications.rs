use brook::{
    DownloadOutcome,
    Status,
    Uuid,
};
use gpui::SystemNotification;

pub(super) fn notification(
    outcome: DownloadOutcome,
    enabled: bool,
    downloads_active: bool,
) -> Option<SystemNotification> {
    if !enabled
        || downloads_active
        || outcome.podcast_automatic && outcome.status == Status::Completed
    {
        return None;
    }
    let title = match outcome.status {
        Status::Completed => "Download complete",
        Status::Failed => "Download failed",
        Status::Interrupted => "Download interrupted",
        _ => return None,
    };
    // The desktop notification service on Linux can interpret body markup.
    // Brook filenames already exclude angle brackets.
    #[cfg(target_os = "linux")]
    let body = outcome.name.replace('&', "&amp;");
    #[cfg(not(target_os = "linux"))]
    let body = outcome.name;
    Some(SystemNotification {
        // Reusing a tag would replace an earlier result after a retry.
        tag: format!("{}:{}", outcome.id, Uuid::new_v4()).into(),
        title: title.into(),
        body: body.into(),
        actions: Vec::new(),
    })
}

pub(super) fn target(tag: &str) -> Option<Uuid> {
    let (id, attempt) = tag.split_once(':')?;
    Uuid::parse_str(attempt).ok()?;
    Uuid::parse_str(id).ok()
}

// GPUI's Windows backend keeps a native toast and its callback until
// explicitly dismissed, even after the banner disappears.
#[cfg(any(target_os = "windows", test))]
pub(super) fn track_toast(
    recent: &mut std::collections::VecDeque<gpui::SharedString>,
    tag: &gpui::SharedString,
) -> Option<gpui::SharedString> {
    recent.push_back(tag.clone());
    if recent.len() > 64 {
        recent.pop_front()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outcome(status: Status) -> DownloadOutcome {
        DownloadOutcome {
            id: Uuid::new_v4(),
            status,
            name: "café.zip".into(),
            podcast: None,
            podcast_automatic: false,
        }
    }

    #[test]
    fn windows_releases_old_toasts_in_order() {
        let mut recent = std::collections::VecDeque::new();
        for i in 0..128 {
            let expired = track_toast(&mut recent, &i.to_string().into());
            assert_eq!(expired, (i >= 64).then(|| (i - 64).to_string().into()));
            assert!(recent.len() <= 64);
        }
    }

    #[test]
    fn only_background_results_are_posted_when_enabled() {
        for (status, title) in [
            (Status::Completed, "Download complete"),
            (Status::Failed, "Download failed"),
            (Status::Interrupted, "Download interrupted"),
        ] {
            let result = outcome(status);
            assert!(notification(result.clone(), false, false).is_none());
            assert!(notification(result.clone(), true, true).is_none());
            let alert = notification(result.clone(), true, false).unwrap();
            assert_eq!(alert.title, title);
            assert_eq!(alert.body, "café.zip");
            assert!(alert.actions.is_empty());
            assert_eq!(target(&alert.tag), Some(result.id));
            let retry = notification(result, true, false).unwrap();
            assert_ne!(alert.tag, retry.tag);
        }
        for status in [Status::Paused, Status::Waiting, Status::Canceled] {
            assert!(notification(outcome(status), true, false).is_none());
        }
        assert_eq!(target("unrelated"), None);
    }

    #[test]
    fn automatic_podcast_successes_are_quiet() {
        let show = Some(Uuid::new_v4());
        let mut automatic = outcome(Status::Completed);
        automatic.podcast = show;
        automatic.podcast_automatic = true;
        assert!(notification(automatic.clone(), true, false).is_none());
        automatic.status = Status::Failed;
        assert!(notification(automatic, true, false).is_some());

        let mut manual = outcome(Status::Completed);
        manual.podcast = show;
        assert!(notification(manual, true, false).is_some());
    }
}
