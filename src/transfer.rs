use std::collections::BTreeMap;
use std::io::SeekFrom;
use std::ops::Range;
use std::sync::Arc;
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
    Semaphore,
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

pub(crate) enum Event {
    Ready(Box<PartialFile>, String, Option<u64>, oneshot::Sender<()>),
    Progress(u32, u64),
    Waiting(u32),
    Saved(u32, String, oneshot::Sender<()>),
    End(Result<u64>),
}

#[derive(Clone)]
pub(crate) struct Transfer {
    pub client: Client,
    pub slots: Arc<Semaphore>,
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
    async fn download(&self, job: Job, policy: Policy, restart: bool) -> Result<u64> {
        let d = job.view;
        let old = job.partial.filter(|_| !restart);
        if let Some(p) = old.as_ref() {
            let check = p.clone();
            let stop = self.stop.subscribe();
            tokio::task::spawn_blocking(move || files::verify(&check, d.total, &stop))
                .await?
                .map_err(|e| e.context(files::InvalidPartial))?;
            if p.complete
                || p.plan
                    .is_some_and(|plan| plan.count() as usize == p.saved.len())
            {
                return Ok(d.total.unwrap_or(d.bytes));
            }
            if p.plan.is_none() {
                return Err(Changed.into());
            }
        }

        let mut tries = 0;
        let (mut probe, permit) = loop {
            let permit = self
                .interruptible(async { Ok(self.slots.acquire().await?) })
                .await?;
            match self
                .interruptible(http::inspect(&self.client, &d.url))
                .await
            {
                Ok(probe) => break (probe, permit),
                Err(e) if http::transient(&e) && tries + 1 < ATTEMPTS => {
                    drop(permit);
                    self.delay(0, tries).await?;
                    tries += 1;
                }
                Err(e) => return Err(e),
            }
        };
        let total = probe.total;
        let name = if old.is_some() { d.name } else { probe.name };
        let fresh = old.is_none();
        let p = if let Some(part) = old {
            if part.source != probe.source
                || part.etag.is_none()
                || part.etag != probe.etag
                || total != d.total
            {
                return Err(Changed.into());
            }
            part
        } else {
            let plan = total
                .filter(|_| probe.etag.is_some())
                .map(|n| Plan::new(n, policy))
                .transpose()?
                .filter(|p| p.count() > 1);
            let folder = d.folder;
            let id = self.id;
            let (path, identity) =
                tokio::task::spawn_blocking(move || files::create(&folder, id, total)).await??;
            PartialFile {
                identity,
                path,
                source: probe.source,
                etag: probe.etag,
                plan,
                saved: BTreeMap::new(),
                complete: false,
            }
        };
        let (tx, rx) = oneshot::channel();
        self.send(Event::Ready(Box::new(p.clone()), name, total, tx));
        if rx.await.is_err() {
            if fresh {
                let _ = files::discard(&p);
            }
            anyhow::bail!("Could not prepare download")
        }
        let Some(plan) = p.plan else {
            if total == Some(0) {
                return Ok(0);
            }
            let mut first = probe.full.take();
            let mut permit = Some(permit);
            for attempt in 0..ATTEMPTS {
                let slot = match permit.take() {
                    Some(p) => p,
                    None => {
                        self.interruptible(async { Ok(self.slots.acquire().await?) })
                            .await?
                    }
                };
                self.send(Event::Progress(0, 0));
                let mut written = 0;
                let result = self
                    .receive(&p, 0, None, total, first.take(), &mut written)
                    .await;
                drop(slot);
                match result {
                    Ok(_) => return Ok(written),
                    Err(e) if written == 0 && http::transient(&e) && attempt + 1 < ATTEMPTS => {
                        self.delay(0, attempt).await?
                    }
                    Err(e) => {
                        self.send(Event::Progress(0, written));
                        return Err(e);
                    }
                }
            }
            unreachable!()
        };
        drop(permit);
        let mut pending = (0..plan.count()).filter(|i| !p.saved.contains_key(i));
        let concurrency = plan.parallelism(plan.count() as usize - p.saved.len());
        if concurrency == 0 {
            return Ok(plan.total);
        }
        let mut requests = FuturesUnordered::new();
        for i in pending.by_ref().take(concurrency) {
            requests.push(self.part(&p, plan, i));
        }
        while let Some(result) = requests.next().await {
            if let Err(e) = result {
                // Dropping another worker mid-write can leave blocking file operations running.
                self.stop.send_replace(true);
                while requests.next().await.is_some() {}
                return Err(e);
            }
            if let Some(i) = pending.next() {
                requests.push(self.part(&p, plan, i));
            }
        }
        Ok(plan.total)
    }
    async fn part(&self, p: &PartialFile, plan: Plan, i: u32) -> Result<()> {
        let range = plan.range(i).context("Invalid chunk")?;
        for attempt in 0..ATTEMPTS {
            let slot = self
                .interruptible(async { Ok(self.slots.acquire().await?) })
                .await?;
            self.send(Event::Progress(i, 0));
            let mut written = 0;
            let result = self
                .receive(
                    p,
                    i,
                    Some(range.clone()),
                    Some(plan.total),
                    None,
                    &mut written,
                )
                .await;
            drop(slot);
            match result {
                Ok(hash) => {
                    let (tx, rx) = oneshot::channel();
                    self.send(Event::Saved(i, hash, tx));
                    rx.await.context("Could not save chunk")?;
                    return Ok(());
                }
                Err(e) if http::transient(&e) && attempt + 1 < ATTEMPTS => {
                    self.delay(i, attempt).await?
                }
                Err(e) => return Err(e),
            }
        }
        unreachable!()
    }

    async fn receive(
        &self,
        p: &PartialFile,
        i: u32,
        range: Option<Range<u64>>,
        total: Option<u64>,
        first: Option<Response>,
        written: &mut u64,
    ) -> Result<String> {
        let expected = range.as_ref().map(|r| r.end - r.start).or(total);
        let response = match first {
            Some(r) => r,
            None => {
                self.interruptible(http::fetch(
                    &self.client,
                    &p.source,
                    range.clone(),
                    total,
                    p.etag.as_deref(),
                ))
                .await?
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
                    self.send(Event::Progress(i, *written));
                    return Err(e);
                }
            };
            let next = written
                .checked_add(chunk.len() as u64)
                .context("File too large")?;
            if expected.is_some_and(|n| next > n) {
                file.flush().await?;
                self.send(Event::Progress(i, *written));
                anyhow::bail!("Oversized response")
            }
            file.write_all(&chunk).await?;
            if range.is_some() {
                hash.update(&chunk);
            }
            *written = next;
            if last.elapsed() >= Duration::from_millis(100) {
                self.send(Event::Progress(i, next));
                last = Instant::now();
            }
        }
        file.flush().await?;
        if expected.is_some_and(|n| *written != n) {
            self.send(Event::Progress(i, *written));
            anyhow::bail!("Incomplete response")
        }
        file.get_ref().sync_data().await?;
        files::check(p, total.or(Some(*written)))?;
        Ok(hash.finalize().to_hex().to_string())
    }
}
