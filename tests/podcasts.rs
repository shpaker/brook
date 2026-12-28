//! Exercise real RSS refreshes, the common queue and on-disk retention together.
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{
    AtomicUsize,
    Ordering,
};
use std::time::Duration;

use brook::podcast::{
    Action,
    Initial,
    Options,
    Overrides,
};
use brook::{
    Command,
    DownloadManager,
    Snapshot,
    Status,
    Uuid,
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

struct Fixture {
    profile: TempDir,
    folder: TempDir,
    server: MockServer,
    latest: Arc<AtomicUsize>,
}

impl Fixture {
    async fn start() -> Self {
        let server = MockServer::start().await;
        let latest = Arc::new(AtomicUsize::new(3));
        let base = server.uri();
        let number = latest.clone();
        Mock::given(method("GET"))
            .respond_with(move |r: &Request| {
                let path = r.url.path();
                match path {
                    "/feed" => {
                        let n = number.load(Ordering::SeqCst);
                        if n == 0 {
                            return ResponseTemplate::new(503);
                        }
                        let items = (1..=n)
                            .rev()
                            .map(|n| {
                                let source = if n == 4 && number.load(Ordering::SeqCst) > 4 {
                                    "renewed".into()
                                } else {
                                    n.to_string()
                                };
                                format!(
                                    r#"<item><guid>ep{n}</guid><title>Episode {n}</title>
                            <enclosure url="{base}/{source}.mp3" type="audio/mpeg"/></item>"#
                                )
                            })
                            .collect::<String>();
                        let feed = format!(
                            "<rss><channel><title>Field Notes</title>{items}</channel></rss>"
                        );
                        ResponseTemplate::new(200).set_body_raw(feed, "application/rss+xml")
                    }
                    "/4.mp3" => ResponseTemplate::new(404),
                    "/10.mp3" => ResponseTemplate::new(200).set_body_raw("<html/>", "text/html"),
                    "/17.mp3" => ResponseTemplate::new(200)
                        .set_body_raw(r#"{"detail":"unavailable"}"#, "application/problem+json"),
                    "/11.mp3" => ResponseTemplate::new(200).set_body_raw("", "audio/mpeg"),
                    _ => ResponseTemplate::new(200)
                        .insert_header("Content-Disposition", "attachment; filename=unrelated.exe")
                        .set_body_raw(path.as_bytes(), "audio/mpeg"),
                }
            })
            .mount(&server)
            .await;
        Self {
            profile: tempdir().unwrap(),
            folder: tempdir().unwrap(),
            server,
            latest,
        }
    }
    fn subscribe(&self, initial: Initial, options: Overrides) -> DownloadManager {
        let m = DownloadManager::open_in(self.profile.path()).unwrap();
        m.send(Command::SetFolder(self.folder.path().to_owned()))
            .unwrap();
        send(
            &m,
            Action::Subscribe {
                url: format!("{}/feed", self.server.uri()),
                initial,
                options,
            },
        );
        m
    }
    fn advance(&self, m: &DownloadManager, n: usize) {
        self.latest.store(n, Ordering::SeqCst);
        send(m, Action::Refresh(None))
    }
}
fn send(m: &DownloadManager, action: Action) {
    m.send(Command::Podcast(action)).unwrap()
}
async fn wait(m: &mut DownloadManager, check: impl Fn(&Snapshot) -> bool) -> Snapshot {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let s = m.updates.borrow_and_update().clone();
            if check(&s) {
                return s;
            }
            m.updates.changed().await.unwrap()
        }
    })
    .await
    .unwrap_or_else(|_| panic!("Timed out waiting for {:?}", m.updates.borrow()))
}
fn downloaded(s: &Snapshot, n: usize) -> bool {
    s.podcasts
        .shows
        .first()
        .and_then(|show| show.episodes.iter().find(|e| e.key == format!("ep{n}")))
        .and_then(|e| s.get(e.download?))
        .is_some_and(|d| d.status == Status::Completed)
}
async fn removed(path: &Path) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while path.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await
        }
    })
    .await
    .expect("Retired file was not removed")
}
fn limit(n: u32) -> Overrides {
    Overrides {
        auto: None,
        keep: Some(Some(n)),
    }
}

