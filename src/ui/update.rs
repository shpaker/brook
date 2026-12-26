//! Signed release checks. No executable paths or URLs come from the release JSON.
use std::fs::{
    self,
    File,
};
use std::io::{
    Read,
    Seek,
    Write,
};
use std::path::{
    Path,
    PathBuf,
};
use std::time::Duration;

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
use reqwest::{
    Client,
    Url,
    redirect,
};
use semver::Version;
use serde::Deserialize;
use sha2::{
    Digest,
    Sha256,
};

const CURRENT: &str = env!("CARGO_PKG_VERSION");
const KEY: &str = include_str!("../../assets/update.pub");
const LATEST: &str = "https://api.github.com/repos/shpaker/brook/releases/latest";
const MAX_ARCHIVE: u64 = 128 << 20;
const PLATFORMS: [&str; 3] = ["macos-arm64.zip", "windows-x64.zip", "linux-x64.tar.gz"];

pub(super) enum State {
    Idle,
    Checking,
    Current,
    Ready(Package),
    Installing,
    RestartRequired,
    CheckFailed(CheckError),
    Error(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CheckError {
    Setup,
    Unsupported,
    Network,
    Response,
    Verification,
    Cache,
}

impl CheckError {
    pub fn message(self) -> &'static str {
        match self {
            Self::Setup => "Could not start the update check. Try restarting Brook.",
            Self::Unsupported => "This build of Brook does not support in-app updates.",
            Self::Network => {
                "Could not download the update from GitHub. Check your connection and retry."
            }
            Self::Response => "GitHub returned an unexpected update response. Try again later.",
            Self::Verification => "Brook could not verify the downloaded update. Try again later.",
            Self::Cache => {
                "Could not save the update. Check free disk space and permissions for Brook's data folder."
            }
        }
    }
}

pub(super) struct Package {
    pub version: Version,
    cache: File,
    digest: String,
}

fn profile() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("BROOK_APP_DIR").filter(|p| !p.is_empty()) {
        return Ok(dir.into());
    }
    Ok(ProjectDirs::from("", "", "brook")
        .context("No profile")?
        .data_dir()
        .to_owned())
}

fn preference() -> Result<PathBuf> {
    Ok(profile()?.join("automatic-updates-off"))
}

pub(super) fn automatic() -> bool {
    preference().is_ok_and(|p| {
        p.symlink_metadata()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    })
}

pub(super) fn set_automatic(enabled: bool) -> Result<()> {
    let path = preference()?;
    if enabled {
        ensure!(
            path.symlink_metadata()?.is_file() && path.metadata()?.len() == 0,
            "Invalid preference"
        );
        fs::remove_file(path)?;
    } else {
        File::create_new(path)?.sync_all()?;
    }
    Ok(())
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    prerelease: bool,
    draft: bool,
}

impl Release {
    fn newer(&self, current: &str) -> Result<Option<Version>> {
        let version = Version::parse(
            self.tag_name
                .strip_prefix('v')
                .context("Unexpected release tag")?,
        )?;
        Ok((!self.prerelease
            && !self.draft
            && version.pre.is_empty()
            && version.build.is_empty()
            && version > Version::parse(current)?)
        .then_some(version))
    }
}

fn platform() -> Result<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Ok(PLATFORMS[0]),
        ("windows", "x86_64") => Ok(PLATFORMS[1]),
        ("linux", "x86_64") => Ok(PLATFORMS[2]),
        _ => anyhow::bail!("Updates are unavailable for this platform"),
    }
}

fn trusted(url: &Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && matches!(
            url.host_str(),
            Some(
                "github.com"
                    | "api.github.com"
                    | "release-assets.githubusercontent.com"
                    | "objects.githubusercontent.com"
            )
        )
}

async fn get(client: &Client, url: &str, limit: u64) -> Result<Vec<u8>, CheckError> {
    let url = Url::parse(url).map_err(|_| CheckError::Response)?;
    if !trusted(&url) {
        return Err(CheckError::Response);
    }
    let res = client
        .get(url)
        .send()
        .await
        .map_err(|_| CheckError::Network)?;
    read_response(res, limit).await
}

