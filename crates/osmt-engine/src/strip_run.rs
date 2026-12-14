// SPDX-License-Identifier: GPL-3.0-or-later

//! Running channel strips next to each other (FR-48, NFR-15): their meters
//! and the worker threads. For the stereo mix's thread and the bounce
//! thread only, never an audio callback.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use crossbeam_channel::{unbounded, Receiver, Sender};
use osmt_core::StripKind;

use crate::strip::StripProcessor;

/// What a strip did since the last reading: the most gain reduction of
/// each part (dB, positive) and the highest peaks (linear).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct StripReading {
    /// Gate or expander.
    pub gate_db: f32,
    /// The two de-esser bands (S-Channel).
    pub de_ess_db: [f32; 2],
    /// Compressor.
    pub comp_db: f32,
    /// Output limiter (S-Channel).
    pub limiter_db: f32,
    /// Peak at the strip's input (S-Channel: after its input gain).
    pub input: f32,
    /// Peak at the strip's output.
    pub output: f32,
}

/// A running strip's meters, written by the mix thread through atomics.
#[derive(Debug, Default)]
pub struct StripMeters {
    cells: [AtomicU32; 7],
}

impl StripMeters {
    pub(crate) fn record(&self, r: &StripReading) {
        let values = [
            r.gate_db,
            r.de_ess_db[0],
            r.de_ess_db[1],
            r.comp_db,
            r.limiter_db,
            r.input,
            r.output,
        ];
        for (c, v) in self.cells.iter().zip(values) {
            // Non-negative floats order like their bits; NaN is never > 0.
            if v > 0.0 {
                c.fetch_max(v.to_bits(), Ordering::Relaxed);
            }
        }
    }

    /// Takes the highest readings since the last call. Use from one reader
    /// only.
    pub fn take(&self) -> StripReading {
        let v = |i: usize| f32::from_bits(self.cells[i].swap(0, Ordering::Relaxed));
        StripReading {
            gate_db: v(0),
            de_ess_db: [v(1), v(2)],
            comp_db: v(3),
            limiter_db: v(4),
            input: v(5),
            output: v(6),
        }
    }
}

/// One strip at work on one slot of the raw samples.
pub(crate) struct Work {
    pub(crate) strip: StripProcessor,
    pub(crate) slot: usize,
    pub(crate) meters: Arc<StripMeters>,
    /// The last batch, processed.
    pub(crate) out: Vec<f32>,
}

impl Work {
    /// Processes `frames` frames of its slot of `raw` (`stride` slots).
    fn run(&mut self, raw: &[f32], stride: usize, frames: usize) {
        self.out.clear();
        let samples = raw.iter().skip(self.slot).step_by(stride).take(frames);
        self.out.extend(samples.map(|&x| self.strip.process(x)));
        self.meters.record(&self.strip.take_reading());
    }

    /// Rough cost per sample (ns), to share the work out.
    fn cost(&self) -> u64 {
        match self.strip.kind() {
            StripKind::Light => 100,
            StripKind::SChannel => 500,
        }
    }
}

/// Work worth a thread of its own (ns): well above the cost of waking one.
const SHARE_NS: u64 = 150_000;

/// Threads the strips of one mix may use, the mix thread included: half
/// the computer's, so the disk writer and the app keep theirs.
pub(crate) fn strip_threads() -> usize {
    let all = std::thread::available_parallelism().map_or(2, std::num::NonZeroUsize::get);
    (all / 2).clamp(1, 8)
}

/// Strips handed to a worker, with the samples they read.
struct Job {
    raw: Arc<Vec<f32>>,
    stride: usize,
    frames: usize,
    works: Vec<(usize, Work)>,
}

impl Job {
    fn run(&mut self) {
        for (_, w) in &mut self.works {
            w.run(&self.raw, self.stride, self.frames);
        }
    }
}

struct Workers {
    jobs: Sender<Job>,
    done: Receiver<Vec<(usize, Work)>>,
    threads: Vec<JoinHandle<()>>,
}

/// The worker threads of one mix, started when the work first needs them.
pub(crate) struct StripPool {
    max: usize,
    workers: Option<Workers>,
}

impl StripPool {
    /// A pool using at most `threads` threads, the caller's included.
    pub(crate) fn new(threads: usize) -> Self {
        StripPool {
            max: threads.max(1),
            workers: None,
        }
    }

