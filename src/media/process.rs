use std::fs::File;
use std::io::{
    Read,
    Seek,
};
use std::process::{
    Command,
    Stdio,
};
use std::sync::mpsc::{
    self,
    RecvTimeoutError,
};
use std::time::{
    Duration,
    Instant,
};

use anyhow::{
    Context,
    Result,
    bail,
    ensure,
};
use process_wrap::std::*;
use serde_json::Value;

use crate::media_tools::Tools;

fn extractor(tools: &Tools) -> Command {
    let mut cmd = Command::new(&tools.yt_dlp);
    cmd.stdin(Stdio::null());
    cmd.args([
        "--ignore-config",
        "--no-plugin-dirs",
        "--no-cache-dir",
        "--no-remote-components",
        "--no-playlist",
        "--playlist-end",
        "1",
        "--no-js-runtimes",
        "--js-runtimes",
    ])
    .arg(format!("deno:{}", tools.deno.display()))
    .arg("--ffmpeg-location")
    .arg(&tools.ffmpeg)
    .args([
        "--quiet",
        "--no-warnings",
        "--socket-timeout",
        "20",
        "--abort-on-unavailable-fragments",
        "--no-progress",
        "--no-part",
        "--no-continue",
        "--no-write-thumbnail",
    ]);
    cmd
}

fn failure(stderr: &[u8]) -> anyhow::Error {
    // Helper output can include signed URLs or other private fields.
    let msg = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    let message = if msg.contains("could not resolve host") || msg.contains("resolving timed out") {
        "DNS lookup failed. Check your network settings"
    } else if msg.contains("not a bot") && msg.contains("sign in") {
        "The site requires sign-in to verify this request"
    } else if [
        "login",
        "sign in",
        "sign-in",
        "cookies",
        "private video",
        "authentication",
    ]
    .iter()
    .any(|s| msg.contains(s))
    {
        "This media requires sign-in"
    } else if msg.contains("unsupported url") {
        "No supported media found at this address"
    } else if msg.contains("requested format") {
        "Selected format unavailable. Analyze the link again"
    } else if msg.contains("http error 403") {
        "The media site denied this request (HTTP 403)"
    } else if msg.contains("http error 429") {
        "Media site rate limited the request. Try again later"
    } else {
        "Could not read this media. Check the link or update media tools"
    };
    anyhow::anyhow!(message)
}

