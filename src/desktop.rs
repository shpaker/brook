use std::borrow::Cow;
use std::path::Path;

use gpui::{
    App,
    AssetSource,
    SharedString,
};
pub struct Icons;
impl AssetSource for Icons {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        macro_rules! icons {
            ($($name:literal),*) => {
                match path {
                    $($name => include_bytes!(concat!("../assets/", $name, ".svg")).as_slice(),)*
                    _ => return Ok(None),
                }
            };
        }
        Ok(Some(Cow::Borrowed(icons!(
            "arrow-left",
            "copy",
            "download",
            "ellipsis",
            "file",
            "file-archive",
            "file-box",
            "file-code",
            "file-image",
            "file-music",
            "file-text",
            "file-video-camera",
            "folder-open",
            "info",
            "pause",
            "play",
            "plus",
            "rotate-ccw",
            "search",
            "trash-2",
            "x"
        ))))
    }
    fn list(&self, _: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(vec![])
    }
}

pub fn icon(path: &Path) -> (&'static str, u32) {
    let ext = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "avif" | "heic" => ("file-image", 0x209c85),
        "mp4" | "mov" | "mkv" | "avi" | "webm" | "flv" | "3gp" => ("file-video-camera", 0x8263dc),
        "mp3" | "wav" | "flac" | "m4a" | "opus" | "ogg" | "aac" | "mka" => ("file-music", 0xc75095),
        "zip" | "tar" | "gz" | "7z" | "xz" | "rar" => ("file-archive", 0xd08b28),
        "iso" | "dmg" | "msi" | "pkg" | "exe" => ("file-box", 0x58789c),
        "rs" | "toml" | "json" | "css" | "html" => ("file-code", 0x647cad),
        "pdf" => ("file-text", 0xd75751),
        "docx" | "doc" | "txt" | "rtf" | "md" | "csv" | "odt" => ("file-text", 0x317fe2),
        _ => ("file", 0x788699),
    }
}
pub fn openable_type(path: &Path) -> bool {
    matches!(
        icon(path).0,
        "file-image" | "file-music" | "file-video-camera" | "file-text"
    ) && !path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .contains('.')
}

pub fn open(path: &Path, reveal: bool, cx: &App) -> Result<(), &'static str> {
    let metadata = path.symlink_metadata().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            "File not found"
        } else {
            "File unavailable"
        }
    })?;
    #[cfg(unix)]
    let executable = {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    };
    #[cfg(not(unix))]
    let executable = false;
    let safe = !executable && metadata.is_file() && openable_type(path);
    if !reveal && safe {
        cx.open_with_system(path)
    } else {
        cx.reveal_path(path)
    }
    Ok(())
}
