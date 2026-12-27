use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{
    AtomicUsize,
    Ordering,
};
use std::time::Duration;

use brook::{
    Command,
    Download,
    DownloadManager,
    Status,
};
use tempfile::{
    TempDir,
    tempdir,
};
use wiremock::matchers::method;
use wiremock::{
    Mock,
    MockServer,
    Request,
    ResponseTemplate,
};

const MB: usize = 1024 * 1024;
// Concurrent transfers can spend over ten seconds queued on Windows runners.
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(30);

fn profile() -> TempDir {
    let dir = tempdir().unwrap();
    fs::write(
        dir.path().join("brook.yaml"),
        "download:\n  piece_size_min_mib: 1\n  piece_size_max_mib: 1\n",
    )
    .unwrap();
    dir
}
fn add(m: &DownloadManager, path: &Path, url: &str) {
    m.send(Command::Add {
        url: url.into(),
        folder: path.into(),
        set_default: true,
    })
    .unwrap();
}
async fn wait(m: &mut DownloadManager, condition: impl Fn(&Download) -> bool) -> Download {
    wait_with_timeout(m, TRANSFER_TIMEOUT, condition).await
}
async fn wait_with_timeout(
    m: &mut DownloadManager,
    timeout: Duration,
    condition: impl Fn(&Download) -> bool,
) -> Download {
    tokio::time::timeout(timeout, async {
        loop {
            m.updates.changed().await.unwrap();
            if let Some(d) = m.updates.borrow().downloads.iter().find(|d| condition(d)) {
                return d.clone();
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("Timeout: {:?}", *m.updates.borrow()))
}

async fn ranges(len: usize, version: Arc<AtomicUsize>) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(move |r: &Request| {
            let v = version.load(Ordering::SeqCst);
            let tag = format!("\"{v}\"");
            let (start, end) = r.headers["range"].to_str().unwrap()[6..]
                .split_once('-')
                .unwrap();
            let a = start.parse::<usize>().unwrap();
            let b = end.parse::<usize>().unwrap();
            if b > 0 {
                assert_eq!(r.headers["if-match"], tag);
            }
            let mut res = ResponseTemplate::new(206)
                .insert_header("etag", tag.as_str())
                .insert_header("content-range", format!("bytes {a}-{b}/{len}").as_str());
            if b > 0 {
                res = res.set_delay(Duration::from_millis(if a == 0 { 50 } else { 270 }));
            }
            res.set_body_bytes(vec![(a / MB + v) as u8; b - a + 1])
        })
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn form_replies_identify_each_add_even_when_watch_updates_coalesce() {
    let root = profile();
    let downloads = tempdir().unwrap();
    let m = DownloadManager::open_in(root.path()).unwrap();
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(30)))
        .mount(&server)
        .await;
    let submit = |name: &str| {
        m.send_form(Command::Add {
            url: format!("{}/{name}", server.uri()),
            folder: downloads.path().into(),
            set_default: false,
        })
        .unwrap()
    };
    let first = submit("first").await.unwrap().unwrap().unwrap();
    // Closing immediately after Add must already see a busy queue.
    assert!(m.updates.borrow().get(first).unwrap().status.busy());
    let duplicate = submit("first#again");
    let second = submit("second");
    let second = second.await.unwrap().unwrap().unwrap();
    assert_ne!(first, second);
    assert_eq!(m.updates.borrow().selection.unwrap().1, second);
    assert_eq!(duplicate.await.unwrap().unwrap(), Some(first));
    assert_eq!(m.updates.borrow().downloads.len(), 2);
}

#[tokio::test]
async fn outcomes_keep_every_live_attempt_without_replaying_history() {
    let root = profile();
    let downloads = tempdir().unwrap();
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(|r: &Request| match r.url.path() {
            "/missing" => ResponseTemplate::new(404),
            _ => ResponseTemplate::new(200).set_body_bytes("saved"),
        })
        .mount(&server)
        .await;
    let mut m = DownloadManager::open_in(root.path()).unwrap();
    let mut outcomes = m.subscribe_outcomes().unwrap();
    drop(m.subscribe_outcomes().unwrap());
    for name in ["a", "b", "c", "d", "e", "f", "missing"] {
        add(&m, downloads.path(), &format!("{}/{name}", server.uri()));
    }

    // Let more results accumulate than fit in the recent list before reading any.
    let failed = {
        let all_done = m.updates.wait_for(|s| s.downloads.len() == 7 && !s.busy());
        let state = tokio::time::timeout(TRANSFER_TIMEOUT, all_done)
            .await
            .expect("Timed out waiting for all seven download outcomes")
            .unwrap();
        let mut seen = std::collections::HashSet::new();
        for _ in 0..7 {
            let outcome = outcomes.try_recv().unwrap();
            assert!(seen.insert(outcome.id));
            let row = state.get(outcome.id).unwrap();
            assert_eq!(outcome.name, row.name);
            assert_eq!(outcome.status, row.status);
            if row.name != "missing" {
                assert_eq!(row.status, Status::Completed);
            }
        }
        let failed = state
            .downloads
            .iter()
            .find(|d| d.name == "missing")
            .unwrap();
        assert_eq!(failed.status, Status::Failed);
        assert!(outcomes.is_empty());
        failed.id
    };
    m.send(Command::Retry(failed)).unwrap();
    wait(&mut m, |d| {
        d.status == Status::Failed && d.attempts == Some(2)
    })
    .await;
    let retry = outcomes.try_recv().unwrap();
    assert_eq!(retry.id, failed);
    assert_eq!(retry.status, Status::Failed);
    assert!(outcomes.is_empty());
    drop(m);
    assert!(outcomes.recv().await.is_none());

    let m = DownloadManager::open_in(root.path()).unwrap();
    let fresh = m.subscribe_outcomes().unwrap();
    m.flush_commands().unwrap().await.unwrap();
    assert!(fresh.is_empty());
}

#[tokio::test]
async fn quit_observes_an_ordinary_start_or_resume_before_the_next_progress_tick() {
    let root = profile();
    let downloads = tempdir().unwrap();
    let mut m = DownloadManager::open_in(root.path()).unwrap();
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(30)))
        .mount(&server)
        .await;
    add(&m, downloads.path(), &server.uri());
    m.flush_commands().unwrap().await.unwrap();
    let id = m.updates.borrow().downloads[0].id;
    assert!(m.updates.borrow().busy());
    m.send(Command::Pause(id)).unwrap();
    wait(&mut m, |d| d.status == Status::Paused).await;
    m.send(Command::Resume(id)).unwrap();
    m.flush_commands().unwrap().await.unwrap();
    assert!(m.updates.borrow().get(id).unwrap().status.busy());
}

