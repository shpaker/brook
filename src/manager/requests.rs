//! Admission and recovery for HTTP requests. Only the manager mutates the queue.
use std::collections::{
    HashMap,
    VecDeque,
};
use std::time::{
    Duration,
    Instant,
    SystemTime,
};

use serde::{
    Deserialize,
    Serialize,
};
use tokio::sync::{
    mpsc,
    oneshot,
};
use uuid::Uuid;

use super::{
    Event,
    Running,
};
use crate::chunks::LIMIT;

const BACKOFF_SECS: [u64; 5] = [30, 60, 120, 240, 300];

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Cooldown {
    until: SystemTime,
    step: usize,
}

#[derive(Default)]
pub(super) struct Failures {
    count: u8,
    last: HashMap<String, u64>,
}

impl Failures {
    fn record(&mut self, origin: &str, wave: u64) {
        if !self.exhausted() && self.last.insert(origin.to_owned(), wave) != Some(wave) {
            self.count += 1;
        }
    }

    pub(super) fn exhausted(&self) -> bool {
        self.count >= 10
    }
}

#[derive(Clone, Copy, Default)]
enum Outcome {
    #[default]
    Released,
    Limited(Option<Duration>),
    Confirmed,
}

#[derive(Default)]
pub(crate) struct Release {
    owner: Uuid,
    origin: String,
    wave: u64,
    outcome: Outcome,
}

// The grant can also be dropped before the worker receives it, e.g. on pause.
pub(crate) struct Permit {
    id: Uuid,
    tx: mpsc::UnboundedSender<(Uuid, Event)>,
    release: Release,
}

impl Permit {
    pub(crate) fn limited(mut self, delay: Option<Duration>) {
        self.release.outcome = Outcome::Limited(delay);
    }

    pub(crate) fn confirmed(mut self) {
        self.release.outcome = Outcome::Confirmed;
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        let release = std::mem::take(&mut self.release);
        let _ = self.tx.send((self.id, Event::Release(release)));
    }
}

struct Origin {
    active: usize,
    limit: usize,
    wave: u64,
    step: usize,
    until: Option<Instant>,
}

impl Default for Origin {
    fn default() -> Self {
        Self {
            active: 0,
            limit: LIMIT,
            wave: 0,
            step: 0,
            until: None,
        }
    }
}

impl Origin {
    fn available(&self, now: Instant) -> bool {
        self.active < self.limit && self.until.is_none_or(|end| end <= now)
    }

    fn back_off(&mut self, wave: u64, delay: Option<Duration>, now: Instant) -> bool {
        // Requests already in flight count as one refusal. A later Retry-After
        // can extend the pause, but cannot shorten it or double the backoff.
        let fallback = Duration::from_secs(BACKOFF_SECS[self.step]);
        if wave == self.wave {
            self.wave += 1;
            self.step = (self.step + 1).min(BACKOFF_SECS.len() - 1);
        } else if delay.is_none() {
            return false;
        }
        let end = delay
            .and_then(|d| now.checked_add(d))
            .unwrap_or(now + fallback);
        if self.until.is_some_and(|until| end <= until) {
            return false;
        }
        self.limit = 1;
        self.until = Some(end);
        true
    }

    fn confirmed(&mut self, wave: u64) {
        if self.wave == wave {
            self.limit = (self.limit + 1).min(LIMIT);
            self.step = 0;
        }
    }
}

struct Pending {
    id: Uuid,
    origin: String,
    reply: oneshot::Sender<Permit>,
}

#[derive(Default)]
pub(super) struct Queue {
    active: usize,
    origins: HashMap<String, Origin>,
    pending: VecDeque<Pending>,
    held: HashMap<Uuid, usize>,
}

