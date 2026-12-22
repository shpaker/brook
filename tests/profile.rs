use std::fs;

use brook::{
    DownloadManager,
    Status,
    Uuid,
};
use rusqlite::{
    Connection,
    params,
};
use tempfile::tempdir;

fn legacy(path: &std::path::Path, revision: u8) -> Connection {
    let db = Connection::open(path.join("brook.db")).unwrap();
    db.execute_batch(include_str!("fixtures/v1.sql")).unwrap();
    if revision == 0 {
        db.execute_batch(
            "DROP TRIGGER trg_bump_activity_status_changes;
             DROP TRIGGER trg_bump_activity_piece_insert;
             DROP TRIGGER trg_bump_activity_piece_finish;
             DROP TRIGGER trg_bump_activity_attempt_insert;
             DROP TRIGGER trg_bump_activity_attempt_finish;
             DROP INDEX idx_files_last_activity;
             ALTER TABLE files DROP COLUMN last_activity_at;",
        )
        .unwrap();
    }
    db.execute_batch("PRAGMA user_version=1;PRAGMA journal_mode=WAL;
    INSERT INTO statuses VALUES ('pending'),('running'),('paused'),('retrying'),('done'),('failed'),('cancelled');
    INSERT INTO reason_codes VALUES ('network'),('timeout'),('http_4xx'),('http_5xx'),('source_mutated'),('disk_full'),('invalid_response'),('cancelled_by_user'),('unknown');").unwrap();
    if revision == 2 {
        db.execute("INSERT INTO reason_codes VALUES ('file_missing')", [])
            .unwrap();
    }
    db
}

#[test]
fn three_v1_layouts_keep_progress_and_history() {
    for v in 0..3 {
        let dir = tempdir().unwrap();
        let db = legacy(dir.path(), v);
        let id = Uuid::new_v4();
        let history = Uuid::new_v4();
        let extra = if v == 0 { "" } else { "1," };
        let folder = dir.path().to_str().unwrap();
        db.execute(&format!("INSERT INTO files VALUES (?,'https://example.org/a',?,'a','running',1,{extra}20,8,'\"v1\"',null,null,1)"),params![id.to_string(),folder]).unwrap();
        db.execute(&format!("INSERT INTO files VALUES (?,'https://example.org/b',?,'b',?,2,{extra}22,8,null,null,null,1)"),params![history.to_string(),folder,if v==2{"failed"}else{"done"}]).unwrap();
        db.execute(
            "INSERT INTO status_changes VALUES ('a',?,'done',null,null,10)",
            [history.to_string()],
        )
        .unwrap();
        if v == 2 {
            db.execute(
                "INSERT INTO status_changes VALUES ('b',?,'failed','file_missing',null,20)",
                [history.to_string()],
            )
            .unwrap();
        }
        db.execute("INSERT INTO pieces VALUES ('one',?1,0,'done',1,1),('two',?1,1,'pending',1,null),('three',?1,2,'done',1,1)",[id.to_string()]).unwrap();
        fs::write(dir.path().join("a.data.brook"), b"AAAABBBB00000000EEEE").unwrap();
        fs::write(
            dir.path().join("brook.yaml"),
            format!("download:\n  default_dir: {folder}\n"),
        )
        .unwrap();
        for _ in 0..2 {
            let m = DownloadManager::open_in(dir.path()).unwrap();
            let state = m.updates.borrow();
            assert_eq!(state.folder, dir.path());
            let task = state.get(id).unwrap();
            assert_eq!(task.status, Status::Interrupted);
            assert_eq!((task.bytes, task.saved, task.parts), (12, 2, 3));
            let done = state.get(history).unwrap();
            assert_eq!(done.status, Status::Completed);
            assert_eq!(done.finished, Some(10));
        }
        let backups: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|s| s == "bak"))
            .collect();
        assert_eq!(backups.len(), 1);
        let backup = Connection::open(&backups[0]).unwrap();
        assert_eq!(
            backup
                .query_row("SELECT COUNT(*) FROM files", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            2
        );
    }
}
#[test]
fn unknown_database_is_untouched() {
    for version in [0, 1, 2, 3, 99] {
        let root = tempdir().unwrap();
        let p = root.path().join("brook.db");
        let db = Connection::open(&p).unwrap();
        db.execute_batch(&format!(
            "CREATE TABLE other(id TEXT);PRAGMA user_version={version}"
        ))
        .unwrap();
        drop(db);
        let before = fs::read(&p).unwrap();
        assert!(DownloadManager::open_in(root.path()).is_err());
        assert_eq!(fs::read(&p).unwrap(), before);
    }
}

#[tokio::test]
async fn migrated_sparse_map_requests_only_the_missing_24_ranges() {
    resume_sparse(8).await;
}

#[tokio::test]
#[ignore = "writes a full GiB in a temporary directory"]
async fn resume_sparse_gib() {
    resume_sparse(16 * 1024 * 1024).await;
}

