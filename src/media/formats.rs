use std::collections::BTreeMap;

use anyhow::{
    Context,
    Result,
    ensure,
};
use serde::{
    Deserialize,
    Serialize,
};
use serde_json::Value;

#[derive(Clone, Debug)]
pub struct Info {
    pub title: String,
    pub duration: Option<u64>,
    pub thumbnail: Option<String>,
    pub video: Vec<Choice>,
    pub audio: Vec<Choice>,
}

#[derive(Clone, Debug)]
pub struct Choice {
    pub label: String,
    pub variants: Vec<Variant>,
}

#[derive(Clone, Debug)]
pub struct Variant {
    pub label: String,
    pub selection: Selection,
}

// Keep the stable identity and exact track choices, never signed stream URLs or request headers.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Selection {
    title: Box<str>,
    item: Box<str>,
    pub(super) primary: String,
    pub(super) companion: Option<String>,
    pub(super) audio: bool,
    pub(super) ext: String,
    pub(super) bitrate: Option<u16>,
    pub(super) convert: bool,
    pub(super) transcode: bool,
    signature: String,
    tools_revision: u64,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

impl Selection {
    pub fn filename(&self) -> String {
        let title = crate::files::safe_name(&self.title[..self.title.floor_char_boundary(180)]);
        format!("{title}.{}", self.ext)
    }
    pub fn is_audio(&self) -> bool {
        self.audio
    }
    pub(crate) fn same_output(&self, other: &Self) -> bool {
        self.item == other.item
            && self.primary == other.primary
            && self.companion == other.companion
            && self.audio == other.audio
            && self.ext == other.ext
            && self.bitrate == other.bitrate
            && self.convert == other.convert
            && self.transcode == other.transcode
            && self.signature == other.signature
    }
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            !self.item.is_empty()
                && self.item.len() <= 4096
                && valid_id(&self.primary)
                && self.companion.as_deref().is_none_or(valid_id)
                && self.bitrate.is_none_or(|b| matches!(b, 128 | 192 | 256))
                && if self.audio {
                    self.companion.is_none()
                        && matches!(
                            self.ext.as_str(),
                            "opus"
                                | "ogg"
                                | "m4a"
                                | "mp3"
                                | "aac"
                                | "flac"
                                | "wav"
                                | "webm"
                                | "mka"
                        )
                } else {
                    self.bitrate.is_none()
                        && matches!(
                            self.ext.as_str(),
                            "mp4" | "webm" | "mkv" | "mov" | "flv" | "avi" | "3gp"
                        )
                },
            "Invalid media selection"
        );
        Ok(())
    }
    #[cfg(test)]
    pub(crate) fn test_video() -> Self {
        Self {
            title: "Local video".into(),
            item: "test:fixture".into(),
            primary: "test".into(),
            companion: None,
            audio: false,
            ext: "mp4".into(),
            bitrate: None,
            convert: false,
            transcode: false,
            signature: String::new(),
            tools_revision: 1,
        }
    }
}

fn field<'a>(val: &'a Value, name: &str) -> &'a str {
    val[name].as_str().unwrap_or("")
}

pub(super) fn tracks(data: &Value) -> &[Value] {
    data["formats"]
        .as_array()
        .map(Vec::as_slice)
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| std::slice::from_ref(data))
}
fn playable(f: &Value) -> bool {
    valid_id(field(f, "format_id"))
        && matches!(&f["has_drm"], Value::Null | Value::Bool(false))
        && matches!(
            field(f, "protocol"),
            "https" | "http" | "m3u8_native" | "m3u8" | "http_dash_segments" | ""
        )
        && (field(f, "acodec") != "none" || field(f, "vcodec") != "none")
}
fn audio_only(f: &Value) -> bool {
    field(f, "vcodec") == "none"
        || matches!(
            field(f, "ext"),
            "m4a" | "mp3" | "opus" | "flac" | "wav" | "aac" | "ogg"
        )
}
fn audio_ext(f: &Value) -> &str {
    match field(f, "acodec").split('.').next().unwrap_or("") {
        "mp4a" | "aac" => "m4a",
        "vorbis" => "ogg",
        "opus" => "opus",
        "mp3" => "mp3",
        "flac" => "flac",
        _ => match field(f, "ext") {
            s @ ("mp3" | "m4a" | "flac" | "wav" | "opus" | "aac" | "ogg") => s,
            _ => "mka",
        },
    }
}
pub(super) fn segmented(f: &Value) -> bool {
    !matches!(field(f, "protocol"), "http" | "https" | "") || f["fragments"].is_array()
}
impl Choice {
    fn new(label: impl Into<String>, variants: Vec<Variant>) -> Self {
        Self {
            label: label.into(),
            variants,
        }
    }
}

