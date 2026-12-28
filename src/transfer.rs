mod media;

use std::collections::BTreeMap;
use std::io::SeekFrom;
use std::time::{
    Duration,
    Instant,
};

use anyhow::{
    Context,
    Result,
};
use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use reqwest::{
    Client,
    Response,
};
use tokio::io::{
    AsyncSeekExt,
    AsyncWriteExt,
    BufWriter,
};
use tokio::sync::{
    mpsc,
    oneshot,
    watch,
};
use tokio::time::sleep;
use uuid::Uuid;

use crate::chunks::{
    Plan,
    Policy,
};
use crate::download::{
    Job,
    PartialFile,
};
use crate::files;
use crate::http::{
    self,
    Changed,
};
use crate::manager::requests::{
    Permit,
    Release,
};

pub(crate) enum Event {
    Acquire(String, oneshot::Sender<Permit>),
    Release(Release),
    Create(bool, oneshot::Sender<(std::path::PathBuf, file_id::FileId)>),
    StreamHash(String, file_id::FileId),
    MediaSaved {
        bytes: u64,
        digest: String,
        identity: file_id::FileId,
        validator: Option<String>,
        ack: oneshot::Sender<()>,
    },
    Ready(Box<PartialFile>, String, Option<u64>, oneshot::Sender<()>),
    Progress(u32, u64),
    Waiting(u32),
    Saved(u32, String, oneshot::Sender<()>),
    End(Result<u64>),
}

#[derive(Clone)]
pub(crate) struct Transfer {
    pub client: Client,
    pub feed: Option<String>,
    pub tx: mpsc::UnboundedSender<(Uuid, Event)>,
    pub id: Uuid,
    pub stop: watch::Sender<bool>,
}
const ATTEMPTS: u32 = 10;

impl Transfer {
    fn send(&self, event: Event) {
        let _ = self.tx.send((self.id, event));
    }
    async fn interruptible<T>(&self, f: impl Future<Output = Result<T>>) -> Result<T> {
        let mut stop = self.stop.subscribe();
        tokio::select! {
            biased;
            _ = stop.wait_for(|b| *b) => anyhow::bail!("Stopped"),
            res = f => res,
        }
    }
    async fn delay(&self, idx: u32, attempt: u32) -> Result<()> {
        self.send(Event::Waiting(idx));
        self.interruptible(async {
            sleep(Duration::from_millis(300 << attempt.min(5))).await;
            Ok(())
        })
        .await
    }
    pub async fn run(self, job: Job, policy: Policy, restart: bool) {
        let res = self.download(job, policy, restart).await;
        self.send(Event::End(res))
    }
    async fn verify(&self, mut part: PartialFile, total: Option<u64>) -> Result<PartialFile> {
        let stop = self.stop.subscribe();
        tokio::task::spawn_blocking(move || {
            files::verify(&mut part, total, &stop).context(files::InvalidPartial)?;
            Ok(part)
        })
        .await?
    }

    async fn get(
        &self,
        source: &str,
        request: http::Request<'_>,
        index: Option<u32>,
    ) -> Result<(Response, Permit)> {
        let mut url = http::parse_url(source)?;
        let mut redirects = 0;
        loop {
            if let Some(feed) = &self.feed {
                http::podcast_target(Some(feed), &url)?;
            }
            let (tx, rx) = oneshot::channel();
            self.send(Event::Acquire(url.origin().ascii_serialization(), tx));
            let permit = self.interruptible(async { Ok(rx.await?) }).await?;
            if let Some(i) = index {
                self.send(Event::Progress(i, 0));
            }
            match self
                .interruptible(http::get(&self.client, &url, request))
                .await?
            {
                http::Reply::Response(response) => {
                    if self.feed.is_some() {
                        http::episode_response(&response)?;
                    }
                    return Ok((response, permit));
                }
                http::Reply::Redirect(next) => {
                    redirects += 1;
                    anyhow::ensure!(redirects <= 10, "Too many redirects");
                    url = next;
                }
                http::Reply::Limited(delay) => permit.limited(delay),
            }
            if let Some(i) = index {
                self.send(Event::Waiting(i));
            }
        }
    }