async fn read_response(mut res: reqwest::Response, limit: u64) -> Result<Vec<u8>, CheckError> {
    if res.status() != reqwest::StatusCode::OK || res.content_length().is_some_and(|n| n > limit) {
        return Err(CheckError::Response);
    }
    let mut body = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|_| CheckError::Network)? {
        if body.len() as u64 + chunk.len() as u64 > limit {
            return Err(CheckError::Response);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn signed_digest(
    key: &VerifyingKey,
    manifest: &[u8],
    signature: &[u8],
    name: &str,
) -> Result<String> {
    key.verify_strict(manifest, &Signature::from_slice(signature)?)?;
    let mut found = None;
    for line in std::str::from_utf8(manifest)?.lines() {
        let (hash, file) = line.split_once("  ").context("Bad update manifest")?;
        ensure!(
            hash.len() == 64 && hash.bytes().all(|c| c.is_ascii_hexdigit()),
            "Invalid checksum"
        );
        if file == name {
            ensure!(found.is_none(), "Duplicate checksum");
            found = Some(hash.to_owned());
        }
    }
    found.context("Missing release checksum")
}

fn checksum(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut result = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        write!(result, "{byte:02x}").unwrap();
    }
    result
}

fn verify(bytes: &[u8], digest: &str) -> Result<()> {
    ensure!(
        !bytes.is_empty() && checksum(bytes) == digest,
        "Invalid update checksum"
    );
    Ok(())
}

fn cache_update(dir: &Path, bytes: &[u8]) -> Result<File, CheckError> {
    // Keep only an anonymous file descriptor. Even a cache directory replacement
    // cannot change the path used by the installer, and quitting clears it.
    let cache_error = |_| CheckError::Cache;
    fs::create_dir_all(dir).map_err(cache_error)?;
    let mut cache = tempfile::tempfile_in(dir).map_err(cache_error)?;
    cache.write_all(bytes).map_err(cache_error)?;
    cache.sync_all().map_err(cache_error)?;
    Ok(cache)
}

pub(super) fn check() -> Result<Option<Package>, CheckError> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| CheckError::Setup)?
        .block_on(async {
            let client = Client::builder()
                .https_only(true)
                .user_agent(concat!("Brook/", env!("CARGO_PKG_VERSION")))
                .timeout(Duration::from_secs(180))
                .connect_timeout(Duration::from_secs(12))
                .retry(reqwest::retry::never())
                .redirect(redirect::Policy::custom(|attempt| {
                    if attempt.previous().len() < 5 && trusted(attempt.url()) {
                        attempt.follow()
                    } else {
                        attempt.stop()
                    }
                }))
                .build()
                .map_err(|_| CheckError::Setup)?;
            let platform = platform().map_err(|_| CheckError::Unsupported)?;
            let release: Release = serde_json::from_slice(&get(&client, LATEST, 1 << 20).await?)
                .map_err(|_| CheckError::Response)?;
            let Some(version) = release.newer(CURRENT).map_err(|_| CheckError::Response)? else {
                return Ok(None);
            };
            let base = format!("https://github.com/shpaker/brook/releases/download/v{version}");
            let name = format!("Brook-{version}-{platform}");
            let manifest = get(&client, &format!("{base}/SHA256SUMS"), 4096).await?;
            let signature = get(&client, &format!("{base}/SHA256SUMS.sig"), 64).await?;
            let digest = signed_digest(
                &VerifyingKey::from_public_key_pem(KEY).map_err(|_| CheckError::Verification)?,
                &manifest,
                &signature,
                &name,
            )
            .map_err(|_| CheckError::Verification)?;
            let bytes = get(&client, &format!("{base}/{name}"), MAX_ARCHIVE).await?;
            verify(&bytes, &digest).map_err(|_| CheckError::Verification)?;
            let dir = profile().map_err(|_| CheckError::Cache)?.join("updates");
            let cache = cache_update(&dir, &bytes)?;
            Ok(Some(Package {
                version,
                cache,
                digest,
            }))
        })
}

pub(super) fn installation() -> Result<file_id::FileId> {
    let exe = std::env::current_exe()?.canonicalize()?;
    #[cfg(windows)]
    let _ = cleanup_windows(&exe, &profile()?.join("update-backup"));
    Ok(file_id::get_file_id(exe)?)
}

#[derive(Debug)]
pub(super) struct Restore(pub PathBuf);

