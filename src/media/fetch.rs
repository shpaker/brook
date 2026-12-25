use std::fs::File;
use std::io::{
    Read,
    Seek,
    SeekFrom,
    Write,
};
use std::path::Path;
use std::process::{
    Command,
    Stdio,
};

use anyhow::{
    Context,
    Result,
    ensure,
};
use serde_json::Value;
use tokio::sync::watch;

use super::{
    Selection,
    formats,
    process,
};
use crate::files;
use crate::http::Changed;
use crate::http::media::Track;
use crate::media_tools::{
    self,
    Tools,
};

// A changed CDN URL or a segmented stream has no reusable HTTP validator.
// Compare the saved prefix byte for byte before appending anything.
fn append<'a>(file: &mut File, saved: u64, position: u64, bytes: &'a [u8]) -> Result<&'a [u8]> {
    if position == 0 {
        file.rewind()?;
    }
    let overlap = saved.saturating_sub(position).min(bytes.len() as u64) as usize;
    if overlap > 0 {
        let mut buf = vec![0; overlap];
        file.read_exact(&mut buf)?;
        ensure!(buf == bytes[..overlap], Changed::Source);
    }
    file.write_all(&bytes[overlap..])?;
    Ok(&bytes[overlap..])
}

// Only the extractor knows which hosts and paths may receive guest cookies.
// Leave the scoped metadata with it instead of forwarding headers ourselves.
fn has_guest_cookies(data: &Value) -> bool {
    let present = |v: &Value| v.as_str().is_some_and(|s| !s.trim().is_empty());
    present(&data["cookies"])
        || data["http_headers"].as_object().is_some_and(|headers| {
            headers
                .iter()
                .any(|(key, value)| key.eq_ignore_ascii_case("cookie") && present(value))
        })
}