    async fn probe(&self, url: &str) -> Result<(http::Probe, Permit)> {
        for attempt in 0..ATTEMPTS {
            let result = self
                .get(url, http::Request::Probe, None)
                .await
                .and_then(|(response, permit)| Ok((http::inspect(response)?, permit)));
            match result {
                Ok(probe) => return Ok(probe),
                Err(e) if http::transient(&e) && attempt + 1 < ATTEMPTS => {
                    self.delay(0, attempt).await?;
                }
                Err(e) => return Err(e),
            }
        }
        unreachable!()
    }

    async fn download(&self, job: Job, policy: Policy, restart: bool) -> Result<u64> {
        let d = job.view;
        let mut old = job.partial;
        if !restart && let Some(part) = old.take() {
            let part = self.verify(part, d.total).await?;
            if part.is_complete() {
                return d.total.context("Missing file size");
            }
            if part.plan.is_none() {
                return Err(Changed::Source.into());
            }
            old = Some(part);
        }

        let (probe, permit) = self.probe(&d.url).await?;
        let total = probe.total;
        let fresh = restart || old.is_none();
        let name = if fresh { probe.name } else { d.name };
        let single = restart
            && old.as_ref().is_some_and(|p| {
                // A CDN can alternate validators even between consecutive probes.
                p.single_on_restart
                    && (p.saved.is_empty() || p.source == probe.source && p.etag == probe.etag)
            });
        let p = if let Some(part) = old.filter(|_| !restart) {
            if part.source != probe.source
                || part.etag.is_none()
                || part.etag != probe.etag
                || total != d.total
            {
                return Err(Changed::Source.into());
            }
            part
        } else {
            let plan = total
                .filter(|_| !single && probe.etag.is_some())
                .map(|n| Plan::new(n, policy))
                .transpose()?
                .filter(|p| p.count() > 1);
            let (tx, rx) = oneshot::channel();
            self.send(Event::Create(total != Some(0), tx));
            let (path, identity) = rx.await.context("Could not create temporary file")?;
            PartialFile {
                identity,
                path,
                source: probe.source,
                etag: probe.etag,
                plan,
                saved: BTreeMap::new(),
                complete: false,
                copy_id: None,
                stream_hash: None,
                single_on_restart: false,
            }
        };
        if fresh && let Some(n) = p.plan.map(|plan| plan.total) {
            let part = p.clone();
            tokio::task::spawn_blocking(move || files::preallocate(&part, n)).await??;
        }
        let (tx, rx) = oneshot::channel();
        self.send(Event::Ready(Box::new(p.clone()), name, total, tx));
        if rx.await.is_err() {
            anyhow::bail!("Could not prepare download")
        }
        if let Some(plan) = p.plan {
            drop(permit);
            self.chunks(p, plan).await
        } else if total == Some(0) {
            self.send(Event::StreamHash(
                blake3::hash(&[]).to_hex().to_string(),
                files::finish_empty(&p, 0)?,
            ));
            Ok(0)
        } else {
            // A 200 response to the probe already contains the full file.
            let first = probe.full.map(move |response| (response, permit));
            let (len, digest, permit) = self.request(&p, 0, total, first).await?;
            let id = if len == 0 {
                files::finish_empty(&p, 1)?
            } else {
                p.identity
            };
            self.send(Event::StreamHash(digest, id));
            permit.confirmed();
            Ok(len)
        }
    }

    async fn chunks(&self, mut p: PartialFile, plan: Plan) -> Result<u64> {
        let mut pending = (0..plan.count()).filter(|i| !p.saved.contains_key(i));
        let concurrency = plan.parallelism(plan.count() as usize - p.saved.len());
        let mut requests = FuturesUnordered::new();
        let mut received = Vec::new();
        for i in pending.by_ref().take(concurrency) {
            requests.push(self.part(&p, i));
        }
        while let Some(result) = requests.next().await {
            match result {
                Ok(chunk) => received.push(chunk),
                Err(e) => {
                    // Drain active writes before announcing that the file has stopped.
                    self.stop.send_replace(true);
                    while requests.next().await.is_some() {}
                    return Err(e);
                }
            }
            if let Some(i) = pending.next() {
                requests.push(self.part(&p, i));
            }
        }
        drop(requests);
        p.saved.extend(received);
        self.verify(p, Some(plan.total)).await?;
        Ok(plan.total)
    }

