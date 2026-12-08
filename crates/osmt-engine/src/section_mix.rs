// SPDX-License-Identifier: GPL-3.0-or-later

//! Section mixes in playback (FR-40).
//!
//! A non-real-time thread turns the markers' snapshots into a [`Schedule`]:
//! the stereo-mix gains of every playback route, per section, from each
//! section's start sample. The playback callback reads the gains at its
//! timeline position, so the mix switches at a marker's exact sample, with
//! a linear ramp of [`RAMP_SECONDS`] from there, through seeks, loops and
//! splices alike (the gains depend only on the position).
//!
//! Schedules reach the callback through a ring, and the callback hands the
//! one it replaces back through another, so it never frees memory
//! (NFR-01).

use rtrb::{Consumer, Producer, RingBuffer};

/// Length of the ramp at a section start (FR-40: about 10 ms).
pub const RAMP_SECONDS: f64 = 0.01;
/// Schedules waiting for the callback.
const QUEUE: usize = 4;

/// `(slot, left, right)` gains of one section.
pub(crate) type SlotGains = Vec<(usize, f32, f32)>;

/// Gains per section, per slot. Empty: no schedule (the gains come from
/// the atomics).
#[derive(Debug, Default)]
pub(crate) struct Schedule {
    /// Section starts, ascending; the first is 0 (the base mix).
    starts: Box<[u64]>,
    /// `starts.len()` × `slots` (left, right) gains.
    gains: Box<[(f32, f32)]>,
    slots: usize,
    ramp: u64,
}

impl Schedule {
    /// A schedule from per-section `(slot, left, right)` lists, the first
    /// for position 0. A section starting at 0 replaces the base mix; of
    /// sections at one position the last one counts. Slots not listed in a
    /// section keep the base mix's gains.
    pub(crate) fn build(
        base: &[(usize, f32, f32)],
        sections: &[(u64, SlotGains)],
        slots: usize,
        ramp: u64,
    ) -> Box<Self> {
        let slots = slots.max(1);
        let mut base_gains = vec![(0.0f32, 0.0f32); slots];
        for &(s, l, r) in base {
            if let Some(g) = base_gains.get_mut(s) {
                *g = (l, r);
            }
        }
        let mut sorted: Vec<&(u64, SlotGains)> = sections.iter().collect();
        sorted.sort_by_key(|(p, _)| *p);
        let mut starts = vec![0u64];
        let mut gains = base_gains.clone();
        for (pos, list) in sorted {
            if starts.last() != Some(pos) {
                starts.push(*pos);
                gains.extend_from_slice(&base_gains);
            }
            let row = (starts.len() - 1) * slots;
            gains[row..row + slots].copy_from_slice(&base_gains);
            for &(s, l, r) in list {
                if s < slots {
                    gains[row + s] = (l, r);
                }
            }
        }
        Box::new(Schedule {
            starts: starts.into_boxed_slice(),
            gains: gains.into_boxed_slice(),
            slots,
            ramp: ramp.max(1),
        })
    }

    /// Whether there is a schedule.
    #[inline]
    pub(crate) fn is_active(&self) -> bool {
        !self.starts.is_empty()
    }

    /// Index of the section at `pos`.
    #[inline]
    fn section(&self, pos: u64) -> usize {
        self.starts.partition_point(|&s| s <= pos).saturating_sub(1)
    }

    /// Frames from `pos` on which the gains stay on one straight line
    /// (at least 1).
    #[inline]
    pub(crate) fn piece(&self, pos: u64) -> u64 {
        let s = self.section(pos);
        let next = self.starts.get(s + 1).copied().unwrap_or(u64::MAX);
        let start = self.starts.get(s).copied().unwrap_or(0);
        let end = if s > 0 && pos < start.saturating_add(self.ramp) {
            next.min(start + self.ramp)
        } else {
            next
        };
        end.saturating_sub(pos).max(1)
    }

    /// The gains of `slot` at `pos` and their change per frame:
    /// `(left, right, d_left, d_right)`.
    #[inline]
    pub(crate) fn at(&self, slot: usize, pos: u64) -> (f32, f32, f32, f32) {
        let s = self.section(pos);
        let Some(&(l, r)) = self.gains.get(s * self.slots + slot) else {
            return (0.0, 0.0, 0.0, 0.0);
        };
        let start = self.starts.get(s).copied().unwrap_or(0);
        if s == 0 || pos >= start.saturating_add(self.ramp) {
            return (l, r, 0.0, 0.0);
        }
        let (l0, r0) = self.gains[(s - 1) * self.slots + slot];
        let k = self.ramp as f32;
        let (dl, dr) = ((l - l0) / k, (r - r0) / k);
        let x = (pos - start + 1) as f32;
        (l0 + dl * x, r0 + dr * x, dl, dr)
    }
}

