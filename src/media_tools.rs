//! Resolve the media tools installed in the Brook profile.
//!
//! Use absolute paths from one verified, immutable bundle for the whole
//! operation. Installing another bundle cannot change those paths.

use std::collections::BTreeMap;
use std::fs::{
    self,
    File,
};
use std::io::Read;
use std::path::{
    Path,
    PathBuf,
};

use anyhow::{
    Context,
    Result,
    ensure,
};
use directories::ProjectDirs;
use ed25519_dalek::pkcs8::DecodePublicKey;
use ed25519_dalek::{
    Signature,
    VerifyingKey,
};
use serde::Deserialize;
use sha2::{
    Digest,
    Sha256,
};

const KEY: &str = include_str!("../assets/update.pub");
const BUNDLED: &[u8] = include_bytes!("../assets/media-catalog.json");
const BOOTSTRAP_DIGESTS: &str = include_str!("../assets/media-catalog-digests");
const MANIFEST: &str = "manifest.json";
const SIGNATURE: &str = "manifest.sig";
const MAX_MANIFEST: u64 = 32 * 1024;
const MAX_ASSET: u64 = 256 << 20;
const TOOLS_DIR: &str = "media-tools";

#[derive(Clone, Debug)]
pub struct Tools {
    pub yt_dlp: PathBuf,
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
    pub deno: PathBuf,
    pub revision: u64,
}

pub fn profile_root() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("BROOK_APP_DIR").filter(|p| !p.is_empty()) {
        return Ok(path.into());
    }
    Ok(ProjectDirs::from("", "", "brook")
        .context("No profile folder")?
        .data_dir()
        .to_owned())
}

pub fn resolve(profile: &Path) -> Result<Tools> {
    let bundle = latest(profile)?.context("Media components are not installed")?;
    bundle.verify()?;
    Ok(bundle.tools())
}

