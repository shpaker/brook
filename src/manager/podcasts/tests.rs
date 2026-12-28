use std::fs;
use std::path::Path;

use tempfile::tempdir;

use super::*;
use crate::db::Db;
use crate::download::PartialFile;
use crate::media::Selection;

fn episode(n: i64) -> Episode {
    Episode {
        key: n.to_string(),
        title: format!("Episode {n}"),
        url: format!("https://example.test/{n}.mp3"),
        extension: "mp3".into(),
        published: Some(n),
        description: String::new(),
        duration: String::new(),
        download: None,
        manual: false,
    }
}

fn show(folder: &Path) -> Show {
    Show {
        id: Uuid::new_v4(),
        url: "https://example.test/feed".into(),
        title: "Show".into(),
        artwork: None,
        episodes: vec![episode(3), episode(2)],
        options: Overrides::default(),
        refreshing: false,
        error: None,
        folder: folder.into(),
    }
}

#[test]
fn shortened_feeds_and_archive_backfill_do_not_displace_newer_downloads() {
    let mut show = show(Path::new("unused"));
    let id = Uuid::new_v4();
    show.episodes[0].download = Some(id);
    show.episodes[0].manual = true;
    let feed = |episodes| Feed {
        url: String::new(),
        title: "Show".into(),
        artwork: None,
        episodes,
    };
    assert_eq!(merge(&mut show, feed(vec![episode(2), episode(1)])), 0);
    assert_eq!(merge(&mut show, feed(vec![episode(0)])), 0);
    assert_eq!(
        merge(&mut show, feed(vec![episode(5), episode(4), episode(3)])),
        2
    );
    assert_eq!(
        show.episodes
            .iter()
            .map(|e| e.published.unwrap())
            .collect::<Vec<_>>(),
        [5, 4, 3, 2, 1, 0]
    );
    assert_eq!(show.episodes[2].download, Some(id));
    assert!(show.episodes[2].manual);
}

fn completed_part(path: &Path) -> PartialFile {
    fs::write(path, b"audio").unwrap();
    PartialFile {
        path: path.into(),
        identity: file_id::get_file_id(path).unwrap(),
        source: "https://example.test/1.mp3".into(),
        etag: None,
        plan: None,
        saved: Default::default(),
        complete: true,
        stream_hash: Some(blake3::hash(b"audio").to_hex().to_string()),
        copy_id: None,
        single_on_restart: false,
    }
}

#[test]
fn retirement_checks_identity_and_bytes_even_with_matching_timestamps() {
    let tmp = tempdir().unwrap();
    let folder = tmp.path().canonicalize().unwrap();
    let mut d = Download::new(
        "https://example.test/file.mp3".parse().unwrap(),
        folder.clone(),
    );
    d.total = Some(5);
    let path = d.path();
    let part = completed_part(&path);
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    let stop = watch::channel(false).1;
    let proof = files::PodcastFile::published(&d, &part).unwrap();
    fs::write(&path, b"other").unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    assert!(proof.discard(&stop).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"other");
    let part = completed_part(&path);
    let proof = files::PodcastFile::published(&d, &part).unwrap();
    fs::rename(&path, folder.join("old")).unwrap();
    fs::write(&path, b"audio").unwrap();
    assert!(proof.discard(&stop).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"audio");
}

#[test]
fn media_profiles_recover_published_episodes_and_pending_retirement() {
    let profile = tempdir().unwrap();
    let dest = tempdir().unwrap();
    let dir = dest.path().canonicalize().unwrap();
    let open = || {
        // A concurrent crash test can briefly inherit the lock before exec.
        let start = Instant::now();
        loop {
            let opened = Db::open(Some(profile.path().into()));
            if let Err(e) = &opened
                && e.to_string() == "Brook is already running"
                && start.elapsed() < Duration::from_secs(1)
            {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            break opened.unwrap();
        }
    };
    let (db, _, _) = open();
    let mut video = Download::new("https://example.test/clip".parse().unwrap(), dir.clone());
    video.media = Some(Selection::test_video());
    db.save(&Job {
        view: video,
        partial: None,
    })
    .unwrap();
    let mut show = show(&dir);
    let mut job = episode_job(show.id, &dir, &mut show.episodes[0], false).unwrap();
    let key = job.view.id;
    let library = Library {
        shows: vec![show],
        ..Default::default()
    };
    db.save_podcasts(&library, std::slice::from_ref(&job), &HashSet::new(), &[])
        .unwrap();
    // Simulate process exit after a verified exclusive copy, before completion.
    let (path, _) = db.create(&job, true).unwrap();
    let mut part = completed_part(&path);
    let output = job.view.path();
    fs::copy(&path, &output).unwrap();
    part.copy_id = Some((file_id::get_file_id(&output).unwrap(), true));
    job.partial = Some(part);
    job.view.total = Some(5);
    job.view.bytes = 5;
    db.replace(&job, None).unwrap();
    drop(db);
    let (db, _, jobs) = open();
    assert_eq!(db.podcasts(&jobs).unwrap().shows.len(), 1);
    let job = jobs.iter().find(|j| j.view.id == key).unwrap();
    assert_eq!(job.view.status, Status::Completed);
    assert!(jobs.iter().any(|j| j.view.media.is_some()));
    assert_eq!(db.podcast_file(&job.view).unwrap().path(), output);
    assert!(!path.exists());
    db.save_podcasts(&Library::default(), &[], &HashSet::from([key]), &[key])
        .unwrap();
    drop(db);
    let (db, _, jobs) = open();
    assert_eq!(jobs.len(), 1);
    let mut retired = db.retired_podcasts().unwrap();
    assert_eq!(retired.len(), 1);
    let (id, proof) = retired.pop().unwrap();
    assert_eq!(id, key);
    proof.discard(&watch::channel(false).1).unwrap();
    assert!(!output.exists());
    db.finish_retirement(&[key]).unwrap();
    assert!(db.retired_podcasts().unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn podcast_folder_refuses_a_redirected_destination() {
    let parent = tempdir().unwrap();
    let other = tempdir().unwrap();
    std::os::unix::fs::symlink(other.path(), parent.path().join("Podcasts")).unwrap();
    assert!(files::podcast_folder(parent.path(), "Show", Uuid::new_v4()).is_err());
    assert!(fs::read_dir(other.path()).unwrap().next().is_none());
}
