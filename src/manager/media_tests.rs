use std::fs;
use std::io::{
    BufRead,
    BufReader,
    Write,
};
use std::net::TcpListener;
use std::path::Path;
use std::time::Duration;

use tempfile::tempdir;
use tokio::time::timeout;

use super::*;
use crate::media::Selection;

async fn add(m: &DownloadManager, folder: &Path, url: &str, selection: Selection) -> Uuid {
    m.send_form(Command::AddMedia {
        url: url.into(),
        folder: folder.into(),
        selection,
    })
    .unwrap()
    .await
    .unwrap()
    .unwrap()
    .unwrap()
}

async fn wait(
    m: &mut DownloadManager,
    id: Uuid,
    condition: impl Fn(&Download) -> bool,
) -> Download {
    let next = m.updates.wait_for(|s| s.get(id).is_some_and(&condition));
    timeout(Duration::from_secs(10), next)
        .await
        .unwrap()
        .unwrap()
        .get(id)
        .unwrap()
        .clone()
}

#[derive(Clone, Copy, PartialEq)]
enum Resume {
    Accepted,
    Changed,
    Ignored,
}

fn fixture(response: Resume) -> (String, std::thread::JoinHandle<usize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/movie#clip", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        const TOTAL: usize = 4 << 20;
        for resume in [false, true] {
            let (mut stream, _) = listener.accept().unwrap();
            let headers = BufReader::new(&stream)
                .lines()
                .map(Result::unwrap)
                .take_while(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
                .to_lowercase();
            if resume {
                let (start, end) = headers
                    .split_once("range: bytes=")
                    .unwrap()
                    .1
                    .lines()
                    .next()
                    .unwrap()
                    .split_once('-')
                    .unwrap();
                let start: usize = start.parse().unwrap();
                assert!(start > 0 && start < TOTAL);
                assert_eq!(end, (TOTAL - 1).to_string());
                assert!(headers.contains("if-match: \"v1\""));
                if response == Resume::Ignored {
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nETag: \"v1\"\r\nContent-Length: {TOTAL}\r\n\r\n"
                    )
                    .unwrap();
                    let _ = stream.write_all(&vec![8; TOTAL]);
                    return start;
                }
                let tag = if response == Resume::Changed {
                    "v2"
                } else {
                    "v1"
                };
                write!(
                    stream,
                    "HTTP/1.1 206 Partial Content\r\nConnection: close\r\nETag: \"{tag}\"\r\n\
                    Content-Range: bytes {start}-{end}/{TOTAL}\r\nContent-Length: {}\r\n\r\n",
                    TOTAL - start
                )
                .unwrap();
                let _ = stream.write_all(&vec![
                    if response == Resume::Changed { 9 } else { 7 };
                    TOTAL - start
                ]);
                return start;
            }
            write!(stream, "HTTP/1.1 200 OK\r\nConnection: close\r\nETag: \"v1\"\r\nContent-Length: {TOTAL}\r\n\r\n").unwrap();
            for _ in 0..TOTAL / 32768 {
                if stream.write_all(&[7; 32768]).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        unreachable!()
    });
    (url, server)
}

