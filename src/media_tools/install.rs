use std::io::{
    Seek,
    Write,
};
use std::sync::Mutex;
use std::time::Duration;

use reqwest::{
    Client,
    StatusCode,
    redirect,
};

use super::*;

const FEED: &str = "https://raw.githubusercontent.com/shpaker/brook/media-tools-v1";
static INSTALLING: Mutex<()> = Mutex::new(());

pub fn estimate() -> Option<(u64, u64)> {
    let catalog = Catalog::authenticate(BUNDLED, None).ok()?;
    let package = catalog.package().ok()?;
    Some(
        package
            .assets()
            .iter()
            .fold((0, 0), |(download, disk), (_, asset)| {
                (
                    download + asset.download.bytes,
                    disk + asset.executable().bytes,
                )
            }),
    )
}

pub fn installed() -> bool {
    profile_root()
        .and_then(|profile| latest(&profile))
        .ok()
        .flatten()
        .is_some_and(|bundle| {
            bundle.package.assets().iter().all(|(name, asset)| {
                bundle
                    .directory
                    .join(executable(name))
                    .symlink_metadata()
                    .is_ok_and(|metadata| {
                        metadata.is_file() && metadata.len() == asset.executable().bytes
                    })
            })
        })
}

pub fn install() -> Result<()> {
    let _guard = INSTALLING
        .lock()
        .map_err(|_| anyhow::anyhow!("Media installer stopped"))?;
    let profile = profile_root()?;
    let existing = latest(&profile)?;
    if existing.as_ref().is_some_and(|b| b.verify().is_ok()) {
        return Ok(());
    }
    runtime()?.block_on(async {
        let client = client()?;
        let catalog = Catalog::authenticate(BUNDLED, None)?;
        if let Some(current) = existing.as_ref()
            && current.revision > catalog.revision
        {
            return repair(&profile, &client, current).await;
        }
        stage(&profile, &client, existing.as_ref(), BUNDLED, None).await
    })
}

async fn repair(profile: &Path, client: &Client, current: &Bundle) -> Result<()> {
    // The local signed catalog remains usable even if the feed is offline.
    let manifest = read_small(&current.directory.join(MANIFEST), MAX_MANIFEST)?;
    let signature = read_small(&current.directory.join(SIGNATURE), 64).ok();
    stage(
        profile,
        client,
        Some(current),
        &manifest,
        signature.as_deref(),
    )
    .await
}

pub fn update() -> Result<bool> {
    let _guard = INSTALLING
        .lock()
        .map_err(|_| anyhow::anyhow!("Media installer stopped"))?;
    let profile = profile_root()?;
    let Some(current) = latest(&profile)? else {
        return Ok(false);
    };
    let bundled = Catalog::authenticate(BUNDLED, None)?;
    runtime()?.block_on(async {
        let client = client()?;
        // A newer Brook binary can carry a newer bootstrap catalog even when
        // the independent feed has not been published.
        let remote = catalog_from_feed(&client).await;
        let remote = match remote {
            Ok(remote) => remote,
            Err(_) if bundled.revision > current.revision => None,
            Err(e) => return Err(e),
        };
        let remote = remote.filter(|(_, _, catalog)| catalog.revision >= bundled.revision);
        let (manifest, signature, revision) = match &remote {
            Some((body, signature, catalog)) => (&body[..], Some(&signature[..]), catalog.revision),
            None => (BUNDLED, None, bundled.revision),
        };
        if revision <= current.revision {
            if current.verify().is_ok() {
                return Ok(false);
            }
            repair(&profile, &client, &current).await?;
            return Ok(true);
        }
        stage(&profile, &client, Some(&current), manifest, signature).await?;
        Ok(true)
    })
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?)
}

fn trusted(url: &url::Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && matches!(
            url.host_str(),
            Some(
                "github.com"
                    | "release-assets.githubusercontent.com"
                    | "objects.githubusercontent.com"
                    | "raw.githubusercontent.com"
            )
        )
}

