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
        if !p.try_exists()? && p.symlink_metadata().is_err() && !reserved(&p) {
            return Ok(candidate);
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
    File::create_new(&probe).context("Choose a writable folder")?;
    fs::remove_file(probe)?;
    Ok(folder)
}
pub(crate) fn expand(path: &Path) -> PathBuf {
    if let Ok(rest) = path.strip_prefix("~")
        && let Some(home) = directories::BaseDirs::new()
    {
        return home.home_dir().join(rest);
    }
    path.to_owned()
}

pub(crate) fn create(
    folder: &Path,
    id: Uuid,
    total: Option<u64>,
) -> Result<(PathBuf, file_id::FileId)> {
    let path = folder.join(format!(".{id}-{}.brook", Uuid::new_v4()));
    let file = File::create_new(&path)?;
    if let Some(size) = total
        && let Err(e) = file.set_len(size)
    {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(e.into());
    }
    Ok((path.clone(), file_id::get_file_id(&path)?))
}

pub(crate) fn owned_path(d: &crate::Download, path: &Path) -> bool {
    if path.parent() != Some(d.folder.as_path()) || path == d.path() {
        return false;
    }
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    name.ends_with(".data.brook")
        || name
            .strip_prefix(&format!(".{}-", d.id))
            .and_then(|tail| tail.strip_suffix(".brook"))
            .is_some_and(|nonce| Uuid::parse_str(nonce).is_ok())
}

pub(crate) fn check(part: &PartialFile, len: Option<u64>) -> Result<()> {
    let m = fs::symlink_metadata(&part.path)?;
    ensure!(
        m.is_file() && file_id::get_file_id(&part.path)? == part.identity,
        "Temporary file was replaced"
    );
    ensure!(
        len.is_none_or(|n| m.len() == n),
        "Temporary file size changed"
    );
    Ok(())
}

pub(crate) fn verify(
    part: &mut PartialFile,
    len: Option<u64>,
    stop: &tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    check(part, len)?;
    if let Some(plan) = part.plan {
        let mut file = File::open(&part.path)?;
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
    }
    Ok(())
}

pub(crate) fn writer(p: &PartialFile) -> Result<File> {
    let len = p.plan.map(|plan| plan.total);
    check(p, len)?;
    let f = OpenOptions::new().write(true).open(&p.path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = f.metadata()?;
        ensure!(
            file_id::FileId::new_inode(meta.dev(), meta.ino()) == p.identity,
            "Temporary file was replaced"
        );
    }
    #[cfg(not(unix))]
    check(p, len)?;
    Ok(f)
}
pub(crate) fn discard(p: &PartialFile) -> Result<()> {
    if p.path.try_exists()? {
        check(p, None)?;
        fs::remove_file(&p.path)?
    }
    Ok(())
}

// Create the final directory entry without replacing a file that appeared during transfer.
// Keep the temporary link until SQLite has committed the completed state.
pub(crate) fn publish(job: &mut Job) -> Result<()> {
    let p = job.partial.as_ref().context("Missing temporary file")?;
    ensure!(p.is_complete(), "Incomplete download");
    check(p, job.view.total)?;
    let base = job.view.name.clone();
    loop {
        let target = job.view.path();
        if target.symlink_metadata().is_ok_and(|m| m.is_file())
            && file_id::get_file_id(&target).ok() == Some(p.identity)
        {
            return Ok(());
        }
        match fs::hard_link(&p.path, &target) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                job.view.name = available(&job.view.folder, &base, |_| false)?;
            }
            Err(e) => return Err(e.into()),
        }
    }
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