#[tokio::test]
async fn podcast_retention_protects_manual_files_and_waits_for_success() {
    let f = Fixture::start().await;
    let mut m = f.subscribe(Initial::Latest(1), limit(2));
    let s = wait(&mut m, |s| downloaded(s, 3)).await;
    let show = &s.podcasts.shows[0];
    let id = show.id;
    assert_eq!(s.downloads.len(), 1);
    assert!(s.recent().is_empty());
    assert!(
        show.folder
            .starts_with(f.folder.path().canonicalize().unwrap().join("Podcasts"))
    );
    let old = s.downloads[0].path();
    assert_eq!(old.file_name().unwrap(), "Episode 3.mp3");
    assert_eq!(fs::read(&old).unwrap(), b"/3.mp3");
    send(
        &m,
        Action::Download {
            show: id,
            key: "ep1".into(),
        },
    );
    let s = wait(&mut m, |s| downloaded(s, 1)).await;
    let manual = s
        .get(s.podcasts.shows[0].episodes[2].download.unwrap())
        .unwrap()
        .path();
    f.advance(&m, 4);
    wait(&mut m, |s| {
        s.downloads.iter().any(|d| d.status == Status::Failed)
    })
    .await;
    assert!(old.exists());
    f.advance(&m, 5);
    wait(&mut m, |s| downloaded(s, 5)).await;
    assert!(old.exists());
    f.advance(&m, 9);
    let s = wait(&mut m, |s| {
        downloaded(s, 9) && downloaded(s, 8) && !downloaded(s, 3)
    })
    .await;
    assert!(!downloaded(&s, 7));
    assert!(
        s.podcasts.shows[0]
            .episodes
            .iter()
            .filter(|e| matches!(e.key.as_str(), "ep6" | "ep7"))
            .all(|e| e.download.is_none())
    );
    removed(&old).await;
    assert_eq!(fs::read(&manual).unwrap(), b"/1.mp3");
    drop(m);
    let mut m = DownloadManager::open_in(f.profile.path()).unwrap();
    let s = wait(&mut m, |s| downloaded(s, 1) && downloaded(s, 9)).await;
    assert_eq!(s.podcasts.shows[0].id, id);
    let mut unsubscribe = Action::Unsubscribe {
        show: id,
        delete: vec![],
    };
    let delete = s.podcasts.removals(&unsubscribe, &s.downloads);
    assert_eq!(delete.len(), 2);
    let paths: Vec<_> = delete.iter().map(|&id| s.get(id).unwrap().path()).collect();
    if let Action::Unsubscribe { delete: items, .. } = &mut unsubscribe {
        *items = delete
    }
    send(&m, unsubscribe);
    wait(&mut m, |s| s.podcasts.shows.is_empty()).await;
    for p in paths {
        removed(&p).await
    }
    assert!(manual.exists());
}