impl Queue {
    pub(super) fn restore(saved: &HashMap<String, Cooldown>) -> Self {
        let mut queue = Self::default();
        let now = Instant::now();
        let wall = SystemTime::now();
        for (origin, cooldown) in saved {
            if let Ok(delay) = cooldown.until.duration_since(wall)
                && let Some(until) = now.checked_add(delay)
            {
                queue.origins.insert(
                    origin.clone(),
                    Origin {
                        until: Some(until),
                        limit: 1,
                        step: cooldown.step.min(BACKOFF_SECS.len() - 1),
                        ..Origin::default()
                    },
                );
            }
        }
        queue
    }

    pub(super) fn push(&mut self, id: Uuid, origin: String, reply: oneshot::Sender<Permit>) {
        self.pending.push_back(Pending { id, origin, reply });
    }

    pub(super) fn dispatch(
        &mut self,
        running: &HashMap<Uuid, Running>,
        tx: &mpsc::UnboundedSender<(Uuid, Event)>,
    ) {
        let now = Instant::now();
        if self.pending.is_empty() || self.active == LIMIT {
            return;
        }
        self.pending.retain(|p| {
            !p.reply.is_closed() && running.get(&p.id).is_some_and(|r| !*r.stop.borrow())
        });
        while self.active < LIMIT {
            // Reserve one global slot for a different file, even if a large
            // transfer is already stalled. Prefer the least served file, FIFO on ties.
            let next = self
                .pending
                .iter()
                .enumerate()
                .filter_map(|(i, p)| {
                    let held = self.held.get(&p.id).copied().unwrap_or_default();
                    if held >= LIMIT - 1
                        || self
                            .origins
                            .get(&p.origin)
                            .is_some_and(|o| !o.available(now))
                    {
                        return None;
                    }
                    Some((held, i))
                })
                .min();
            let Some((_, i)) = next else { break };
            let request = self.pending.remove(i).unwrap();
            let id = request.id;
            *self.held.entry(id).or_default() += 1;
            let host = self.origins.entry(request.origin.clone()).or_default();
            host.active += 1;
            self.active += 1;
            let release = Release {
                owner: id,
                origin: request.origin,
                wave: host.wave,
                outcome: Outcome::Released,
            };
            let _ = request.reply.send(Permit {
                id,
                tx: tx.clone(),
                release,
            });
        }
    }

    pub(super) fn release(
        &mut self,
        release: Release,
        run: Option<&mut Running>,
        saved: &mut HashMap<String, Cooldown>,
    ) -> bool {
        let Release {
            owner,
            origin,
            wave,
            outcome,
        } = release;
        let held = self.held.get_mut(&owner).expect("outstanding permit");
        *held -= 1;
        if *held == 0 {
            self.held.remove(&owner);
        }
        self.active -= 1;
        let host = self.origins.get_mut(&origin).unwrap();
        host.active -= 1;
        match outcome {
            Outcome::Limited(delay) => {
                if let Some(run) = run {
                    run.failures.record(&origin, wave);
                    if run.failures.exhausted() {
                        run.stop.send_replace(true);
                    }
                }
                let now = Instant::now();
                if host.back_off(wave, delay, now) {
                    let duration = host.until.unwrap().saturating_duration_since(now);
                    // Retry-After: 0 still limits concurrency, but there is no
                    // future deadline to persist or expire on the next tick.
                    if duration.is_zero() {
                        return saved.remove(&origin).is_some();
                    }
                    if let Some(until) = SystemTime::now().checked_add(duration) {
                        saved.insert(
                            origin,
                            Cooldown {
                                until,
                                step: host.step,
                            },
                        );
                        return true;
                    }
                }
            }
            Outcome::Confirmed => {
                host.confirmed(wave);
                if let Some(run) = run
                    && !run.failures.exhausted()
                {
                    run.failures.count = 0;
                }
            }
            Outcome::Released => {}
        }
        false
    }

