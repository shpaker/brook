mod legacy;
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
use crate::download::Job;
use crate::files;
use crate::manager::requests::Cooldown;

pub(crate) struct Db {
    conn: Connection,
    _lock: File,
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
PRAGMA user_version=4;";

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
            4 => {}
            0 if !exists => init(&mut conn, &initial.unwrap(), false)?,
            1 if legacy::known(&conn).unwrap_or(false) => {
                let settings = Settings::initial(config)?;
                let backup = data.join(format!("brook-v1-{}.db.bak", Uuid::new_v4()));
                conn.backup(rusqlite::MAIN_DB, &backup, None)?;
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
                    if !files::owned_path(d, &p.path) || !p.valid_map(d.total) {
                        job.detach_partial(
                            "Invalid temporary file or chunk map. Original file kept.",
                        );
                    } else if p.plan.is_none() && !p.complete {
                        d.needs_restart = true;
                    }
                }
                job.checkpoint();
                jobs.push(job);
            }
        }
        check_ownership(&mut jobs);
        Ok((Self { conn, _lock: lock }, settings, jobs))
    }
    pub fn save(&self, j: &Job) -> Result<()> {
        save(&self.conn, j)
    }
    pub fn settings(&self, s: &Settings) -> Result<()> {
        settings(&self.conn, s)
    }
    pub fn remove(&self, id: Uuid) -> Result<()> {
        self.conn
            .execute("DELETE FROM downloads WHERE id=?", [id.to_string()])?;
        Ok(())
    }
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
    settings(&tx, initial)?;
    if upgrade {
        legacy::import(&tx)?
    }
    let integrity: String = tx.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    ensure!(integrity == "ok", "Database integrity check failed");
    tx.commit()?;
    Ok(())
}