    async fn part(&self, p: &PartialFile, i: u32) -> Result<(u32, String)> {
        let (_, hash, permit) = self
            .request(p, i, p.plan.map(|plan| plan.total), None)
            .await?;
        let (tx, rx) = oneshot::channel();
        self.send(Event::Saved(i, hash.clone(), tx));
        rx.await.context("Could not save chunk")?;
        permit.confirmed();
        Ok((i, hash))
    }

    async fn request(
        &self,
        p: &PartialFile,
        i: u32,
        total: Option<u64>,
        mut first: Option<(Response, Permit)>,
    ) -> Result<(u64, String, Permit)> {
        for attempt in 0..ATTEMPTS {
            let mut written = 0;
            let result = self.receive(p, i, total, first.take(), &mut written).await;
            match result {
                Ok((hash, permit)) => return Ok((written, hash, permit)),
                Err(e) => {
                    // Only range requests can safely repeat after writing bytes.
                    if attempt + 1 == ATTEMPTS
                        || !http::transient(&e)
                        || (p.plan.is_none() && written != 0)
                    {
                        self.send(Event::Progress(i, written));
                        return Err(e);
                    }
                    self.delay(i, attempt).await?;
                }
            }
        }
        unreachable!()
    }

    async fn receive(
        &self,
        p: &PartialFile,
        i: u32,
        total: Option<u64>,
        first: Option<(Response, Permit)>,
        written: &mut u64,
    ) -> Result<(String, Permit)> {
        let range = p
            .plan
            .map(|plan| plan.range(i).context("Invalid chunk"))
            .transpose()?;
        let expected = range.as_ref().map(|r| r.end - r.start).or(total);
        let (response, permit) = match first {
            Some(r) => {
                self.send(Event::Progress(i, 0));
                r
            }
            None => {
                let request = http::Request::File {
                    source: &p.source,
                    range: range.as_ref(),
                    total,
                    etag: p.etag.as_deref(),
                };
                self.get(&p.source, request, Some(i)).await?
            }
        };
        let mut stream = response.bytes_stream();
        let file = tokio::fs::File::from_std(files::writer(p)?);
        let mut file = BufWriter::with_capacity(128 * 1024, file);
        if let Some(r) = &range {
            file.seek(SeekFrom::Start(r.start)).await?;
        }
        let mut hash = blake3::Hasher::new();
        let mut last = Instant::now();
        loop {
            let chunk = self
                .interruptible(async {
                    Ok(stream
                        .next()
                        .await
                        .transpose()
                        .map_err(|e| e.without_url())?)
                })
                .await;
            let chunk = match chunk {
                Ok(Some(c)) => c,
                Ok(None) => break,
                Err(e) => {
                    file.flush().await?;
                    return Err(e);
                }
            };
            let next = written
                .checked_add(chunk.len() as u64)
                .filter(|&n| n <= i64::MAX as u64)
                .context("File too large")?;
            if expected.is_some_and(|n| next > n) {
                file.flush().await?;
                anyhow::bail!("Oversized response")
            }
            file.write_all(&chunk).await?;
            hash.update(&chunk);
            *written = next;
            if last.elapsed() >= Duration::from_millis(100) {
                self.send(Event::Progress(i, next));
                last = Instant::now();
            }
        }
        file.flush().await?;
        if expected.is_some_and(|n| *written != n) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "Incomplete response",
            )
            .into());
        }
        #[cfg(test)]
        crate::db::fault("written");
        file.get_ref().sync_data().await?;
        #[cfg(test)]
        crate::db::fault("synced");
        files::check(p, total.or(Some((*written).max(1))))?;
        Ok((hash.finalize().to_hex().to_string(), permit))
    }
}
