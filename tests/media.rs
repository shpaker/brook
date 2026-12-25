//! Exercise the real tools without contacting a media site.
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use brook::{
    DownloadManager,
    Status,
    media,
    media_tools,
};
use wiremock::matchers::{
    header,
    path,
};
use wiremock::{
    Mock,
    MockServer,
    ResponseTemplate,
};

async fn save(
    manager: &mut DownloadManager,
    folder: &std::path::Path,
    url: &str,
    selection: &media::Selection,
) -> std::path::PathBuf {
    let id = manager
        .send_form(brook::Command::AddMedia {
            url: url.into(),
            folder: folder.into(),
            selection: selection.clone(),
        })
        .unwrap()
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let snapshot = tokio::time::timeout(
        Duration::from_secs(90),
        manager
            .updates
            .wait_for(|s| s.get(id).is_some_and(|d| !d.status.busy())),
    )
    .await
    .unwrap()
    .unwrap();
    let result = snapshot.get(id).unwrap();
    assert_eq!(result.status, Status::Completed, "{:?}", result.error);
    assert_eq!(
        result.bytes,
        std::fs::metadata(result.path()).unwrap().len()
    );
    result.path()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a disposable BROOK_APP_DIR with installed media tools"]
async fn public_video_and_audio() {
    let profile = std::env::var("BROOK_APP_DIR").unwrap();
    assert!(!profile.is_empty());
    let tools = media_tools::resolve(profile.as_ref()).unwrap();
    let mut manager = DownloadManager::open().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("sample.mp4");
    assert!(
        Command::new(&tools.ffmpeg)
            .args([
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=blue:s=320x240:r=24",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=44100:cl=stereo",
                "-t",
                "1",
                "-c:v",
                "mpeg4",
                "-c:a",
                "aac",
                "-movflags",
                "+faststart"
            ])
            .arg(&source)
            .status()
            .unwrap()
            .success()
    );
    let data = std::fs::read(&source).unwrap();
    let server = MockServer::start().await;
    Mock::given(path("/sample.mp4"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(data.clone(), "video/mp4"))
        .mount(&server)
        .await;
    let url = format!("{}/watch", server.uri());
    Mock::given(path("/watch")).respond_with(ResponseTemplate::new(200).set_body_raw(
        r#"<html><head><title>Local sample</title></head><body><video src="/sample.mp4" controls></video></body></html>"#,"text/html")).mount(&server).await;
    let info = media::analyze(&url, &AtomicBool::new(false)).unwrap();
    let video = save(
        &mut manager,
        dir.path(),
        &url,
        &info.video[0].variants[0].selection,
    )
    .await;
    assert_eq!(std::fs::read(video).unwrap(), data);
    for (choice, codec) in info.audio.iter().zip(["aac", "mp3", "aac"]) {
        let audio = save(
            &mut manager,
            dir.path(),
            &url,
            &choice.variants[0].selection,
        )
        .await;
        let output = Command::new(&tools.ffprobe)
            .args([
                "-loglevel",
                "error",
                "-show_entries",
                "stream=codec_name",
                "-of",
                "csv=p=0",
            ])
            .arg(audio)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), codec);
    }
    assert_eq!(info.audio.len(), 3);
    // A public page can issue an anonymous cookie scoped to its media URL.
    Mock::given(path("/guest"))
        .respond_with(ResponseTemplate::new(200)
            .insert_header("Set-Cookie", "guest=example; Path=/")
            .set_body_raw(r#"<html><head><title>Guest</title></head><body><video src="/guest.mp4"></video></body></html>"#, "text/html"))
        .mount(&server)
        .await;
    Mock::given(path("/guest.mp4"))
        .and(header("cookie", "guest=example"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(data.clone(), "video/mp4"))
        .mount(&server)
        .await;
    let url = format!("{}/guest", server.uri());
    let info = media::analyze(&url, &AtomicBool::new(false)).unwrap();
    let selection = &info.video[0].variants[0].selection;
    assert!(
        !serde_json::to_string(selection)
            .unwrap()
            .contains("guest=example")
    );
    let output = save(&mut manager, dir.path(), &url, selection).await;
    assert_eq!(std::fs::read(output).unwrap(), data);

    // Split the same sample into independent HLS tracks to exercise both
    // helper streams and the seekable FFmpeg inputs and output.
    for (name, mapping, codec) in [("video", "0:v:0", "libx264"), ("audio", "0:a:0", "aac")] {
        assert!(
            Command::new(&tools.ffmpeg)
                .current_dir(dir.path())
                .args([
                    "-loglevel",
                    "error",
                    "-i",
                    "sample.mp4",
                    "-map",
                    mapping,
                    "-c",
                    codec,
                    "-f",
                    "hls"
                ])
                .arg(format!("{name}.m3u8"))
                .status()
                .unwrap()
                .success()
        );
        for (suffix, kind) in [
            (".m3u8", "application/vnd.apple.mpegurl"),
            ("0.ts", "video/mp2t"),
        ] {
            let filename = format!("{name}{suffix}");
            Mock::given(path(format!("/{filename}")))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_raw(std::fs::read(dir.path().join(filename)).unwrap(), kind),
                )
                .mount(&server)
                .await;
        }
    }
    let master = r#"#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="sound",NAME="English",DEFAULT=YES,AUTOSELECT=YES,URI="audio.m3u8"
#EXT-X-STREAM-INF:BANDWIDTH=400000,RESOLUTION=320x240,CODECS="avc1.4d401f,mp4a.40.2",AUDIO="sound"
video.m3u8
"#;
    Mock::given(path("/master.m3u8"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(master, "application/vnd.apple.mpegurl"),
        )
        .mount(&server)
        .await;
    let url = format!("{}/master.m3u8", server.uri());
    let info = media::analyze(&url, &AtomicBool::new(false)).unwrap();
    let video = save(
        &mut manager,
        dir.path(),
        &url,
        &info.video[0].variants[0].selection,
    )
    .await;
    let output = Command::new(&tools.ffprobe)
        .args([
            "-loglevel",
            "error",
            "-show_entries",
            "stream=codec_name",
            "-of",
            "csv=p=0",
        ])
        .arg(video)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .collect::<Vec<_>>(),
        ["h264", "aac"]
    );
}
