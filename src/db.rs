#[cfg(test)]
mod crash;
mod legacy;
mod podcasts;
#[cfg(test)]
pub(crate) fn fault(point: &str) {
    if std::env::var("BROOK_TEST_ABORT").is_ok_and(|s| s == point) {
        std::process::exit(83);
    }
}

use std::collections::HashMap;
use std::fs::{
    self,
    File,
};
use std::path::{
    Path,
    PathBuf,
};

use anyhow::{
    Context,
    Result,
    bail,
    ensure,
};
use directories::{
    ProjectDirs,
    UserDirs,
};
use rusqlite::{
    Connection,
    params,
};
use serde::{
    Deserialize,
    Serialize,
};
use uuid::Uuid;

use crate::chunks::Policy;
use crate::download::{
    Job,
    PartialFile,
};
use crate::files;
use crate::manager::requests::Cooldown;

pub(crate) struct Db {
    conn: Connection,
    _lock: File,
    pub root: PathBuf,
}
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Settings {
    pub folder: PathBuf,
    pub window: Option<(u32, u32)>,
    pub policy: Policy,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub cooldowns: HashMap<String, Cooldown>,
}

impl Settings {
    fn initial(config: &Path) -> Result<Self> {
        let mut settings = Self {
            folder: UserDirs::new()
                .map(|u| u.download_dir().unwrap_or(u.home_dir()).to_owned())
                .context("No home folder")?,
            window: None,
            policy: Policy::default(),
            cooldowns: HashMap::new(),
        };
        let path = config.join("brook.yaml");
        if path.try_exists()? {
            let yaml: serde_yaml::Value = serde_yaml::from_slice(&fs::read(path)?)?;
            if let Some(download) = yaml.get("download") {
                if let Some(dir) = download
                    .get("default_dir")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                {
                    settings.folder = files::expand(Path::new(dir));
                }
                settings.policy = serde_yaml::from_value(download.clone())?;
                crate::chunks::Plan::new(1, settings.policy)?;
            }
        }
        Ok(settings)
    }
}
const SCHEMA: &str = "
CREATE TABLE downloads(id TEXT PRIMARY KEY, data TEXT NOT NULL);
CREATE TABLE settings(id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL);
";
const JOURNAL: &str = "
CREATE TABLE file_ops(path TEXT PRIMARY KEY, owner TEXT NOT NULL, identity TEXT);
PRAGMA user_version=5;";

