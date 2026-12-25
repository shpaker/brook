//! Public media support. Classifying a URL never contacts a server.
mod fetch;
mod formats;
mod process;

use std::sync::atomic::{
    AtomicBool,
    Ordering,
};

use anyhow::{
    Result,
    ensure,
};
pub(crate) use fetch::fetch;
pub use formats::{
    Choice,
    Info,
    Selection,
    Variant,
};
#[cfg(feature = "desktop")]
pub(crate) use process::probe_tools;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Invalid,
    File,
    Media,
    Unknown,
}

pub fn classify(input: &str) -> Kind {
    let Ok(url) = crate::http::media_url(input) else {
        return Kind::Invalid;
    };
    let path = url.path().to_ascii_lowercase();
    let host = url.host_str().unwrap_or_default();
    let site = |domain: &str| {
        host == domain || host.strip_suffix(domain).is_some_and(|s| s.ends_with('.'))
    };
    if let Some((_, ext)) = path.rsplit_once('.')
        && matches!(
            ext,
            "zip"
                | "tar"
                | "gz"
                | "xz"
                | "bz2"
                | "7z"
                | "rar"
                | "iso"
                | "dmg"
                | "pkg"
                | "deb"
                | "rpm"
                | "exe"
                | "msi"
                | "pdf"
                | "txt"
                | "docx"
                | "epub"
                | "jpg"
                | "jpeg"
                | "png"
                | "webp"
                | "gif"
                | "svg"
                | "csv"
                | "json"
                | "mp4"
                | "webm"
                | "mkv"
                | "mov"
                | "mp3"
                | "aac"
                | "m4a"
                | "flac"
                | "wav"
                | "ogg"
                | "opus"
        )
    {
        return Kind::File;
    }
    let parts: Vec<_> = path.split('/').filter(|s| !s.is_empty()).collect();
    let param = |name| {
        url.query_pairs()
            .any(|(key, value)| key == name && !value.is_empty())
    };
    let known = match parts.as_slice() {
        ["watch"] if site("youtube.com") || site("youtube-nocookie.com") => param("v"),
        ["shorts" | "embed" | "live", _, ..]
            if site("youtube.com") || site("youtube-nocookie.com") =>
        {
            true
        }
        [_] if site("youtu.be")
            || site("vm.tiktok.com")
            || site("vt.tiktok.com")
            || site("fb.watch")
            || site("dai.ly") =>
        {
            true
        }
        ["p" | "reel" | "reels" | "tv", _, ..] if site("instagram.com") => true,
        [_, "video", _, ..] | ["t", _, ..] if site("tiktok.com") => true,
        [_, "status", _, ..] if site("twitter.com") || site("x.com") => true,
        [id, ..] if site("vk.com") || site("vkvideo.ru") => {
            id.starts_with("video") || id.starts_with("clip")
        }
        ["video", _, ..] if site("dailymotion.com") || site("rutube.ru") || site("vimeo.com") => {
            true
        }
        [id, ..] if site("vimeo.com") => id.bytes().all(|b| b.is_ascii_digit()),
        ["watch"] if site("facebook.com") => param("v"),
        ["reel", _, ..] | [_, "videos", _, ..] if site("facebook.com") => true,
        ["videos", _, ..] | [_, "clip", _, ..] if site("twitch.tv") => true,
        [_, _] if site("soundcloud.com") => true,
        ["r", _, "comments", _, ..] if site("reddit.com") => true,
        _ => path.ends_with(".m3u8") || path.ends_with(".mpd"),
    };
    if known { Kind::Media } else { Kind::Unknown }
}

/// Run off the UI thread. A suggestion from the clipboard alone is not consent to analyze.
pub fn analyze(url: &str, stop: &AtomicBool) -> Result<Info> {
    let url = crate::http::media_url(url)?;
    ensure!(!stop.load(Ordering::Relaxed), "Stopped");
    let tools = crate::media_tools::resolve(&crate::media_tools::profile_root()?)?;
    let data = process::inspect(&tools, url.as_str(), || stop.load(Ordering::Relaxed))?;
    formats::choices(&data, tools.revision)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recognize_only_media_paths() {
        for (link, wanted) in [
            ("https://youtu.be/123", Kind::Media),
            ("https://www.youtube.com/watch?v=abc&list=1", Kind::Media),
            ("https://instagram.com/reel/123/", Kind::Media),
            ("https://instagram.com/profile", Kind::Unknown),
            ("https://notyoutube.com/watch?v=123", Kind::Unknown),
            ("https://x.com/u/status/123", Kind::Media),
            ("https://example.org/a.MP4?redirect=youtube.com", Kind::File),
            ("https://youtube.com/file.zip", Kind::File),
            ("https://short.example/q", Kind::Unknown),
            ("file:///tmp/test", Kind::Invalid),
            ("https://bad:pass@youtube.com/watch?v=x", Kind::Invalid),
        ] {
            assert_eq!(classify(link), wanted, "{link}");
        }
    }
}