impl std::fmt::Display for Restore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Could not restore Brook. Your previous version is at {}",
            self.0.display()
        )
    }
}
impl std::error::Error for Restore {}

pub(super) fn install(mut package: Package, expected: Option<file_id::FileId>) -> Result<PathBuf> {
    let mut bytes = Vec::new();
    package.cache.rewind()?;
    package
        .cache
        .take(MAX_ARCHIVE + 1)
        .read_to_end(&mut bytes)?;
    verify(&bytes, &package.digest)?;
    let exe = std::env::current_exe()?.canonicalize()?;
    let target = target(&exe)?;
    let dir = target.parent().context("No installation folder")?;
    let stage = tempfile::Builder::new()
        .prefix(".brook-update-")
        .tempdir_in(dir)?;
    let next = unpack(&bytes, stage.path(), &package.version)?;
    ensure!(
        expected == Some(file_id::get_file_id(&exe)?),
        "The installation has changed"
    );
    #[cfg(windows)]
    {
        let marker = profile()?.join("update-backup");
        let mut state = tempfile::NamedTempFile::new_in(profile()?)?;
        let name = stage
            .path()
            .file_name()
            .and_then(|n| n.to_str())
            .context("Invalid update folder")?;
        serde_json::to_writer(
            &mut state,
            &(name, expected.unwrap(), file_id::get_file_id(&next)?),
        )?;
        state.as_file().sync_all()?;
        state.persist_noclobber(&marker)?;
        if let Err(e) = replace(&next, target) {
            if e.is::<Restore>() {
                // Both installation and rollback failed. Preserve the only backup.
                let _ = stage.keep();
            } else {
                let _ = fs::remove_file(marker);
            }
            return Err(e);
        }
    }
    #[cfg(not(windows))]
    replace(&next, target)?;
    Ok(target.to_path_buf())
}

#[cfg(target_os = "macos")]
fn target(exe: &Path) -> Result<&Path> {
    ensure!(
        exe.ends_with("Brook.app/Contents/MacOS/brook"),
        "Install Brook.app to enable updates"
    );
    exe.ancestors().nth(3).context("Invalid bundle")
}
#[cfg(not(target_os = "macos"))]
fn target(exe: &Path) -> Result<&Path> {
    ensure!(
        exe.ends_with(if cfg!(windows) { "brook.exe" } else { "brook" }),
        "Unexpected executable name"
    );
    Ok(exe)
}

// Extract only known payload files to fresh paths. Never honor archive links,
// Windows alternate streams, permissions or metadata paths.
fn copy(mut reader: impl Read, path: &Path) -> Result<()> {
    fs::create_dir_all(path.parent().context("Invalid payload")?)?;
    let mut out = File::create_new(path)?;
    let limit = 256 << 20;
    let n = std::io::copy(&mut reader.by_ref().take(limit + 1), &mut out)?;
    ensure!(n > 0 && n <= limit, "Invalid payload size");
    out.sync_all()?;
    Ok(())
}

#[cfg(unix)]
fn executable(file: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(file, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn unpack(bytes: &[u8], dir: &Path, _version: &Version) -> Result<PathBuf> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(bytes));
    let out = dir.join("brook");
    for entry in archive.entries()? {
        let entry = entry?;
        ensure!(entry.header().entry_type().is_file(), "Invalid tar member");
        let path = entry.path()?.into_owned();
        match path.to_str() {
            Some("brook") => copy(entry, &out)?,
            Some("LICENSE" | "GPUI-LICENSE") => {}
            _ => anyhow::bail!("Unknown tar member"),
        }
    }
    executable(&out)?;
    Ok(out)
}