struct Source<'a> {
    tools: &'a Tools,
    data: &'a Value,
    stop: &'a watch::Receiver<bool>,
}
impl Source<'_> {
    fn download(
        &self,
        id: &str,
        file: &mut File,
        validator: &mut Option<String>,
        mut progress: impl FnMut(&[u8]),
    ) -> Result<()> {
        let format = formats::tracks(self.data)
            .iter()
            .find(|f| f["format_id"] == id)
            .context(Changed::Source)?;
        let saved = file.seek(SeekFrom::End(0))?;
        let mut received = saved;
        let mut write = |pos: u64, data: &[u8]| {
            let new = append(file, saved, pos, data)?;
            if !new.is_empty() {
                progress(new);
                received += new.len() as u64;
            }
            Ok(())
        };
        let segmented = formats::segmented(format);
        if segmented || has_guest_cookies(format) || has_guest_cookies(self.data) {
            *validator = None;
            let mut cursor = 0;
            process::stream(
                self.tools,
                self.data,
                id,
                || *self.stop.borrow(),
                |bytes| {
                    write(cursor, bytes)?;
                    cursor += bytes.len() as u64;
                    Ok(())
                },
            )?;
            ensure!(cursor >= saved, Changed::Source);
            ensure!(cursor > 0, "Empty media response");
        } else {
            Track {
                url: format["url"].as_str().context("Missing media URL")?,
                headers: &format["http_headers"],
            }
            .transfer(saved, validator, self.stop, write)?;
        }
        ensure!(
            file.metadata()?.len() == received,
            "Media file changed during download"
        );
        if let Some(size) = format["filesize"].as_u64()
            && !segmented
        {
            ensure!(size == received, "Incomplete media response");
        }
        file.sync_all()?;
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn fetch(
    root: &Path,
    url: &str,
    selection: &Selection,
    path: &Path,
    output: &mut File,
    validator: &mut Option<String>,
    stop: &watch::Receiver<bool>,
    progress: impl FnMut(&[u8]),
) -> Result<Option<Assembly>> {
    selection.validate()?;
    ensure!(!*stop.borrow(), "Stopped");
    #[cfg(test)]
    if *selection == Selection::test_video() {
        let saved = output.seek(SeekFrom::End(0))?;
        let mut progress = progress;
        Track {
            url,
            headers: &Value::Null,
        }
        .transfer(saved, validator, stop, |pos, data| {
            progress(append(output, saved, pos, data)?);
            Ok(())
        })?;
        return Ok(None);
    }
    let tools = media_tools::resolve(root)?;
    let data = process::inspect(&tools, url, || *stop.borrow())?;
    let info = formats::choices(&data, tools.revision)?;
    ensure!(
        info.video
            .iter()
            .chain(&info.audio)
            .flat_map(|c| &c.variants)
            .any(|v| selection.same_output(&v.selection)),
        Changed::Source
    );
    let source = Source {
        tools: &tools,
        data: &data,
        stop,
    };
    source.download(&selection.primary, output, validator, progress)?;
    if !selection.convert {
        return Ok(None);
    }
    let dir = path.parent().context("Missing download folder")?;
    let mut second = None;
    if let Some(audio) = &selection.companion {
        let mut track = tempfile::tempfile_in(dir)?;
        source.download(audio, &mut track, &mut None, |_| {})?;
        track.rewind()?;
        second = Some(track);
    }
    ensure!(!*stop.borrow(), "Stopped");
    ensure!(
        file_id::get_file_id(path)? == files::identity(output)?,
        files::InvalidPartial
    );
    Ok(Some(Assembly {
        tools,
        audio: second,
        selection: selection.clone(),
    }))
}

pub(crate) struct Assembly {
    tools: Tools,
    audio: Option<File>,
    selection: Selection,
}
// Short HLS segments can contain too few transport packets for FFmpeg's
// automatic probe. Check the sync bytes before supplying a demuxer hint.
fn hint_transport_stream(cmd: &mut Command, file: &mut File) -> Result<()> {
    let mut head = [0; 188 * 3];
    if file.metadata()?.len() >= head.len() as u64 {
        file.read_exact(&mut head)?;
        file.rewind()?;
        if head.as_chunks::<188>().0.iter().all(|p| p[0] == 0x47) {
            cmd.args(["-f", "mpegts"]);
        }
    }
    Ok(())
}
impl Assembly {
    pub(crate) fn write(
        self,
        path: &Path,
        output: File,
        stop: &watch::Receiver<bool>,
    ) -> Result<()> {
        // The manager already owns the destination. FFmpeg can seek on fd: when
        // stdout is a regular file, without reopening or truncating a named path.
        let Self {
            tools,
            audio,
            selection,
        } = self;
        let mut cmd = Command::new(&tools.ffmpeg);
        cmd.args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-xerror",
            "-n",
        ]);
        let formats = "mov,matroska,webm,mpegts,mp3,ogg,flac,wav,aac,avi,flv,mpeg,asf";
        hint_transport_stream(&mut cmd, &mut File::open(path)?)?;
        cmd.args([
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            formats,
            "-i",
        ])
        .arg(path);
        let separate = audio.is_some();
        if let Some(mut track) = audio {
            hint_transport_stream(&mut cmd, &mut track)?;
            cmd.stdin(track).args([
                "-protocol_whitelist",
                "fd",
                "-format_whitelist",
                formats,
                "-i",
                "fd:",
            ]);
        } else {
            cmd.stdin(Stdio::null());
        }
        if selection.audio {
            cmd.args(["-map", "0:a:0", "-vn"]);
            let codec = match selection.ext.as_str() {
                "mp3" if selection.transcode => "libmp3lame",
                "m4a" if selection.transcode => "aac",
                _ => "copy",
            };
            cmd.args(["-c:a", codec]);
            if codec != "copy" {
                cmd.args(["-b:a", &format!("{}k", selection.bitrate.unwrap_or(192))]);
            }
        } else {
            cmd.args([
                "-map",
                "0:v:0",
                "-map",
                if separate { "1:a:0" } else { "0:a:0?" },
                "-c",
                "copy",
            ]);
        }
        let muxer = match selection.ext.as_str() {
            "m4a" => "ipod",
            "mka" | "mkv" => "matroska",
            "aac" => "adts",
            ext => ext,
        };
        cmd.args([
            "-map_metadata",
            "-1",
            "-map_chapters",
            "-1",
            "-f",
            muxer,
            "fd:",
        ]);
        process::assemble(cmd, output, || *stop.borrow())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn guest_cookie_detection_ignores_empty_and_unrelated_headers() {
        use serde_json::json;
        assert!(has_guest_cookies(&json!({"cookies": "guest=example"})));
        assert!(has_guest_cookies(
            &json!({"http_headers": {"cOoKiE": "guest=example"}})
        ));
        assert!(!has_guest_cookies(&json!({
            "cookies": "", "http_headers": {"Cookie": " ", "Referer": "https://example.test/"}
        })));
    }

    #[test]
    fn replay_checks_the_entire_prefix_before_appending() -> Result<()> {
        let mut file = tempfile::tempfile()?;
        file.write_all(b"first")?;
        append(&mut file, 5, 0, b"fi")?;
        assert!(
            append(&mut file, 5, 2, b"zzzz")
                .unwrap_err()
                .is::<Changed>()
        );
        assert_eq!(file.metadata()?.len(), 5);
        append(&mut file, 5, 0, b"fir")?;
        append(&mut file, 5, 3, b"st second")?;
        file.rewind()?;
        let mut data = String::new();
        file.read_to_string(&mut data)?;
        assert_eq!(data, "first second");
        Ok(())
    }
}
