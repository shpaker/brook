use std::collections::BTreeMap;
use std::fs;
use std::io::{
    Read,
    Write,
};
use std::path::{
    Path,
    PathBuf,
};
use std::time::Duration;

use brook::{
    DownloadManager,
    Status,
    Uuid,
};
use rusqlite::{
    Connection,
    params,
};
use serde_json::{
    Value,
    json,
};
use tempfile::tempdir;

#[test]
fn fresh_profile_reopens_with_saved_settings() {
    let dir = tempdir().unwrap();
    let folder = dir.path().join("downloads");
    let config = dir.path().join("brook.yaml");
    fs::write(
        &config,
        format!("download:\n  default_dir: {}\n", folder.display()),
    )
    .unwrap();
    drop(DownloadManager::open_in(dir.path()).unwrap());
    let db = Connection::open(dir.path().join("brook.db")).unwrap();
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        7
    );
    drop(db);
    fs::remove_file(config).unwrap();
    let m = DownloadManager::open_in(dir.path()).unwrap();
    let state = m.updates.borrow();
    assert_eq!(state.folder, folder);
    assert!(state.downloads.is_empty());
    assert!(state.podcasts.shows.is_empty());
}

#[test]
fn unsupported_database_is_untouched() {
    for version in [0, 1, 2, 3, 4, 5, 6, 7, 99] {
        let root = tempdir().unwrap();
        let p = root.path().join("brook.db");
        if version != 7 {
            drop(DownloadManager::open_in(root.path()).unwrap());
        }
        let db = Connection::open(&p).unwrap();
        if version == 7 {
            db.execute("CREATE TABLE unrelated(id TEXT)", []).unwrap();
        }
        db.pragma_update(None, "user_version", version).unwrap();
        drop(db);
        let before = fs::read(&p).unwrap();
        assert!(
            DownloadManager::open_in(root.path()).is_err(),
            "version {version}"
        );
        assert_eq!(fs::read(&p).unwrap(), before);
    }
}

fn insert_job(
    folder: &Path,
    id: Uuid,
    name: &str,
    url: &str,
    status: Status,
    total: u64,
    partial: Value,
) {
    let job = json!({
        "view": {
            "id": id, "name": name, "folder": folder, "url": url,
            "domain": url::Url::parse(url).unwrap().host_str().unwrap(),
            "status": status, "created": 1, "finished": (status == Status::Completed).then_some(2),
            "total": total, "bytes": if status == Status::Completed { total } else { 0 },
            "parts": 0, "saved": 0, "attempts": 1, "elapsed_ms": 0, "needs_restart": false
        },
        "partial": partial
    });
    let db = Connection::open(folder.join("brook.db")).unwrap();
    db.execute(
        "INSERT INTO downloads VALUES (?,?)",
        params![id.to_string(), job.to_string()],
    )
    .unwrap();
}

// Write a synced checkpoint directly so tests can model a process exit between transactions.
fn checkpoint(
    folder: &Path,
    url: &str,
    status: Status,
    size: usize,
    chunks: impl IntoIterator<Item = (Vec<u8>, bool)>,
) -> (Uuid, PathBuf) {
    drop(DownloadManager::open_in(folder).unwrap());
    let id = Uuid::new_v4();
    let path = folder.join(format!(".{id}-{}.brook", Uuid::new_v4()));
    let mut file = fs::File::create(&path).unwrap();
    let mut saved = BTreeMap::new();
    for (i, (bytes, done)) in chunks.into_iter().enumerate() {
        file.write_all(&bytes).unwrap();
        if done {
            saved.insert(i, blake3::hash(&bytes).to_hex().to_string());
        }
    }
    file.sync_all().unwrap();
    let total = file.metadata().unwrap().len();
    let partial = json!({
        "path": path, "identity": file_id::get_file_id(&path).unwrap(), "source": url,
        "etag": "\"stable\"", "plan": {"size": size, "total": total},
        "saved": saved, "complete": false, "single_on_restart": false
    });
    insert_job(folder, id, "disk.iso", url, status, total, partial);
    (id, path)
}

#[tokio::test]
async fn sparse_map_requests_only_the_missing_24_ranges() {
    resume_sparse(8).await;
}

