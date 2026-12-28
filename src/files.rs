use std::fs::{
    self,
    File,
    OpenOptions,
};
use std::io::{
    Read,
    Seek,
    SeekFrom,
};
use std::path::{
    Path,
    PathBuf,
};

use anyhow::{
    Context,
    Result,
    ensure,
};
use percent_encoding::percent_decode_str;
use url::Url;
use uuid::Uuid;

use crate::download::{
    Job,
    PartialFile,
};

#[derive(Debug)]
pub(crate) struct InvalidPartial;
impl std::fmt::Display for InvalidPartial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The temporary file is missing, inaccessible or changed")
    }
}
impl std::error::Error for InvalidPartial {}

const MAX_NAME: usize = 210;

pub(crate) fn safe_name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let name: String = base
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(c,
                    '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200b}'..='\u{200f}'
                )
        })
        .map(|c| if "<>:\"|?*".contains(c) { '_' } else { c })
        .collect();
    let name = name.trim().trim_matches(['.', ' ']);
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase();
    if name.is_empty()
        || name.len() > MAX_NAME
        || matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        || ["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(prefix)
                .is_some_and(|s| s.chars().count() == 1 && s.chars().all(char::is_numeric))
        })
    {
        return "download".into();
    }
    name.into()
}

pub(crate) fn filename(url: &Url, header: Option<&str>) -> String {
    let mut simple = None;
    let decode = |s: &str| percent_decode_str(s).decode_utf8_lossy().into_owned();
    for field in header.unwrap_or("").split(';').skip(1) {
        let Some((key, value)) = field.trim().split_once('=') else {
            continue;
        };
        let value = value.trim().trim_matches('"');
        if key.eq_ignore_ascii_case("filename*")
            && let Some((encoding, rest)) = value.split_once('\'')
            && encoding.eq_ignore_ascii_case("utf-8")
            && let Some((_, name)) = rest.split_once('\'')
        {
            return safe_name(&decode(name));
        }
        if key.eq_ignore_ascii_case("filename") && !value.is_empty() {
            simple = Some(value)
        }
    }
    if let Some(name) = simple {
        return safe_name(name);
    }
    safe_name(&decode(
        url.path_segments()
            .and_then(|mut s| s.next_back())
            .unwrap_or(""),
    ))
}

pub(crate) fn available(
    folder: &Path,
    name: &str,
    reserved: impl Fn(&Path) -> bool,
) -> Result<String> {
    let path = Path::new(name);
    let stem = path
        .file_stem()
        .context("Invalid filename")?
        .to_string_lossy();
    let ext = path
        .extension()
        .map(|x| format!(".{}", x.to_string_lossy()))
        .unwrap_or_default();
    for i in 0..10000 {
        let candidate = if i == 0 {
            name.to_owned()
        } else {
            let suffix = format!(" ({i}){ext}");
            let limit = MAX_NAME.saturating_sub(suffix.len());
            let stem = &stem[..stem.floor_char_boundary(limit)];
            if stem.is_empty() {
                format!("download ({i})")
            } else {
                format!("{stem}{suffix}")
            }
        };
        let p = folder.join(&candidate);
        match p.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if !reserved(&p) {
                    return Ok(candidate);
                }
            }
            Err(e) => return Err(e.into()),
            Ok(_) => {}
        }
    }
    anyhow::bail!("Cannot find a free filename")
}

pub(crate) fn folder(path: &Path) -> Result<PathBuf> {
    let expanded = expand(path);
    let folder = expanded
        .canonicalize()
        .context("Choose a writable folder")?;
    let probe = folder.join(format!(".brook-{}.tmp", Uuid::new_v4()));
    let file = File::create_new(&probe).context("Choose a writable folder")?;
    discard_id(&probe, identity(&file)?)?;
    Ok(folder)
}