    /// Runs every strip of `works` on `frames` frames of `raw`, on this
    /// thread and as many workers as the work is worth. The result does not
    /// depend on how it is shared out. Every entry comes back.
    pub(crate) fn run(
        &mut self,
        raw: &Arc<Vec<f32>>,
        stride: usize,
        frames: usize,
        works: &mut [Option<Work>],
    ) {
        let total: u64 = works
            .iter()
            .flatten()
            .map(|w| w.cost() * frames as u64)
            .sum();
        let parts = usize::try_from(total.div_ceil(SHARE_NS))
            .unwrap_or(usize::MAX)
            .min(self.max)
            .min(works.len());
        if parts > 1 {
            self.start();
        }
        let workers = match &self.workers {
            Some(w) if parts > 1 && !w.threads.is_empty() => w,
            _ => {
                for w in works.iter_mut().flatten() {
                    w.run(raw, stride, frames);
                }
                return;
            }
        };
        let mut shares: Vec<(u64, Vec<(usize, Work)>)> = (0..parts).map(|_| (0, vec![])).collect();
        for (i, w) in works.iter_mut().enumerate() {
            let Some(w) = w.take() else { continue };
            // `parts` ≥ 2, so there always is a smallest one.
            if let Some(s) = shares.iter_mut().min_by_key(|s| s.0) {
                s.0 += w.cost();
                s.1.push((i, w));
            }
        }
        let mut jobs = shares.into_iter().map(|(_, works)| Job {
            raw: raw.clone(),
            stride,
            frames,
            works,
        });
        let mine = jobs.next();
        let mut sent = 0;
        let mut back = |list: Vec<(usize, Work)>| {
            for (i, w) in list {
                works[i] = Some(w);
            }
        };
        for job in jobs {
            match workers.jobs.send(job) {
                Ok(()) => sent += 1,
                // No worker left: do it here.
                Err(e) => {
                    let mut job = e.0;
                    job.run();
                    back(job.works);
                }
            }
        }
        if let Some(mut job) = mine {
            job.run();
            back(job.works);
        }
        for _ in 0..sent {
            if let Ok(list) = workers.done.recv() {
                back(list);
            }
        }
    }

    fn start(&mut self) {
        if self.workers.is_some() {
            return;
        }
        let (jobs, rx) = unbounded::<Job>();
        let (tx, done) = unbounded();
        let threads = (1..self.max)
            .filter_map(|i| {
                let (rx, tx) = (rx.clone(), tx.clone());
                std::thread::Builder::new()
                    .name(format!("osmt-strips-{i}"))
                    .spawn(move || work(&rx, &tx))
                    .map_err(|e| tracing::warn!("strip worker thread: {e}"))
                    .ok()
            })
            .collect();
        self.workers = Some(Workers {
            jobs,
            done,
            threads,
        });
    }
}

/// A worker: every job taken is handed back, whatever happens in it, since
/// the mix thread waits for it.
fn work(rx: &Receiver<Job>, tx: &Sender<Vec<(usize, Work)>>) {
    while let Ok(mut job) = rx.recv() {
        if catch_unwind(AssertUnwindSafe(|| job.run())).is_err() {
            tracing::error!("a channel strip failed; its tracks are silent for one block");
            for (_, w) in &mut job.works {
                w.strip.reset();
                w.out.clear();
                w.out.resize(job.frames, 0.0);
            }
        }
        let Job { raw, works, .. } = job;
        // Given up first, so the mix thread can use the buffer again.
        drop(raw);
        if tx.send(works).is_err() {
            return;
        }
    }
}

impl Drop for StripPool {
    fn drop(&mut self) {
        if let Some(Workers { jobs, threads, .. }) = self.workers.take() {
            drop(jobs);
            for t in threads {
                let _ = t.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use osmt_core::strip_presets::factory_presets;

    #[test]
    fn workers_change_nothing_and_every_strip_comes_back() {
        const SLOTS: usize = 11;
        let raw: Arc<Vec<f32>> = Arc::new(
            (0..SLOTS * 4096)
                .map(|n| ((n * 7919) % 10_007) as f32 / 20_000.0 - 0.25)
                .collect(),
        );
        let presets = factory_presets(StripKind::SChannel);
        let works = || -> Vec<Option<Work>> {
            (0..SLOTS)
                .map(|slot| {
                    Some(Work {
                        strip: StripProcessor::new(&presets[slot].strip, 48_000),
                        slot,
                        meters: Arc::default(),
                        out: vec![],
                    })
                })
                .collect()
        };
        let (mut a, mut b) = (works(), works());
        let (mut alone, mut pool) = (StripPool::new(1), StripPool::new(4));
        for _ in 0..5 {
            alone.run(&raw, SLOTS, 4096, &mut a);
            pool.run(&raw, SLOTS, 4096, &mut b);
            for (a, b) in a.iter().zip(&b) {
                let (a, b) = (a.as_ref().unwrap(), b.as_ref().unwrap());
                assert_eq!(a.slot, b.slot);
                assert_eq!(a.out.len(), 4096);
                assert!(a.out == b.out);
                assert_eq!(a.meters.take(), b.meters.take());
            }
            assert_eq!(Arc::strong_count(&raw), 1, "nobody keeps the samples");
        }
        assert!(alone.workers.is_none());
        assert_eq!(pool.workers.as_ref().unwrap().threads.len(), 3);
        // Little work stays on this thread.
        let mut small = StripPool::new(4);
        small.run(&raw, SLOTS, 16, &mut a);
        assert!(small.workers.is_none());
    }

    #[test]
    fn meters_keep_the_highest_until_taken() {
        let m = StripMeters::default();
        let r = |comp_db, output| StripReading {
            comp_db,
            output,
            ..StripReading::default()
        };
        m.record(&r(3.0, 0.2));
        m.record(&r(1.0, 0.5));
        m.record(&r(f32::NAN, 0.1));
        assert_eq!(m.take(), r(3.0, 0.5));
        assert_eq!(m.take(), StripReading::default());
    }
}