pub(super) fn choices(data: &Value, tools_revision: u64) -> Result<Info> {
    ensure!(
        !data["entries"].is_array() && matches!(field(data, "_type"), "" | "video"),
        "Enter a link to a single video or audio track"
    );
    ensure!(
        data["is_live"] != true && !matches!(field(data, "live_status"), "is_live" | "is_upcoming"),
        "Live streams are not supported"
    );
    let title = data["title"].as_str().unwrap_or("Media").trim();
    let title = title[..title.floor_char_boundary(512)].to_owned();
    let item = format!(
        "{}:{}",
        field(data, "extractor_key"),
        data["id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("Missing media ID")?
    );
    ensure!(item.len() <= 4096, "Media ID too long");
    let signature = |f: &Value| {
        let mut hash = blake3::Hasher::new();
        for key in [
            "ext", "vcodec", "acodec", "width", "height", "language", "fps", "protocol",
        ] {
            hash.update(f[key].to_string().as_bytes());
        }
        hash.finalize().to_hex().to_string()
    };
    let make = |f: &Value, audio, ext: &str| Selection {
        item: item.as_str().into(),
        title: title.as_str().into(),
        primary: field(f, "format_id").into(),
        companion: None,
        audio,
        ext: ext.into(),
        bitrate: None,
        convert: false,
        transcode: false,
        signature: signature(f),
        tools_revision,
    };
    // yt-dlp returns formats sorted from least to most preferred.
    let all: Vec<_> = tracks(data).iter().rev().filter(|f| playable(f)).collect();
    ensure!(all.len() <= 2048, "Too many media formats");
    let sounds: Vec<_> = all.iter().copied().filter(|f| audio_only(f)).collect();
    let mut groups = BTreeMap::<u64, Vec<Variant>>::new();
    for &f in all.iter().filter(|f| !audio_only(f)) {
        let ext = field(f, "ext");
        let mut pick = make(f, false, ext);
        if field(f, "acodec") == "none" && !sounds.is_empty() {
            let a = sounds
                .iter()
                .find(|a| {
                    matches!(
                        (ext, audio_ext(a)),
                        ("mp4", "m4a") | ("webm", "opus" | "ogg")
                    )
                })
                .copied()
                .unwrap_or(sounds[0]);
            pick.signature.push_str(&signature(a));
            pick.companion = Some(field(a, "format_id").into());
            if !matches!(
                (ext, audio_ext(a)),
                ("mp4", "m4a") | ("webm", "opus" | "ogg")
            ) {
                pick.ext = "mkv".into();
            }
        }
        let unsupported = !matches!(
            pick.ext.as_str(),
            "mp4" | "webm" | "mkv" | "mov" | "flv" | "avi" | "3gp"
        );
        if unsupported {
            pick.ext = "mkv".into();
        }
        pick.convert = segmented(f) || unsupported || pick.companion.is_some();
        let h = f["height"].as_u64().unwrap_or_default();
        let resolution = h.min(f["width"].as_u64().unwrap_or(h));
        let mut label = pick.ext.to_ascii_uppercase();
        if let Some(codec) = f["vcodec"].as_str() {
            label.push_str(&format!(" · {codec}"))
        }
        if let Some(fps) = f["fps"].as_f64() {
            label.push_str(&format!(" · {fps:.0} fps"))
        }
        if field(f, "acodec") == "none" && pick.companion.is_none() {
            label.push_str(" · No audio")
        }
        groups.entry(resolution).or_default().push(Variant {
            label,
            selection: pick,
        });
    }
    let mut video: Vec<_> = groups
        .into_iter()
        .rev()
        .map(|(h, variants)| {
            Choice::new(
                if h > 0 {
                    format!("{h}p")
                } else {
                    "Source".into()
                },
                variants,
            )
        })
        .collect();
    // Prefer a playable result with sound over a higher, silent rendition.
    let best = video
        .iter()
        .flat_map(|group| &group.variants)
        .find(|v| {
            v.selection.companion.is_some()
                || all
                    .iter()
                    .any(|f| f["format_id"] == v.selection.primary && field(f, "acodec") != "none")
        })
        .or_else(|| video.first()?.variants.first())
        .cloned();
    if let Some(best) = best {
        video.insert(0, Choice::new("Best available", vec![best]));
    }
    let mut sources = sounds;
    if sources.is_empty()
        && let Some(f) = all.iter().find(|f| field(f, "acodec") != "none")
    {
        sources.push(f)
    }
    let mut audio = Vec::new();
    if let Some(&first) = sources.first() {
        let originals = sources
            .into_iter()
            .map(|f| {
                let mut pick = make(f, true, audio_ext(f));
                pick.convert = !audio_only(f) || segmented(f) || pick.ext != field(f, "ext");
                let mut label = pick.ext.to_ascii_uppercase();
                if let Some(rate) = f["abr"].as_f64() {
                    label.push_str(&format!(" · {rate:.0} kbps"))
                }
                if let Some(language) = f["language"].as_str() {
                    label.push_str(&format!(" · {language}"))
                }
                Variant {
                    label,
                    selection: pick,
                }
            })
            .collect();
        audio.push(Choice::new("Original", originals));
        for ext in ["mp3", "m4a"] {
            let variants = [None, Some(128), Some(192), Some(256)]
                .into_iter()
                .map(|rate| {
                    let mut pick = make(first, true, ext);
                    pick.bitrate = rate;
                    pick.transcode = true;
                    pick.convert = true;
                    Variant {
                        label: rate.map_or_else(|| "Auto".into(), |n| format!("{n} kbps")),
                        selection: pick,
                    }
                })
                .collect();
            audio.push(Choice::new(ext.to_ascii_uppercase(), variants));
        }
    }
    ensure!(
        !video.is_empty() || !audio.is_empty(),
        "No supported public video or audio formats"
    );
    Ok(Info {
        title,
        video,
        audio,
        duration: data["duration"]
            .as_f64()
            .filter(|s| *s > 0.)
            .map(|v| v.round() as u64),
        thumbnail: data["thumbnail"]
            .as_str()
            .filter(|s| s.starts_with("https://") && crate::parse_url(s).is_ok())
            .map(str::to_owned),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    #[test]
    fn exact_tracks_survive_tool_updates_and_expiring_urls() {
        let mut data = json!({"id":"clip", "title":"Test", "extractor_key":"Example", "formats":[
            {"format_id":"a","ext":"m4a","acodec":"mp4a.40.2","vcodec":"none","abr":128},
            {"format_id":"b","ext":"webm","acodec":"opus","vcodec":"none","abr":160},
            {"format_id":"c","ext":"mp4","width":720,"height":1280,"acodec":"aac","vcodec":"avc1"},
            {"format_id":"d","ext":"webm","height":1080,"acodec":"none","vcodec":"vp9"},
            {"format_id":"e","ext":"mp4","height":1080,"acodec":"none","vcodec":"avc1","fps":60,"url":"https://example.test/secret"}
        ]});
        let info = choices(&data, 1).unwrap();
        assert_eq!(info.video.len(), 3);
        assert_eq!(info.video[1].label, "1080p");
        assert_eq!(info.video[2].label, "720p");
        assert_eq!(info.video[1].variants.len(), 2);
        assert!(info.video[1].variants[0].label.contains("60 fps"));
        let best = &info.video[0].variants[0].selection;
        assert_eq!(best.primary, "e");
        assert_eq!(best.companion.as_deref(), Some("a"));
        assert!(!serde_json::to_string(best).unwrap().contains("secret"));
        assert_eq!(info.audio[0].variants.len(), 2);
        assert!(!info.audio[0].variants[0].selection.transcode);
        assert_eq!(info.audio[1].variants[2].selection.bitrate, Some(192));
        assert!(info.audio[2].variants[0].selection.transcode);
        for v in info
            .video
            .iter()
            .chain(&info.audio)
            .flat_map(|group| &group.variants)
        {
            v.selection.validate().unwrap();
        }
        data["formats"][4]["url"] = json!("https://example.test/updated");
        assert!(best.same_output(&choices(&data, 2).unwrap().video[0].variants[0].selection));
        data["formats"][4]["fps"] = json!(30);
        assert!(!best.same_output(&choices(&data, 2).unwrap().video[0].variants[0].selection));
    }
    #[test]
    fn reject_playlists_live_streams_and_protected_media() {
        let data = json!({"id":"clip","format_id":"1","ext":"mp4","acodec":"aac","vcodec":"avc1"});
        let info = choices(&data, 1).unwrap();
        let original = &info.audio[0].variants[0].selection;
        assert!(original.convert && !original.transcode);
        assert_eq!(original.ext, "m4a");
        for (key, value) in [
            ("entries", json!([])),
            ("is_live", json!(true)),
            ("has_drm", json!(true)),
            ("protocol", json!("file")),
            ("format_id", json!("a/b")),
        ] {
            let mut bad = data.clone();
            bad[key] = value;
            assert!(choices(&bad, 1).is_err(), "{key}");
        }
    }
}