#[cfg(not(target_os = "linux"))]
fn unpack(bytes: &[u8], dir: &Path, _version: &Version) -> Result<PathBuf> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))?;
    for idx in 0..archive.len() {
        let entry = archive.by_index(idx)?;
        let name = entry.name()?.to_string();
        ensure!(
            entry.enclosed_name().is_some() && !entry.is_symlink(),
            "Invalid zip member"
        );
        #[cfg(target_os = "macos")]
        {
            if entry.is_dir() || name.rsplit('/').next().is_some_and(|s| s.starts_with("._")) {
                continue;
            }
            ensure!(
                matches!(
                    name.as_str(),
                    "Brook.app/Contents/MacOS/brook"
                        | "Brook.app/Contents/Info.plist"
                        | "Brook.app/Contents/_CodeSignature/CodeResources"
                        | "Brook.app/Contents/Resources/LICENSE"
                        | "Brook.app/Contents/Resources/GPUI-LICENSE"
                ),
                "Unknown bundle member"
            );
        }
        #[cfg(not(target_os = "macos"))]
        match name.as_str() {
            "brook.exe" => {}
            "LICENSE" | "GPUI-LICENSE" => continue,
            _ => anyhow::bail!("Unknown zip member"),
        }
        copy(entry, &dir.join(name))?;
    }
    #[cfg(target_os = "macos")]
    {
        let app = dir.join("Brook.app");
        executable(&app.join("Contents/MacOS/brook"))?;
        let info = app.join("Contents/Info.plist");
        for (key, value) in [
            ("CFBundleIdentifier", "org.shpaker.brook".to_owned()),
            ("CFBundleVersion", _version.to_string()),
        ] {
            let result = std::process::Command::new("/usr/bin/plutil")
                .args(["-extract", key, "raw", "-o", "-"])
                .arg(&info)
                .output()?;
            ensure!(
                result.status.success() && String::from_utf8(result.stdout)?.trim() == value,
                "Unexpected bundle identity"
            );
        }
        ensure!(
            std::process::Command::new("/usr/bin/codesign")
                .args(["--verify", "--strict"])
                .arg(&app)
                .status()?
                .success(),
            "Invalid bundle signature"
        );
        Ok(app)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let out = dir.join("brook.exe");
        ensure!(out.is_file(), "Missing executable");
        Ok(out)
    }
}

#[cfg(target_os = "macos")]
fn replace(next: &Path, current: &Path) -> Result<()> {
    use rustix::fs::{
        CWD,
        RenameFlags,
        renameat_with,
    };
    // After exchange TempDir will remove the old bundle recursively. Avoid
    // discarding unrelated data stored there, including unfinished downloads.
    fn check_contents(current: &Path, next: &Path) -> Result<()> {
        for entry in fs::read_dir(current)? {
            let entry = entry?;
            let ty = entry.file_type()?;
            // Finder metadata and AppleDouble sidecars accompany normal bundles.
            let name = entry.file_name();
            if ty.is_file()
                && (name == ".DS_Store"
                    || name
                        .to_str()
                        .and_then(|n| n.strip_prefix("._"))
                        .is_some_and(|n| !matches!(n, "" | "." | "..") && next.join(n).exists()))
            {
                continue;
            }
            let other = next.join(name);
            let replacement = other.symlink_metadata()?.file_type();
            ensure!(
                ty == replacement && (ty.is_file() || ty.is_dir()),
                "Unexpected bundle contents"
            );
            if ty.is_dir() {
                check_contents(&entry.path(), &other)?;
            }
        }
        Ok(())
    }
    check_contents(current, next)?;
    renameat_with(CWD, next, CWD, current, RenameFlags::EXCHANGE)?;
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn replace(next: &Path, current: &Path) -> Result<()> {
    fs::rename(next, current)?;
    Ok(())
}

// Only the next launch can remove a previous running image. Never scan for
// similarly named files or accept an arbitrary path from the cleanup marker.
#[cfg(any(windows, test))]
fn cleanup_windows(exe: &Path, marker: &Path) -> Result<()> {
    let (name, id, installed): (String, file_id::FileId, file_id::FileId) =
        serde_json::from_slice(&fs::read(marker)?)?;
    let current = file_id::get_file_id(exe)?;
    ensure!(
        (current == installed || current == id) && id != installed,
        "Unexpected installation"
    );
    let suffix = name
        .strip_prefix(".brook-update-")
        .context("Bad update path")?;
    ensure!(
        !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_alphanumeric()),
        "Bad update path"
    );
    let dir = exe.parent().context("Missing parent")?.join(name);
    let old = dir.join("previous.exe");
    let (obsolete, expected) = if current == id {
        // Interrupted before the first move, or immediately after rollback.
        ensure!(!old.try_exists()?, "Unexpected backup");
        (dir.join("brook.exe"), installed)
    } else {
        (old, id)
    };
    if obsolete.try_exists()? {
        ensure!(
            dir.symlink_metadata()?.is_dir()
                && obsolete.symlink_metadata()?.is_file()
                && file_id::get_file_id(&obsolete)? == expected,
            "Unrecognized update file"
        );
        fs::remove_file(obsolete)?;
    }
    let _ = fs::remove_dir(dir);
    fs::remove_file(marker)?;
    Ok(())
}

