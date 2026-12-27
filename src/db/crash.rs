//! Integration through the public engine API in a subprocess. Only the test
//! binary has the exit hooks. The parent keeps the fixture and profile alive.
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use rusqlite::Connection;
use wiremock::matchers::method;
use wiremock::{
    Mock,
    MockServer,
    Request,
    ResponseTemplate,
};

use crate::{
    Command,
    DownloadManager,
    Status,
};

// Publishing and recovery can exceed ten seconds on busy Windows runners.
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(30);

#[test]
fn crash_child() {
    let Some(profile) = std::env::var_os("BROOK_TEST_ROOT") else {
        return;
    };
    let root = PathBuf::from(profile);
    let point = std::env::var("BROOK_TEST_ABORT").unwrap();
    let manager = DownloadManager::open_in(&root).unwrap();
    if point == "canceled" {
        let id = manager.updates.borrow().downloads[0].id;
        manager.send(Command::Cancel(id)).unwrap();
    } else {
        manager
            .send(Command::Add {
                url: std::env::var("BROOK_TEST_URL").unwrap(),
                folder: root.join("downloads"),
                set_default: false,
            })
            .unwrap();
    }
    std::thread::sleep(TRANSFER_TIMEOUT);
    panic!("Missed crash point {point}: {:?}", manager.updates.borrow());
}

async fn terminate(root: &std::path::Path, url: &str, point: &str, rename: bool) {
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child
        .args(["--exact", "db::crash::crash_child", "--nocapture"])
        .env("BROOK_TEST_ROOT", root)
        .env("BROOK_TEST_URL", url)
        .env("BROOK_TEST_ABORT", point);
    if point == "copying" || point == "copied" {
        child.env("BROOK_TEST_COPY", "1");
        if point == "copied" {
            child.env("BROOK_TEST_ABORT", "published");
        }
    }
    if rename {
        child.env("BROOK_TEST_MOVE", "1");
    }
    let status = tokio::task::spawn_blocking(move || child.status())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status.code(), Some(83), "{point}");
}

fn profile() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("downloads")).unwrap();
    fs::write(
        root.path().join("brook.yaml"),
        "download:\n  piece_size_min_mib: 1\n  piece_size_max_mib: 1\n",
    )
    .unwrap();
    root
}

#[tokio::test]
async fn recover_each_boundary() {
    let server = MockServer::start().await;
    let url = format!("{}/data", server.uri());
    const N: usize = 1048579;
    Mock::given(method("GET"))
        .respond_with(|r: &Request| {
            let range = r.headers["range"]
                .to_str()
                .unwrap()
                .strip_prefix("bytes=")
                .unwrap();
            let (a, b) = range.split_once('-').unwrap();
            let len = b.parse::<usize>().unwrap() - a.parse::<usize>().unwrap() + 1;
            ResponseTemplate::new(206)
                .insert_header("content-range", format!("bytes {range}/{N}").as_str())
                .insert_header("etag", "\"v1\"")
                .set_body_bytes(vec![77; len])
        })
        .mount(&server)
        .await;
    for point in [
        "created",
        "written",
        "synced",
        "saved",
        "canceled",
        "published",
        "renamed",
        "completed",
    ] {
        let root = profile();
        let path = root.path();
        let dir = path.join("downloads");
        match point {
            "canceled" => {
                terminate(path, &url, "saved", false).await;
                terminate(path, &url, "canceled", false).await;
            }
            "renamed" => terminate(path, &url, "published", true).await,
            _ => terminate(path, &url, point, false).await,
        }
        let mut m = DownloadManager::open_in(path).unwrap();
        let item = m.updates.borrow().downloads[0].clone();
        match point {
            "canceled" => {
                assert_eq!(item.status, Status::Canceled);
                assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
                continue;
            }
            "published" | "renamed" | "completed" => assert_eq!(item.status, Status::Completed),
            _ => {
                assert_eq!(item.status, Status::Interrupted);
                assert_eq!(item.saved, u32::from(point == "saved"));
                m.send(Command::Resume(item.id)).unwrap();
                tokio::time::timeout(TRANSFER_TIMEOUT, async {
                    while m.updates.borrow().get(item.id).unwrap().status != Status::Completed {
                        m.updates.changed().await.unwrap();
                    }
                })
                .await
                .unwrap_or_else(|_| {
                    panic!("Timed out recovering {point}: {:?}", m.updates.borrow())
                });
            }
        }
        drop(m);
        drop(DownloadManager::open_in(path).unwrap());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "{point}");
        assert_eq!(fs::read(dir.join("data")).unwrap(), vec![77; N]);
        let db = Connection::open(path.join("brook.db")).unwrap();
        assert_eq!(
            db.query_row("SELECT count(*) FROM file_ops", [], |row| row
                .get::<_, u32>(0))
                .unwrap(),
            0
        );
    }
}