async fn resume_sparse(size: usize) {
    use std::io::{
        Read,
        Write,
    };
    use std::time::Duration;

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
    let id = Uuid::new_v4();
    let total = 64 * size;
    let mut partial = fs::File::create(root.path().join("disk.iso.data.brook")).unwrap();
    let db = legacy(root.path(), 2);
    db.execute("INSERT INTO files VALUES (?1,?2,?3,'disk.iso','paused',1,1,?4,?5,'\"stable\"',null,null,1)",
        params![id.to_string(),url,root.path().to_str().unwrap(),total as i64,size as i64]).unwrap();
    for i in 0..64 {
        let done = (1..=5).contains(&(i % 8));
        partial
            .write_all(&vec![if done { i as u8 + 1 } else { 0 }; size])
            .unwrap();
        db.execute(
            "INSERT INTO pieces VALUES (?1,?2,?3,?4,1,NULL)",
            params![
                i.to_string(),
                id.to_string(),
                i as i64,
                if done { "done" } else { "pending" }
            ],
        )
        .unwrap();
    }
    drop(db);
    drop(partial);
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
    // Migrate, close the profile and verify the next opening before resuming.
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
    let db = legacy(dir.path(), 2);
    let id = Uuid::new_v4();
    db.execute(
        "INSERT INTO files VALUES (?1,?2,?3,'a','running',1,1,6,4,'\"v1\"',null,null,1)",
        params![id.to_string(), server.uri(), dir.path().to_str().unwrap()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO pieces VALUES ('one',?1,0,'done',1,1),('two',?1,1,'done',1,1)",
        [id.to_string()],
    )
    .unwrap();
    drop(db);
    fs::write(dir.path().join("a.data.brook"), b"ABCDEF").unwrap();
    drop(DownloadManager::open_in(dir.path()).unwrap());

    // Simulate the last Saved transaction committing just before the process died.
    let db = Connection::open(dir.path().join("brook.db")).unwrap();
    db.execute(
        "UPDATE downloads SET data=json_set(data,'$.partial.complete',json('false'),
         '$.view.status','Downloading')",
        [],
    )
    .unwrap();
    drop(db);
    let mut m = DownloadManager::open_in(dir.path()).unwrap();
    assert_eq!(m.updates.borrow().get(id).unwrap().bytes, 6);
    m.send(brook::Command::Resume(id)).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while m.updates.borrow().get(id).unwrap().status != Status::Completed {
            m.updates.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert!(server.received_requests().await.unwrap().is_empty());
    assert_eq!(fs::read(dir.path().join("a")).unwrap(), b"ABCDEF");
}

#[tokio::test]
async fn legacy_temp_name_cannot_claim_a_completed_download() {
    let dir = tempdir().unwrap();
    let db = legacy(dir.path(), 2);
    let id = Uuid::new_v4();
    let file = dir.path().join("a.data.brook");
    fs::write(&file, b"finished").unwrap();
    db.execute(
        "INSERT INTO files VALUES
         (?1,'https://example.org/a',?2,'a','paused',1,1,8,4,'\"v1\"',null,null,1),
         (?3,'https://example.org/b',?2,'a.data.brook','done',2,2,8,4,null,null,null,1)",
        params![
            id.to_string(),
            dir.path().to_str().unwrap(),
            Uuid::new_v4().to_string()
        ],
    )
    .unwrap();
    db.execute(
        "INSERT INTO pieces VALUES ('one',?1,0,'done',1,1),('two',?1,1,'pending',1,null)",
        [id.to_string()],
    )
    .unwrap();
    drop(db);
    let mut m = DownloadManager::open_in(dir.path()).unwrap();
    m.send(brook::Command::Cancel(id)).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while m.updates.borrow().get(id).unwrap().status != Status::Canceled {
            m.updates.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert_eq!(fs::read(file).unwrap(), b"finished");
}

#[test]
fn out_of_bounds_chunk_is_isolated_without_rewriting_the_profile() {
    let dir = tempdir().unwrap();
    let db = legacy(dir.path(), 2);
    let id = Uuid::new_v4();
    db.execute(
        "INSERT INTO files VALUES
         (?1,'https://example.org/a',?2,'a','paused',1,1,8,4,'\"v1\"',null,null,1),
         (?3,'https://example.org/b',?2,'b','done',2,2,8,4,null,null,null,1)",
        params![
            id.to_string(),
            dir.path().to_str().unwrap(),
            Uuid::new_v4().to_string()
        ],
    )
    .unwrap();
    db.execute(
        "INSERT INTO pieces VALUES ('one',?1,0,'done',1,1),('two',?1,1,'pending',1,null)",
        [id.to_string()],
    )
    .unwrap();
    let path = dir.path().join("a.data.brook");
    fs::write(&path, b"ABCD0000").unwrap();
    drop(db);
    drop(DownloadManager::open_in(dir.path()).unwrap());
    let db = Connection::open(dir.path().join("brook.db")).unwrap();
    db.execute("UPDATE downloads SET data=json_set(data,'$.partial.saved',json('{\"2\":\"\"}')) WHERE id=?",
        [id.to_string()]).unwrap();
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
    assert_eq!(raw, r#"{"2":""}"#);
}