#[cfg(windows)]
fn replace(next: &Path, current: &Path) -> Result<()> {
    // Windows permits a running image to be renamed but not unlinked.
    let old = next.with_file_name("previous.exe");
    fs::rename(current, &old)?;
    let move_new = |src: &Path| -> Result<()> {
        use std::os::windows::ffi::OsStrExt;

        use windows_sys::Win32::Storage::FileSystem::MoveFileW;
        let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
        let (from, to) = (wide(src), wide(current));
        // SAFETY: both UTF-16 paths are terminated and live across the call.
        if unsafe { MoveFileW(from.as_ptr(), to.as_ptr()) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(())
    };
    if let Err(e) = move_new(next) {
        move_new(&old).context(Restore(old))?;
        return Err(e);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::{
        Signer,
        SigningKey,
    };
    use wiremock::matchers::path;
    use wiremock::{
        Mock,
        MockServer,
        ResponseTemplate,
    };

    use super::*;

    #[tokio::test]
    async fn rejects_invalid_update_responses() {
        let server = MockServer::start().await;
        let client = Client::builder().no_proxy().build().unwrap();
        for (route, template, expected) in [
            (
                "/missing",
                ResponseTemplate::new(404),
                Err(CheckError::Response),
            ),
            (
                "/oversized",
                ResponseTemplate::new(200).set_body_bytes(b"large"),
                Err(CheckError::Response),
            ),
            (
                "/valid",
                ResponseTemplate::new(200).set_body_bytes(b"data"),
                Ok(b"data".to_vec()),
            ),
        ] {
            Mock::given(path(route))
                .respond_with(template)
                .mount(&server)
                .await;
            let response = client
                .get(format!("{}{route}", server.uri()))
                .send()
                .await
                .unwrap();
            assert_eq!(read_response(response, 4).await, expected);
        }
    }

    #[test]
    fn reports_an_unavailable_update_cache() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().join("updates");
        fs::write(&dir, b"keep")?;
        assert!(matches!(
            cache_update(&dir, b"data"),
            Err(CheckError::Cache)
        ));
        assert_eq!(fs::read(dir)?, b"keep");
        Ok(())
    }

    #[test]
    fn only_newer_stable_tags() {
        for (tag, expected) in [
            ("v0.10.0", true),
            ("v0.2.0", false),
            ("v0.1.1", false),
            ("v0.3.0-beta.1", false),
            ("v0.3.0+build", false),
        ] {
            let mut release = Release {
                tag_name: tag.into(),
                prerelease: false,
                draft: false,
            };
            assert_eq!(release.newer("0.2.0").unwrap().is_some(), expected);
            release.prerelease = true;
            assert!(release.newer("0.2.0").unwrap().is_none());
            release.prerelease = false;
            release.draft = true;
            assert!(release.newer("0.2.0").unwrap().is_none());
        }
        assert!(trusted(&Url::parse(LATEST).unwrap()));
        for url in [
            "http://github.com/x",
            "https://github.com.example.com/x",
            "https://attacker@github.com",
            "https://github.com:1234/x",
        ] {
            assert!(!trusted(&Url::parse(url).unwrap()));
        }
    }

    #[test]
    fn verify_release_chain() {
        let sk = SigningKey::from_bytes(&[3; 32]);
        let pk = sk.verifying_key();
        let data = b"fake payload";
        let name = format!("Brook-0.3.0-{}", platform().unwrap());
        let manifest = format!("{}  {name}\n", checksum(data));
        let manifest = manifest.as_bytes();
        let signature = sk.sign(manifest).to_bytes();
        let digest = signed_digest(&pk, manifest, &signature, &name).unwrap();
        verify(data, &digest).unwrap();
        assert!(verify(b"altered", &digest).is_err());
        assert!(signed_digest(&pk, manifest, &signature, "Brook-other").is_err());
        assert!(signed_digest(&pk, &manifest[1..], &signature, &name).is_err());
        assert!(signed_digest(&pk, manifest, &[0; 64], &name).is_err());
        assert!(
            signed_digest(
                &VerifyingKey::from_public_key_pem(KEY).unwrap(),
                manifest,
                &signature,
                &name
            )
            .is_err()
        );
    }

    #[test]
    fn interrupted_before_backup_allows_another_update() -> Result<()> {
        let root = tempfile::tempdir()?;
        let name = ".brook-update-abcd";
        let dir = root.path().join(name);
        fs::create_dir(&dir)?;
        let marker = root.path().join("marker");
        let staged = dir.join("brook.exe");
        let target = root.path().join("brook.exe");
        fs::write(&staged, b"new")?;
        fs::write(&target, b"old")?;
        let ids = (
            name,
            file_id::get_file_id(&target)?,
            file_id::get_file_id(&staged)?,
        );
        fs::write(&marker, serde_json::to_vec(&ids)?)?;
        cleanup_windows(&target, &marker)?;
        assert!(!marker.exists() && !staged.exists());
        assert_eq!(fs::read(target)?, b"old");
        Ok(())
    }

    #[test]
    fn unrelated_installation_cannot_collect_rollback_backup() -> Result<()> {
        let root = tempfile::tempdir()?;
        let name = ".brook-update-abcd";
        let dir = root.path().join(name);
        fs::create_dir(&dir)?;
        let marker = root.path().join("marker");
        let backup = dir.join("previous.exe");
        let staged = dir.join("brook.exe");
        let target = root.path().join("brook.exe");
        fs::write(&backup, b"old")?;
        fs::write(&staged, b"new")?;
        fs::write(&target, b"unrelated")?;
        let ids = (
            name,
            file_id::get_file_id(&backup)?,
            file_id::get_file_id(&staged)?,
        );
        fs::write(&marker, serde_json::to_vec(&ids)?)?;
        let _ = cleanup_windows(&target, &marker);
        assert!(backup.exists() && marker.exists());
        fs::remove_file(&target)?;
        fs::rename(staged, &target)?;
        cleanup_windows(&target, &marker)?;
        assert!(!backup.exists() && !marker.exists());
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn bundle_update_preserves_unknown_files() -> Result<()> {
        let root = tempfile::tempdir()?;
        let stage = tempfile::tempdir_in(root.path())?;
        let current = root.path().join("Brook.app");
        let next = stage.path().join("Brook.app");
        fs::create_dir(&current)?;
        fs::create_dir(&next)?;
        fs::write(current.join("personal"), b"keep")?;
        let _ = replace(&next, &current);
        drop(stage);
        assert_eq!(fs::read(current.join("personal"))?, b"keep");
        Ok(())
    }

    #[test]
    fn replacement_failure_preserves_previous() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("current");
        fs::write(&target, b"previous").unwrap();
        assert!(replace(&dir.path().join("missing"), &target).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"previous");
        assert!(
            unpack(
                b"invalid archive",
                dir.path(),
                &Version::parse(CURRENT).unwrap()
            )
            .is_err()
        );
    }

    #[test]
    #[ignore = "requires the archive built in the release job"]
    fn install_packaged_release() -> Result<()> {
        let bytes = fs::read(format!("dist/Brook-{CURRENT}-{}", platform()?))?;
        let root = tempfile::tempdir()?;
        let stage = tempfile::tempdir_in(root.path())?;
        let next = unpack(&bytes, stage.path(), &Version::parse(CURRENT)?)?;
        let target = root.path().join(next.file_name().unwrap());
        if next.is_dir() {
            fs::create_dir(&target)?
        } else {
            fs::write(&target, b"old")?
        }
        replace(&next, &target)?;
        #[cfg(target_os = "macos")]
        let target = {
            fs::write(target.join(".DS_Store"), b"Finder")?;
            fs::write(target.join("Contents/MacOS/._brook"), b"AppleDouble")?;
            let update = tempfile::tempdir_in(root.path())?;
            let second = unpack(&bytes, update.path(), &Version::parse(CURRENT)?)?;
            replace(&second, &target)?;
            target.join("Contents/MacOS/brook")
        };
        let result = std::process::Command::new(target)
            .arg("--version")
            .env("BROOK_APP_DIR", root.path().join("profile"))
            .output()?;
        assert!(result.status.success());
        assert_eq!(
            String::from_utf8(result.stdout)?.trim(),
            format!("Brook {CURRENT}")
        );
        Ok(())
    }
}