/// The callback's end of the schedule link.
pub(crate) struct ScheduleRx {
    rx: Consumer<Box<Schedule>>,
    ret: Producer<Box<Schedule>>,
    cur: Box<Schedule>,
}

impl ScheduleRx {
    /// Takes the newest schedule waiting, handing back the ones it
    /// replaces; true if it changed. Real-time safe: never frees memory.
    #[inline]
    pub(crate) fn update(&mut self) -> bool {
        let mut changed = false;
        while self.ret.slots() > 0 {
            match self.rx.pop() {
                Ok(new) => {
                    let old = std::mem::replace(&mut self.cur, new);
                    let _ = self.ret.push(old);
                    changed = true;
                }
                Err(_) => break,
            }
        }
        changed
    }

    /// The schedule in use.
    #[inline]
    pub(crate) fn current(&self) -> &Schedule {
        &self.cur
    }
}

/// The control side's end of the schedule link.
pub(crate) struct ScheduleTx {
    tx: Producer<Box<Schedule>>,
    ret: Consumer<Box<Schedule>>,
    pending: Option<Box<Schedule>>,
}

impl ScheduleTx {
    /// Sends `s` (replacing one still waiting here).
    pub(crate) fn send(&mut self, s: Box<Schedule>) {
        self.pending = Some(s);
        self.flush();
    }

    /// Frees the schedules the callback handed back and sends one that was
    /// waiting for room.
    pub(crate) fn flush(&mut self) {
        while self.ret.pop().is_ok() {}
        if let Some(p) = self.pending.take() {
            if let Err(rtrb::PushError::Full(p)) = self.tx.push(p) {
                self.pending = Some(p);
            }
        }
    }
}

