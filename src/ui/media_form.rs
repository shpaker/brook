use std::io::Cursor;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{
    Result,
    ensure,
};
use brook::media::{
    Choice,
    Info,
    Selection,
};
use gpui::{
    Image,
    ImageFormat,
};

use super::Uuid;

pub(super) const PREVIEW_WIDTH: u32 = 96;
pub(super) const PREVIEW_HEIGHT: u32 = 64;

pub(super) enum Stage {
    Address,
    Install(Uuid),
    Analyze(Uuid),
    Ready(Box<Options>),
    Replay(Selection),
}

impl Stage {
    pub fn selection(&self) -> Option<&Selection> {
        match self {
            Self::Ready(options) => options.selection(),
            Self::Replay(selection) => Some(selection),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Picker {
    Quality,
    Variant,
}

pub(super) struct Options {
    pub id: Uuid,
    pub info: Info,
    pub thumbnail: Option<Arc<Image>>,
    pub audio: bool,
    pub advanced: bool,
    pub picker: Option<Picker>,
    video_pick: (usize, usize),
    audio_pick: (usize, usize),
}

impl Options {
    pub fn new(id: Uuid, info: Info) -> Self {
        Self {
            audio: info.video.is_empty(),
            id,
            info,
            thumbnail: None,
            advanced: false,
            picker: None,
            video_pick: (0, 0),
            audio_pick: (0, 0),
        }
    }

    pub fn choices(&self) -> &[Choice] {
        if self.audio {
            &self.info.audio
        } else {
            &self.info.video
        }
    }

    pub fn picked(&self) -> (usize, usize) {
        if self.audio {
            self.audio_pick
        } else {
            self.video_pick
        }
    }

    pub fn selection(&self) -> Option<&Selection> {
        let (choice, variant) = self.picked();
        Some(&self.choices().get(choice)?.variants.get(variant)?.selection)
    }

    pub fn set_mode(&mut self, audio: bool) {
        let available = if audio {
            !self.info.audio.is_empty()
        } else {
            !self.info.video.is_empty()
        };
        if available {
            self.audio = audio;
            self.picker = None;
        }
    }

    pub fn pick(&mut self, picker: Picker, index: usize) {
        if self.picker != Some(picker) {
            return;
        }
        let (choice, variant) = self.picked();
        let picks = match picker {
            Picker::Quality if index < self.choices().len() => {
                (index, if index == choice { variant } else { 0 })
            }
            Picker::Variant
                if self
                    .choices()
                    .get(choice)
                    .is_some_and(|c| index < c.variants.len()) =>
            {
                (choice, index)
            }
            _ => return,
        };
        if self.audio {
            self.audio_pick = picks
        } else {
            self.video_pick = picks
        }
        self.picker = None;
    }
}

// A publisher controls the thumbnail URL. Fetch only HTTPS from a public
// address, without redirects or any browser credentials, and keep it optional.
pub(super) fn thumbnail(raw: &str) -> Result<Arc<Image>> {
    let url = brook::parse_url(raw)?;
    ensure!(
        url.scheme() == "https" && url.port().is_none(),
        "Unsupported thumbnail URL"
    );
    let host = url
        .domain()
        .ok_or_else(|| anyhow::anyhow!("Unsupported thumbnail host"))?;
    let data = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let addresses: Vec<_> =
                tokio::time::timeout(Duration::from_secs(2), tokio::net::lookup_host((host, 443)))
                    .await??
                    .filter(|addr| public_address(addr.ip()))
                    .collect();
            ensure!(!addresses.is_empty(), "Unsupported thumbnail address");
            let client = reqwest::Client::builder()
                .https_only(true)
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .resolve_to_addrs(host, &addresses)
                .timeout(Duration::from_secs(4))
                .build()?;
            let mut response = client.get(url.clone()).send().await?;
            const LIMIT: usize = 1 << 20;
            ensure!(
                response.status() == reqwest::StatusCode::OK
                    && response.content_length().is_none_or(|n| n <= LIMIT as u64),
                "Thumbnail unavailable"
            );
            let mut data = Vec::new();
            while let Some(chunk) = response.chunk().await? {
                ensure!(data.len() + chunk.len() <= LIMIT, "Thumbnail too large");
                data.extend_from_slice(&chunk);
            }
            Ok::<_, anyhow::Error>(data)
        })?;
    let mut reader = image::ImageReader::new(Cursor::new(data)).with_guessed_format()?;
    ensure!(
        matches!(
            reader.format(),
            Some(image::ImageFormat::Png | image::ImageFormat::Jpeg | image::ImageFormat::WebP)
        ),
        "Unsupported thumbnail format"
    );
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(2048);
    limits.max_image_height = Some(2048);
    limits.max_alloc = Some(24 << 20);
    reader.limits(limits);
    let decoded = reader.decode()?;
    let (width, height) = (PREVIEW_WIDTH * 2, PREVIEW_HEIGHT * 2);
    let scaled = decoded.thumbnail(width, height).into_rgba8();
    let mut fitted = image::RgbaImage::new(width, height);
    image::imageops::overlay(
        &mut fitted,
        &scaled,
        i64::from((width - scaled.width()) / 2),
        i64::from((height - scaled.height()) / 2),
    );
    let mut png = Cursor::new(Vec::new());
    fitted.write_to(&mut png, image::ImageFormat::Png)?;
    Ok(Arc::new(Image::from_bytes(
        ImageFormat::Png,
        png.into_inner(),
    )))
}

fn public_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_documentation()
                && a > 0
                && a < 224
                && !(a == 100 && (64..128).contains(&b))
                && !(a == 192 && b == 0 && c == 0)
                && !(a == 198 && (18..=19).contains(&b))
        }
        IpAddr::V6(ip) => ip.to_ipv4_mapped().map_or_else(
            || {
                let [a, b, ..] = ip.segments();
                a & 0xe000 == 0x2000 && a != 0x2002 && (a, b) != (0x2001, 0x0db8)
            },
            |mapped| public_address(IpAddr::V4(mapped)),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnail_addresses_exclude_local_networks() {
        for address in [
            "127.0.0.1",
            "10.8.9.4",
            "169.254.1.1",
            "100.67.0.1",
            "198.18.0.1",
            "::1",
            "fc00::1",
            "::ffff:192.168.1.2",
            "2002:c0a8:101::1",
        ] {
            assert!(!public_address(address.parse().unwrap()), "{address}");
        }
        for address in ["1.1.1.1", "2606:4700:4700::1111"] {
            assert!(public_address(address.parse().unwrap()), "{address}");
        }
    }
}