#[tokio::test]
async fn form_errors_are_addressed_and_dropped_receivers_do_not_cancel_commands() {
    let root = profile();
    let downloads = tempdir().unwrap();
    let m = DownloadManager::open_in(root.path()).unwrap();
    assert!(m.send_form(Command::PauseAll).is_err());
    let set_folder = || Command::SetFolder(downloads.path().into());
    drop(m.send_form(set_folder()).unwrap());
    m.send(Command::WindowSize(530, 410)).unwrap();
    let invalid_folder = || Command::SetFolder(downloads.path().join("missing"));
    let folder_error = m.send_form(invalid_folder()).unwrap();
    let add_error = m
        .send_form(Command::Add {
            url: "invalid".into(),
            folder: downloads.path().into(),
            set_default: false,
        })
        .unwrap();
    assert_eq!(
        add_error.await.unwrap().unwrap_err().to_string(),
        "Enter an HTTP or HTTPS URL"
    );
    assert_eq!(
        folder_error.await.unwrap().unwrap_err().to_string(),
        "Choose a writable folder"
    );
    {
        let state = m.updates.borrow();
        assert_eq!(state.folder, downloads.path().canonicalize().unwrap());
        assert_eq!(state.window, Some((530, 410)));
        assert!(state.form_error.is_none());
        assert_eq!(state.notice.as_ref().unwrap().1, "Default folder updated");
    }

    // Ordinary send still delivers form failures through the shared snapshot.
    m.send(invalid_folder()).unwrap();
    assert_eq!(
        m.send_form(set_folder()).unwrap().await.unwrap().unwrap(),
        None
    );
    assert_eq!(
        m.updates.borrow().form_error.as_ref().unwrap().1,
        "Choose a writable folder"
    );
}

#[tokio::test]
async fn rejected_folder_change_stays_rejected_after_saving_window_size() {
    let root = profile();
    let original = tempdir().unwrap();
    let rejected = tempdir().unwrap();
    let m = DownloadManager::open_in(root.path()).unwrap();
    let set_folder = |path: &Path| m.send_form(Command::SetFolder(path.into())).unwrap();
    set_folder(original.path()).await.unwrap().unwrap();
    let db = rusqlite::Connection::open(root.path().join("brook.db")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_settings BEFORE INSERT ON settings
        BEGIN SELECT RAISE(FAIL, 'disk full'); END;",
    )
    .unwrap();
    let error = set_folder(rejected.path()).await.unwrap().unwrap_err();
    assert!(error.to_string().contains("disk full"));
    let expected = original.path().canonicalize().unwrap();
    assert_eq!(m.updates.borrow().folder, expected);

    db.execute_batch("DROP TRIGGER reject_settings").unwrap();
    m.send(Command::WindowSize(530, 410)).unwrap();
    m.flush_commands().unwrap().await.unwrap();
    drop(m);
    let reopened = DownloadManager::open_in(root.path()).unwrap();
    assert_eq!(reopened.updates.borrow().window, Some((530, 410)));
    assert_eq!(reopened.updates.borrow().folder, expected);
}

#[tokio::test]
async fn parallel_pause_restart_and_short_tail() {
    let root = profile();
    let path = root.path();
    let len = 21 * MB + 15;
    let server = ranges(len, Arc::new(AtomicUsize::new(1))).await;
    let url = format!("{}/disk.iso", server.uri());
    let mut m = DownloadManager::open_in(path).unwrap();
    assert!(DownloadManager::open_in(path).is_err());
    add(&m, path, &url);
    add(&m, path, &format!("{url}#again"));
    let active = wait(&mut m, |d| d.saved > 0 && d.active >= 2).await;
    assert_eq!(m.updates.borrow().downloads.len(), 1);
    m.send(Command::Pause(active.id)).unwrap();
    let paused = wait(&mut m, |d| d.status == Status::Paused).await;
    assert!(paused.saved > 0 && paused.saved < 22);
    assert_eq!(paused.active, 0);
    let count = server.received_requests().await.unwrap().len();
    tokio::time::sleep(Duration::from_millis(380)).await;
    assert_eq!(server.received_requests().await.unwrap().len(), count);
    drop(m);
    let mut m = DownloadManager::open_in(path).unwrap();
    assert_eq!(m.updates.borrow().downloads[0].saved, paused.saved);
    assert_eq!(m.updates.borrow().downloads[0].bytes, paused.bytes);
    // Pause immediately while the saved chunks are being rechecked.
    m.send(Command::Resume(active.id)).unwrap();
    m.send(Command::Pause(active.id)).unwrap();
    let rechecked = wait(&mut m, |d| d.status == Status::Paused).await;
    assert!(!rechecked.needs_restart);
    assert_eq!(rechecked.bytes, paused.bytes);
    let count = server.received_requests().await.unwrap().len();
    m.send(Command::Resume(active.id)).unwrap();
    // Each remaining part includes a delayed response and a disk sync.
    // On Windows runners the last sync can take us past the usual 10 s.
    let done = wait_with_timeout(&mut m, Duration::from_secs(60), |d| {
        d.status == Status::Completed
    })
    .await;
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len() - count, 1 + 22 - paused.saved as usize);
    assert_eq!(done.saved, 22);
    assert_eq!(done.attempts, Some(1));
    let bytes = fs::read(done.path()).unwrap();
    assert_eq!(bytes.len(), len);
    assert!(
        bytes
            .chunks(MB)
            .enumerate()
            .all(|(i, c)| c.iter().all(|&b| b == (i + 1) as u8))
    );
    m.send(Command::Remove(active.id)).unwrap();
    drop(m);
    assert!(done.path().exists());
    assert!(
        DownloadManager::open_in(path)
            .unwrap()
            .updates
            .borrow()
            .downloads
            .is_empty()
    );
}