// Drain both pipes, including while a helper is blocked on the network. A bounded
// channel prevents a fast helper from running ahead of the destination disk.
fn run(
    mut command: Command,
    output: Option<File>,
    stopped: impl Fn() -> bool,
    mut consume: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    ensure!(!stopped(), "Stopped");
    command
        .stdout(output.map_or_else(Stdio::piped, Stdio::from))
        .stderr(Stdio::piped());
    let mut command = CommandWrap::from(command);
    #[cfg(unix)]
    command.wrap(ProcessGroup::leader());
    #[cfg(windows)]
    command.wrap(CreationFlags(0x08000000)).wrap(JobObject);
    let mut child = command.spawn().context("Could not start media tool")?;
    let stdout = child.stdout().take();
    let mut stderr = child.stderr().take().context("Missing media diagnostics")?;
    std::thread::scope(|scope| {
        let (tx, rx) = mpsc::sync_channel(4);
        let reader = scope.spawn(move || -> std::io::Result<()> {
            let Some(mut stdout) = stdout else {
                return Ok(());
            };
            loop {
                let mut buf = vec![0; 64 * 1024];
                let read = stdout.read(&mut buf)?;
                buf.truncate(read);
                if read == 0 || tx.send(buf).is_err() {
                    return Ok(());
                }
            }
        });
        let errors = scope.spawn(move || {
            let mut msg = Vec::new();
            let _ = (&mut stderr).take(16 * 1024).read_to_end(&mut msg);
            let _ = std::io::copy(&mut stderr, &mut std::io::sink());
            msg
        });
        let result = (|| {
            let poll = Duration::from_millis(60);
            loop {
                ensure!(!stopped(), "Stopped");
                match rx.recv_timeout(poll) {
                    Ok(bytes) => consume(&bytes)?,
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
            while child.try_wait()?.is_none() {
                ensure!(!stopped(), "Stopped");
                std::thread::sleep(poll);
            }
            Ok(child.wait()?)
        })();
        drop(rx);
        if result.is_err() {
            let _ = child.start_kill();
            let _ = child.wait();
        }
        let status = result?;
        let stderr = errors
            .join()
            .map_err(|_| anyhow::anyhow!("Media diagnostic read failed"))?;
        if !status.success() {
            return Err(failure(&stderr));
        }
        reader
            .join()
            .map_err(|_| anyhow::anyhow!("Media output read failed"))??;
        Ok(())
    })
}

pub(super) fn inspect(tools: &Tools, url: &str, stop: impl Fn() -> bool) -> Result<Value> {
    let mut cmd = extractor(tools);
    cmd.args(["--flat-playlist", "--dump-single-json", "--", url]);
    let mut buf = Vec::new();
    let start = Instant::now();
    let limit = Duration::from_secs(90);
    let result = run(
        cmd,
        None,
        || stop() || start.elapsed() >= limit,
        |bytes| {
            ensure!(
                buf.len() + bytes.len() <= 16 << 20,
                "Media information too large"
            );
            buf.extend_from_slice(bytes);
            Ok(())
        },
    );
    if start.elapsed() >= limit {
        bail!("Media analysis timed out")
    }
    result?;
    serde_json::from_slice(&buf).context("Invalid response from media tool")
}

pub(super) fn stream(
    tools: &Tools,
    data: &Value,
    format: &str,
    stop: impl Fn() -> bool,
    write: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    // Bind both tracks to this exact analysis. A fresh extraction of the page
    // could refer to a different item with the same format identifiers.
    let mut input = tempfile::tempfile()?;
    serde_json::to_writer(&mut input, data)?;
    input.rewind()?;
    let mut cmd = extractor(tools);
    cmd.stdin(input).args([
        "--no-simulate",
        "--match-filter",
        "!is_live",
        "-f",
        format,
        "-o",
        "-",
        "--load-info-json",
        "-",
    ]);
    run(cmd, None, stop, write)
}

#[cfg(feature = "desktop")]
pub(crate) fn probe_tools(tools: &Tools) -> Result<()> {
    for (path, args) in [
        (
            &tools.yt_dlp,
            &["--ignore-config", "--no-plugin-dirs", "--version"][..],
        ),
        (&tools.deno, &["--version"][..]),
        (&tools.ffprobe, &["-version"][..]),
        (&tools.ffmpeg, &["-hide_banner", "-encoders"][..]),
        (&tools.ffmpeg, &["-hide_banner", "-protocols"][..]),
    ] {
        let mut cmd = Command::new(path);
        cmd.stdin(Stdio::null()).args(args);
        let mut output = Vec::new();
        let start = Instant::now();
        run(
            cmd,
            None,
            || start.elapsed() > Duration::from_secs(30),
            |bytes| {
                ensure!(
                    output.len() + bytes.len() <= 1024 * 1024,
                    "Unexpected media component output"
                );
                output.extend_from_slice(bytes);
                Ok(())
            },
        )
        .context("A media component could not run on this system")?;
        let text = String::from_utf8_lossy(&output);
        ensure!(!text.trim().is_empty(), "No media component version found");
        let has = |name| text.split_whitespace().any(|token| token == name);
        match args.last() {
            Some(&"-encoders") => {
                ensure!(has("aac") && has("libmp3lame"), "Missing audio encoders")
            }
            Some(&"-protocols") => ensure!(has("fd"), "Missing FFmpeg file descriptor support"),
            _ => {}
        }
    }
    Ok(())
}

pub(super) fn assemble(cmd: Command, output: File, stop: impl Fn() -> bool) -> Result<()> {
    run(cmd, Some(output), stop, |_| Ok(())).context("Could not assemble the selected media format")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn public_errors_do_not_expose_signed_links() {
        let message =
            failure(b"ERROR: sign in with cookies to download https://example.com/secret");
        assert_eq!(message.to_string(), "This media requires sign-in");
        let dns = failure(b"curl: (6) Could not resolve host: example.test/secret");
        assert!(dns.to_string().contains("DNS"));
        assert!(!dns.to_string().contains("secret"));
        let check = failure(b"Sign in to confirm you're not a bot. Use cookies");
        assert!(check.to_string().contains("verify this request"));
        let denied = failure(b"ERROR: HTTP Error 403: Forbidden https://example.test/429");
        assert!(denied.to_string().contains("403"));
    }
    #[cfg(unix)]
    #[test]
    fn stop_interrupts_child_and_descendant() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "sleep 10 & wait"]);
        let start = Instant::now();
        assert!(
            run(
                cmd,
                None,
                || start.elapsed() > Duration::from_millis(150),
                |_| Ok(())
            )
            .is_err()
        );
        assert!(start.elapsed() < Duration::from_secs(4));
    }
}