/// Never follow a feed-selected folder through a link to another location.
pub(crate) fn podcast_folder(root: &Path, title: &str, id: Uuid) -> Result<PathBuf> {
    let mut path = folder(root)?;
    let name = safe_name(&title.replace(['/', '\\'], "_"));
    let name = &name[..name.floor_char_boundary(100)];
    for subdir in [
        "Podcasts".to_string(),
        format!("{name} ({:.8})", id.simple().to_string()),
    ] {
        path.push(subdir);
        match fs::create_dir(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        ensure!(
            path.symlink_metadata()?.is_dir() && path.canonicalize()? == path,
            "The podcast folder was replaced"
        );
    }
    Ok(path)
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct PodcastFile {
    output: PartialFile,
    len: u64,
    modified: std::time::SystemTime,
}

impl PodcastFile {
    pub(crate) fn published(d: &crate::Download, part: &PartialFile) -> Result<Self> {
        let mut output = part.clone();
        output.path = d.path();
        if let Some((id, true)) = part.copy_id {
            output.identity = id;
        } else if part
            .path
            .symlink_metadata()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            // An exclusive move can change the file ID on name-based volumes.
            // As in recover_published, the original digests remain mandatory.
            output.identity = file_id::get_file_id(&output.path)?;
        }
        let len = d.total.context("Missing podcast size")?;
        let file = checked_open(&output.path, output.identity, Some(len), false)?;
        let modified = file.metadata()?.modified()?;
        Ok(Self {
            output,
            len,
            modified,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.output.path
    }

    pub(crate) fn discard(mut self, stop: &tokio::sync::watch::Receiver<bool>) -> Result<()> {
        let p = &mut self.output;
        ensure!(
            p.path.canonicalize()? == p.path
                && p.complete
                && p.valid_map(Some(self.len))
                && p.is_complete()
                && (p.plan.is_some() || p.stream_hash.is_some())
                && p.saved.values().all(|v| !v.is_empty()),
            "Unverified podcast file"
        );
        verify(p, Some(self.len), stop)?;
        let file = checked_open(&p.path, p.identity, Some(self.len), false)?;
        ensure!(
            file.metadata()?.modified()? == self.modified && !*stop.borrow(),
            "Podcast file changed"
        );
        discard_id(&p.path, p.identity)
    }
}
pub(crate) fn expand(path: &Path) -> PathBuf {
    if let Ok(rest) = path.strip_prefix("~")
        && let Some(home) = directories::BaseDirs::new()
    {
        return home.home_dir().join(rest);
    }
    path.to_owned()
}

pub(crate) fn create(path: &Path, nonempty: bool) -> Result<file_id::FileId> {
    let file = File::create_new(path)?;
    mark_download(&file, path);
    // macOS FAT drivers assign the stable inode at first allocation.
    // The first write replaces this byte, never counts it as progress.
    if nonempty {
        file.set_len(1)?;
    }
    identity(&file)
}

#[cfg(unix)]
pub(crate) fn identity(f: &File) -> Result<file_id::FileId> {
    use std::os::unix::fs::MetadataExt;
    let m = f.metadata()?;
    Ok(file_id::FileId::new_inode(m.dev(), m.ino()))
}
#[cfg(windows)]
pub(crate) fn identity(f: &File) -> Result<file_id::FileId> {
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION,
        FILE_ID_INFO,
        FileIdInfo,
        GetFileInformationByHandle,
        GetFileInformationByHandleEx,
    };
    let mut high = FILE_ID_INFO::default();
    let mut low = BY_HANDLE_FILE_INFORMATION::default();
    // Both output buffers match the selected Windows structure. The file
    // remains open throughout the calls. Match file-id's legacy fallback.
    unsafe {
        if GetFileInformationByHandleEx(
            f.as_raw_handle(),
            FileIdInfo,
            (&raw mut high).cast(),
            std::mem::size_of_val(&high) as u32,
        ) != 0
        {
            return Ok(file_id::FileId::new_high_res(
                high.VolumeSerialNumber,
                u128::from_le_bytes(high.FileId.Identifier),
            ));
        }
        if GetFileInformationByHandle(f.as_raw_handle(), &mut low) == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    Ok(file_id::FileId::new_low_res(
        low.dwVolumeSerialNumber,
        ((low.nFileIndexHigh as u64) << 32) | low.nFileIndexLow as u64,
    ))
}

// Best effort on volumes without extended attributes or alternate streams.
// Mark at creation, before writing untrusted content, without storing the URL.
#[cfg(target_os = "macos")]
fn mark_download(file: &File, _: &Path) {
    use std::os::fd::AsRawFd;
    let tag = format!("0081;{:x};Brook;{}", crate::download::now(), Uuid::new_v4());
    // The fd and byte slice stay live for the duration of fsetxattr.
    unsafe {
        libc::fsetxattr(
            file.as_raw_fd(),
            c"com.apple.quarantine".as_ptr(),
            tag.as_ptr().cast(),
            tag.len(),
            0,
            libc::XATTR_CREATE,
        );
    }
}
#[cfg(windows)]
fn mark_download(file: &File, path: &Path) {
    use std::io::Write;
    use std::os::windows::fs::OpenOptionsExt;

    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
    let mut ads = path.as_os_str().to_owned();
    ads.push(":Zone.Identifier");
    if let Ok(mut stream) = OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(ads)
        && identity(&stream)
            .ok()
            .is_some_and(|id| Some(id) == identity(file).ok())
    {
        let _ = stream.write_all(b"[ZoneTransfer]\r\nZoneId=3\r\n");
    }
}
#[cfg(not(any(windows, target_os = "macos")))]
fn mark_download(_: &File, _: &Path) {}

fn checked_open(path: &Path, id: file_id::FileId, len: Option<u64>, write: bool) -> Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true).write(write);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = opts.open(path)?;
    let m = file.metadata()?;
    ensure!(
        m.is_file() && identity(&file)? == id,
        "Temporary file was replaced"
    );
    #[cfg(unix)]
    if write {
        use std::os::unix::fs::MetadataExt;
        ensure!(m.nlink() == 1, "Temporary file has additional links");
    }
    ensure!(
        len.is_none_or(|n| m.len() == n),
        "Temporary file size changed"
    );
    Ok(file)
}

// Unknown-length bodies reserve one byte just like nonempty downloads.
// A zero-length EOF must truncate it and bind the resulting FAT identity.
pub(crate) fn finish_empty(part: &PartialFile, expected: u64) -> Result<file_id::FileId> {
    let file = checked_open(&part.path, part.identity, Some(expected), true)?;
    if expected > 0 {
        file.set_len(0)?;
    }
    file.sync_all()?;
    let id = identity(&file)?;
    checked_open(&part.path, id, Some(0), false)?;
    Ok(id)
}

pub(crate) fn preallocate(part: &PartialFile, len: u64) -> Result<()> {
    checked_open(&part.path, part.identity, Some(1), true)?.set_len(len)?;
    Ok(())
}

pub(crate) fn owned_path(d: &crate::Download, path: &Path) -> bool {
    if path.parent() != Some(d.folder.as_path()) || path == d.path() {
        return false;
    }
    owned_name(d.id, path)
}
pub(crate) fn owned_name(id: Uuid, path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    name.ends_with(".data.brook")
        || name
            .strip_prefix(&format!(".{id}-"))
            .and_then(|tail| tail.strip_suffix(".brook"))
            .is_some_and(|nonce| Uuid::parse_str(nonce).is_ok())
}

pub(crate) fn check(part: &PartialFile, len: Option<u64>) -> Result<()> {
    checked_open(&part.path, part.identity, len, false)?;
    Ok(())
}

pub(crate) fn verify(
    part: &mut PartialFile,
    len: Option<u64>,
    stop: &tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    let mut file = checked_open(&part.path, part.identity, len, false)?;
    if let Some(plan) = part.plan {
        let mut buf = vec![0; 128 * 1024];
        for (&idx, digest) in &mut part.saved {
            let range = plan.range(idx).context("Invalid chunk number")?;
            let mut left = range.end - range.start;
            file.seek(SeekFrom::Start(range.start))?;
            let mut h = blake3::Hasher::new();
            while left > 0 {
                ensure!(!*stop.borrow(), "Stopped");
                let n = left.min(buf.len() as u64) as usize;
                file.read_exact(&mut buf[..n])?;
                h.update(&buf[..n]);
                left -= n as u64;
            }
            let actual = h.finalize().to_hex();
            if digest.is_empty() && part.path.to_string_lossy().ends_with(".data.brook") {
                // Older profiles only tracked which chunks had been synced.
                *digest = actual.to_string();
            }
            ensure!(actual.as_str() == digest, "Saved chunk changed");
        }
    } else if let Some(digest) = &part.stream_hash {
        verify_prefix(&mut file, digest, stop)?;
    }
    Ok(())
}

pub(crate) fn verify_prefix(
    file: &mut File,
    digest: &str,
    stop: &tokio::sync::watch::Receiver<bool>,
) -> Result<blake3::Hasher> {
    let mut hash = blake3::Hasher::new();
    let mut buf = vec![0; 128 * 1024];
    loop {
        ensure!(!*stop.borrow(), "Stopped");
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    ensure!(
        hash.finalize().to_hex().as_str() == digest,
        "Saved file changed"
    );
    Ok(hash)
}

pub(crate) fn writer(p: &PartialFile) -> Result<File> {
    let len = p.plan.map(|plan| plan.total);
    checked_open(&p.path, p.identity, len, true)
}

pub(crate) fn media_writer(p: &PartialFile, bytes: u64) -> Result<File> {
    checked_open(&p.path, p.identity, Some(bytes), true).context(InvalidPartial)
}

// Seal a prefix on pause or failure, or the whole output before publication.
// The first write may change an empty file's identity on FAT.
pub(crate) fn seal_media(part: &mut PartialFile, file: &mut File) -> Result<u64> {
    file.sync_all()?;
    let bytes = file.metadata()?.len();
    file.rewind()?;
    let mut hash = blake3::Hasher::new();
    hash.update_reader(&mut *file)?;
    ensure!(hash.count() == bytes, "Media file size changed");
    part.identity = identity(file)?;
    check(part, Some(bytes))?;
    part.stream_hash = Some(hash.finalize().to_hex().to_string());
    Ok(bytes)
}

pub(crate) fn discard_id(path: &Path, id: file_id::FileId) -> Result<()> {
    match path.symlink_metadata() {
        Ok(_) => {
            let _file = checked_open(path, id, None, false)?;
            fs::remove_file(path)?;
        }
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                && path.parent().is_some_and(Path::is_dir) => {}
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn move_exclusive(from: &Path, to: &Path) -> std::io::Result<()> {
    use rustix::fs::{
        CWD,
        RenameFlags,
        renameat_with,
    };
    renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE).map_err(Into::into)
}
#[cfg(windows)]
fn move_exclusive(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::Storage::FileSystem::MoveFileW;
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let (a, b) = (wide(from), wide(to));
    // Both same-directory names are NUL-terminated. MoveFileW never replaces.
    if unsafe { MoveFileW(a.as_ptr(), b.as_ptr()) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn move_exclusive(_from: &Path, _to: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

pub(crate) fn published(job: &Job) -> bool {
    job.partial.as_ref().is_some_and(|p| {
        p.complete
            && p.is_complete()
            && checked_open(&job.view.path(), p.identity, job.view.total, false).is_ok()
    })
}

// The manager commits each candidate before trying it. Never emulate
// no-replace with an existence check followed by an overwriting rename.
pub(crate) fn publish(job: &mut Job, save: impl Fn(&Job) -> Result<()>) -> Result<bool> {
    let p = job.partial.as_ref().context("Missing temporary file")?;
    ensure!(p.is_complete(), "Incomplete download");
    let file = checked_open(&p.path, p.identity, job.view.total, false)?;
    let target = job.view.path();
    if published(job) {
        return Ok(true);
    }
    let result = if cfg!(test) && std::env::var_os("BROOK_TEST_COPY").is_some() {
        Err(std::io::ErrorKind::Unsupported.into())
    } else if cfg!(test) && std::env::var_os("BROOK_TEST_MOVE").is_some() {
        move_exclusive(&p.path, &target)
    } else {
        fs::hard_link(&p.path, &target).or_else(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                return Err(e);
            }
            move_exclusive(&p.path, &target)
        })
    };
    match result {
        Ok(()) => {
            checked_open(&target, identity(&file)?, job.view.total, false)?;
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::Unsupported => {
            // macOS exFAT lacks both hard links and RENAME_EXCL. Keep the
            // verified source until both copy verification and commit succeed.
            let mut out = match File::create_new(&target) {
                Ok(f) => f,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
                Err(e) => return Err(e.into()),
            };
            mark_download(&out, &target);
            if job.view.total != Some(0) {
                out.set_len(1)?;
            }
            let id = identity(&out)?;
            job.partial.as_mut().unwrap().copy_id = Some((id, false));
            if let Err(error) = save(job) {
                drop(out);
                clean_copy(job).context("Could not register or clean the unfinished copy")?;
                return Err(error);
            }
            #[cfg(test)]
            crate::db::fault("copying");
            let mut input = file;
            std::io::copy(&mut input, &mut out)?;
            out.sync_all()?;
            job.partial.as_mut().unwrap().copy_id = Some((id, true));
            if !recover_published(job).unwrap_or(false) {
                job.partial.as_mut().unwrap().copy_id = Some((id, false));
                anyhow::bail!("Failed to verify published copy");
            }
            save(job)?;
            Ok(true)
        }
        Err(e) => Err(e.into()),
    }
}

// Only remove an unfinished copy if the source is still available and the
// output is the reserved byte or an exact prefix. Never remove a replacement.
pub(crate) fn clean_copy(job: &mut Job) -> Result<()> {
    let Some(part) = job.partial.as_mut() else {
        return Ok(());
    };
    let Some((id, false)) = part.copy_id else {
        return Ok(());
    };
    let path = job.view.path();
    if path
        .symlink_metadata()
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        part.copy_id = None;
        return Ok(());
    }
    let mut source = checked_open(&part.path, part.identity, job.view.total, false)?;
    let mut candidate = checked_open(&path, id, None, false)?;
    let mut a = [0u8; 32 * 1024];
    let mut b = [0u8; 32 * 1024];
    let len = candidate.metadata()?.len();
    loop {
        let n = candidate.read(&mut a)?;
        if n == 0 {
            break;
        }
        if len == 1 && a[0] == 0 {
            break;
        }
        source.read_exact(&mut b[..n])?;
        ensure!(a[..n] == b[..n], "Unfinished copy changed, both files kept");
    }
    discard_id(&path, id)?;
    part.copy_id = None;
    Ok(())
}

// A crash after exclusive rename leaves only the target. On a filesystem
// where IDs depend on names, require every digest before accepting a new ID.
pub(crate) fn recover_published(job: &Job) -> Result<bool> {
    let Some(part) = job.partial.as_ref() else {
        return Ok(false);
    };
    if !part.complete || !part.is_complete() {
        return Ok(false);
    }
    let mut target = part.clone();
    target.path = job.view.path();
    if let Some((copy_id, synced)) = part.copy_id {
        if !synced {
            return Ok(false);
        }
        target.identity = copy_id;
        ensure!(
            part.plan.is_some() || part.stream_hash.is_some(),
            "Missing source digest"
        );
    } else if !published(job) {
        if !part
            .path
            .symlink_metadata()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            || (part.plan.is_none() && part.stream_hash.is_none())
            || part.saved.values().any(String::is_empty)
        {
            return Ok(false);
        }
        target.identity = file_id::get_file_id(&target.path)?;
    }
    let (_, stop) = tokio::sync::watch::channel(false);
    verify(&mut target, job.view.total, &stop)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn suffix_fits_a_long_unicode_name() {
        let dir = tempfile::tempdir().unwrap();
        let name = format!("{}.pdf", "Я".repeat(103));
        fs::write(dir.path().join(&name), b"keep").unwrap();
        let candidate = available(dir.path(), &name, |_| false).unwrap();
        assert_eq!(candidate, safe_name(&candidate));
        assert!(candidate.ends_with(" (1).pdf"));
    }

    #[test]
    fn exclusive_move_does_not_replace() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("download");
        let new = dir.path().join(".temporary");
        fs::write(&old, b"original").unwrap();
        fs::write(&new, b"download").unwrap();
        assert!(move_exclusive(&new, &old).is_err());
        assert_eq!(fs::read(&old).unwrap(), b"original");
        assert_eq!(fs::read(&new).unwrap(), b"download");
    }
    #[cfg(unix)]
    #[test]
    fn substituted_files_are_not_opened_for_writing_or_cleanup() {
        let d = tempfile::tempdir().unwrap();
        let source = d.path().join("source");
        let original = d.path().join("original");
        let id = create(&source, true).unwrap();
        fs::rename(&source, &original).unwrap();
        std::os::unix::fs::symlink(&original, &source).unwrap();
        assert!(checked_open(&source, id, None, true).is_err());
        assert!(discard_id(&source, id).is_err());
        fs::remove_file(&source).unwrap();
        fs::hard_link(&original, &source).unwrap();
        assert!(checked_open(&source, id, None, true).is_err());
        fs::remove_file(&source).unwrap();
        fs::write(&source, b"not mine").unwrap();
        assert!(discard_id(&source, id).is_err());
        assert_eq!(fs::read(&source).unwrap(), b"not mine");
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn quarantine_contains_no_url() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        create(&path, true).unwrap();
        let output = std::process::Command::new("/usr/bin/xattr")
            .args(["-p", "com.apple.quarantine"])
            .arg(path)
            .output()
            .unwrap();
        assert!(output.status.success());
        let mark = String::from_utf8(output.stdout).unwrap();
        assert!(mark.contains(";Brook;") && !mark.contains("://"));
    }

    #[test]
    fn portable_names() {
        assert_eq!(safe_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_name(r"C:\path\COM1.txt"), "download");
        assert_eq!(safe_name(".."), "download");
        assert_eq!(safe_name("x\u{202e}.exe"), "x.exe");
        let u = Url::parse("https://example.org/a%20b").unwrap();
        assert_eq!(
            filename(
                &u,
                Some("attachment; filename=x; filename*=UTF-8''%D0%AF.zip")
            ),
            "Я.zip"
        );
        assert_eq!(filename(&u, None), "a b");
    }
}