#[tokio::test]
async fn changed_version_and_tampered_file_are_not_merged() {
    for case in 0..3 {
        let root = profile();
        let path = root.path();
        let version = Arc::new(AtomicUsize::new(1));
        let server = ranges(3 * MB, version.clone()).await;
        let mut m = DownloadManager::open_in(path).unwrap();
        add(&m, path, &format!("{}/test.zip", server.uri()));
        let id = wait(&mut m, |d| d.saved == 1).await.id;
        m.send(Command::Pause(id)).unwrap();
        wait(&mut m, |d| d.status == Status::Paused).await;
        let part = partial_path(path);
        match case {
            0 => version.store(2, Ordering::SeqCst),
            1 => fs::write(&part, b"bad").unwrap(),
            _ => fs::write(&part, vec![42; 3 * MB]).unwrap(),
        }
        let before = fs::read(&part).unwrap();
        m.send(Command::Resume(id)).unwrap();
        let failed = wait(&mut m, |d| d.needs_restart).await;
        assert!(!failed.path().exists());
        assert_eq!(before, fs::read(&part).unwrap());
        m.send(Command::Restart(id)).unwrap();
        let done = wait(&mut m, |d| d.status == Status::Completed).await;
        assert_eq!(
            fs::read(done.path()).unwrap()[0],
            version.load(Ordering::SeqCst) as u8
        );
    }
}

#[tokio::test]
async fn full_response_never_overwrites_or_appends() {
    let root = profile();
    let path = root.path();
    fs::write(path.join("name.txt"), "old").unwrap();
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header(
                    "Content-Disposition",
                    "attachment; filename=\"../name.txt\"",
                )
                .set_body_bytes("ABCDEF"),
        )
        .mount(&server)
        .await;
    let mut m = DownloadManager::open_in(path).unwrap();
    add(&m, path, &server.uri());
    let d = wait(&mut m, |d| d.status == Status::Completed).await;
    assert_eq!(d.name, "name (1).txt");
    assert_eq!(d.bytes, 6);
    assert_eq!(fs::read(d.path()).unwrap(), b"ABCDEF");
    assert_eq!(fs::read(path.join("name.txt")).unwrap(), b"old");
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn clear_history_is_atomic_and_keeps_files_and_unconfirmed_entries() {
    let root = profile();
    let downloads = tempdir().unwrap();
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(|request: &Request| match request.url.path() {
            "/done" | "/later" => ResponseTemplate::new(200).set_body_bytes("saved"),
            "/failed" => ResponseTemplate::new(404),
            _ => ResponseTemplate::new(200).set_delay(Duration::from_secs(30)),
        })
        .mount(&server)
        .await;
    let mut m = DownloadManager::open_in(root.path()).unwrap();
    let submit = |name: &str, m: &DownloadManager| {
        add(m, downloads.path(), &format!("{}/{name}", server.uri()))
    };
    submit("done", &m);
    let done = wait(&mut m, |d| d.status == Status::Completed).await;
    submit("failed", &m);
    let failed = wait(&mut m, |d| d.status == Status::Failed).await;
    submit("cancel", &m);
    let cancel = wait(&mut m, |d| d.status.busy()).await;
    m.send(Command::Cancel(cancel.id)).unwrap();
    wait(&mut m, |d| d.status == Status::Canceled).await;
    submit("pause", &m);
    let paused = wait(&mut m, |d| d.status.busy()).await;
    m.send(Command::Pause(paused.id)).unwrap();
    wait(&mut m, |d| d.status == Status::Paused).await;
    submit("active", &m);
    let active = wait(&mut m, |d| d.status.busy()).await;
    let mut ids: Vec<_> = m.updates.borrow().downloads.iter().map(|d| d.id).collect();
    ids.extend([done.id, brook::Uuid::new_v4()]);
    submit("later", &m);
    let later = wait(&mut m, |d| d.id != done.id && d.status == Status::Completed).await;

    let db = rusqlite::Connection::open(root.path().join("brook.db")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_second BEFORE DELETE ON downloads
        WHEN (SELECT count(*) FROM downloads) = 5
        BEGIN SELECT RAISE(FAIL, 'disk full'); END;",
    )
    .unwrap();
    m.send(Command::ClearHistory(ids.clone())).unwrap();
    m.flush_commands().unwrap().await.unwrap();
    assert_eq!(m.updates.borrow().downloads.len(), 6);
    let rows: i64 = db
        .query_row("SELECT count(*) FROM downloads", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 6);
    db.execute_batch("DROP TRIGGER reject_second").unwrap();
    m.send(Command::ClearHistory(ids)).unwrap();
    m.flush_commands().unwrap().await.unwrap();
    assert!(m.updates.borrow().get(active.id).unwrap().status.busy());
    assert_eq!(m.updates.borrow().downloads.len(), 4);
    drop(m);
    let m = DownloadManager::open_in(root.path()).unwrap();
    let state = m.updates.borrow();
    assert!(state.get(done.id).is_none());
    assert!(state.get(cancel.id).is_none());
    assert_eq!(state.get(paused.id).unwrap().status, Status::Paused);
    assert_eq!(state.get(failed.id).unwrap().status, Status::Failed);
    assert_eq!(state.get(later.id).unwrap().status, Status::Completed);
    assert_eq!(fs::read(done.path()).unwrap(), b"saved");
}