impl Db {
    pub fn open(root: Option<PathBuf>) -> Result<(Self, Settings, Vec<Job>)> {
        let dirs = ProjectDirs::from("", "", "brook").context("No profile folder")?;
        let data = root.as_deref().unwrap_or(dirs.data_dir());
        let cache = root.as_deref().unwrap_or(dirs.cache_dir());
        let config = root.as_deref().unwrap_or(dirs.config_dir());
        fs::create_dir_all(cache)?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(cache.join(".brook.lock"))?;
        lock.try_lock().map_err(|e| match e {
            fs::TryLockError::WouldBlock => anyhow::anyhow!("Brook is already running"),
            fs::TryLockError::Error(e) => e.into(),
        })?;
        fs::create_dir_all(data)?;
        let path = data.join("brook.db");
        let exists = path.try_exists()?;
        let initial = if !exists {
            Some(Settings::initial(config)?)
        } else {
            None
        };
        let mut conn = Connection::open(&path)?;
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        match version {
            5..=7 => {}
            4 => {
                let tx = conn.transaction()?;
                tx.prepare("SELECT id, data FROM downloads")?;
                tx.prepare("SELECT id, data FROM settings")?;
                tx.execute_batch(JOURNAL)?;
                #[cfg(test)]
                fault("migration");
                tx.commit()?;
            }
            0 if !exists || empty_database(&conn)? => {
                let initial = match initial {
                    Some(s) => s,
                    None => Settings::initial(config)?,
                };
                init(&mut conn, &initial, false)?;
            }
            1 if legacy::known(&conn).unwrap_or(false) => {
                let settings = Settings::initial(config)?;
                let backup = data.join(format!("brook-v1-{}.db.bak", Uuid::new_v4()));
                conn.backup(rusqlite::MAIN_DB, &backup, rusqlite::backup::NO_PROGRESS)?;
                init(&mut conn, &settings, true)?;
            }
            _ => bail!("Unsupported database format in {}", data.display()),
        }
        let raw: String =
            conn.query_row("SELECT data FROM settings WHERE id=1", [], |r| r.get(0))?;
        let settings: Settings = serde_json::from_str(&raw)?;
        let mut jobs = Vec::new();
        {
            let mut query = conn.prepare("SELECT id,data FROM downloads ORDER BY rowid DESC")?;
            let mut rows = query.query([])?;
            while let Some(row) = rows.next()? {
                let mut job: Job = serde_json::from_str(&row.get::<_, String>(1)?)?;
                let d = &mut job.view;
                if let Some(media) = &d.media {
                    ensure!(version >= 6, "Unexpected media record");
                    crate::http::media_url(&d.url)?;
                    media.validate()?;
                }
                if d.podcast.is_some() {
                    ensure!(
                        version == 7 && d.media.is_none(),
                        "Unexpected podcast record"
                    );
                    crate::http::parse_url(&d.url)?;
                }
                ensure!(
                    d.id.to_string() == row.get::<_, String>(0)?
                        && d.name == files::safe_name(&d.name),
                    "Invalid download record"
                );
                if d.status.busy() {
                    d.set_status(crate::Status::Interrupted);
                    d.error = Some("Download interrupted".into());
                }
                if let Some(p) = &job.partial {
                    if !files::owned_path(d, &p.path)
                        || !p.valid_map(d.total)
                        || d.media.is_some()
                            && (p.source != d.url
                                || p.plan.is_some()
                                || p.complete && p.stream_hash.is_none())
                    {
                        job.detach_partial(
                            "Invalid temporary file or chunk map. Original file kept.",
                        );
                    } else if d.media.is_some() {
                        // A crash can leave bytes beyond the last synced media checkpoint.
                        // Keep the entire file and ask before discarding anything.
                        if !p.complete
                            && (d.bytes > 0 && p.stream_hash.is_none()
                                || files::check(p, Some(d.bytes)).is_err())
                        {
                            d.needs_restart = true;
                        }
                    } else if p.plan.is_none() && !p.complete {
                        d.needs_restart = true;
                    }
                }
                job.checkpoint();
                jobs.push(job);
            }
        }
        check_ownership(&mut jobs);
        let db = Self {
            conn,
            _lock: lock,
            root: data.to_owned(),
        };
        for job in &mut jobs {
            if let Err(e) = files::clean_copy(job) {
                job.view.error = Some(e.to_string());
                continue;
            }
            if files::recover_published(job).unwrap_or(false)
                && let Err(e) = db.complete(job)
            {
                job.view.error = Some(e.to_string());
            }
        }
        db.retry_cleanup(&jobs)?;
        Ok((db, settings, jobs))
    }
    pub fn save(&self, j: &Job) -> Result<()> {
        // Mark the profile in the same commit as its first media job. Older
        // builds would otherwise ignore the selection and download the HTML.
        if j.view.media.is_some()
            && self
                .conn
                .pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))?
                == 5
        {
            let tx = self.conn.unchecked_transaction()?;
            tx.pragma_update(None, "user_version", 6)?;
            save(&tx, j)?;
            return Ok(tx.commit()?);
        }
        save(&self.conn, j)
    }
    pub fn settings(&self, s: &Settings) -> Result<()> {
        settings(&self.conn, s)
    }
    pub fn create(&self, job: &Job, nonempty: bool) -> Result<(PathBuf, file_id::FileId)> {
        let id = job.view.id;
        let path = job
            .view
            .folder
            .join(format!(".{id}-{}.brook", Uuid::new_v4()));
        let raw = serde_json::to_string(&path)?;
        // Reserve the name first. A crash before recording its identity must
        // never authorize deleting a different file which reused that name.
        self.conn.execute(
            "INSERT INTO file_ops(path,owner) VALUES (?,?)",
            params![raw, id.to_string()],
        )?;
        let identity = match files::create(&path, nonempty) {
            Ok(id) => id,
            Err(e) => {
                if path
                    .symlink_metadata()
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                {
                    self.conn
                        .execute("DELETE FROM file_ops WHERE path=?", [&raw])?;
                }
                return Err(e);
            }
        };
        self.conn.execute(
            "UPDATE file_ops SET identity=? WHERE path=?",
            params![serde_json::to_string(&identity)?, raw],
        )?;
        #[cfg(test)]
        fault("created");
        Ok((path, identity))
    }

    // The replacement and the cleanup obligation commit together. Until
    // then the old partial must remain usable by the last committed job.
    pub fn replace(&self, job: &Job, old: Option<&PartialFile>) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        save(&tx, job)?;
        if let Some(p) = old {
            queue_cleanup(&tx, job.view.id, p)?;
            if job.view.podcast.is_some() && job.view.status == crate::Status::Completed {
                podcasts::published(&tx, &job.view, p)?;
            }
        }
        if let Some(p) = &job.partial {
            tx.execute(
                "DELETE FROM file_ops WHERE path=? AND owner=?",
                params![serde_json::to_string(&p.path)?, job.view.id.to_string()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn complete(&self, job: &mut Job) -> Result<PartialFile> {
        let part = job.partial.take().context("Missing partial file")?;
        job.view.set_status(crate::Status::Completed);
        if let Err(e) = self.replace(job, Some(&part)) {
            job.partial = Some(part);
            job.view.set_status(crate::Status::Failed);
            job.view.unsaved = true;
            return Err(e);
        }
        job.view.unsaved = false;
        Ok(part)
    }

    pub fn remove<'a>(&self, jobs: impl IntoIterator<Item = &'a Job>) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut delete = tx.prepare("DELETE FROM downloads WHERE id=?")?;
            for job in jobs {
                delete.execute([job.view.id.to_string()])?;
                if let Some(p) = &job.partial {
                    queue_cleanup(&tx, job.view.id, p)?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn cleanup(&self, path: &Path, id: file_id::FileId) -> Result<()> {
        files::discard_id(path, id)?;
        self.conn.execute(
            "DELETE FROM file_ops WHERE path=? AND identity=?",
            params![serde_json::to_string(path)?, serde_json::to_string(&id)?],
        )?;
        Ok(())
    }

    fn retry_cleanup(&self, jobs: &[Job]) -> Result<()> {
        let mut stmt = self
            .conn
            .prepare("SELECT path,owner,identity FROM file_ops")?;
        let entries = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (raw, owner, identity) in entries {
            let path: PathBuf = serde_json::from_str(&raw)?;
            let id = Uuid::parse_str(&owner)?;
            if !files::owned_name(id, &path)
                || jobs.iter().any(|j| {
                    j.view.path() == path || j.partial.as_ref().is_some_and(|p| p.path == path)
                })
            {
                continue;
            }
            if let Some(identity) = identity {
                let _ = self.cleanup(&path, serde_json::from_str(&identity)?);
            } else if path
                .symlink_metadata()
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            {
                self.conn
                    .execute("DELETE FROM file_ops WHERE path=?", [raw])?;
            }
        }
        Ok(())
    }
}

fn empty_database(c: &Connection) -> Result<bool> {
    Ok(c.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema)
        AND (SELECT application_id FROM pragma_application_id)=0",
        [],
        |row| row.get(0),
    )?)
}

fn queue_cleanup(tx: &Connection, id: Uuid, p: &PartialFile) -> Result<()> {
    tx.execute(
        "INSERT INTO file_ops VALUES (?,?,?)",
        params![
            serde_json::to_string(&p.path)?,
            id.to_string(),
            serde_json::to_string(&p.identity)?
        ],
    )?;
    Ok(())
}
// Imported names can collide, including through an alias on a case-insensitive volume.
fn check_ownership(jobs: &mut [Job]) {
    let mut owners = HashMap::new();
    for p in jobs.iter().filter_map(|j| j.partial.as_ref()) {
        *owners.entry(p.identity).or_insert(0) += 1;
    }
    if owners.is_empty() {
        return;
    }
    for job in jobs
        .iter()
        .filter(|j| j.view.status == crate::Status::Completed)
    {
        if let Ok(id) = file_id::get_file_id(job.view.path())
            && let Some(n) = owners.get_mut(&id)
        {
            *n += 1;
        }
    }
    for job in jobs {
        if job
            .partial
            .as_ref()
            .is_some_and(|p| owners[&p.identity] > 1)
        {
            job.detach_partial("Another download uses this file. Original file kept.");
        }
    }
}

fn save(c: &Connection, j: &Job) -> Result<()> {
    c.execute(
        "INSERT INTO downloads VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET data=excluded.data",
        params![j.view.id.to_string(), serde_json::to_string(j)?],
    )?;
    Ok(())
}
fn settings(c: &Connection, s: &Settings) -> Result<()> {
    c.execute(
        "INSERT OR REPLACE INTO settings VALUES(1,?)",
        [serde_json::to_string(s)?],
    )?;
    Ok(())
}
fn init(conn: &mut Connection, initial: &Settings, upgrade: bool) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute_batch(SCHEMA)?;
    tx.execute_batch(JOURNAL)?;
    settings(&tx, initial)?;
    #[cfg(test)]
    if !upgrade {
        fault("init");
    }
    if upgrade {
        legacy::import(&tx)?;
        #[cfg(test)]
        fault("import");
    }
    let integrity: String = tx.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    ensure!(integrity == "ok", "Database integrity check failed");
    tx.commit()?;
    Ok(())
}