#[tokio::test]
async fn podcast_archive_and_confirmation_survive_restart() {
    let f = Fixture::start().await;
    let mut m = f.subscribe(Initial::All, Overrides::default());
    let s = wait(&mut m, |s| (1..=3).all(|n| downloaded(s, n))).await;
    assert_eq!(s.podcasts.shows[0].options.keep, Some(None));
    let ids = s.downloads.iter().map(|d| d.id).collect();
    m.send(Command::ClearHistory(ids)).unwrap();
    m.flush_commands().unwrap().await.unwrap();
    drop(m);
    let mut m = DownloadManager::open_in(f.profile.path()).unwrap();
    let s = m.updates.borrow().clone();
    assert_eq!(s.podcasts.shows[0].options.keep, Some(None));
    assert_eq!(s.downloads.len(), 3);
    let id = s.podcasts.shows[0].id;
    let change = |confirmed: Vec<Uuid>| Action::Configure {
        show: id,
        options: limit(1),
        confirmed,
    };
    let ids = s.podcasts.removals(&change(vec![]), &s.downloads);
    assert_eq!(ids.len(), 2);
    let paths: Vec<_> = ids.iter().map(|&id| s.get(id).unwrap().path()).collect();
    send(&m, change(vec![ids[0]]));
    let s = wait(&mut m, |s| s.notice.is_some()).await;
    assert_eq!(s.podcasts.shows[0].options.keep, Some(None));
    assert!(paths.iter().all(|p| p.exists()));
    send(&m, change(ids));
    let s = wait(&mut m, |s| s.downloads.len() == 1).await;
    for p in paths {
        removed(&p).await
    }
    let latest = s.downloads[0].path();
    send(
        &m,
        Action::Unsubscribe {
            show: id,
            delete: vec![],
        },
    );
    wait(&mut m, |s| s.podcasts.shows.is_empty()).await;
    drop(m);
    assert!(latest.exists());
}

#[tokio::test]
async fn podcast_defaults_apply_to_new_episodes_only_and_feed_errors_keep_history() {
    let f = Fixture::start().await;
    let mut m = f.subscribe(Initial::None, Overrides::default());
    let s = wait(&mut m, |s| !s.podcasts.shows.is_empty()).await;
    assert_eq!(s.downloads.len(), 0);
    send(
        &m,
        Action::Defaults {
            options: Options {
                auto: false,
                keep: Some(2),
            },
            interval_minutes: 15,
            confirmed: vec![],
        },
    );
    f.advance(&m, 5);
    let s = wait(&mut m, |s| s.podcasts.shows[0].episodes.len() == 5).await;
    assert_eq!(s.downloads.len(), 0);
    assert_eq!(s.podcasts.interval_minutes, 15);
    let id = s.podcasts.shows[0].id;
    send(
        &m,
        Action::Configure {
            show: id,
            options: Overrides {
                auto: Some(true),
                keep: None,
            },
            confirmed: vec![],
        },
    );
    f.advance(&m, 0);
    let s = wait(&mut m, |s| s.podcasts.shows[0].error.is_some()).await;
    assert_eq!(s.podcasts.shows[0].episodes.len(), 5);
    f.advance(&m, 6);
    let s = wait(&mut m, |s| downloaded(s, 6)).await;
    assert_eq!(s.downloads.len(), 1);
    send(
        &m,
        Action::Subscribe {
            url: format!("{}/feed#again", f.server.uri()),
            initial: Initial::All,
            options: Overrides::default(),
        },
    );
    let s = wait(&mut m, |s| {
        s.notice
            .as_ref()
            .is_some_and(|(_, message)| message.contains("Already subscribed"))
    })
    .await;
    assert_eq!(s.podcasts.shows.len(), 1);
    assert_eq!(s.downloads.len(), 1);
}

#[tokio::test]
async fn podcast_startup_and_refresh_reject_empty_or_non_audio_replacements() {
    let f = Fixture::start().await;
    let mut m = f.subscribe(Initial::Latest(1), limit(1));
    let s = wait(&mut m, |s| downloaded(s, 3)).await;
    let original = s.downloads[0].path();
    drop(m);
    f.latest.store(10, Ordering::SeqCst);
    let mut m = DownloadManager::open_in(f.profile.path()).unwrap();
    wait(&mut m, |s| {
        s.downloads
            .iter()
            .any(|d| d.status == Status::Failed && d.url.ends_with("/10.mp3"))
    })
    .await;
    f.advance(&m, 11);
    let s = wait(&mut m, |s| {
        s.downloads
            .iter()
            .any(|d| d.status == Status::Failed && d.url.ends_with("/11.mp3"))
    })
    .await;
    assert!(downloaded(&s, 3));
    f.advance(&m, 17);
    let s = wait(&mut m, |s| {
        s.downloads
            .iter()
            .any(|d| d.url.ends_with("/17.mp3") && !d.status.queued())
    })
    .await;
    assert!(!downloaded(&s, 17));
    assert!(downloaded(&s, 3));
    assert_eq!(fs::read(original).unwrap(), b"/3.mp3");
}

