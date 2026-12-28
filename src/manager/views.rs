//! Preserve insertion order while sharing immutable history between progress ticks.
use std::collections::HashMap;
use std::sync::Arc;

use uuid::Uuid;

use crate::Download;
use crate::download::Job;

#[derive(Clone, Debug)]
pub struct Downloads {
    base: Arc<Base>,
    live: Arc<HashMap<usize, Download>>,
}
#[derive(Debug)]
struct Base {
    rows: Vec<Download>,
    index: HashMap<Uuid, usize>,
    queue: Vec<usize>,
    recent: Vec<usize>,
}
impl Downloads {
    pub(super) fn new(jobs: &[Job]) -> Self {
        let rows: Vec<_> = jobs.iter().map(|j| j.view.clone()).collect();
        let index = rows.iter().enumerate().map(|(i, d)| (d.id, i)).collect();
        let (queue, mut recent): (Vec<_>, Vec<_>) =
            (0..rows.len()).partition(|&i| rows[i].status.queued());
        recent.retain(|&i| rows[i].podcast.is_none());
        recent.sort_by_key(|&i| std::cmp::Reverse(rows[i].finished));
        recent.truncate(5);
        Self {
            base: Arc::new(Base {
                rows,
                index,
                queue,
                recent,
            }),
            live: Arc::default(),
        }
    }
    pub(super) fn refresh(
        &mut self,
        jobs: &[Job],
        ids: impl Iterator<Item = Uuid>,
        waits: &HashMap<Uuid, u64>,
    ) {
        self.live = Arc::new(
            ids.map(|id| {
                let i = self.base.index[&id];
                let mut d = jobs[i].view.clone();
                if d.status.busy()
                    && d.status != crate::Status::Pausing
                    && d.active == 0
                    && let Some(&seconds) = waits.get(&id)
                {
                    d.set_status(crate::Status::Waiting);
                    d.retry_after = Some(seconds);
                }
                (i, d)
            })
            .collect(),
        );
    }
    pub fn len(&self) -> usize {
        self.base.rows.len()
    }
    pub fn is_empty(&self) -> bool {
        self.base.rows.is_empty()
    }
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &Download> {
        (0..self.len()).map(|i| &self[i])
    }
    pub fn queued(&self) -> impl Iterator<Item = &Download> {
        self.base.queue.iter().map(|&i| &self[i])
    }
    pub(super) fn recent(&self) -> Vec<&Download> {
        self.base.recent.iter().map(|&i| &self[i]).collect()
    }
    pub(crate) fn position(&self, id: Uuid) -> Option<usize> {
        self.base.index.get(&id).copied()
    }
}
impl std::ops::Index<usize> for Downloads {
    type Output = Download;
    fn index(&self, i: usize) -> &Download {
        self.live.get(&i).unwrap_or_else(|| &self.base.rows[i])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn jobs(count: usize, active: usize) -> Vec<Job> {
        (0..count + active)
            .map(|i| {
                let mut view = Download::new(
                    "https://example.test/download.bin".parse().unwrap(),
                    "downloads".into(),
                );
                if i >= active {
                    view.set_status(crate::Status::Completed);
                }
                Job {
                    view,
                    partial: None,
                }
            })
            .collect()
    }
    #[test]
    fn progress_shares_history_without_changing_old_snapshots() {
        let mut jobs = jobs(100, 1);
        let mut rows = Downloads::new(&jobs);
        let old = rows.clone();
        jobs[0].view.bytes = 100;
        rows.refresh(&jobs, std::iter::once(jobs[0].view.id), &HashMap::new());
        assert_eq!(old[0].bytes, 0);
        assert_eq!(rows[0].bytes, 100);
        assert!(std::ptr::eq(&old[1], &rows[1]));
        assert_eq!(rows.recent().len(), 5);
    }
    #[test]
    #[ignore = "release-mode snapshot microbenchmark"]
    fn measure_snapshots() {
        use std::hint::black_box;
        use std::time::Instant;
        for n in [100, 1000, 10000] {
            for active in [1, 12] {
                let jobs = jobs(n, active);
                let mut rows = Downloads::new(&jobs);
                for old in [true, false] {
                    let mut times = Vec::new();
                    for _ in 0..201 {
                        let start = Instant::now();
                        if old {
                            black_box(
                                jobs.iter()
                                    .map(|j| j.view.clone())
                                    .collect::<Arc<[Download]>>(),
                            );
                        } else {
                            rows.refresh(
                                &jobs,
                                jobs[..active].iter().map(|j| j.view.id),
                                &HashMap::new(),
                            );
                            black_box(rows.clone());
                        }
                        times.push(start.elapsed());
                    }
                    times.sort();
                    println!(
                        "history={n} active={active} baseline={old} p50={:?} p95={:?}",
                        times[100], times[190]
                    );
                }
            }
        }
    }
}
