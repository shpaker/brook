use chrono::{
    DateTime,
    Local,
};

use super::{
    Download,
    Snapshot,
    Status,
    tray,
};

pub(super) fn bytes(n: u64) -> String {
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
pub(super) fn time(sec: u64) -> String {
    match sec {
        0..60 => format!("{sec}s"),
        60..3600 => format!("{}m {}s", sec / 60, sec % 60),
        _ => format!("{}h {}m", sec / 3600, (sec / 60) % 60),
    }
}
pub(super) fn date(ts: u64, full: bool) -> String {
    DateTime::from_timestamp(ts as i64, 0)
        .map(|d| {
            d.with_timezone(&Local)
                .format(if full { "%b %e, %Y · %H:%M" } else { "%b %e" })
                .to_string()
        })
        .unwrap_or_default()
}
pub(super) fn verifying(d: &Download) -> bool {
    d.status == Status::Downloading && d.parts > 0 && d.saved == d.parts
}

pub(super) fn label(d: &Download) -> &'static str {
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
pub(super) fn primary(d: &Download) -> (&'static str, &'static str) {
    match d.status {
        Status::Canceled | Status::Completed if d.missing || d.status == Status::Canceled => {
            ("rotate-ccw", "Download again")
        }
        Status::Completed if cfg!(target_os = "macos") => ("search", "Show in Finder"),
        Status::Completed => ("folder-open", "Show in folder"),
        status if status.resumable() && d.needs_restart => ("rotate-ccw", "Restart…"),
        Status::Paused | Status::Interrupted => ("play", "Resume"),
        Status::Failed => ("rotate-ccw", "Retry"),
        Status::Pausing => ("pause", "Pausing…"),
        _ => ("pause", "Pause"),
    }
}
pub(super) fn percent(d: &Download) -> Option<f32> {
    d.total
        .filter(|&n| n > 0)
        .map(|n| (d.bytes as f32 / n as f32).min(1.))
}
pub(super) fn wrappable(value: &str) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    value.graphemes(true).collect::<Vec<_>>().join("\u{200b}")
}
pub(super) fn description(d: &Download, metadata: &str) -> String {
    if d.status.queued() && d.status != Status::Queued
        || d.status == Status::Completed && !d.missing && !d.inaccessible
    {
        format!("{}  ·  {metadata}", label(d))
    } else {
        metadata.to_owned()
    }
}

pub(super) fn meta(d: &Download) -> String {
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
        fields.push(if d.media.is_some() && d.total.is_none() {
            format!("{} transferred", bytes(d.bytes))
        } else {
            format!("{} of {size}", bytes(d.bytes))
        });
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

#[derive(Default, Debug, PartialEq, Eq)]
pub(super) struct Summary {
    active: usize,
    speed: u64,
    paused: usize,
    error: bool,
}

impl Summary {
    pub fn from_snapshot(state: &Snapshot) -> Self {
        let mut summary = Self::default();
        for row in state.downloads.queued() {
            if row.status.busy() {
                summary.active += 1;
                summary.speed = summary.speed.saturating_add(row.speed);
            } else {
                summary.paused += 1;
            }
            summary.error |= row.unsaved || row.status == Status::Interrupted;
        }
        summary.error |= state
            .recent()
            .first()
            .is_some_and(|d| d.status == Status::Failed);
        summary
    }

    pub fn speed(&self) -> Option<String> {
        (self.active > 0).then(|| format!("{}/s", bytes(self.speed)))
    }

    pub fn status(&self) -> tray::Status {
        use tray::IconState::*;
        let (icon, mut text) = if let Some(speed) = self.speed() {
            (Active, format!("{} active · {speed}", self.active))
        } else if self.paused > 0 {
            (Paused, format!("{} paused", self.paused))
        } else {
            (Idle, "No active downloads".to_string())
        };
        if self.error {
            text.push_str(" · Needs attention");
        }
        tray::Status {
            icon: if self.error { Error } else { icon },
            text,
        }
    }
}

#[cfg(test)]
mod tests {
    use tray::IconState;

    use super::*;

    #[test]
    fn header_and_tray_share_speed_and_state() {
        let mut summary = Summary::default();
        assert_eq!(summary.status().icon, IconState::Idle);
        summary.paused = 2;
        assert_eq!(summary.status().icon, IconState::Paused);
        assert!(summary.speed().is_none());
        summary.active = 1;
        summary.speed = 1536;
        assert_eq!(summary.status().icon, IconState::Active);
        assert_eq!(summary.status().text, "1 active · 1.5 KiB/s");
        summary.error = true;
        assert_eq!(summary.status().icon, IconState::Error);
        assert!(summary.status().text.contains(&summary.speed().unwrap()));
    }
}