#[tokio::test]
async fn podcast_default_startup_catches_up_only_the_latest_five() {
    let f = Fixture::start().await;
    let mut m = f.subscribe(Initial::Latest(1), Overrides::default());
    let s = wait(&mut m, |s| downloaded(s, 3)).await;
    assert_eq!(
        s.podcasts.defaults,
        Options {
            auto: true,
            keep: Some(5)
        }
    );
    assert_eq!(s.podcasts.interval_minutes, 60);
    assert_eq!(s.downloads.len(), 1);
    let first = s.downloads[0].path();
    drop(m);
    f.latest.store(16, Ordering::SeqCst);
    let mut m = DownloadManager::open_in(f.profile.path()).unwrap();
    let s = wait(&mut m, |s| {
        (12..=16).all(|n| downloaded(s, n)) && !downloaded(s, 3)
    })
    .await;
    assert_eq!(s.downloads.len(), 5);
    removed(&first).await;
    assert!(f.server.received_requests().await.unwrap().iter().all(|r| {
        matches!(
            r.url.path(),
            "/feed" | "/3.mp3" | "/12.mp3" | "/13.mp3" | "/14.mp3" | "/15.mp3" | "/16.mp3"
        )
    }));
}

#[tokio::test]
async fn shrinking_while_offline_does_not_authorize_later_deletion() {
    let f = Fixture::start().await;
    let mut m = f.subscribe(Initial::All, Overrides::default());
    let s = wait(&mut m, |s| (1..=3).all(|n| downloaded(s, n))).await;
    let show = &s.podcasts.shows[0];
    let folder = show.folder.clone();
    let offline = folder.with_file_name("offline");
    drop(m);
    fs::rename(&folder, &offline).unwrap();
    let mut m = DownloadManager::open_in(f.profile.path()).unwrap();
    wait(&mut m, |s| s.downloads.iter().all(|d| d.inaccessible)).await;
    send(
        &m,
        Action::Configure {
            show: show.id,
            options: limit(1),
            confirmed: vec![],
        },
    );
    wait(&mut m, |s| {
        s.podcasts.shows[0].options.keep == Some(Some(1))
    })
    .await;
    drop(m);
    fs::rename(&offline, &folder).unwrap();
    let mut m = DownloadManager::open_in(f.profile.path()).unwrap();
    m.flush_commands().unwrap().await.unwrap();
    let s = m.updates.borrow_and_update().clone();
    assert_eq!(s.downloads.len(), 3);
    assert!(s.downloads.iter().all(|d| d.path().is_file()));
}

#[tokio::test]
async fn retry_uses_renewed_enclosure_without_changing_episode_ownership() {
    let f = Fixture::start().await;
    f.latest.store(4, Ordering::SeqCst);
    let mut m = f.subscribe(Initial::Latest(1), Overrides::default());
    let s = wait(&mut m, |s| {
        s.downloads.iter().any(|d| d.status == Status::Failed)
    })
    .await;
    let id = s.downloads[0].id;
    f.advance(&m, 5);
    wait(&mut m, |s| downloaded(s, 5)).await;
    m.send(Command::Retry(id)).unwrap();
    m.flush_commands().unwrap().await.unwrap();
    let s = wait(&mut m, |s| !s.get(id).unwrap().status.queued()).await;
    assert!(downloaded(&s, 4));
    assert_eq!(
        fs::read(s.get(id).unwrap().path()).unwrap(),
        b"/renewed.mp3"
    );
    assert!(!s.podcasts.shows[0].episodes[1].manual);
}