#[tokio::test]
async fn interrupted_migration_is_atomic() {
    let root = profile();
    drop(DownloadManager::open_in(root.path()).unwrap());
    let path = root.path().join("brook.db");
    Connection::open(&path)
        .unwrap()
        .execute_batch("DROP TABLE file_ops; PRAGMA user_version=4;")
        .unwrap();
    terminate(root.path(), "", "migration", false).await;
    let version = || {
        Connection::open(&path)
            .unwrap()
            .query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))
            .unwrap()
    };
    assert_eq!(version(), 4);
    drop(DownloadManager::open_in(root.path()).unwrap());
    assert_eq!(version(), 5);
}

#[tokio::test]
async fn replaced_target_is_not_completed() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes("abcdef"))
        .mount(&server)
        .await;
    let root = profile();
    let path = root.path();
    terminate(path, &format!("{}/data", server.uri()), "published", true).await;
    let target = path.join("downloads/data");
    fs::write(&target, b"ABCDEF").unwrap();
    let m = DownloadManager::open_in(path).unwrap();
    assert_ne!(m.updates.borrow().downloads[0].status, Status::Completed);
    assert_eq!(fs::read(target).unwrap(), b"ABCDEF");
}

#[tokio::test]
async fn existing_target_survives_exclusive_move_collision() {
    let dir = profile();
    let folder = dir.path().join("downloads");
    let server = MockServer::start().await;
    let url = format!("{}/data", server.uri());
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes("downloaded"))
        .mount(&server)
        .await;
    terminate(dir.path(), &url, "before_publish", true).await;
    let existing = folder.join("data");
    fs::write(&existing, b"previous").unwrap();
    let mut m = DownloadManager::open_in(dir.path()).unwrap();
    let id = m.updates.borrow().downloads[0].id;
    m.send(Command::Resume(id)).unwrap();
    tokio::time::timeout(TRANSFER_TIMEOUT, async {
        while m.updates.borrow().get(id).unwrap().status != Status::Completed {
            m.updates.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert_eq!(fs::read(existing).unwrap(), b"previous");
    assert_eq!(fs::read(folder.join("data (1)")).unwrap(), b"downloaded");
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn interrupted_first_launch_recovers_empty_schema() {
    let dir = profile();
    terminate(dir.path(), "", "init", false).await;
    let manager = DownloadManager::open_in(dir.path()).unwrap();
    assert!(manager.updates.borrow().downloads.is_empty());
}

#[tokio::test]
async fn copy_fallback_rechecks_contents_before_completing() {
    // Same size even immediately after the one-byte allocation.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![0]))
        .mount(&server)
        .await;
    for point in ["copying", "copied"] {
        let root = profile();
        terminate(root.path(), &format!("{}/data", server.uri()), point, false).await;
        let m = DownloadManager::open_in(root.path()).unwrap();
        let item = m.updates.borrow().downloads[0].clone();
        assert_eq!(item.status == Status::Completed, point == "copied");
        if point == "copying" {
            let folder = root.path().join("downloads");
            let part = fs::read_dir(folder)
                .unwrap()
                .filter_map(|p| p.ok().map(|p| p.path()))
                .find(|p| p.extension().is_some_and(|s| s == "brook"))
                .unwrap();
            assert_eq!(fs::read(part).unwrap(), [0]);
            assert!(!item.path().exists());
        } else {
            assert_eq!(fs::read(item.path()).unwrap(), [0]);
        }
    }
}

#[tokio::test]
async fn unknown_lengths_publish_only_received_bytes() {
    use std::io::{
        BufRead,
        BufReader,
        Write,
    };
    use std::net::TcpListener;
    for body in ["", "payload"] {
        let root = profile();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/data", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            for line in BufReader::new(&socket).lines() {
                if line.unwrap().is_empty() {
                    break;
                }
            }
            write!(socket, "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{body}").unwrap();
        });
        let mut manager = DownloadManager::open_in(root.path()).unwrap();
        manager
            .send(Command::Add {
                url,
                folder: root.path().join("downloads"),
                set_default: false,
            })
            .unwrap();
        tokio::time::timeout(TRANSFER_TIMEOUT, async {
            loop {
                manager.updates.changed().await.unwrap();
                if let Some(item) = manager.updates.borrow().downloads.iter().next()
                    && !item.status.busy()
                {
                    assert_eq!(item.status, Status::Completed, "{item:?}");
                    assert_eq!(fs::read(item.path()).unwrap(), body.as_bytes());
                    break;
                }
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "Timed out publishing {} bytes: {:?}",
                body.len(),
                manager.updates.borrow()
            )
        });
        server.join().unwrap();
    }
}

