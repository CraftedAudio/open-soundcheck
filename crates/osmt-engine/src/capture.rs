// SPDX-License-Identifier: GPL-3.0-or-later

//! Capture ring between the audio callback and the disk writer (NFR-01, NFR-03).
//!
//! The callback pushes whole interleaved f32 blocks into a wait-free SPSC
//! ring. If a block does not fit (the writer fell behind), it is dropped and
//! a [`Dropout`] record "N frames lost at device frame F" goes into a second
//! small ring. The writer fills exactly that gap with silence, so recordings
//! stay sample-aligned with real time even after a dropout.
//!
//! Ordering: a dropout record is always pushed before any later audio. While
//! a record is waiting for space, later blocks are dropped too (extending the
//! same record), so the writer never sees audio from after a gap before it
//! knows about the gap.

/// Frames lost because the capture ring was full.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Dropout {
    /// Device frame index of the first lost frame.
    pub at: u64,
    /// Number of lost frames.
    pub frames: u64,
}

/// Capacity of the dropout record ring.
const DROPOUT_RECORDS: usize = 1024;

/// Callback side of the capture ring. Real-time safe.
pub(crate) struct CaptureProducer {
    audio: rtrb::Producer<f32>,
    drops: rtrb::Producer<Dropout>,
    pending: Option<Dropout>,
    channels: usize,
}

/// Writer side of the capture ring.
pub(crate) struct CaptureConsumer {
    pub audio: rtrb::Consumer<f32>,
    pub drops: rtrb::Consumer<Dropout>,
}

/// A ring holding `frames` frames of `channels` interleaved samples.
pub(crate) fn capture_ring(channels: usize, frames: usize) -> (CaptureProducer, CaptureConsumer) {
    let channels = channels.max(1);
    let (ap, ac) = rtrb::RingBuffer::new(channels * frames.max(1));
    let (dp, dc) = rtrb::RingBuffer::new(DROPOUT_RECORDS);
    (
        CaptureProducer {
            audio: ap,
            drops: dp,
            pending: None,
            channels,
        },
        CaptureConsumer {
            audio: ac,
            drops: dc,
        },
    )
}

/// Result of offering one block to the ring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pushed {
    /// The block is in the ring.
    Stored,
    /// The block was dropped (ring full or a dropout record still pending).
    Dropped,
}

impl CaptureProducer {
    /// Whether a block of `frames` frames would fit right now.
    #[cfg(feature = "fake-device")]
    pub fn can_accept(&self, frames: usize) -> bool {
        self.pending.is_none() && self.audio.slots() >= frames * self.channels
    }

    /// Offers `frames` whole frames (`data` interleaved) that start at device
    /// frame `at`. Allocation-free.
    pub fn push<T: Copy>(
        &mut self,
        data: &[T],
        frames: usize,
        at: u64,
        to_f32: &impl Fn(T) -> f32,
    ) -> Pushed {
        if let Some(p) = self.pending {
            if self.drops.push(p).is_ok() {
                self.pending = None;
            }
        }
        let n = frames * self.channels;
        if self.pending.is_none() && self.audio.slots() >= n {
            if let Ok(chunk) = self.audio.write_chunk_uninit(n) {
                chunk.fill_from_iter(data[..n].iter().map(|&s| to_f32(s)));
                return Pushed::Stored;
            }
        }
        let frames = frames as u64;
        self.pending = Some(match self.pending {
            Some(p) if p.at + p.frames == at => Dropout {
                at: p.at,
                frames: p.frames + frames,
            },
            // Not contiguous cannot happen (blocks arrive in order), but keep
            // the older record's audio position honest by starting a new one
            // only after it was delivered.
            Some(p) => p,
            None => Dropout { at, frames },
        });
        if let Some(p) = self.pending {
            if self.drops.push(p).is_ok() {
                self.pending = None;
            }
        }
        Pushed::Dropped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_ring_drops_whole_blocks_and_records_them_in_order() {
        let (mut p, mut c) = capture_ring(2, 4);
        let id = |x: f32| x;
        assert_eq!(p.push(&[1.0, 1.0, 2.0, 2.0], 2, 0, &id), Pushed::Stored);
        assert_eq!(p.push(&[3.0, 3.0, 4.0, 4.0], 2, 2, &id), Pushed::Stored);
        assert!(!p.can_accept(1));
        // Ring full: two blocks dropped, recorded as one contiguous gap.
        assert_eq!(p.push(&[5.0, 5.0, 6.0, 6.0], 2, 4, &id), Pushed::Dropped);
        assert_eq!(p.push(&[7.0, 7.0], 1, 6, &id), Pushed::Dropped);
        assert_eq!(c.drops.pop(), Ok(Dropout { at: 4, frames: 2 }));
        assert_eq!(c.drops.pop(), Ok(Dropout { at: 6, frames: 1 }));
        // Writer catches up; capture resumes.
        let chunk = c.audio.read_chunk(8).unwrap();
        let (a, b) = chunk.as_slices();
        assert_eq!([a, b].concat(), [1.0, 1.0, 2.0, 2.0, 3.0, 3.0, 4.0, 4.0]);
        chunk.commit_all();
        assert_eq!(p.push(&[8.0, 8.0], 1, 7, &id), Pushed::Stored);
    }

    #[test]
    fn audio_waits_behind_an_undelivered_dropout_record() {
        let (mut p, mut c) = capture_ring(1, 1024);
        let id = |x: f32| x;
        // Fill the dropout ring so the next record cannot be delivered.
        for i in 0..DROPOUT_RECORDS as u64 {
            p.drops
                .push(Dropout {
                    at: i * 10,
                    frames: 1,
                })
                .unwrap();
        }
        // Force a drop by filling the audio ring.
        let big = vec![0.0f32; 1024];
        assert_eq!(p.push(&big, 1024, 0, &id), Pushed::Stored);
        assert_eq!(p.push(&[1.0], 1, 1024, &id), Pushed::Dropped);
        // Space appears in the audio ring, but the record is still pending:
        // the next block must be dropped too, extending the same gap.
        c.audio.read_chunk(1024).unwrap().commit_all();
        assert_eq!(p.push(&[2.0], 1, 1025, &id), Pushed::Dropped);
        for _ in 0..DROPOUT_RECORDS {
            c.drops.pop().unwrap();
        }
        assert_eq!(p.push(&[3.0], 1, 1026, &id), Pushed::Stored);
        assert_eq!(
            c.drops.pop(),
            Ok(Dropout {
                at: 1024,
                frames: 2
            })
        );
        assert_eq!(c.audio.pop(), Ok(3.0));
    }
}