#[tokio::test]
async fn media_pause_all_and_resume_after_reopening() {
    for response in [Resume::Accepted, Resume::Changed, Resume::Ignored] {
        let profile = tempdir().unwrap();
        let folder = tempdir().unwrap();
        let original = folder.path().join("Local video.mp4");
        fs::write(&original, b"keep").unwrap();
        let (url, server) = fixture(response);
        let mut m = DownloadManager::open_in(profile.path()).unwrap();
        let outcomes = m.subscribe_outcomes().unwrap();
        let id = add(&m, folder.path(), &url, Selection::test_video()).await;
        wait(&mut m, id, |d| d.bytes > 0).await;
        assert_eq!(
            add(&m, folder.path(), &url, Selection::test_video()).await,
            id
        );
        let mut audio = serde_json::to_value(Selection::test_video()).unwrap();
        audio["audio"] = true.into();
        audio["ext"] = "m4a".into();
        let second = add(
            &m,
            folder.path(),
            &url,
            serde_json::from_value(audio).unwrap(),
        )
        .await;
        assert_ne!(second, id);
        assert_eq!(
            m.updates.borrow().get(second).unwrap().status,
            Status::Queued
        );
        m.send(Command::PauseAll).unwrap();
        timeout(
            Duration::from_secs(10),
            m.updates.wait_for(|s| s.paused_all),
        )
        .await
        .unwrap()
        .unwrap();
        let saved = m.updates.borrow().get(id).unwrap().bytes;
        assert!(saved > 0);
        assert_eq!(
            m.updates.borrow().get(second).unwrap().status,
            Status::Paused
        );
        assert!(outcomes.is_empty());
        drop(m);
        let mut m = DownloadManager::open_in(profile.path()).unwrap();
        let mut outcomes = m.subscribe_outcomes().unwrap();
        let restored = m.updates.borrow().get(id).unwrap().clone();
        assert_eq!(restored.url, url);
        assert_eq!(restored.media, Some(Selection::test_video()));
        assert_eq!(restored.status, Status::Paused);
        assert_eq!(restored.bytes, saved);
        assert!(!restored.needs_restart);
        m.send(Command::Resume(id)).unwrap();
        let done = wait(&mut m, id, |d| {
            d.status == Status::Completed || d.needs_restart || d.status == Status::Failed
        })
        .await;
        assert_ne!(done.status, Status::Failed, "{done:?}");
        let outcome = outcomes.try_recv().unwrap();
        assert_eq!(outcome.id, id);
        assert_eq!(outcome.status, done.status);
        assert_eq!(outcome.name, done.name);
        assert_eq!(server.join().unwrap() as u64, saved);
        assert_eq!(fs::read(&original).unwrap(), b"keep");
        if response != Resume::Accepted {
            assert_eq!(done.status, Status::Interrupted);
            assert!(done.needs_restart);
            assert_eq!(done.bytes, saved);
            assert!(!done.path().exists());
            let partial = fs::read_dir(folder.path())
                .unwrap()
                .map(|p| p.unwrap().path())
                .find(|p| p.extension().is_some_and(|ext| ext == "brook"))
                .unwrap();
            assert_eq!(fs::read(&partial).unwrap(), vec![7; saved as usize]);
            m.send(Command::Cancel(id)).unwrap();
            wait(&mut m, id, |d| d.status == Status::Canceled).await;
            assert!(!partial.exists());
        } else {
            assert_eq!(done.status, Status::Completed, "{done:?}");
            assert_eq!(done.name, "Local video (1).mp4");
            assert_eq!(fs::read(done.path()).unwrap(), vec![7; 4 << 20]);
            assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 2);
        }
        assert!(outcomes.is_empty());
    }
}

#[test]
fn media_crash_preserves_unsynced_bytes_for_explicit_restart() {
    let profile = tempdir().unwrap();
    let folder = tempdir().unwrap();
    let root = profile.path();
    let (db, _, _) = Db::open(Some(root.into())).unwrap();
    let version = || {
        rusqlite::Connection::open(root.join("brook.db"))
            .unwrap()
            .pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))
            .unwrap()
    };
    assert_eq!(version(), 5);
    let mut view = Download::new(
        "https://example.test/clip".parse().unwrap(),
        folder.path().into(),
    );
    let id = view.id;
    view.media = Some(Selection::test_video());
    let mut job = Job {
        view,
        partial: None,
    };
    db.save(&job).unwrap();
    assert_eq!(version(), 6);
    let (path, identity) = db.create(&job, false).unwrap();
    job.partial = Some(crate::download::PartialFile {
        path: path.clone(),
        identity,
        source: job.view.url.clone(),
        etag: None,
        plan: None,
        saved: Default::default(),
        complete: false,
        stream_hash: None,
        copy_id: None,
        single_on_restart: false,
    });
    db.replace(&job, None).unwrap();
    fs::write(&path, b"unsynced").unwrap();
    drop(db);
    let m = DownloadManager::open_in(root).unwrap();
    let d = m.updates.borrow().get(id).unwrap().clone();
    assert_eq!(d.status, Status::Interrupted);
    assert!(d.needs_restart && d.would_lose_progress());
    m.send(Command::Resume(id)).unwrap();
    m.flush_commands().unwrap().blocking_recv().unwrap();
    assert_eq!(
        m.updates.borrow().get(id).unwrap().status,
        Status::Interrupted
    );
    assert_eq!(fs::read(path).unwrap(), b"unsynced");
}

#[tokio::test]
async fn edited_media_is_never_published() {
    let profile = tempdir().unwrap();
    let folder = tempdir().unwrap();
    let mut m = DownloadManager::open_in(profile.path()).unwrap();
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/video", socket.local_addr().unwrap());
    let (release, wait_for_edit) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        let (mut client, _) = socket.accept().unwrap();
        for line in BufReader::new(&client).lines() {
            if line.unwrap().is_empty() {
                break;
            }
        }
        write!(
            client,
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 8\r\n\r\npart"
        )
        .unwrap();
        wait_for_edit.recv_timeout(Duration::from_secs(10)).unwrap();
        write!(client, "last").unwrap();
    });
    let id = add(&m, folder.path(), &url, Selection::test_video()).await;
    wait(&mut m, id, |d| d.bytes == 4).await;
    let partial = fs::read_dir(folder.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::OpenOptions::new()
        .write(true)
        .open(&partial)
        .unwrap()
        .write_all(b"edit")
        .unwrap();
    release.send(()).unwrap();
    let result = wait(&mut m, id, |d| !d.status.busy()).await;
    server.join().unwrap();
    assert!(result.needs_restart && !result.path().exists());
    assert_eq!(fs::read(partial).unwrap(), b"editlast");
}