#[test]
fn retry_child() {
    let Some(profile) = std::env::var_os("BROOK_TEST_ROOT") else {
        return;
    };
    let root = PathBuf::from(profile);
    let manager = DownloadManager::open_in(&root).unwrap();
    let mut outcomes = manager.subscribe_outcomes().unwrap();
    let db = Connection::open(root.join("brook.db")).unwrap();
    let reject = std::env::var("BROOK_REJECT").unwrap();
    db.execute_batch(&format!("CREATE TRIGGER reject_state BEFORE UPDATE ON downloads WHEN {reject} BEGIN SELECT RAISE(FAIL,'disk full'); END;")).unwrap();
    manager
        .send(Command::Add {
            url: std::env::var("BROOK_TEST_URL").unwrap(),
            folder: root.join("downloads"),
            set_default: false,
        })
        .unwrap();
    let mut retry = false;
    let start = std::time::Instant::now();
    while start.elapsed() < TRANSFER_TIMEOUT {
        std::thread::sleep(Duration::from_millis(25));
        let state = manager.updates.borrow();
        let Some(item) = state.downloads.iter().next() else {
            continue;
        };
        if !retry && item.status == Status::Failed {
            assert_eq!(outcomes.try_recv().unwrap().status, Status::Failed);
            assert!(outcomes.is_empty());
            assert_eq!(fs::read(item.path()).unwrap(), b"expected");
            db.execute_batch("DROP TRIGGER reject_state").unwrap();
            retry = true;
            manager.send(Command::Retry(item.id)).unwrap();
        } else if retry && item.status == Status::Completed {
            assert_eq!(outcomes.try_recv().unwrap().status, Status::Completed);
            assert!(outcomes.is_empty());
            assert_eq!(item.name, "data");
            assert!(!item.unsaved);
            assert_eq!(fs::read(item.path()).unwrap(), b"expected");
            assert_eq!(fs::read_dir(root.join("downloads")).unwrap().count(), 1);
            return;
        } else if retry && item.needs_restart {
            panic!("Retry discarded the published file: {item:?}");
        }
    }
    panic!("Retry did not finish: {:?}", manager.updates.borrow());
}

#[tokio::test]
async fn retry_publication_after_database_failure() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes("expected"))
        .mount(&server)
        .await;
    for (mode, reject) in [
        (
            "BROOK_TEST_MOVE",
            "json_extract(NEW.data,'$.view.status')='Completed'",
        ),
        (
            "BROOK_TEST_COPY",
            "json_extract(NEW.data,'$.view.status')='Completed'",
        ),
        (
            "BROOK_TEST_COPY",
            "json_extract(NEW.data,'$.partial.copy_id[1]')=1",
        ),
    ] {
        let root = profile();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args(["--exact", "db::crash::retry_child", "--nocapture"])
            .env("BROOK_TEST_ROOT", root.path())
            .env("BROOK_TEST_URL", format!("{}/data", server.uri()))
            .env(mode, "1")
            .env("BROOK_REJECT", reject);
        assert!(
            tokio::task::spawn_blocking(move || child.status())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
}

#[tokio::test]
async fn failed_completion_on_reopen_keeps_the_profile_accessible() {
    let root = profile();
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes("expected"))
        .mount(&server)
        .await;
    terminate(
        root.path(),
        &format!("{}/data", server.uri()),
        "published",
        true,
    )
    .await;
    let db = Connection::open(root.path().join("brook.db")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_state BEFORE UPDATE ON downloads
        WHEN json_extract(NEW.data,'$.view.status')='Completed'
        BEGIN SELECT RAISE(FAIL,'disk full'); END;",
    )
    .unwrap();
    let manager = DownloadManager::open_in(root.path()).unwrap();
    let item = manager.updates.borrow().downloads[0].clone();
    assert_eq!(item.status, Status::Failed);
    assert!(item.unsaved);
    assert_eq!(fs::read(item.path()).unwrap(), b"expected");
    let mut outcomes = manager.subscribe_outcomes().unwrap();
    manager.send(Command::Retry(item.id)).unwrap();
    manager.flush_commands().unwrap().await.unwrap();
    assert_eq!(outcomes.try_recv().unwrap().status, Status::Failed);
    assert!(outcomes.is_empty());
    drop(manager);
    db.execute_batch("DROP TRIGGER reject_state").unwrap();
    let manager = DownloadManager::open_in(root.path()).unwrap();
    let outcomes = manager.subscribe_outcomes().unwrap();
    manager.flush_commands().unwrap().await.unwrap();
    assert!(outcomes.is_empty());
    assert_eq!(
        manager.updates.borrow().downloads[0].status,
        Status::Completed
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}
