//! One-time import of the three known v1 profiles. Never change files on disk here.
use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{
    Context,
    Result,
    ensure,
};
use rusqlite::Connection;
use uuid::Uuid;

use crate::chunks::Plan;
use crate::download::{
    Job,
    PartialFile,
};
use crate::{
    Download,
    Status,
    files,
    http,
};

pub(super) fn known(c: &Connection) -> Result<bool> {
    let tables: String = c.query_row(
        "SELECT group_concat(name, ',') FROM (
            SELECT name FROM sqlite_master
            WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name
        )",
        [],
        |r| r.get(0),
    )?;
    if tables != "files,piece_attempts,pieces,reason_codes,status_changes,statuses,workers" {
        return Ok(false);
    }
    let columns = |t: &str| {
        c.query_row(
            "SELECT group_concat(name,',') FROM pragma_table_info(?)",
            [t],
            |r| r.get::<_, String>(0),
        )
    };
    let fields = columns("files")?;
    let activity = fields.contains(",last_activity_at,");
    let codes: String = c.query_row(
        "SELECT group_concat(code,',') FROM (SELECT code FROM reason_codes ORDER BY code)",
        [],
        |r| r.get(0),
    )?;
    let states: String = c.query_row(
        "SELECT group_concat(name,',') FROM (SELECT name FROM statuses ORDER BY name)",
        [],
        |r| r.get(0),
    )?;
    Ok(
        states == "cancelled,done,failed,paused,pending,retrying,running"
            && (activity || !codes.contains("file_missing"))
            && codes.replace("file_missing,", "")
                == "cancelled_by_user,disk_full,http_4xx,http_5xx,invalid_response,network,source_mutated,timeout,unknown"
            && fields.replace(",last_activity_at", "")
                == "id,url,target_dir,filename,status_id,created_at,total_size,piece_size,etag,last_modified,effective_url,accepts_ranges"
            && columns("pieces")? == "id,file_id,number,status_id,created_at,finished_at"
            && columns("status_changes")?
                == "id,file_id,status_id,reason_code_id,reason_message,created_at"
            && columns("workers")?
                == "id,file_id,slot_index,status_id,started_at,finished_at,error"
            && columns("piece_attempts")?
                == "id,piece_id,worker_id,status_id,started_at,finished_at,bytes,error",
    )
}

pub(super) fn import(c: &Connection) -> Result<()> {
    let mut q = c.prepare(
        "SELECT id, url, target_dir, filename, status_id, created_at, total_size,
                piece_size, etag, effective_url, accepts_ranges
         FROM files ORDER BY created_at, rowid",
    )?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let id: String = r.get(0)?;
        let folder = PathBuf::from(r.get::<_, String>(2)?);
        let mut d = Download::new(http::parse_url(&r.get::<_, String>(1)?)?, folder);
        d.id = Uuid::parse_str(&id)?;
        d.created = r.get::<_, i64>(5)?.try_into()?;
        d.total = r.get::<_, Option<i64>>(6)?.map(u64::try_from).transpose()?;
        d.attempts = None;
        if let Some(name) = r.get::<_, Option<String>>(3)? {
            ensure!(
                name == files::safe_name(&name),
                "Invalid filename in old profile"
            );
            d.name = name;
        }
        let mut history = c.prepare_cached(
            "SELECT status_id, reason_code_id, created_at FROM status_changes
             WHERE file_id=? ORDER BY created_at DESC, rowid DESC LIMIT 2",
        )?;
        let events = history
            .query_map([&id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, i64>(2)?.max(0) as u64,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let old: String = r.get(4)?;
        let missing = old == "failed"
            && events.len() == 2
            && events[0].0 == "failed"
            && events[0].1.as_deref() == Some("file_missing")
            && events[1].0 == "done";
        d.status = match old.as_str() {
            "done" => Status::Completed,
            "cancelled" => Status::Canceled,
            "paused" => Status::Paused,
            "failed" if missing => Status::Completed,
            "failed" => Status::Failed,
            "pending" | "running" | "retrying" => Status::Interrupted,
            _ => anyhow::bail!("Invalid old status"),
        };
        if !d.status.queued() {
            d.finished = Some(events.get(usize::from(missing)).map_or(d.created, |e| e.2))
        }
        let mut job = Job {
            view: d,
            partial: None,
        };
        let d = &mut job.view;
        if d.status == Status::Completed {
            d.bytes = d.total.unwrap_or(0)
        } else if d.status != Status::Canceled {
            let path = d.folder.join(format!("{}.data.brook", d.name));
            let count: i64 = c.query_row(
                "SELECT count(*) FROM files WHERE target_dir=?1 AND (
                    (filename=?2 AND status_id NOT IN ('cancelled', 'done'))
                    OR filename=?2 || '.data.brook'
                 )",
                rusqlite::params![d.folder.to_str(), d.name],
                |r| r.get(0),
            )?;
            let mut pieces =
                c.prepare("SELECT number,status_id FROM pieces WHERE file_id=? ORDER BY number")?;
            let map = pieces
                .query_map([&id], |r| Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if !map.is_empty() || path.symlink_metadata().is_ok() {
                let checked = (|| -> Result<PartialFile> {
                    let plan = Plan::from_saved(
                        d.total.context("Missing size")?,
                        r.get::<_, Option<i64>>(7)?
                            .context("Missing chunk size")?
                            .try_into()?,
                    )?;
                    let tag = r
                        .get::<_, Option<String>>(8)?
                        .filter(|s| http::strong(s))
                        .context("No strong validator")?;
                    ensure!(
                        count == 1 && r.get::<_, bool>(10)? && plan.count() as usize == map.len(),
                        "Incompatible layout"
                    );
                    let mut saved = BTreeMap::new();
                    for (n, (idx, status)) in map.iter().enumerate() {
                        ensure!(n == *idx as usize, "Invalid chunk map");
                        if status == "done" {
                            saved.insert(*idx, String::new());
                        }
                    }
                    let identity = file_id::get_file_id(&path)?;
                    let part = PartialFile {
                        path,
                        identity,
                        source: r
                            .get::<_, Option<String>>(9)?
                            .unwrap_or_else(|| d.url.clone()),
                        etag: Some(tag),
                        plan: Some(plan),
                        copy_id: None,
                        stream_hash: None,
                        complete: saved.len() == map.len(),
                        single_on_restart: false,
                        saved,
                    };
                    files::check(&part, d.total)?;
                    Ok(part)
                })();
                match checked {
                    Ok(p) => {
                        job.partial = Some(p);
                        job.checkpoint();
                    }
                    Err(_) => {
                        d.error = Some(
                            "Old temporary file could not be verified. Start a new download."
                                .into(),
                        );
                        d.needs_restart = true;
                    }
                }
            }
        }
        super::save(c, &job)?;
    }
    drop(rows);
    drop(q);
    let ok: bool = c.query_row(
        "SELECT (SELECT count(*) FROM files)=(SELECT count(*) FROM downloads)",
        [],
        |r| r.get(0),
    )?;
    ensure!(ok, "Profile record count changed");
    c.execute_batch(
        "DROP TABLE piece_attempts;
         DROP TABLE workers;
         DROP TABLE pieces;
         DROP TABLE status_changes;
         DROP TABLE files;
         DROP TABLE reason_codes;
         DROP TABLE statuses;",
    )?;
    Ok(())
}