/// A schedule link, starting with no schedule.
pub(crate) fn link() -> (ScheduleTx, ScheduleRx) {
    let (tx, rx) = RingBuffer::new(QUEUE);
    let (ret_tx, ret_rx) = RingBuffer::new(2 * QUEUE);
    (
        ScheduleTx {
            tx,
            ret: ret_rx,
            pending: None,
        },
        ScheduleRx {
            rx,
            ret: ret_tx,
            cur: Box::default(),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gains_switch_at_the_start_with_a_ramp() {
        let s = Schedule::build(
            &[(0, 1.0, 0.5)],
            &[(100, vec![(0, 0.0, 1.0)]), (200, vec![])],
            2,
            10,
        );
        assert!(s.is_active());
        assert_eq!(s.at(0, 99), (1.0, 0.5, 0.0, 0.0));
        assert_eq!(s.piece(50), 50, "up to the section start");
        let (l, r, dl, dr) = s.at(0, 100);
        assert!((l - 0.9).abs() < 1e-6 && (r - 0.55).abs() < 1e-6);
        assert!((dl + 0.1).abs() < 1e-6 && (dr - 0.05).abs() < 1e-6);
        assert_eq!(s.piece(100), 10, "the ramp");
        assert_eq!(s.piece(105), 5);
        let (l, r, ..) = s.at(0, 109);
        assert!(l.abs() < 1e-6 && (r - 1.0).abs() < 1e-6, "done at the end");
        assert_eq!(s.at(0, 110), (0.0, 1.0, 0.0, 0.0));
        assert_eq!(s.piece(110), 90);
        // A section without an entry for a slot takes its base gains.
        assert_eq!(s.at(0, 300), (1.0, 0.5, 0.0, 0.0));
        assert_eq!(s.at(1, 300), (0.0, 0.0, 0.0, 0.0));
        assert_eq!(s.piece(300), u64::MAX - 300);
    }

    #[test]
    fn a_section_at_zero_replaces_the_base_and_later_duplicates_win() {
        let s = Schedule::build(
            &[(0, 1.0, 1.0)],
            &[
                (0, vec![(0, 0.25, 0.25)]),
                (50, vec![(0, 0.5, 0.5)]),
                (50, vec![(0, 0.75, 0.75)]),
            ],
            1,
            4,
        );
        assert_eq!(s.at(0, 0), (0.25, 0.25, 0.0, 0.0), "no ramp at 0");
        assert_eq!(s.at(0, 60), (0.75, 0.75, 0.0, 0.0));
        assert!(!Schedule::default().is_active());
    }

    /// The playback callback with one track of 1.0s into a tap, from
    /// timeline position 900.
    fn playback(
        sched: &[(u64, SlotGains)],
    ) -> (
        crate::output::PlaybackProducer,
        crate::output::OutputProcessor,
        crate::stereo::MixBus,
        ScheduleTx,
    ) {
        use crate::output::{playback_ring, OutputProcessor, PlaybackShared, Segment};
        use std::sync::atomic::Ordering;
        let shared = std::sync::Arc::new(PlaybackShared::new(1));
        shared.playing.store(true, Ordering::Relaxed);
        let (mut p, c) = playback_ring(1, 4096);
        let bus = crate::stereo::MixBus::new();
        bus.enable_for_test();
        let mut tap = bus.tap(1, 48_000);
        let mut tx = tap.schedule_link();
        tx.send(Schedule::build(&[(0, 0.5, 0.25)], sched, 1, 10));
        let proc = OutputProcessor::new(shared, c, 1, vec![0], 0, Some(tap), None);
        p.segments
            .push(Segment {
                ring_frame: 0,
                pos: 900,
            })
            .unwrap();
        (p, proc, bus, tx)
    }

    fn push(p: &mut crate::output::PlaybackProducer, frames: usize) {
        p.audio
            .write_chunk_uninit(frames)
            .unwrap()
            .fill_from_iter(std::iter::repeat(1.0f32));
    }

    fn expected(p: u64) -> (f32, f32) {
        match p {
            ..1000 => (0.5, 0.25),
            1000..1010 => {
                let x = (p - 999) as f32;
                (0.5 + 0.05 * x, 0.25 - 0.025 * x)
            }
            _ => (1.0, 0.0),
        }
    }

    #[test]
    fn playback_switches_at_the_exact_sample_through_jumps() {
        let (mut p, mut proc, bus, _tx) = playback(&[(1000, vec![(0, 1.0, 0.0)])]);
        push(&mut p, 300);
        // A jump back into the ramp at ring frame 300 (a loop or seek).
        p.segments
            .push(crate::output::Segment {
                ring_frame: 300,
                pos: 1003,
            })
            .unwrap();
        push(&mut p, 100);
        let mut out = vec![0.0f32; 37];
        for _ in 0..11 {
            proc.process(&mut out, |x| x);
        }
        let mix = bus.drain_for_test(0);
        assert_eq!(mix.len(), 2 * 37 * 11);
        let positions = (900..1200).chain(1003..1103);
        for (f, p) in positions.enumerate() {
            let (l, r) = expected(p);
            let (gl, gr) = (mix[2 * f], mix[2 * f + 1]);
            assert!(
                (gl - l).abs() < 1e-6 && (gr - r).abs() < 1e-6,
                "frame {f} (position {p}): ({gl}, {gr}) vs ({l}, {r})"
            );
        }
    }

    #[test]
    fn a_new_schedule_while_playing_is_ramped_to() {
        let (mut p, mut proc, bus, mut tx) = playback(&[]);
        push(&mut p, 256);
        let mut out = vec![0.0f32; 64];
        proc.process(&mut out, |x| x);
        tx.send(Schedule::build(&[(0, 1.0, 1.0)], &[], 1, 10));
        proc.process(&mut out, |x| x);
        proc.process(&mut out, |x| x);
        let mix = bus.drain_for_test(0);
        assert_eq!(mix[2 * 63], 0.5, "the old schedule");
        let left: Vec<f32> = mix.chunks(2).skip(64).take(64).map(|f| f[0]).collect();
        assert!(left.windows(2).all(|w| w[1] > w[0]), "a ramp, not a jump");
        assert!((left[63] - 1.0).abs() < 1e-6);
        assert!(mix.chunks(2).skip(128).all(|f| f == [1.0, 1.0]));
        // Taking schedules off: back to the atomics' gains (0 here).
        tx.send(Box::default());
        proc.process(&mut out, |x| x);
        proc.process(&mut out, |x| x);
        let mix = bus.drain_for_test(0);
        assert!(mix[0] > 0.9 && mix[0] < 1.0, "ramped from the last gains");
        assert!(mix[128..].iter().all(|&v| v == 0.0));
    }

    #[test]
    fn the_link_hands_back_replaced_schedules() {
        let (mut tx, mut rx) = link();
        assert!(!rx.current().is_active());
        for _ in 0..10 {
            tx.send(Schedule::build(&[], &[], 1, 1));
        }
        assert!(rx.update());
        assert!(rx.current().is_active());
        assert!(!rx.update());
        tx.flush();
        tx.send(Schedule::build(&[], &[(5, vec![])], 1, 1));
        assert!(rx.update());
        assert_eq!(rx.current().starts.len(), 2);
    }
}
