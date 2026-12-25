use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{
    Context,
    Result,
    ensure,
};
use tokio::sync::{
    Semaphore,
    oneshot,
};

use super::{
    Event,
    Job,
    PartialFile,
    Transfer,
    files,
};

impl Transfer {
    async fn reserve_media(&self, source: String) -> Result<PartialFile> {
        let (tx, rx) = oneshot::channel();
        self.send(Event::Create(false, tx));
        let (path, identity) = rx.await.context("Could not create temporary file")?;
        Ok(PartialFile {
            path,
            identity,
            source,
            etag: None,
            plan: None,
            saved: Default::default(),
            complete: false,
            copy_id: None,
            stream_hash: None,
            single_on_restart: false,
        })
    }

    async fn media_ready(&self, part: PartialFile, name: String, total: Option<u64>) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.send(Event::Ready(Box::new(part), name, total, tx));
        rx.await.context("Could not prepare media download")
    }

    pub(crate) async fn run_media(
        self,
        job: Job,
        restart: bool,
        root: PathBuf,
        slot: Arc<Semaphore>,
    ) {
        let permit = self
            .interruptible(async { Ok(slot.acquire().await?) })
            .await;
        let result = match permit {
            Ok(_permit) => self.download_media(job, restart, root).await,
            Err(error) => Err(error),
        };
        self.send(Event::End(result));
    }

    async fn download_media(&self, job: Job, restart: bool, root: PathBuf) -> Result<u64> {
        let d = job.view;
        let selection = d.media.context("Missing media selection")?;
        let mut part = if let Some(old) = job.partial.filter(|_| !restart) {
            if old.complete {
                self.verify(old, Some(d.bytes)).await?;
                return d.total.context("Missing media size");
            }
            old
        } else {
            self.reserve_media(d.url.clone()).await?
        };
        let bytes = if restart { 0 } else { d.bytes };
        self.media_ready(part.clone(), d.name.clone(), None).await?;
        let worker = self.clone();
        let stop = self.stop.subscribe();
        let (part, bytes, result) = tokio::task::spawn_blocking(move || -> Result<_> {
            let mut output = files::media_writer(&part, bytes)?;
            let mut digest = if bytes > 0 {
                files::verify_prefix(
                    &mut output,
                    part.stream_hash.as_deref().context(files::InvalidPartial)?,
                    &stop,
                )
                .map_err(|error| {
                    if *stop.borrow() {
                        error
                    } else {
                        error.context(files::InvalidPartial)
                    }
                })?
            } else {
                blake3::Hasher::new()
            };
            let mut last = None;
            let result = crate::media::fetch(
                &root,
                &part.source,
                &selection,
                &part.path,
                &mut output,
                &mut part.etag,
                &stop,
                |written| {
                    digest.update(written);
                    if last.is_none_or(|t: std::time::Instant| {
                        t.elapsed() >= std::time::Duration::from_millis(100)
                    }) {
                        worker.send(Event::Progress(0, digest.count()));
                        last = Some(std::time::Instant::now());
                    }
                },
            );
            let bytes = files::seal_media(&mut part, &mut output).context(files::InvalidPartial)?;
            ensure!(
                part.stream_hash.as_deref() == Some(digest.finalize().to_hex().as_str()),
                files::InvalidPartial
            );
            Ok((part, bytes, result))
        })
        .await??;
        let (ack, done) = oneshot::channel();
        self.send(Event::MediaSaved {
            bytes,
            digest: part.stream_hash.clone().context("Missing media digest")?,
            identity: part.identity,
            validator: part.etag.clone(),
            ack,
        });
        done.await.context("Could not save media progress")?;
        let Some(assembly) = result? else {
            ensure!(bytes > 0, "Empty media output");
            return Ok(bytes);
        };
        // Keep the raw input until the complete, verified replacement is committed.
        let mut next = self.reserve_media(d.url).await?;
        let stop = self.stop.subscribe();
        let (next, total) = tokio::task::spawn_blocking(move || -> Result<_> {
            files::check(&part, Some(bytes))?;
            let mut output = files::media_writer(&next, 0)?;
            assembly.write(&part.path, output.try_clone()?, &stop)?;
            let total = files::seal_media(&mut next, &mut output)?;
            ensure!(total > 0, "Empty media output");
            next.complete = true;
            Ok((next, total))
        })
        .await??;
        self.media_ready(next, d.name, Some(total)).await?;
        Ok(total)
    }
}