#[cfg(feature = "desktop")]
mod install;
#[cfg(feature = "desktop")]
pub use install::{
    estimate,
    install,
    installed,
    update,
};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    schema: u32,
    revision: u64,
    platforms: BTreeMap<String, Package>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Package {
    #[serde(rename = "yt-dlp")]
    yt_dlp: Asset,
    ffmpeg: Asset,
    ffprobe: Asset,
    deno: Asset,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Asset {
    url: String,
    download: Payload,
    entry: Option<Payload>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Payload {
    bytes: u64,
    sha256: String,
}

impl Payload {
    fn validate(&self) -> Result<()> {
        ensure!(
            (1..=MAX_ASSET).contains(&self.bytes)
                && self.sha256.len() == 64
                && self
                    .sha256
                    .bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')),
            "Invalid media component checksum"
        );
        Ok(())
    }

    fn verify(&self, path: &Path) -> Result<()> {
        let metadata = path.symlink_metadata()?;
        ensure!(
            metadata.is_file() && metadata.len() == self.bytes,
            "Invalid media component file"
        );
        let mut file = File::open(path)?.take(self.bytes + 1);
        let mut digest = Sha256::new();
        let mut size = 0;
        let mut buffer = vec![0; 128 * 1024];
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            size += count as u64;
            digest.update(&buffer[..count]);
        }
        ensure!(
            size == self.bytes && sha256_hex(digest) == self.sha256,
            "Media component checksum does not match"
        );
        Ok(())
    }
}

fn sha256_hex(digest: Sha256) -> String {
    use std::fmt::Write;
    let mut result = String::with_capacity(64);
    for byte in digest.finalize() {
        write!(&mut result, "{byte:02x}").unwrap();
    }
    result
}

fn executable(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

impl Asset {
    fn executable(&self) -> &Payload {
        self.entry.as_ref().unwrap_or(&self.download)
    }

    fn validate(&self, name: &str) -> Result<()> {
        let url = url::Url::parse(&self.url)?;
        ensure!(
            url.scheme() == "https"
                && url.host_str() == Some("github.com")
                && url.port().is_none()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "Invalid media component URL"
        );
        let repository = match name {
            "yt-dlp" => "/yt-dlp/yt-dlp/releases/download/",
            "deno" => "/denoland/deno/releases/download/",
            _ => "/shaka-project/static-ffmpeg-binaries/releases/download/",
        };
        let (tag, file) = url
            .path()
            .strip_prefix(repository)
            .and_then(|path| path.split_once('/'))
            .context("Unexpected media component source")?;
        ensure!(
            !tag.is_empty()
                && tag != "latest"
                && !file.is_empty()
                && !file.contains('/')
                && (self.entry.is_some() == (name == "deno"))
                && (self.entry.is_none() || file.ends_with(".zip")),
            "Invalid media component asset"
        );
        self.download.validate()?;
        if let Some(entry) = &self.entry {
            entry.validate()?;
        }
        Ok(())
    }
}

impl Package {
    fn assets(&self) -> [(&'static str, &Asset); 4] {
        [
            ("yt-dlp", &self.yt_dlp),
            ("ffmpeg", &self.ffmpeg),
            ("ffprobe", &self.ffprobe),
            ("deno", &self.deno),
        ]
    }
}

impl Catalog {
    fn authenticate(bytes: &[u8], signature: Option<&[u8]>) -> Result<Self> {
        if bytes != BUNDLED && !trusted_bootstrap_digest(bytes, BOOTSTRAP_DIGESTS) {
            let key = VerifyingKey::from_public_key_pem(KEY)?;
            let signature = signature.context("Media catalog has no signature")?;
            verify_catalog(&key, bytes, signature)?;
        }
        let catalog: Self = serde_json::from_slice(bytes)?;
        ensure!(
            catalog.schema == 1 && catalog.revision > 0,
            "Unsupported media catalog"
        );
        Ok(catalog)
    }

    fn package(&self) -> Result<&Package> {
        let platform = match (std::env::consts::OS, std::env::consts::ARCH) {
            ("macos", "aarch64") => "macos-arm64",
            ("windows", "x86_64") => "windows-x64",
            ("linux", "x86_64") => "linux-x64",
            _ => anyhow::bail!("Media downloads are unavailable for this platform"),
        };
        let package = self
            .platforms
            .get(platform)
            .context("No media package for this platform")?;
        for (name, asset) in package.assets() {
            asset.validate(name)?;
        }
        Ok(package)
    }
}

fn trusted_bootstrap_digest(bytes: &[u8], expected: &str) -> bool {
    let digest = sha256_hex(Sha256::new_with_prefix(bytes));
    expected.lines().any(|known| known == digest)
}

fn verify_catalog(key: &VerifyingKey, bytes: &[u8], signature: &[u8]) -> Result<()> {
    key.verify_strict(bytes, &Signature::from_slice(signature)?)
        .context("Invalid media catalog signature")
}

struct Bundle {
    revision: u64,
    directory: PathBuf,
    package: Package,
}

impl Bundle {
    fn tools(&self) -> Tools {
        let path = |name| self.directory.join(executable(name));
        Tools {
            yt_dlp: path("yt-dlp"),
            ffmpeg: path("ffmpeg"),
            ffprobe: path("ffprobe"),
            deno: path("deno"),
            revision: self.revision,
        }
    }

    fn verify(&self) -> Result<()> {
        for (name, asset) in self.package.assets() {
            asset
                .executable()
                .verify(&self.directory.join(executable(name)))?;
        }
        Ok(())
    }
}

fn directory(profile: &Path) -> Result<PathBuf> {
    let dir = profile.join(TOOLS_DIR);
    ensure!(
        dir.symlink_metadata()?.is_dir(),
        "Invalid media components directory"
    );
    Ok(dir.canonicalize()?)
}

fn read_small(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let metadata = path.symlink_metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= limit,
        "Invalid media catalog file"
    );
    let mut bytes = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= limit, "Media catalog is too large");
    Ok(bytes)
}

fn latest(profile: &Path) -> Result<Option<Bundle>> {
    let directory = match directory(profile) {
        Ok(dir) => dir,
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    let mut newest: Option<Bundle> = None;
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let Some((revision, suffix)) = name
            .to_str()
            .and_then(|s| s.strip_prefix("bundle-"))
            .and_then(|s| s.split_once('-'))
        else {
            continue;
        };
        let Ok(revision) = revision.parse::<u64>() else {
            continue;
        };
        if uuid::Uuid::parse_str(suffix).is_err()
            || newest.as_ref().is_some_and(|b| b.revision > revision)
        {
            continue;
        }
        let dir = entry.path();
        let Ok(manifest) = read_small(&dir.join(MANIFEST), MAX_MANIFEST) else {
            continue;
        };
        let signature = read_small(&dir.join(SIGNATURE), 64).ok();
        let Ok(catalog) = Catalog::authenticate(&manifest, signature.as_deref()) else {
            continue;
        };
        if catalog.revision != revision {
            continue;
        }
        let Ok(package) = catalog.package().cloned() else {
            continue;
        };
        let candidate = Bundle {
            revision,
            directory: dir,
            package,
        };
        // An installation repair may commit a fresh copy of the same revision.
        // Prefer a complete copy when two directories have the same revision.
        if newest.as_ref().is_none_or(|b| b.revision < revision) || candidate.verify().is_ok() {
            newest = Some(candidate);
        }
    }
    Ok(newest)
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::{
        Signer,
        SigningKey,
    };

    use super::*;

    #[test]
    fn bundled_catalog_matches_all_release_targets() -> Result<()> {
        let catalog = Catalog::authenticate(BUNDLED, None)?;
        assert!(trusted_bootstrap_digest(BUNDLED, BOOTSTRAP_DIGESTS));
        assert_eq!(
            catalog
                .platforms
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["linux-x64", "macos-arm64", "windows-x64"]
        );
        for package in catalog.platforms.values() {
            for (name, asset) in package.assets() {
                asset.validate(name)?;
            }
        }
        assert!(Catalog::authenticate(b"{}", None).is_err());
        Ok(())
    }

    #[test]
    fn a_new_bootstrap_digest_does_not_invalidate_old_catalogs() {
        let previous = b"previous catalog";
        let updated = b"updated catalog";
        let digest = |body: &[u8]| sha256_hex(Sha256::new_with_prefix(body));
        let trusted = format!("{}\n{}\n", digest(previous), digest(updated));
        assert!(trusted_bootstrap_digest(previous, &trusted));
        assert!(trusted_bootstrap_digest(updated, &trusted));
        assert!(!trusted_bootstrap_digest(b"unknown catalog", &trusted));
    }

    #[test]
    fn rejects_changed_catalog_and_signature_from_another_key() -> Result<()> {
        let trusted = SigningKey::from_bytes(&[1; 32]);
        let other = SigningKey::from_bytes(&[2; 32]);
        let signature = trusted.sign(BUNDLED).to_bytes();
        verify_catalog(&trusted.verifying_key(), BUNDLED, &signature)?;
        assert!(verify_catalog(&trusted.verifying_key(), b"{}", &signature).is_err());
        assert!(verify_catalog(&other.verifying_key(), BUNDLED, &signature).is_err());
        Ok(())
    }

    #[test]
    fn checks_installed_payload_bytes_even_when_size_matches() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("tool");
        let bytes = b"media tool";
        fs::write(&path, bytes)?;
        let payload = Payload {
            bytes: bytes.len() as u64,
            sha256: sha256_hex(Sha256::new_with_prefix(bytes)),
        };
        payload.verify(&path)?;
        fs::write(&path, b"wrong tool")?;
        assert!(payload.verify(&path).is_err());
        Ok(())
    }
}