#[tokio::test]
#[ignore = "writes a full GiB in a temporary directory"]
async fn resume_sparse_gib() {
    resume_sparse(16 * 1024 * 1024).await;
}

async fn resume_sparse(size: usize) {
    use wiremock::matchers::method;
    use wiremock::{
        Mock,
        MockServer,
        Request,
        ResponseTemplate,
    };
    let root = tempdir().unwrap();
    let server = MockServer::start().await;
    let url = format!("{}/disk.iso", server.uri());
    let total = 64 * size;
    let chunks = (0..64).map(|i| {
        let done = (1..=5).contains(&(i % 8));
        (vec![if done { i + 1 } else { 0 }; size], done)
    });
    let (id, _) = checkpoint(root.path(), &url, Status::Paused, size, chunks);
    Mock::given(method("GET"))
        .respond_with(move |r: &Request| {
            let range = r.headers["range"].to_str().unwrap();
            let (a, b) = range[6..].split_once('-').unwrap();
            let a = a.parse::<usize>().unwrap();
            let b = b.parse::<usize>().unwrap();
            if b > 0 {
                assert_eq!(r.headers["if-match"], "\"stable\"");
                assert!(!(1..=5).contains(&(a / size % 8)));
                assert_eq!(a % size, 0);
                assert_eq!(b, a + size - 1);
            }
            ResponseTemplate::new(206)
                .insert_header("content-range", format!("bytes {a}-{b}/{total}").as_str())
                .insert_header("etag", "\"stable\"")
                .set_body_bytes(vec![(a / size + 1) as u8; b - a + 1])
        })
        .expect(25)
        .mount(&server)
        .await;
    // Reopening must keep the paused checkpoint idle until the explicit resume.
    drop(DownloadManager::open_in(root.path()).unwrap());
    assert!(server.received_requests().await.unwrap().is_empty());
    let mut m = DownloadManager::open_in(root.path()).unwrap();
    {
        let state = m.updates.borrow();
        let d = state.get(id).unwrap();
        assert_eq!((d.bytes, d.saved, d.parts), (40 * size as u64, 40, 64));
        assert_eq!(d.status, Status::Paused);
    }
    m.send(brook::Command::Resume(id)).unwrap();
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            m.updates.changed().await.unwrap();
            let state = m.updates.borrow();
            let d = state.get(id).unwrap();
            assert_ne!(d.status, Status::Failed, "{d:?}");
            if d.status == Status::Completed {
                break;
            }
        }
    })
    .await
    .unwrap();
    let mut file = fs::File::open(root.path().join("disk.iso")).unwrap();
    assert_eq!(file.metadata().unwrap().len(), total as u64);
    let mut buffer = vec![0; size];
    for i in 1..=64 {
        file.read_exact(&mut buffer).unwrap();
        assert_eq!(buffer, vec![i; size], "chunk {i} differs");
    }
}

