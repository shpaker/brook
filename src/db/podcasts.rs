//! A feed refresh and all jobs it selects commit together. Until the first
//! subscription change, ordinary profiles remain readable by older Brook.
use std::collections::HashSet;

use anyhow::{
    Result,
    ensure,
};
use rusqlite::{
    Connection,
    params,
};
use uuid::Uuid;

use super::{
    Db,
    save,
};
use crate::Download;
use crate::download::{
    Job,
    PartialFile,
};
use crate::files::PodcastFile;
use crate::podcast::Library;

impl Db {
    pub(crate) fn podcasts(&self, jobs: &[Job]) -> Result<Library> {
        if self
            .conn
            .pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))?
            < 7
        {
            return Ok(Library::default());
        }
        let data: String =
            self.conn
                .query_row("SELECT data FROM podcasts WHERE id=1", [], |r| r.get(0))?;
        let library: Library = serde_json::from_str(&data)?;
        let mut linked: HashSet<_> = jobs
            .iter()
            .filter_map(|j| j.view.podcast.map(|id| (id, j.view.id)))
            .collect();
        let mut ids = HashSet::new();
        ensure!(
            library.defaults.keep != Some(0),
            "Invalid podcast retention limit"
        );
        for show in &library.shows {
            ensure!(
                ids.insert(show.id) && show.options.resolve(library.defaults).keep != Some(0),
                "Invalid podcast subscription"
            );
            crate::http::parse_url(&show.url)?;
            for id in show.episodes.iter().filter_map(|episode| episode.download) {
                ensure!(
                    linked.remove(&(show.id, id)),
                    "Invalid podcast download link"
                );
            }
        }
        ensure!(linked.is_empty(), "Missing podcast subscription");
        Ok(library)
    }

    pub(crate) fn save_podcasts(
        &self,
        library: &Library,
        add: &[Job],
        forget: &HashSet<Uuid>,
        delete: &[Uuid],
    ) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        if tx.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))? < 7 {
            tx.execute_batch(
                "CREATE TABLE podcasts(id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL);
                 CREATE TABLE podcast_files(id TEXT PRIMARY KEY, data TEXT NOT NULL, retired INTEGER NOT NULL DEFAULT 0);
                 PRAGMA user_version=7;",
            )?;
        }
        for job in add.iter().rev() {
            save(&tx, job)?;
        }
        for id in delete {
            ensure!(
                tx.execute(
                    "UPDATE podcast_files SET retired=1 WHERE id=? AND retired=0",
                    [id.to_string()]
                )? == 1,
                "Missing podcast file proof"
            );
        }
        for id in forget {
            let key = id.to_string();
            tx.execute("DELETE FROM downloads WHERE id=?", [&key])?;
            tx.execute("DELETE FROM podcast_files WHERE id=? AND retired=0", [&key])?;
        }
        tx.execute(
            "INSERT INTO podcasts VALUES(1,?) ON CONFLICT(id) DO UPDATE SET data=excluded.data
             WHERE data<>excluded.data",
            [serde_json::to_string(library)?],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn podcast_file(&self, d: &Download) -> Result<PodcastFile> {
        let data: String = self.conn.query_row(
            "SELECT data FROM podcast_files WHERE id=?",
            [d.id.to_string()],
            |r| r.get(0),
        )?;
        let proof: PodcastFile = serde_json::from_str(&data)?;
        ensure!(proof.path() == d.path(), "Podcast file location changed");
        Ok(proof)
    }

    pub(crate) fn retired_podcasts(&self) -> Result<Vec<(Uuid, PodcastFile)>> {
        if self
            .conn
            .pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))?
            < 7
        {
            return Ok(Vec::new());
        }
        let mut query = self.conn.prepare(
            "SELECT id,data FROM podcast_files
             WHERE retired=1 AND id NOT IN (SELECT id FROM downloads)",
        )?;
        let mut rows = query.query([])?;
        let mut pending = Vec::new();
        while let Some(row) = rows.next()? {
            pending.push((
                Uuid::parse_str(&row.get::<_, String>(0)?)?,
                serde_json::from_str(&row.get::<_, String>(1)?)?,
            ));
        }
        Ok(pending)
    }

    pub(crate) fn finish_retirement(&self, ids: &[Uuid]) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        for id in ids {
            tx.execute(
                "DELETE FROM podcast_files WHERE id=? AND retired=1",
                [id.to_string()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

// Keep the verified bytes and output identity in the same commit that
// retires the partial, including when completing a job during recovery.
pub(super) fn published(tx: &Connection, d: &Download, part: &PartialFile) -> Result<()> {
    let proof = PodcastFile::published(d, part)?;
    tx.execute(
        "INSERT OR REPLACE INTO podcast_files(id,data) VALUES(?,?)",
        params![d.id.to_string(), serde_json::to_string(&proof)?],
    )?;
    Ok(())
}