    pub(super) fn waits(&self) -> HashMap<Uuid, u64> {
        let now = Instant::now();
        let mut waits = HashMap::new();
        for p in &self.pending {
            if !p.reply.is_closed()
                && let Some(until) = self.origins.get(&p.origin).and_then(|host| host.until)
                && let Some(d) = until.checked_duration_since(now)
            {
                let seconds = d.as_secs() + u64::from(d.subsec_nanos() > 0);
                let wait = waits.entry(p.id).or_insert(0);
                *wait = seconds.max(*wait);
            }
        }
        waits
    }

    pub(super) fn expire(&mut self, saved: &mut HashMap<String, Cooldown>) -> bool {
        let now = Instant::now();
        let before = saved.len();
        self.origins.retain(|_, host| {
            if host.until.is_some_and(|end| end <= now) {
                host.until = None;
            }
            host.active > 0 || host.until.is_some() || host.limit < LIMIT
        });
        saved.retain(|origin, _| self.origins.get(origin).is_some_and(|h| h.until.is_some()));
        saved.len() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_pause_per_wave_then_a_gradual_recovery() {
        let mut host = Origin::default();
        let mut now = Instant::now();
        for (wave, seconds) in [30, 60, 120, 240, 300, 300].into_iter().enumerate() {
            let wave = wave as u64;
            assert!(host.back_off(wave, None, now));
            assert!(!host.back_off(wave, None, now));
            let end = now + Duration::from_secs(seconds);
            assert_eq!(host.until, Some(end));
            host.confirmed(wave); // a late success from before the pause
            assert_eq!(host.limit, 1);
            assert!(!host.available(end - Duration::from_millis(1)));
            assert!(host.available(end));
            now = end;
        }
        let wave = host.wave;
        for i in 1..=LIMIT {
            host.active = i;
            assert!(!host.available(now));
            host.active -= 1;
            assert!(host.available(now));
            host.confirmed(wave);
            assert_eq!(host.limit, (i + 1).min(LIMIT));
        }
        assert!(host.back_off(wave, None, now));
        assert_eq!(host.until, Some(now + Duration::from_secs(30)));
    }

    #[test]
    fn simultaneous_refusals_keep_the_latest_deadline_and_count_once_per_file() {
        let mut host = Origin::default();
        let mut a = Failures::default();
        let mut b = Failures::default();
        let now = Instant::now();
        for seconds in [15, 3600, 60] {
            host.back_off(0, Some(Duration::from_secs(seconds)), now);
            a.record("https://example.test", 0);
        }
        assert_eq!(host.until, Some(now + Duration::from_secs(3600)));
        assert_eq!(a.count, 1);
        assert_eq!(b.count, 0);
        b.record("https://example.test", 0);
        for wave in 1..10 {
            a.record("https://example.test", wave);
        }
        assert!(a.exhausted());
        assert_eq!(b.count, 1);
    }
}

#[cfg(test)]
mod fairness {
    use super::*;
    #[test]
    fn late_small_download_can_start_while_ranges_are_stalled() {
        let mut queue = Queue::default();
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut running = HashMap::new();
        let mut held = Vec::new();
        for count in [LIMIT, 1] {
            let id = Uuid::new_v4();
            let now = Instant::now();
            running.insert(
                id,
                Running {
                    failures: Failures::default(),
                    stop: tokio::sync::watch::channel(false).0,
                    cancel: false,
                    restart: false,
                    live: HashMap::new(),
                    last: now,
                    sample: now,
                    previous: 0,
                    failed: None,
                    reserved: None,
                },
            );
            for _ in 0..count {
                let (reply, rx) = oneshot::channel();
                held.push(rx);
                queue.push(id, "https://example.test".into(), reply);
            }
            queue.dispatch(&running, &tx);
        }
        let small = held
            .last_mut()
            .unwrap()
            .try_recv()
            .expect("small request was blocked");
        assert_eq!(queue.active, LIMIT);
        assert!(held[LIMIT - 1].try_recv().is_err());
        drop(small);
    }
}