fn client() -> Result<Client> {
    Ok(Client::builder()
        .https_only(true)
        .user_agent(concat!("Brook/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(900))
        .read_timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(12))
        .redirect(redirect::Policy::custom(|attempt| {
            if attempt.previous().len() < 5 && trusted(attempt.url()) {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .build()?)
}

async fn get(client: &Client, url: &str) -> Result<reqwest::Response> {
    let url = url::Url::parse(url)?;
    ensure!(trusted(&url), "Invalid media component host");
    Ok(client.get(url).send().await.map_err(|e| e.without_url())?)
}

async fn small_response(mut response: reqwest::Response, limit: u64) -> Result<Vec<u8>> {
    ensure!(
        response.status() == StatusCode::OK && response.content_length().is_none_or(|n| n <= limit),
        "Invalid media update response"
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.without_url())? {
        ensure!(
            bytes.len() as u64 + chunk.len() as u64 <= limit,
            "Media catalog is too large"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn catalog_from_feed(client: &Client) -> Result<Option<(Vec<u8>, Vec<u8>, Catalog)>> {
    let manifest = get(client, &format!("{FEED}/{MANIFEST}")).await?;
    if manifest.status() == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let manifest = small_response(manifest, MAX_MANIFEST).await?;
    let signature = small_response(get(client, &format!("{FEED}/{SIGNATURE}")).await?, 64).await?;
    let signed = Catalog::authenticate(&manifest, Some(&signature))?;
    signed.package()?;
    Ok(Some((manifest, signature, signed)))
}

async fn download(client: &Client, source: &Asset, file: &mut File) -> Result<()> {
    let mut response = get(client, &source.url).await?;
    let expected = &source.download;
    ensure!(
        response.status() == StatusCode::OK
            && response
                .content_length()
                .is_none_or(|n| n == expected.bytes),
        "Invalid media component response"
    );
    let mut bytes = 0;
    let mut digest = Sha256::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.without_url())? {
        bytes += chunk.len() as u64;
        ensure!(bytes <= expected.bytes, "Media component is too large");
        digest.update(&chunk);
        file.write_all(&chunk)?;
    }
    ensure!(
        bytes == expected.bytes && sha256_hex(digest) == expected.sha256,
        "Media component download did not match its checksum"
    );
    Ok(())
}

fn new_file(path: &Path) -> Result<File> {
    Ok(File::options().write(true).create_new(true).open(path)?)
}

fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = new_file(path)?;
    file.write_all(bytes)?;
    Ok(file.sync_all()?)
}

fn extract_deno(file: &mut File, output: &Path, expected: &Payload) -> Result<()> {
    file.rewind()?;
    let mut zip = zip::ZipArchive::new(file)?;
    ensure!(zip.len() == 1, "Invalid Deno archive");
    let mut entry = zip.by_name(&executable("deno"))?;
    ensure!(
        entry.is_file() && !entry.is_symlink() && entry.size() == expected.bytes,
        "Invalid Deno archive member"
    );
    let mut dst = new_file(output)?;
    let length = std::io::copy(&mut (&mut entry).take(expected.bytes + 1), &mut dst)?;
    ensure!(length == expected.bytes, "Invalid Deno executable size");
    dst.sync_all()?;
    Ok(())
}

fn execute_permission(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        File::open(path)?.set_permissions(fs::Permissions::from_mode(0o500))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn try_reuse(current: Option<&Bundle>, name: &str, asset: &Asset, target: &Path) -> Result<bool> {
    let Some(current) = current else {
        return Ok(false);
    };
    let source = current.directory.join(executable(name));
    if asset.executable().verify(&source).is_err() {
        return Ok(false);
    }
    if fs::hard_link(&source, target).is_err() {
        let mut to = new_file(target)?;
        std::io::copy(
            &mut File::open(source)?.take(asset.executable().bytes + 1),
            &mut to,
        )?;
        to.sync_all()?;
        execute_permission(target)?;
    }
    // The candidate will be checked again before publication.
    Ok(true)
}

fn publish(staging: tempfile::TempDir, directory: &Path, revision: u64) -> Result<()> {
    let target = directory.join(format!("bundle-{revision}-{}", uuid::Uuid::new_v4()));
    #[cfg(unix)]
    File::open(staging.path())?.sync_all()?;
    fs::rename(staging.path(), &target)?;
    // Keep the staging guard from deleting an unrelated directory if the old
    // random name is reused after publication.
    let _ = staging.keep();
    #[cfg(unix)]
    File::open(directory)?.sync_all()?;
    Ok(())
}

async fn stage_asset(
    client: &Client,
    current: Option<&Bundle>,
    staging: &Path,
    name: &str,
    asset: &Asset,
) -> Result<()> {
    let target = staging.join(executable(name));
    if try_reuse(current, name, asset, &target)? {
        return Ok(());
    }
    if let Some(entry) = &asset.entry {
        let mut archive = tempfile::tempfile_in(staging)?;
        download(client, asset, &mut archive).await?;
        extract_deno(&mut archive, &target, entry)?;
    } else {
        let mut file = new_file(&target)?;
        download(client, asset, &mut file).await?;
        file.sync_all()?;
    }
    execute_permission(&target)
}

async fn stage(
    profile: &Path,
    client: &Client,
    current: Option<&Bundle>,
    manifest: &[u8],
    signature: Option<&[u8]>,
) -> Result<()> {
    let catalog = Catalog::authenticate(manifest, signature)?;
    let package = catalog.package()?;
    ensure!(
        current.is_none_or(|b| b.revision <= catalog.revision),
        "Media components cannot be downgraded"
    );
    match fs::create_dir(profile.join(TOOLS_DIR)) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    let directory = directory(profile)?;
    let staging = tempfile::Builder::new()
        .prefix("staging-")
        .tempdir_in(&directory)?;
    futures_util::future::try_join_all(
        package
            .assets()
            .map(|(name, asset)| stage_asset(client, current, staging.path(), name, asset)),
    )
    .await?;
    activate(staging, &directory, &catalog, manifest, signature)
}

fn activate(
    staging: tempfile::TempDir,
    directory: &Path,
    catalog: &Catalog,
    manifest: &[u8],
    signature: Option<&[u8]>,
) -> Result<()> {
    let candidate = Bundle {
        revision: catalog.revision,
        package: catalog.package()?.clone(),
        directory: staging.path().to_owned(),
    };
    candidate.verify()?;
    crate::media::probe_tools(&candidate.tools())?;
    write(&staging.path().join(MANIFEST), manifest)?;
    if let Some(signature) = signature {
        write(&staging.path().join(SIGNATURE), signature)?;
    }
    publish(staging, directory, catalog.revision)
}

#[cfg(test)]
mod tests {
    use zip::write::SimpleFileOptions;

    use super::*;

    #[test]
    fn extracts_only_the_verified_deno_entry() -> Result<()> {
        let root = tempfile::tempdir()?;
        let output = root.path().join(executable("deno"));
        let bytes = b"test binary";
        let payload = Payload {
            bytes: bytes.len() as u64,
            sha256: sha256_hex(Sha256::new_with_prefix(bytes)),
        };
        let make_zip = |name: &str| -> Result<File> {
            let mut writer = zip::ZipWriter::new(tempfile::tempfile()?);
            writer.start_file(name, SimpleFileOptions::default())?;
            writer.write_all(bytes)?;
            Ok(writer.finish()?)
        };
        assert!(extract_deno(&mut make_zip("../deno")?, &output, &payload).is_err());
        assert!(!output.exists());
        extract_deno(
            &mut make_zip(executable("deno").as_str())?,
            &output,
            &payload,
        )?;
        payload.verify(&output)?;
        assert!(
            extract_deno(
                &mut make_zip(executable("deno").as_str())?,
                &output,
                &payload
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn failed_stage_does_not_replace_published_files() -> Result<()> {
        let root = tempfile::tempdir()?;
        let ready = tempfile::tempdir_in(root.path())?;
        fs::write(ready.path().join("test"), b"working")?;
        publish(ready, root.path(), 1)?;
        let incomplete = tempfile::Builder::new()
            .prefix("staging-")
            .tempdir_in(root.path())?;
        // An executable can have the expected checksum yet fail to launch.
        let mut catalog = Catalog::authenticate(BUNDLED, None)?;
        catalog.revision = 2;
        let bytes = b"incompatible executable";
        let payload = Payload {
            bytes: bytes.len() as u64,
            sha256: sha256_hex(Sha256::new_with_prefix(bytes)),
        };
        for package in catalog.platforms.values_mut() {
            package.yt_dlp.download = payload.clone();
            package.ffmpeg.download = payload.clone();
            package.ffprobe.download = payload.clone();
            package.deno.entry = Some(payload.clone());
        }
        for (name, _) in catalog.package()?.assets() {
            let target = incomplete.path().join(executable(name));
            write(&target, bytes)?;
            execute_permission(&target)?;
        }
        let error = activate(incomplete, root.path(), &catalog, BUNDLED, None).unwrap_err();
        assert!(error.to_string().contains("could not run"), "{error:?}");
        let paths = fs::read_dir(root.path())?.collect::<std::io::Result<Vec<_>>>()?;
        assert_eq!(paths.len(), 1);
        assert!(
            paths[0]
                .file_name()
                .to_string_lossy()
                .starts_with("bundle-1-")
        );
        assert_eq!(fs::read(paths[0].path().join("test"))?, b"working");
        Ok(())
    }

    #[test]
    #[ignore = "Downloads the release tools into a disposable BROOK_APP_DIR"]
    fn install_released_tools() -> Result<()> {
        let profile = std::env::var_os("BROOK_APP_DIR")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .context("Set BROOK_APP_DIR to a disposable profile for the live check")?;
        ensure!(
            profile.is_dir() && fs::read_dir(&profile)?.next().is_none(),
            "Use an empty profile"
        );
        install()?;
        assert!(installed());
        let tools = resolve(&profile)?;
        for (program, flag) in [
            (tools.yt_dlp, "--version"),
            (tools.deno, "--version"),
            (tools.ffmpeg, "-version"),
            (tools.ffprobe, "-version"),
        ] {
            let result = std::process::Command::new(&program)
                .env_clear()
                .arg(flag)
                .output()?;
            assert!(
                result.status.success(),
                "Failed to run {}",
                program.display()
            );
            println!(
                "{}",
                String::from_utf8_lossy(&result.stdout)
                    .lines()
                    .next()
                    .unwrap_or("")
            );
        }
        if update()? {
            assert!(resolve(&profile)?.revision >= tools.revision);
        }
        Ok(())
    }
}