#[tokio::test]
async fn cancel_during_retry() {
    let dir = profile();
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    let mut m = DownloadManager::open_in(dir.path()).unwrap();
    let outcomes = m.subscribe_outcomes().unwrap();
    add(&m, dir.path(), &server.uri());
    let d = wait(&mut m, |d| d.status == Status::Waiting).await;
    m.send(Command::Cancel(d.id)).unwrap();
    wait(&mut m, |d| d.status == Status::Canceled).await;
    assert!(outcomes.is_empty());
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

// The first connection delivers a partial body. A second full response must
// never be appended to it, even when the response had no Content-Length.
#[tokio::test]
async fn broken_single_stream_requires_explicit_restart() {
    use std::io::{
        BufRead,
        BufReader,
        Write,
    };
    use std::net::TcpListener;
    for chunked in [false, true] {
        let dir = profile();
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/movie", server.local_addr().unwrap());
        let requests = Arc::new(AtomicUsize::new(0));
        let count = requests.clone();
        let thread = std::thread::spawn(move || {
            for (i, stream) in server.incoming().take(2).enumerate() {
                let mut stream = stream.unwrap();
                for line in BufReader::new(&stream).lines() {
                    if line.unwrap().is_empty() {
                        break;
                    }
                }
                count.fetch_add(1, Ordering::SeqCst);
                let header = if chunked {
                    "Transfer-Encoding: chunked"
                } else {
                    "Content-Length: 6"
                };
                let body = match (i, chunked) {
                    (0, true) => "3\r\nABC\r\n",
                    (0, false) => "ABC",
                    (_, true) => "6\r\nABCDEF\r\n0\r\n\r\n",
                    _ => "ABCDEF",
                };
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\n{header}\r\nConnection: close\r\n\r\n{body}"
                )
                .unwrap();
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        let mut m = DownloadManager::open_in(dir.path()).unwrap();
        add(&m, dir.path(), &url);
        let d = wait(&mut m, |d| d.status == Status::Failed).await;
        assert!(d.needs_restart);
        assert_eq!(d.bytes, 3);
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        assert!(!d.path().exists());
        m.send(Command::Restart(d.id)).unwrap();
        let done = wait(&mut m, |d| d.status == Status::Completed).await;
        assert_eq!(done.bytes, 6);
        assert_eq!(done.total, Some(6));
        assert_eq!(done.attempts, Some(2));
        assert_eq!(fs::read(done.path()).unwrap(), b"ABCDEF");
        thread.join().unwrap();
    }
}

#[tokio::test]
async fn global_limit_and_pause_all_on_stalled_requests() {
    let root = profile();
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(|r: &Request| {
            if r.headers["range"] == "bytes=0-0" {
                ResponseTemplate::new(206)
                    .insert_header("content-range", "bytes 0-0/52428800")
                    .insert_header("etag", "\"v1\"")
                    .set_body_bytes(vec![1])
            } else {
                ResponseTemplate::new(500).set_delay(Duration::from_secs(30))
            }
        })
        .mount(&server)
        .await;
    let mut m = DownloadManager::open_in(root.path()).unwrap();
    for n in 0..6 {
        add(&m, root.path(), &format!("{}/{n}", server.uri()));
    }
    // Let all six files finish setup on slow disks before testing PauseAll.
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            m.updates.changed().await.unwrap();
            let count = m
                .updates
                .borrow()
                .downloads
                .iter()
                .map(|d| d.active)
                .sum::<usize>();
            assert!(count <= 12);
            if count == 12 {
                break;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("Timeout starting 12 requests: {:?}", *m.updates.borrow()));
    m.send(Command::PauseAll).unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !m.updates.borrow().paused_all {
            m.updates.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    drop(m);
    let reopened = DownloadManager::open_in(root.path()).unwrap();
    let state = reopened.updates.borrow();
    assert_eq!(state.downloads.len(), 6);
    assert!(
        state
            .downloads
            .iter()
            .all(|d| d.status == Status::Paused && d.active == 0)
    );
}

#[tokio::test]
async fn weak_etag_or_unknown_length_requires_a_single_full_request() {
    for range_header in ["bytes 0-0/2097152", "bytes 0-0/*"] {
        let root = profile();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(move |r: &Request| {
                if let Some(range) = r.headers.get("range") {
                    assert_eq!(range, "bytes=0-0");
                    ResponseTemplate::new(206)
                        .insert_header("content-range", range_header)
                        .insert_header("etag", "W/\"weak\"")
                        .set_body_bytes(vec![0])
                } else {
                    ResponseTemplate::new(200).set_body_bytes(vec![5; 2 * MB])
                }
            })
            .mount(&server)
            .await;
        let mut m = DownloadManager::open_in(root.path()).unwrap();
        add(&m, root.path(), &format!("{}/data", server.uri()));
        let done = wait(&mut m, |d| d.status == Status::Completed).await;
        assert!(!done.parallel());
        assert_eq!(fs::read(done.path()).unwrap(), vec![5; 2 * MB]);
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
    }
}

#[tokio::test]
async fn rejected_if_match_without_saved_chunks_falls_back_to_one_full_response() {
    let root = profile();
    let server = MockServer::start().await;
    let probes = AtomicUsize::new(0);
    Mock::given(method("GET"))
        .respond_with(move |r: &Request| {
            match r.headers.get("range").map(|v| v.to_str().unwrap()) {
                Some("bytes=0-0") => {
                    // The next probe may hit another edge with a different ETag.
                    let version = probes.fetch_add(1, Ordering::SeqCst) + 1;
                    ResponseTemplate::new(206)
                        .insert_header("content-range", "bytes 0-0/2097152")
                        .insert_header("etag", format!("\"v{version}\"").as_str())
                        .set_body_bytes(vec![version as u8])
                }
                Some("bytes=0-1048575") => {
                    assert_eq!(r.headers["if-match"], "\"v1\"");
                    ResponseTemplate::new(412).set_body_bytes("Precondition Failed")
                }
                None => {
                    assert!(!r.headers.contains_key("if-match"));
                    ResponseTemplate::new(200)
                        .insert_header("etag", "\"v2\"")
                        .set_body_bytes(vec![2; 2 * MB])
                }
                _ => panic!("unexpected range"),
            }
        })
        .mount(&server)
        .await;
    let mut m = DownloadManager::open_in(root.path()).unwrap();
    let mut outcomes = m.subscribe_outcomes().unwrap();
    add(&m, root.path(), &format!("{}/image+1.img.gz", server.uri()));
    let done = wait(&mut m, |d| !d.status.busy()).await;
    assert_eq!(done.status, Status::Completed);
    assert_eq!(outcomes.try_recv().unwrap().status, Status::Completed);
    assert!(outcomes.is_empty());
    assert!(!done.parallel() && !done.needs_restart);
    assert_eq!((done.saved, done.bytes), (0, (2 * MB) as u64));
    assert_eq!(fs::read(done.path()).unwrap(), vec![2; 2 * MB]);
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 4);
    assert!(!requests.last().unwrap().headers.contains_key("range"));
}

#[tokio::test]
async fn incompatible_range_responses_never_reach_disk() {
    for case in 0..4 {
        let root = profile();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(move |r: &Request| {
                if r.headers["range"] == "bytes=0-0" {
                    return ResponseTemplate::new(206)
                        .insert_header("content-range", "bytes 0-0/2097152")
                        .insert_header("etag", "\"v1\"")
                        .set_body_bytes(vec![1]);
                }
                assert_eq!(r.headers["range"], "bytes=0-1048575");
                let (code, range, tag) = match case {
                    0 => (200, "bytes 0-1048575/2097152", "\"v1\""),
                    1 => (206, "bytes 0-10/5", "\"v1\""),
                    2 => (206, "bytes 0-1048575/2097153", "\"v1\""),
                    _ => (206, "bytes 0-1048575/2097152", "\"v2\""),
                };
                ResponseTemplate::new(code)
                    .insert_header("content-range", range)
                    .insert_header("etag", tag)
                    .set_body_bytes(vec![3; MB])
            })
            .mount(&server)
            .await;
        let mut m = DownloadManager::open_in(root.path()).unwrap();
        add(&m, root.path(), &format!("{}/image.iso", server.uri()));
        let stopped = wait(&mut m, |d| d.needs_restart).await;
        assert_eq!(stopped.saved, 0);
        assert!(!stopped.path().exists());
        let temp = partial_path(root.path());
        assert_eq!(fs::read(temp).unwrap(), vec![0; 2 * MB]);
    }
}

#[tokio::test]
async fn pause_all_cannot_report_success_until_the_profile_is_saved() {
    let dir = profile();
    let mut m = DownloadManager::open_in(dir.path()).unwrap();
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(30)))
        .mount(&server)
        .await;
    add(&m, dir.path(), &server.uri());
    let id = wait(&mut m, |d| d.status == Status::Queued).await.id;
    let db = rusqlite::Connection::open(dir.path().join("brook.db")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_pause BEFORE UPDATE ON downloads
         WHEN json_extract(NEW.data,'$.view.status') = 'Paused'
         BEGIN SELECT RAISE(FAIL, 'disk full'); END;",
    )
    .unwrap();
    m.send(Command::PauseAll).unwrap();
    wait(&mut m, |d| d.unsaved).await;
    assert!(!m.updates.borrow().paused_all);
    db.execute_batch("DROP TRIGGER reject_pause").unwrap();
    drop(db);
    m.send(Command::PauseAll).unwrap();
    wait(&mut m, |d| !d.unsaved && d.status == Status::Paused).await;
    assert!(m.updates.borrow().paused_all);
    drop(m);
    let reopened = DownloadManager::open_in(dir.path()).unwrap();
    assert_eq!(
        reopened.updates.borrow().get(id).unwrap().status,
        Status::Paused
    );
}

fn partial_path(dir: &Path) -> std::path::PathBuf {
    fs::read_dir(dir)
        .unwrap()
        .map(|r| r.unwrap().path())
        .find(|path| path.extension().is_some_and(|s| s == "brook"))
        .unwrap()
}

#[tokio::test]
async fn unverified_range_is_never_merged_and_restart_uses_a_clean_full_response() {
    check_rejected_tail(
        ResponseTemplate::new(206)
            .insert_header("content-range", "bytes 1048576-2097151/2097152")
            .set_body_bytes(vec![9; MB]),
    )
    .await;
}

#[tokio::test]
async fn rejected_if_match_after_a_saved_chunk_preserves_progress() {
    check_rejected_tail(ResponseTemplate::new(412)).await;
}

async fn check_rejected_tail(tail: ResponseTemplate) {
    let dir = profile();
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(move |r: &Request| {
            let Some(range) = r.headers.get("range") else {
                return ResponseTemplate::new(200).set_body_bytes(vec![9; 2 * MB]);
            };
            match range.to_str().unwrap() {
                "bytes=0-0" => ResponseTemplate::new(206)
                    .insert_header("content-range", "bytes 0-0/2097152")
                    .insert_header("etag", "\"v1\"")
                    .set_body_bytes(vec![1]),
                "bytes=0-1048575" => ResponseTemplate::new(206)
                    .insert_header("content-range", "bytes 0-1048575/2097152")
                    .insert_header("etag", "\"v1\"")
                    .set_body_bytes(vec![1; MB]),
                _ => tail.clone(),
            }
        })
        .mount(&server)
        .await;
    let mut m = DownloadManager::open_in(dir.path()).unwrap();
    add(&m, dir.path(), &format!("{}/data", server.uri()));
    let d = wait(&mut m, |d| !d.status.busy()).await;
    assert!(!d.path().exists(), "mixed versions published");
    assert!(d.needs_restart);
    assert_eq!((d.bytes, d.saved), (MB as u64, 1));
    let bytes = fs::read(partial_path(dir.path())).unwrap();
    assert_eq!(&bytes[..MB], vec![1; MB]);
    assert_eq!(&bytes[MB..], vec![0; MB]);
    drop(m);
    let mut m = DownloadManager::open_in(dir.path()).unwrap();
    m.send(Command::Restart(d.id)).unwrap();
    let done = wait(&mut m, |d| d.attempts == Some(2) && !d.status.busy()).await;
    assert_eq!(done.status, Status::Completed);
    assert_eq!(fs::read(done.path()).unwrap(), vec![9; 2 * MB]);
}

#[tokio::test]
async fn edited_chunk_during_transfer_must_not_be_published() {
    use std::io::Write;
    let dir = profile();
    let server = ranges(3 * MB, Arc::new(AtomicUsize::new(1))).await;
    let mut m = DownloadManager::open_in(dir.path()).unwrap();
    add(&m, dir.path(), &format!("{}/archive.zip", server.uri()));
    wait(&mut m, |d| d.saved == 1).await;
    let path = partial_path(dir.path());
    fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .write_all(b"changed")
        .unwrap();
    let d = wait(&mut m, |d| !d.status.busy()).await;
    assert!(!d.path().exists(), "corrupt file published");
    assert!(d.needs_restart);
    assert!(path.exists());
}

#[tokio::test]
async fn rejected_cancel_keeps_the_file_and_persisted_progress() {
    let dir = profile();
    let mut m = DownloadManager::open_in(dir.path()).unwrap();
    let server = ranges(3 * MB, Arc::new(AtomicUsize::new(1))).await;
    add(&m, dir.path(), &format!("{}/archive.zip", server.uri()));
    let id = wait(&mut m, |d| d.saved == 1).await.id;
    m.send(Command::Pause(id)).unwrap();
    let paused = wait(&mut m, |d| d.status == Status::Paused).await;
    let path = partial_path(dir.path());
    let db = rusqlite::Connection::open(dir.path().join("brook.db")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_cancel BEFORE UPDATE ON downloads
        WHEN json_extract(NEW.data,'$.view.status') = 'Canceled'
        BEGIN SELECT RAISE(FAIL, 'disk full'); END;",
    )
    .unwrap();
    m.send(Command::Cancel(id)).unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !m
            .updates
            .borrow()
            .notice
            .as_ref()
            .is_some_and(|(_, s)| s.contains("disk full"))
        {
            m.updates.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert!(
        path.exists(),
        "cancellation lost progress despite failed commit"
    );
    assert_eq!(m.updates.borrow().get(id).unwrap().status, Status::Paused);
    drop(m);
    let mut m = DownloadManager::open_in(dir.path()).unwrap();
    assert_eq!(m.updates.borrow().get(id).unwrap().bytes, paused.bytes);
    db.execute_batch("DROP TRIGGER reject_cancel").unwrap();
    m.send(Command::Cancel(id)).unwrap();
    wait(&mut m, |d| d.status == Status::Canceled).await;
    assert!(!path.exists());
}

// A well-formed chunked body can still end before the declared Content-Range.
// Only the short tail should be requested again.
#[tokio::test]
async fn short_range_retries_only_the_unfinished_chunk() {
    use std::io::{
        BufRead,
        BufReader,
        Write,
    };
    use std::net::TcpListener;
    let dir = profile();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/data", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for (i, range) in ["0-0", "0-1048575", "1048576-1048578", "1048576-1048578"]
            .iter()
            .enumerate()
        {
            let (mut stream, _) = listener.accept().unwrap();
            let headers = BufReader::new(&stream)
                .lines()
                .map(Result::unwrap)
                .take_while(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
                .to_lowercase();
            assert!(headers.contains(&format!("range: bytes={range}")));
            if i > 0 {
                assert!(headers.contains("if-match: \"v1\""));
            }
            let body = match i {
                0 => vec![7],
                1 => vec![7; MB],
                2 => b"X".to_vec(),
                _ => b"ABC".to_vec(),
            };
            write!(
                stream,
                "HTTP/1.1 206 Partial Content\r\nConnection: close\r\nETag: \"v1\"\r\n\
                Content-Range: bytes {range}/1048579\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(&body).unwrap();
            stream.write_all(b"\r\n0\r\n\r\n").unwrap();
        }
    });
    let mut m = DownloadManager::open_in(dir.path()).unwrap();
    add(&m, dir.path(), &url);
    let d = wait(&mut m, |d| !d.status.busy()).await;
    assert_eq!(d.status, Status::Completed);
    server.join().unwrap();
    assert_eq!((d.bytes, d.saved), (1048579, 2));
    let bytes = fs::read(d.path()).unwrap();
    assert!(bytes[..MB].iter().all(|&b| b == 7));
    assert_eq!(&bytes[MB..], b"ABC");
}

#[tokio::test]
async fn rate_limit_survives_pause_cancel_and_reopen_for_the_redirect_target() {
    for header in [Some("3600"), None] {
        let root = profile();
        let target = MockServer::start().await;
        let other = MockServer::start().await;
        let mut rejection = ResponseTemplate::new(429);
        if let Some(value) = header {
            rejection = rejection.insert_header("Retry-After", value);
        }
        Mock::given(method("GET"))
            .respond_with(rejection)
            .mount(&target)
            .await;
        let location = format!("{}/data", target.uri());
        Mock::given(method("GET"))
            .respond_with(move |r: &Request| {
                if r.url.path() == "/redirect" {
                    ResponseTemplate::new(302).insert_header("location", location.as_str())
                } else {
                    ResponseTemplate::new(200).set_body_bytes("ok")
                }
            })
            .mount(&other)
            .await;
        let path = root.path();
        let mut m = DownloadManager::open_in(path).unwrap();
        add(&m, path, &format!("{}/redirect", other.uri()));
        let waiting = wait(&mut m, |d| d.retry_after.is_some()).await;
        assert_eq!(waiting.status, Status::Waiting);
        assert_eq!(waiting.active, 0);
        let seconds = waiting.retry_after.unwrap();
        assert!(if header.is_some() {
            (3590..=3600).contains(&seconds)
        } else {
            (20..=30).contains(&seconds)
        });
        m.send(Command::Pause(waiting.id)).unwrap();
        wait(&mut m, |d| d.status == Status::Paused).await;
        drop(m);

        let mut m = DownloadManager::open_in(path).unwrap();
        m.send(Command::Resume(waiting.id)).unwrap();
        let resumed = wait(&mut m, |d| d.retry_after.is_some()).await;
        assert!(resumed.retry_after.unwrap() <= seconds);
        m.send(Command::Cancel(waiting.id)).unwrap();
        wait(&mut m, |d| d.status == Status::Canceled).await;
        // Fill more than the global limit while the long deadline is active.
        // Confirm that each probe is actually waiting before adding the next.
        let blocked = if header.is_some() { 13 } else { 1 };
        for i in 0..blocked {
            let url = format!("{}/blocked-{i}", target.uri());
            m.send(Command::Add {
                url: url.clone(),
                folder: path.into(),
                set_default: false,
            })
            .unwrap();
            wait(&mut m, |d| d.url == url && d.retry_after.is_some()).await;
        }
        add(&m, path, &format!("{}/unblocked", other.uri()));
        let done = wait(&mut m, |d| d.status == Status::Completed).await;
        assert_eq!(fs::read(done.path()).unwrap(), b"ok");
        assert_eq!(target.received_requests().await.unwrap().len(), 1);
        m.send(Command::PauseAll).unwrap();
        // PauseAll also commits a checkpoint for each of the blocked files.
        tokio::time::timeout(Duration::from_secs(20), async {
            while !m.updates.borrow().paused_all {
                m.updates.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        assert_eq!(
            m.updates
                .borrow()
                .downloads
                .iter()
                .filter(|d| d.status == Status::Paused)
                .count(),
            blocked
        );
    }
}

#[tokio::test]
async fn rate_limit_on_full_get_waits_and_resumes_without_reprobing() {
    let dir = profile();
    let server = MockServer::start().await;
    let attempts = AtomicUsize::new(0);
    Mock::given(method("GET"))
        .respond_with(move |r: &Request| {
            if r.headers.contains_key("range") {
                ResponseTemplate::new(206)
                    .insert_header("content-range", "bytes 0-0/3")
                    .set_body_bytes("x")
            } else if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                ResponseTemplate::new(429)
                    .insert_header("retry-after", "3")
                    .set_body_bytes("ignore me")
            } else {
                ResponseTemplate::new(200).set_body_bytes("xyz")
            }
        })
        .mount(&server)
        .await;
    let mut m = DownloadManager::open_in(dir.path()).unwrap();
    let start = std::time::Instant::now();
    add(&m, dir.path(), &format!("{}/small", server.uri()));
    let waiting = wait(&mut m, |d| d.retry_after.is_some()).await;
    assert_eq!((waiting.active, waiting.bytes), (0, 0));
    let done = wait(&mut m, |d| d.status == Status::Completed).await;
    assert!(start.elapsed() >= Duration::from_secs(3));
    assert_eq!(done.retry_after, None);
    assert_eq!(fs::read(done.path()).unwrap(), b"xyz");
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
}

#[tokio::test]
async fn rate_limit_counts_only_consecutive_refusals_and_preserves_saved_chunks() {
    let dir = profile();
    let server = MockServer::start().await;
    let calls = AtomicUsize::new(0);
    Mock::given(method("GET"))
        .respond_with(move |r: &Request| {
            let tag = "\"v1\"";
            let range = r.headers["range"].to_str().unwrap();
            if range == "bytes=0-0" {
                return ResponseTemplate::new(206)
                    .insert_header("etag", tag)
                    .insert_header("content-range", "bytes 0-0/1048579")
                    .set_body_bytes("A");
            }
            assert_eq!(r.headers["if-match"], tag);
            match calls.fetch_add(1, Ordering::SeqCst) {
                9 => {
                    assert_eq!(range, "bytes=0-1048575");
                    ResponseTemplate::new(206)
                        .insert_header("etag", tag)
                        .insert_header("content-range", "bytes 0-1048575/1048579")
                        .set_body_bytes(vec![b'A'; MB])
                }
                20 => {
                    assert_eq!(range, "bytes=1048576-1048578");
                    ResponseTemplate::new(206)
                        .insert_header("etag", tag)
                        .insert_header("content-range", "bytes 1048576-1048578/1048579")
                        .set_body_bytes("end")
                }
                _ => ResponseTemplate::new(429).insert_header("retry-after", "0"),
            }
        })
        .mount(&server)
        .await;
    let mut m = DownloadManager::open_in(dir.path()).unwrap();
    add(&m, dir.path(), &format!("{}/data", server.uri()));
    let stopped = wait(&mut m, |d| !d.status.busy()).await;
    assert_eq!(stopped.status, Status::Interrupted);
    assert!(stopped.error.as_ref().unwrap().contains("429"));
    assert!(!stopped.needs_restart);
    assert_eq!((stopped.saved, stopped.bytes), (1, MB as u64));
    assert_eq!(server.received_requests().await.unwrap().len(), 21);
    m.send(Command::Resume(stopped.id)).unwrap();
    let done = wait(&mut m, |d| d.status == Status::Completed).await;
    let bytes = fs::read(done.path()).unwrap();
    assert_eq!(&bytes[..MB], vec![b'A'; MB]);
    assert_eq!(&bytes[MB..], b"end");
    assert_eq!(server.received_requests().await.unwrap().len(), 23);
}

#[tokio::test]
async fn simultaneous_rate_limits_restart_with_one_range_then_two() {
    let dir = profile();
    let server = MockServer::start().await;
    let calls = AtomicUsize::new(0);
    let len = 21 * MB;
    let (release, gate) = std::sync::mpsc::channel();
    let gate = std::sync::Mutex::new(gate);
    Mock::given(method("GET"))
        .respond_with(move |r: &Request| {
            let range = r.headers["range"].to_str().unwrap();
            let bounds = range.strip_prefix("bytes=").unwrap();
            let probe = bounds == "0-0";
            if !probe {
                match calls.fetch_add(1, Ordering::SeqCst) {
                    0 | 1 => {
                        return ResponseTemplate::new(429)
                            .insert_header("retry-after", "2")
                            .set_delay(Duration::from_millis(200));
                    }
                    // Hold the first successful response until we observe the
                    // single active range, even if a snapshot tick is delayed.
                    2 => gate
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(10))
                        .unwrap(),
                    _ => return ResponseTemplate::new(500).set_delay(Duration::from_secs(30)),
                }
            }
            ResponseTemplate::new(206)
                .insert_header("etag", "\"v1\"")
                .insert_header("content-range", format!("bytes {bounds}/{len}").as_str())
                .set_body_bytes(vec![1; if probe { 1 } else { MB }])
        })
        .mount(&server)
        .await;
    let mut m = DownloadManager::open_in(dir.path()).unwrap();
    add(&m, dir.path(), &format!("{}/parallel", server.uri()));
    let waiting = wait(&mut m, |d| d.retry_after.is_some()).await;
    assert_eq!((waiting.active, waiting.saved), (0, 0));
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
    let recovering = wait(&mut m, |d| d.active > 0).await;
    assert_eq!((recovering.active, recovering.saved), (1, 0));
    release.send(()).unwrap();
    let normal = wait(&mut m, |d| d.active == 2).await;
    assert!(normal.saved > 0);
    m.send(Command::Pause(normal.id)).unwrap();
    wait(&mut m, |d| d.status == Status::Paused).await;
}

#[tokio::test]
async fn rate_limit_remains_in_force_if_saving_the_deadline_fails() {
    let dir = profile();
    let mut m = DownloadManager::open_in(dir.path()).unwrap();
    let db = rusqlite::Connection::open(dir.path().join("brook.db")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_limit BEFORE INSERT ON settings
         WHEN json_type(NEW.data,'$.cooldowns') IS NOT NULL
         BEGIN SELECT RAISE(FAIL, 'disk full'); END;",
    )
    .unwrap();
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "3600"))
        .mount(&server)
        .await;
    add(&m, dir.path(), &server.uri());
    let first = wait(&mut m, |d| d.retry_after.is_some()).await;
    assert!(m.updates.borrow().unsaved());
    m.send(Command::Add {
        url: format!("{}/next", server.uri()),
        folder: dir.path().into(),
        set_default: false,
    })
    .unwrap();
    wait(&mut m, |d| d.id != first.id && d.retry_after.is_some()).await;
    db.execute_batch("DROP TRIGGER reject_limit").unwrap();
    drop(db);
    m.send(Command::PauseAll).unwrap();
    wait(&mut m, |d| d.id == first.id && d.status == Status::Paused).await;
    assert!(!m.updates.borrow().unsaved());
    drop(m);

    let mut m = DownloadManager::open_in(dir.path()).unwrap();
    m.send(Command::Resume(first.id)).unwrap();
    wait(&mut m, |d| d.retry_after.is_some()).await;
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn oversized_lengths_fail_before_creating_a_partial_and_do_not_log_query_strings() {
    use std::io::{
        BufRead,
        BufReader,
        Write,
    };
    use std::net::TcpListener;
    for headers in [
        "200 OK\r\nContent-Length: 9223372036854775808",
        "206 Partial Content\r\nContent-Range: bytes 0-0/18446744073709551615\r\nContent-Length: 1",
        "206 Partial Content\r\nContent-Range: bytes 0-0/100\r\nContent-Length: 2",
    ] {
        let dir = profile();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://{}/data?token=redact-this",
            listener.local_addr().unwrap()
        );
        let server = std::thread::spawn(move || {
            let (mut client, _) = listener.accept().unwrap();
            for line in BufReader::new(&client).lines() {
                if line.unwrap().is_empty() {
                    break;
                }
            }
            write!(client, "HTTP/1.1 {headers}\r\nConnection: close\r\n\r\n").unwrap();
        });
        let mut m = DownloadManager::open_in(dir.path()).unwrap();
        add(&m, dir.path(), &url);
        let d = wait(&mut m, |d| !d.status.busy()).await;
        server.join().unwrap();
        assert_eq!(d.status, Status::Failed);
        assert!(!d.error.unwrap().contains("redact-this"));
        assert!(!dir.path().join("data").exists());
        assert!(
            !fs::read_dir(dir.path()).unwrap().any(|e| e
                .unwrap()
                .path()
                .extension()
                .is_some_and(|s| s == "brook"))
        );
    }
}

// Hold three ranges just short of completion. Pause must never checkpoint a
// response merely because the destination was preallocated to its final size.
#[tokio::test]
async fn pause_drops_only_unconfirmed_range_bytes() {
    use std::io::{
        BufRead,
        BufReader,
        Write,
    };
    use std::net::TcpListener;
    let root = profile();
    let dir = root.path();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/ranges", listener.local_addr().unwrap());
    let (release, hold) = std::sync::mpsc::channel::<()>();
    let (ready, received) = tokio::sync::oneshot::channel();
    let server = std::thread::spawn(move || {
        let mut open = Vec::new();
        for index in 0..4 {
            let (mut client, _) = listener.accept().unwrap();
            let headers = BufReader::new(&client)
                .lines()
                .map(Result::unwrap)
                .take_while(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
                .to_lowercase();
            let range = headers
                .split("range: bytes=")
                .nth(1)
                .unwrap()
                .lines()
                .next()
                .unwrap();
            let n = if index == 0 { 1 } else { MB };
            write!(client,"HTTP/1.1 206 Partial Content\r\nConnection: close\r\nETag: \"v1\"\r\nContent-Range: bytes {range}/52428800\r\nContent-Length: {n}\r\n\r\n").unwrap();
            if index == 0 {
                client.write_all(&[1]).unwrap();
            } else {
                client.write_all(&vec![1; n - 1]).unwrap();
                open.push(client);
            }
        }
        ready.send(()).unwrap();
        let _ = hold.recv_timeout(Duration::from_secs(30));
    });
    let mut m = DownloadManager::open_in(dir).unwrap();
    add(&m, dir, &url);
    tokio::time::timeout(Duration::from_secs(15), received)
        .await
        .unwrap()
        .unwrap();
    let d = wait(&mut m, |d| d.active == 3).await;
    m.send(Command::Pause(d.id)).unwrap();
    let paused = wait(&mut m, |d| d.status == Status::Paused).await;
    assert_eq!((paused.bytes, paused.saved), (0, 0));
    drop(release);
    server.join().unwrap();
    drop(m);
    let reopened = DownloadManager::open_in(dir).unwrap();
    assert_eq!(reopened.updates.borrow().get(d.id).unwrap().bytes, 0);
}