#[tokio::test]
async fn crash_after_last_chunk_finishes_offline() {
    let dir = tempdir().unwrap();
    let server = wiremock::MockServer::start().await;
    let (id, _) = checkpoint(
        dir.path(),
        &format!("{}/disk.iso", server.uri()),
        Status::Downloading,
        4,
        [(b"ABCD".to_vec(), true), (b"EF".to_vec(), true)],
    );
    let mut m = DownloadManager::open_in(dir.path()).unwrap();
    assert_eq!(
        m.updates.borrow().get(id).unwrap().status,
        Status::Interrupted
    );
    assert_eq!(m.updates.borrow().get(id).unwrap().bytes, 6);
    m.send(brook::Command::Resume(id)).unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while m.updates.borrow().get(id).unwrap().status != Status::Completed {
            m.updates.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert!(server.received_requests().await.unwrap().is_empty());
    assert_eq!(fs::read(dir.path().join("disk.iso")).unwrap(), b"ABCDEF");
}

fn two_downloads(folder: &Path) -> (Uuid, PathBuf) {
    let (id, path) = checkpoint(
        folder,
        "https://example.org/disk.iso",
        Status::Paused,
        4,
        [(b"ABCD".to_vec(), true), (b"0000".to_vec(), false)],
    );
    insert_job(
        folder,
        Uuid::new_v4(),
        "finished",
        "https://example.org/finished",
        Status::Completed,
        8,
        Value::Null,
    );
    (id, path)
}

#[tokio::test]
async fn partial_cannot_claim_a_completed_download() {
    let dir = tempdir().unwrap();
    let (id, path) = two_downloads(dir.path());
    fs::hard_link(&path, dir.path().join("finished")).unwrap();
    let mut m = DownloadManager::open_in(dir.path()).unwrap();
    assert!(m.updates.borrow().get(id).unwrap().needs_restart);
    m.send(brook::Command::Cancel(id)).unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while m.updates.borrow().get(id).unwrap().status != Status::Canceled {
            m.updates.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert_eq!(fs::read(path).unwrap(), b"ABCD0000");
    assert_eq!(fs::read(dir.path().join("finished")).unwrap(), b"ABCD0000");
}

#[test]
fn out_of_bounds_chunk_is_isolated_without_rewriting_the_profile() {
    let dir = tempdir().unwrap();
    let (id, path) = two_downloads(dir.path());
    let db = Connection::open(dir.path().join("brook.db")).unwrap();
    let invalid = json!({"2": blake3::hash(b"ABCD").to_hex().to_string()}).to_string();
    db.execute(
        "UPDATE downloads SET data=json_set(data,'$.partial.saved',json(?)) WHERE id=?",
        params![invalid, id.to_string()],
    )
    .unwrap();
    let m = DownloadManager::open_in(dir.path()).unwrap();
    let state = m.updates.borrow();
    assert_eq!(state.downloads.len(), 2);
    assert!(state.get(id).unwrap().needs_restart);
    assert_eq!(fs::read(path).unwrap(), b"ABCD0000");
    let raw: String = db
        .query_row(
            "SELECT json_extract(data,'$.partial.saved') FROM downloads WHERE id=?",
            [id.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(raw, invalid);
}

#[test]
fn complete_stream_without_a_digest_cannot_be_published() {
    for linked in [false, true] {
        let dir = tempdir().unwrap();
        let (id, path) = two_downloads(dir.path());
        let target = dir.path().join("disk.iso");
        if linked {
            fs::hard_link(&path, &target).unwrap();
        }
        let db = Connection::open(dir.path().join("brook.db")).unwrap();
        db.execute(
            "UPDATE downloads SET data=json_set(data,'$.partial.plan',NULL,
             '$.partial.saved',json('{}'),'$.partial.complete',json('true')) WHERE id=?",
            [id.to_string()],
        )
        .unwrap();
        drop(db);
        let m = DownloadManager::open_in(dir.path()).unwrap();
        let state = m.updates.borrow();
        let item = state.get(id).unwrap();
        assert!(item.needs_restart);
        assert_ne!(item.status, Status::Completed);
        assert_eq!(fs::read(path).unwrap(), b"ABCD0000");
        assert_eq!(target.exists(), linked);
    }
}

#[test]
fn incomplete_profile_is_rejected_before_file_cleanup() {
    for damage in ["DELETE FROM podcasts", "DROP TABLE podcast_files"] {
        let dir = tempdir().unwrap();
        drop(DownloadManager::open_in(dir.path()).unwrap());
        let database = dir.path().join("brook.db");
        let db = Connection::open(&database).unwrap();
        let owner = Uuid::new_v4();
        let file = dir
            .path()
            .join(format!(".{owner}-{}.brook", Uuid::new_v4()));
        fs::write(&file, b"saved").unwrap();
        db.execute(
            "INSERT INTO file_ops VALUES (?,?,?)",
            params![
                serde_json::to_string(&file).unwrap(),
                owner.to_string(),
                serde_json::to_string(&file_id::get_file_id(&file).unwrap()).unwrap()
            ],
        )
        .unwrap();
        db.execute_batch(damage).unwrap();
        drop(db);
        let before = fs::read(&database).unwrap();
        assert!(DownloadManager::open_in(dir.path()).is_err());
        assert_eq!(fs::read(file).unwrap(), b"saved");
        assert_eq!(fs::read(database).unwrap(), before);
    }
}
