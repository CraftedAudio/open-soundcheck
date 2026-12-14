// SPDX-License-Identifier: GPL-3.0-or-later

//! The stereo mix (FR-39, NFR-12).
//!
//! - **Taps.** The main device's callbacks (the input, the play-track
//!   output and the playback output) each own a [`MixTap`], which copies
//!   every slot's raw samples (input channel, play lane or playback route)
//!   into a ring without waiting. A full ring drops the step and counts it.
//!   Copies only: no gain is computed in a callback (NFR-01, NFR-15).
//! - **The bus.** A [`MixBus`] connects the taps to the engine: it holds
//!   the rings' reading ends, the switch the taps check, and the main
//!   device's output pair when the stereo mix plays there.
//! - **The engine** ([`StereoOut`]) runs on its own thread: it applies the
//!   gains to each tap's slots ([`MixSource`]), adds the taps frame by
//!   frame (aligned when a channel strip is late), applies the master level and a safety limiter, and resamples (`rubato`) to the stereo device's rate, adjusting the
//!   ratio so the device's ring stays at a short, steady fill whatever the
//!   two clocks do. When it falls behind for good it drops frames and
//!   counts them, rather than play ever later (NFR-15). The device's callback only copies from that ring.
//! - **The main-device pair.** When the stereo mix plays on two of the
//!   main device's own outputs, the main output callbacks write it there
//!   ([`PairOut`]); no clock correction is needed.
//!
//! Nothing here touches what the callbacks record or send: recorded files,
//! printed play tracks and the device outputs (other than a main-device
//! pair) are the same with the stereo mix on or off (NFR-12).

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{
    Adjustable, Async, FixedAsync, Resampler, SincInterpolationParameters, SincInterpolationType,
    WindowFunction,
};

use crate::device::{Device, DeviceInner};
use crate::error::{EngineError, Result};
use crate::meters::Meters;
use crate::mix_source::{self, MixSource, MixTap, TAP_FRAMES};
use crate::output::{open_output, output_format, OutputConfig, OutputStream, Render};
use crate::strip_run::{strip_threads, StripPool};

/// Length of each tap's ring.
const TAP_RING_SECONDS: f64 = 0.5;
/// Length of each output ring (the stereo device's, a main-pair sink's).
const SINK_RING_SECONDS: f64 = 0.5;
/// Default fill the stereo device's ring is held at (FR-39: 20 to 50 ms).
pub const DEFAULT_STEREO_LATENCY_MS: f64 = 30.0;
/// Frames the resampler takes per step.
const RESAMPLE_CHUNK: usize = 128;
/// A tap with no data for this long is left out of the sum (its stream
/// stopped); while it is shorter, the engine waits for it.
const IDLE: Duration = Duration::from_millis(150);
/// Most a tap may run ahead of the slowest one before the excess is
/// dropped (two streams that are not on one clock).
const MAX_SKEW_SECONDS: f64 = 0.1;
/// Most the drift correction changes the rate (±0.5 %).
const MAX_CORRECTION: f64 = 0.005;
/// Drift correction: proportional and integral terms (per second of fill
/// error), a loop of about 5 s, critically damped.
const KP: f64 = 0.28;
const KI: f64 = 0.04;
/// Most the integral term may correct (±2000 ppm).
const MAX_INTEGRAL: f64 = 0.002 / KI;
/// Smoothing of the measured fill.
const FILL_SMOOTH_SECONDS: f64 = 0.5;
/// A backlog that does not go away within this long is a standing one.
const BACKLOG_SECONDS: f64 = 0.25;
/// A standing backlog longer than this is dropped.
const MAX_BACKLOG_SECONDS: f64 = 0.05;
/// Limiter release.
const RELEASE_SECONDS: f64 = 0.1;
/// A device that consumed nothing for this long has stopped.
const STALL: Duration = Duration::from_secs(1);
/// The limiter's ceiling, a little under full scale so the resampler's
/// ringing stays below it; a hard clip after the resampler is the last
/// guard.
const CEILING: f32 = 0.98;

// ------------------------------------------------------------------ bus

/// Connects the main device's callbacks to the stereo-mix engine (FR-39).
/// Cheap to clone; every clone is the same bus.
#[derive(Clone, Default)]
pub struct MixBus {
    inner: Arc<BusInner>,
}

#[derive(Default)]
struct BusInner {
    /// The taps push only while this is on.
    enabled: Arc<AtomicBool>,
    /// The main device's output pair: left channel (0-based) + 1, or 0.
    pair: AtomicU32,
    /// Fill a main-pair output waits for before it plays (frames).
    prime: AtomicU32,
    sources: Mutex<Vec<Source>>,
    sinks: Mutex<Vec<rtrb::Producer<f32>>>,
    /// Frames the taps dropped because their ring was full.
    tap_dropped: Arc<AtomicU64>,
    /// Frames a main-pair output played as silence after it started.
    pair_underruns: AtomicU64,
}

struct Source {
    mix: MixSource,
    idle_since: Option<Instant>,
}

impl std::fmt::Debug for MixBus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MixBus")
            .field("enabled", &self.is_enabled())
            .finish_non_exhaustive()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic elsewhere never leaves the lists half-changed: use them.
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl MixBus {
    /// A bus with nothing connected, switched off.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the taps feed the stereo mix.
    pub fn is_enabled(&self) -> bool {
        self.inner.enabled.load(Ordering::Acquire)
    }

    /// Frames the callbacks dropped because the mix thread fell behind
    /// (counted separately from recording dropouts, NFR-12).
    pub fn dropped_frames(&self) -> u64 {
        self.inner.tap_dropped.load(Ordering::Relaxed)
    }

    /// Frames a main-device pair played as silence because the stereo mix
    /// did not arrive in time.
    pub fn pair_underrun_frames(&self) -> u64 {
        self.inner.pair_underruns.load(Ordering::Relaxed)
    }

    fn set_enabled(&self, on: bool) {
        self.inner.enabled.store(on, Ordering::Release);
    }

    fn set_pair(&self, left: Option<u16>, prime: usize) {
        self.inner
            .prime
            .store(u32::try_from(prime).unwrap_or(u32::MAX), Ordering::Relaxed);
        self.inner
            .pair
            .store(left.map_or(0, |l| u32::from(l) + 1), Ordering::Release);
    }

    /// A tap for a callback with `slots` sources at `rate`, registered with
    /// the engine.
    pub(crate) fn tap(&self, slots: usize, rate: u32) -> MixTap {
        let frames = (f64::from(rate) * TAP_RING_SECONDS).ceil() as usize;
        let (tap, mix) = mix_source::tap(
            slots,
            rate,
            frames,
            self.inner.enabled.clone(),
            self.inner.tap_dropped.clone(),
        );
        lock(&self.inner.sources).push(Source {
            mix,
            idle_since: None,
        });
        tap
    }

    /// The writer of the main device's output pair, for an output callback
    /// at `rate`, registered with the engine.
    pub(crate) fn pair_out(&self, rate: u32) -> PairOut {
        let frames = (f64::from(rate) * SINK_RING_SECONDS).ceil() as usize;
        let (prod, cons) = rtrb::RingBuffer::new(2 * frames.max(TAP_FRAMES * 2));
        lock(&self.inner.sinks).push(prod);
        PairOut {
            bus: self.inner.clone(),
            ring: cons,
            primed: false,
        }
    }
}

#[cfg(test)]
impl MixBus {
    /// Switches the taps on (tests without an engine).
    pub(crate) fn enable_for_test(&self) {
        self.set_enabled(true);
    }

    /// Everything tap `i` sent, mixed to stereo.
    pub(crate) fn drain_for_test(&self, i: usize) -> Vec<f32> {
        lock(&self.inner.sources)[i].mix.drain_for_test()
    }
}

// ------------------------------------------------------------ pair output

/// Writes the stereo mix onto the main device's output pair from an output
/// callback. Real-time safe.
pub(crate) struct PairOut {
    bus: Arc<BusInner>,
    ring: rtrb::Consumer<f32>,
    primed: bool,
}

impl PairOut {
    /// Overwrites the pair's two channels of `mix` (`oc` interleaved
    /// channels, `n` frames) with the stereo mix while it plays there.
    #[inline]
    pub(crate) fn write(&mut self, mix: &mut [f32], oc: usize, n: usize) {
        let pair = self.bus.pair.load(Ordering::Acquire);
        if pair == 0 || !self.bus.enabled.load(Ordering::Acquire) {
            // Nothing stale may play when it starts again.
            self.primed = false;
            let k = self.ring.slots();
            if k > 0 {
                if let Ok(c) = self.ring.read_chunk(k) {
                    c.commit_all();
                }
            }
            return;
        }
        let l = (pair - 1) as usize;
        if l + 1 >= oc {
            return;
        }
        copy_stereo(
            &mut self.ring,
            &mut self.primed,
            self.bus.prime.load(Ordering::Relaxed) as usize,
            &self.bus.pair_underruns,
            n,
            |f, a, b| {
                mix[f * oc + l] = a;
                mix[f * oc + l + 1] = b;
            },
        );
    }
}

/// Copies up to `n` stereo frames from `ring` through `put(frame, l, r)`,
/// silence for the rest. Waits for `prime` frames before the first copy;
/// after that, missing frames are counted in `underruns`.
#[inline]
fn copy_stereo(
    ring: &mut rtrb::Consumer<f32>,
    primed: &mut bool,
    prime: usize,
    underruns: &AtomicU64,
    n: usize,
    mut put: impl FnMut(usize, f32, f32),
) {
    if !*primed {
        if ring.slots() / 2 >= prime.max(1) {
            *primed = true;
        } else {
            for f in 0..n {
                put(f, 0.0, 0.0);
            }
            return;
        }
    }
    let k = n.min(ring.slots() / 2);
    if let Ok(c) = ring.read_chunk(2 * k) {
        let (a, b) = c.as_slices();
        let at = |i: usize| if i < a.len() { a[i] } else { b[i - a.len()] };
        for f in 0..k {
            put(f, at(2 * f), at(2 * f + 1));
        }
        c.commit_all();
    }
    for f in k..n {
        put(f, 0.0, 0.0);
    }
    if k < n {
        underruns.fetch_add((n - k) as u64, Ordering::Relaxed);
    }
}

// ------------------------------------------------------ master, limiter

/// The stereo mix's master level and safety limiter (FR-39), shared by the
/// live stereo mix and bounces without normalizing (FR-42): the master
/// gain ramps from the last block's over each block; the limiter has an
/// instant attack (nothing leaves above full scale) and a 100 ms release.
#[derive(Debug, Clone)]
pub(crate) struct SafetyLimiter {
    master_last: f32,
    env: f32,
    release: f32,
}

impl SafetyLimiter {
    pub(crate) fn new(rate: u32) -> Self {
        SafetyLimiter {
            master_last: 1.0,
            env: 1.0,
            release: 1.0 - (-1.0 / (RELEASE_SECONDS * f64::from(rate.max(1)))).exp() as f32,
        }
    }

    /// Starts at `master` without a ramp (a bounce's first block).
    pub(crate) fn with_master(rate: u32, master: f32) -> Self {
        SafetyLimiter {
            master_last: master,
            ..Self::new(rate)
        }
    }

    /// Applies master and limiter to interleaved stereo `frames` in place.
    /// Returns (frames limited, left peak, right peak).
    pub(crate) fn process(&mut self, frames: &mut [f32], master: f32) -> (u64, f32, f32) {
        let n = frames.len() / 2;
        let from = self.master_last;
        let step = (master - from) / n.max(1) as f32;
        let mut limited = 0u64;
        let (mut pl, mut pr) = (0.0f32, 0.0f32);
        for f in 0..n {
            let g = from + step * (f + 1) as f32;
            let mut l = frames[2 * f] * g;
            let mut r = frames[2 * f + 1] * g;
            let peak = l.abs().max(r.abs());
            if peak * self.env > CEILING {
                self.env = CEILING / peak;
                limited += 1;
            }
            l = (l * self.env).clamp(-1.0, 1.0);
            r = (r * self.env).clamp(-1.0, 1.0);
            self.env += (1.0 - self.env) * self.release;
            frames[2 * f] = l;
            frames[2 * f + 1] = r;
            pl = pl.max(l.abs());
            pr = pr.max(r.abs());
        }
        if n > 0 {
            self.master_last = master;
        }
        (limited, pl, pr)
    }
}

// ------------------------------------------------------- stereo device

/// The stereo device's callback: two channels from the engine's ring onto
/// the chosen pair, silence on its other outputs.
struct StereoRender {
    ring: rtrb::Consumer<f32>,
    left: usize,
    channels: usize,
    prime: usize,
    primed: bool,
    shared: Arc<StereoShared>,
}

impl Render for StereoRender {
    fn render_block<T: Copy>(&mut self, out: &mut [T], from_f32: impl Fn(f32) -> T) {
        assert_no_alloc::assert_no_alloc(|| {
            let oc = self.channels.max(1);
            let frames = out.len() / oc;
            for o in out.iter_mut() {
                *o = from_f32(0.0);
            }
            let l = self.left;
            if l + 1 < oc {
                copy_stereo(
                    &mut self.ring,
                    &mut self.primed,
                    self.prime,
                    &self.shared.underrun_frames,
                    frames,
                    |f, a, b| {
                        out[f * oc + l] = from_f32(a);
                        out[f * oc + l + 1] = from_f32(b);
                    },
                );
            }
            self.shared
                .device_frames
                .fetch_add(frames as u64, Ordering::Relaxed);
            // When this block was taken, so the engine can tell how much of
            // it is still playing (a clock read, no lock or allocation).
            let nanos = u64::try_from(self.shared.base.elapsed().as_nanos()).unwrap_or(u64::MAX);
            self.shared
                .cb_frames
                .store(frames as u64, Ordering::Relaxed);
            self.shared.cb_nanos.store(nanos, Ordering::Release);
        });
    }

    #[cfg(feature = "fake-device")]
    fn ready(&self, _frames: usize) -> bool {
        true
    }
}

// ---------------------------------------------------------------- engine

#[derive(Debug)]
struct StereoShared {
    /// Master gain (f32 bits).
    master: AtomicU32,
    meters: Arc<Meters>,
    /// Frames the limiter turned down.
    limited: AtomicU64,
    /// Frames the stereo device played as silence after it started.
    underrun_frames: AtomicU64,
    /// Frames dropped because an output ring was full (device stalled).
    overflow_frames: AtomicU64,
    /// Frames dropped to keep two taps together or to catch up.
    skew_frames: AtomicU64,
    /// Stream errors the stereo device reported.
    errors: AtomicU64,
    /// Frames the stereo device has played.
    device_frames: AtomicU64,
    /// Smoothed fill of the device's ring in frames (f64 bits).
    latency: AtomicU64,
    /// Current rate correction (f64 bits), 1.0 = none.
    correction: AtomicU64,
    /// Time base for the device callback's time stamps.
    base: Instant,
    /// When the device's last callback ran (ns since `base`), and how
    /// many frames it took.
    cb_nanos: AtomicU64,
    cb_frames: AtomicU64,
}

impl StereoShared {
    fn new() -> Self {
        StereoShared {
            master: AtomicU32::new(1f32.to_bits()),
            meters: Arc::new(Meters::new(2)),
            limited: AtomicU64::new(0),
            underrun_frames: AtomicU64::new(0),
            overflow_frames: AtomicU64::new(0),
            skew_frames: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            device_frames: AtomicU64::new(0),
            latency: AtomicU64::new(0f64.to_bits()),
            correction: AtomicU64::new(1f64.to_bits()),
            base: Instant::now(),
            cb_nanos: AtomicU64::new(0),
            cb_frames: AtomicU64::new(0),
        }
    }
}

/// Mixes and sums the taps, applies master and limiter, resamples and feeds the
/// outputs. Runs on the stereo-mix thread (or is pumped by tests).
struct StereoEngine {
    bus: Arc<BusInner>,
    shared: Arc<StereoShared>,
    main_rate: u32,
    out_rate: u32,
    /// The stereo stream's ring, while it is open.
    own: Arc<Mutex<Option<rtrb::Producer<f32>>>>,
    /// Also feed the main-pair outputs registered on the bus.
    pair_mode: bool,
    /// Real time: the device's last block is counted as still playing in
    /// proportion to the time since it was taken.
    timed: bool,
    idle: Duration,
    active: Vec<bool>,
    sum: Vec<f32>,
    pending: Vec<f32>,
    out: Vec<f32>,
    rs: Async<f32>,
    limiter: SafetyLimiter,
    target: f64,
    fill: Option<f64>,
    integral: f64,
    /// The output reached its target fill once (the device started).
    started: bool,
    /// Runs the channel strips (FR-48).
    pool: StripPool,
    /// Frames waiting in the taps, and in the output beyond its target.
    behind: Standing,
    ahead: Standing,
    /// Output frames still to drop.
    excess: usize,
}

/// Finds a backlog that stays: the least seen over [`BACKLOG_SECONDS`] of
/// audio, so a large buffer arriving at once does not count.
#[derive(Debug, Clone, Copy)]
struct Standing {
    least: usize,
    frames: usize,
}

impl Standing {
    const NEW: Standing = Standing {
        least: usize::MAX,
        frames: 0,
    };

    /// Notes `waiting` frames after `n` more were mixed. At the end of each
    /// period, the standing backlog if it is over `limit`, else 0.
    fn note(&mut self, waiting: usize, n: usize, period: usize, limit: usize) -> usize {
        self.least = self.least.min(waiting);
        self.frames += n;
        if self.frames < period {
            return 0;
        }
        let least = std::mem::replace(self, Self::NEW).least;
        if least > limit {
            least
        } else {
            0
        }
    }
}

impl StereoEngine {
    #[allow(clippy::too_many_arguments)]
    fn new(
        bus: Arc<BusInner>,
        shared: Arc<StereoShared>,
        main_rate: u32,
        out_rate: u32,
        own: Arc<Mutex<Option<rtrb::Producer<f32>>>>,
        pair_mode: bool,
        idle: Duration,
        latency_ms: f64,
    ) -> Result<Self> {
        let params = SincInterpolationParameters {
            sinc_len: 64,
            f_cutoff: None,
            oversampling_factor: 128,
            interpolation: SincInterpolationType::Linear,
            window: WindowFunction::BlackmanHarris2,
        };
        let ratio = f64::from(out_rate) / f64::from(main_rate.max(1));
        let rs = Async::<f32>::new_sinc(
            ratio,
            1.0 + 2.0 * MAX_CORRECTION,
            &params,
            RESAMPLE_CHUNK,
            2,
            FixedAsync::Input,
        )
        .map_err(|e| EngineError::Backend(format!("stereo mix resampler: {e}")))?;
        let out = vec![0.0; 2 * rs.output_frames_max()];
        Ok(StereoEngine {
            bus,
            shared,
            main_rate: main_rate.max(1),
            out_rate: out_rate.max(1),
            own,
            pair_mode,
            timed: idle > Duration::ZERO,
            idle,
            active: Vec::new(),
            sum: vec![0.0; 2 * TAP_FRAMES],
            pending: Vec::with_capacity(4 * TAP_FRAMES),
            out,
            rs,
            limiter: SafetyLimiter::new(main_rate),
            target: latency_ms.max(1.0) / 1000.0 * f64::from(out_rate.max(1)),
            fill: None,
            integral: 0.0,
            started: false,
            pool: StripPool::new(strip_threads()),
            behind: Standing::NEW,
            ahead: Standing::NEW,
            excess: 0,
        })
    }

    /// One step: takes what every running tap has in common, up to
    /// [`TAP_FRAMES`]. Returns the frames mixed (0: nothing to do yet).
    fn pump(&mut self) -> usize {
        let n = self.gather();
        if n == 0 {
            return 0;
        }
        self.master_and_limit(n);
        self.pending.extend_from_slice(&self.sum[..2 * n]);
        while self.pending.len() >= 2 * self.rs.input_frames_next() {
            self.resample_chunk();
        }
        self.correct(n);
        n
    }

    /// Adds the taps' frames into `sum`; returns how many.
    fn gather(&mut self) -> usize {
        let now = Instant::now();
        let mut sources = lock(&self.bus.sources);
        sources.retain_mut(|s| !s.mix.finished());
        self.active.clear();
        // The whole mix waits for its latest strip (FR-48).
        let late = sources.iter_mut().map(|s| s.mix.prepare()).max();
        let mut n = usize::MAX;
        for s in sources.iter_mut() {
            s.mix.set_latency(late.unwrap_or(0));
            let avail = s.mix.available();
            if avail > 0 {
                s.idle_since = None;
            }
            let since = *s.idle_since.get_or_insert(now);
            let active = avail > 0 || now.duration_since(since) < self.idle;
            if active {
                n = n.min(avail);
            }
            self.active.push(active);
        }
        if n == usize::MAX || n == 0 {
            return 0;
        }
        // What the slowest tap still holds afterwards.
        let slowest = n - n.min(TAP_FRAMES);
        let n = n.min(TAP_FRAMES);
        let max_skew = (MAX_SKEW_SECONDS * f64::from(self.main_rate)) as usize;
        self.sum[..2 * n].fill(0.0);
        for (s, &active) in sources.iter_mut().zip(&self.active) {
            if !active {
                continue;
            }
            let mut d = self.sum.iter_mut();
            s.mix.take(n, &mut self.pool, |v| {
                if let Some(d) = d.next() {
                    *d += v;
                }
            });
            // Keep a stream that runs ahead close to the others.
            let ahead = s.mix.available().saturating_sub(slowest);
            if ahead > max_skew {
                let drop = ahead - max_skew;
                s.mix.skip(drop, &mut self.pool);
                self.shared
                    .skew_frames
                    .fetch_add(drop as u64, Ordering::Relaxed);
            }
        }
        // Falling behind (strips the computer cannot run in time): drop
        // what piles up from every tap alike, strips not run (NFR-15).
        let rate = f64::from(self.main_rate);
        let drop = self.behind.note(
            slowest,
            n,
            (BACKLOG_SECONDS * rate) as usize,
            (MAX_BACKLOG_SECONDS * rate) as usize,
        );
        if drop > 0 {
            for (s, _) in sources.iter_mut().zip(&self.active).filter(|(_, &a)| a) {
                s.mix.skip(drop, &mut self.pool);
            }
            self.shared
                .skew_frames
                .fetch_add(drop as u64, Ordering::Relaxed);
        }
        n
    }

    /// Master level (ramped), safety limiter (instant attack, so nothing
    /// leaves above full scale), meters.
    fn master_and_limit(&mut self, n: usize) {
        let master = f32::from_bits(self.shared.master.load(Ordering::Relaxed));
        let (limited, pl, pr) = self.limiter.process(&mut self.sum[..2 * n], master);
        self.shared.meters.record(0, pl);
        self.shared.meters.record(1, pr);
        if limited > 0 {
            self.shared.limited.fetch_add(limited, Ordering::Relaxed);
        }
    }

    /// Resamples one chunk of `pending` and pushes it to the outputs.
    fn resample_chunk(&mut self) {
        let need = self.rs.input_frames_next();
        let out_frames = self.out.len() / 2;
        let produced = match (
            InterleavedSlice::new(&self.pending[..2 * need], 2, need),
            InterleavedSlice::new_mut(&mut self.out[..], 2, out_frames),
        ) {
            (Ok(input), Ok(mut output)) => self
                .rs
                .process_into_buffer(&input, &mut output, None)
                .map_or(0, |(_, o)| o),
            _ => 0,
        };
        self.pending.drain(..2 * need);
        if produced > 0 {
            self.push_out(produced);
        }
    }

    fn push_out(&mut self, frames: usize) {
        for v in &mut self.out[..2 * frames] {
            *v = v.clamp(-1.0, 1.0);
        }
        // Catching up with a device that is far behind.
        let skip = self.excess.min(frames);
        self.excess -= skip;
        if skip > 0 {
            self.shared
                .overflow_frames
                .fetch_add(skip as u64, Ordering::Relaxed);
        }
        let data = &self.out[2 * skip..2 * frames];
        let frames = frames - skip;
        let push = |p: &mut rtrb::Producer<f32>, shared: &StereoShared| {
            if p.slots() < data.len() {
                shared
                    .overflow_frames
                    .fetch_add(frames as u64, Ordering::Relaxed);
                return;
            }
            if let Ok(c) = p.write_chunk_uninit(data.len()) {
                c.fill_from_iter(data.iter().copied());
            }
        };
        if let Some(p) = lock(&self.own).as_mut() {
            push(p, &self.shared);
        }
        if self.pair_mode {
            let mut sinks = lock(&self.bus.sinks);
            sinks.retain(|p| !p.is_abandoned());
            for p in sinks.iter_mut() {
                push(p, &self.shared);
            }
        }
    }

    /// The fill of the output that sets the pace (frames): the stereo
    /// stream's ring plus what is left of the block its device took last,
    /// else the first main-pair output (taken in step with the taps, so
    /// it needs no such estimate).
    fn output_fill(&self) -> Option<f64> {
        let fill = |p: &rtrb::Producer<f32>| (p.buffer().capacity() - p.slots()) as f64 / 2.0;
        if let Some(p) = lock(&self.own).as_ref() {
            let mut f = fill(p);
            if self.timed {
                let s = &self.shared;
                let taken = s.cb_nanos.load(Ordering::Acquire);
                let block = s.cb_frames.load(Ordering::Relaxed) as f64;
                let now = s.base.elapsed().as_nanos() as f64;
                let played = (now - taken as f64) / 1e9 * f64::from(self.out_rate);
                f += (block - played).clamp(0.0, block);
            }
            return Some(f);
        }
        if self.pair_mode {
            return lock(&self.bus.sinks).first().map(fill);
        }
        None
    }

    /// Drift and rate correction: a PI loop holds the output ring at its
    /// target fill.
    fn correct(&mut self, n: usize) {
        let Some(fill) = self.output_fill() else {
            return;
        };
        if !self.started {
            if fill >= self.target {
                self.started = true;
                self.fill = Some(fill);
            }
            return;
        }
        // Much more than the target all the time (after a stall): drop it at
        // once; the slow rate correction would take minutes.
        let rate = f64::from(self.out_rate);
        let over = (fill - self.target).max(0.0) as usize;
        let drop = self.ahead.note(
            over,
            n,
            (BACKLOG_SECONDS * f64::from(self.main_rate)) as usize,
            (MAX_BACKLOG_SECONDS * rate) as usize,
        );
        if drop > 0 {
            self.excess = drop;
            self.fill = Some(self.target);
            return;
        }
        if self.excess > 0 {
            return;
        }
        let dt = n as f64 / f64::from(self.main_rate);
        let a = 1.0 - (-dt / FILL_SMOOTH_SECONDS).exp();
        let smooth = self.fill.map_or(fill, |s| s + (fill - s) * a);
        self.fill = Some(smooth);
        let e = (self.target - smooth) / f64::from(self.out_rate);
        self.integral = (self.integral + e * dt).clamp(-MAX_INTEGRAL, MAX_INTEGRAL);
        let rel =
            (1.0 + KP * e + KI * self.integral).clamp(1.0 - MAX_CORRECTION, 1.0 + MAX_CORRECTION);
        // Within the bounds given at construction, so it cannot fail.
        let _ = self.rs.set_resample_ratio_relative(rel, true);
        self.shared
            .latency
            .store(smooth.to_bits(), Ordering::Relaxed);
        self.shared
            .correction
            .store(rel.to_bits(), Ordering::Relaxed);
    }
}

// ------------------------------------------------------------ StereoOut

/// Where the stereo mix plays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StereoTarget {
    /// A pair of another device's outputs, starting at this 0-based
    /// channel: its own clock and rate, corrected by the engine.
    Device {
        /// Left channel, 0-based.
        left: u16,
    },
    /// A pair of the main device's outputs, starting at this 0-based
    /// channel: written by the main output callbacks.
    MainPair {
        /// Left channel, 0-based.
        left: u16,
    },
}

/// The stereo mix's state for the app.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StereoStatus {
    /// The stereo output's sample rate.
    pub sample_rate: u32,
    /// Fill of the output ring in ms (about the added latency).
    pub latency_ms: f64,
    /// Current rate correction in ppm.
    pub correction_ppm: f64,
    /// Frames the limiter turned down.
    pub limited_frames: u64,
    /// Frames played as silence after the output started.
    pub underrun_frames: u64,
    /// Frames dropped because the output did not take them.
    pub overflow_frames: u64,
    /// Frames missing from the mix because the mix thread fell behind
    /// (strips the computer cannot run in time) or two main streams ran apart (never a recording dropout, NFR-15).
    pub dropped_frames: u64,
    /// Stream errors the stereo device reported.
    pub errors: u64,
}

enum Runner {
    Thread {
        stop: Arc<AtomicBool>,
        handle: Option<JoinHandle<()>>,
    },
    Manual(Box<StereoEngine>),
}

/// The running stereo mix (FR-39): the engine and the stereo device's
/// stream. Dropping it stops the stereo mix; the main device never
/// notices (NFR-12).
pub struct StereoOut {
    bus: MixBus,
    shared: Arc<StereoShared>,
    runner: Runner,
    own: Arc<Mutex<Option<rtrb::Producer<f32>>>>,
    stream: Option<OutputStream>,
    target: StereoTarget,
    out_rate: u32,
    prime: usize,
    /// The bus's dropped frames when this opened.
    dropped_before: u64,
    /// Device frames and when they last moved (stall detection).
    progress: (u64, Instant),
}

impl std::fmt::Debug for StereoOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StereoOut")
            .field("target", &self.target)
            .field("out_rate", &self.out_rate)
            .finish_non_exhaustive()
    }
}

fn is_manual(device: &Device) -> bool {
    match &device.inner {
        #[cfg(feature = "fake-device")]
        DeviceInner::Fake(f) => f.speed == crate::fake::FakeSpeed::Manual,
        DeviceInner::Cpal(_) => false,
    }
}

impl StereoOut {
    /// Starts the stereo mix of `bus` (whose taps run at `main_rate`) on
    /// `device`: for [`StereoTarget::Device`] a second device, opened at its
    /// default rate; for [`StereoTarget::MainPair`] the main device, whose
    /// output callbacks write the pair (a stream of its own is opened only
    /// with `own_stream`, when no other output stream runs on it).
    pub fn open(
        bus: &MixBus,
        main_rate: u32,
        device: &Device,
        target: StereoTarget,
        own_stream: bool,
    ) -> Result<Self> {
        let (channels, out_rate) = match target {
            StereoTarget::Device { .. } => output_format(device, &OutputConfig::default())?,
            StereoTarget::MainPair { .. } => output_format(
                device,
                &OutputConfig {
                    sample_rate: Some(main_rate),
                    buffer_frames: None,
                },
            )?,
        };
        let left = match target {
            StereoTarget::Device { left } | StereoTarget::MainPair { left } => left,
        };
        if u32::from(left) + 2 > u32::from(channels) {
            return Err(EngineError::UnsupportedConfig(format!(
                "channels {}-{} are not on a device with {channels} outputs",
                left + 1,
                left + 2
            )));
        }
        let pair_mode = matches!(target, StereoTarget::MainPair { .. });
        let shared = Arc::new(StereoShared::new());
        let own = Arc::new(Mutex::new(None));
        let manual = is_manual(device);
        let engine = StereoEngine::new(
            bus.inner.clone(),
            shared.clone(),
            main_rate,
            out_rate,
            own.clone(),
            pair_mode,
            if manual { Duration::ZERO } else { IDLE },
            DEFAULT_STEREO_LATENCY_MS,
        )?;
        let prime = (DEFAULT_STEREO_LATENCY_MS / 1000.0 * f64::from(out_rate)) as usize;
        let runner = if manual {
            Runner::Manual(Box::new(engine))
        } else {
            let stop = Arc::new(AtomicBool::new(false));
            let flag = stop.clone();
            let mut engine = engine;
            let handle = std::thread::Builder::new()
                .name("osmt-stereo-mix".into())
                .spawn(move || {
                    while !flag.load(Ordering::Relaxed) {
                        if engine.pump() == 0 {
                            std::thread::sleep(Duration::from_millis(2));
                        }
                    }
                })
                .map_err(|e| EngineError::Backend(format!("stereo mix thread: {e}")))?;
            Runner::Thread {
                stop,
                handle: Some(handle),
            }
        };
        let mut out = StereoOut {
            bus: bus.clone(),
            shared,
            runner,
            own,
            stream: None,
            target,
            out_rate,
            prime,
            dropped_before: bus.dropped_frames(),
            progress: (0, Instant::now()),
        };
        if pair_mode {
            bus.set_pair(Some(left), prime);
        }
        if !pair_mode || own_stream {
            out.open_stream(device)?;
        }
        bus.set_enabled(true);
        Ok(out)
    }

    /// Opens the stream of its own on `device` (the stereo device, or the
    /// main device for a main pair when no other output stream runs on
    /// it). Does nothing if it is open.
    pub fn open_stream(&mut self, device: &Device) -> Result<()> {
        if self.stream.is_some() {
            return Ok(());
        }
        let left = match self.target {
            StereoTarget::Device { left } | StereoTarget::MainPair { left } => usize::from(left),
        };
        let config = OutputConfig {
            sample_rate: Some(self.out_rate),
            buffer_frames: None,
        };
        let (channels, _) = output_format(device, &config)?;
        let frames = (f64::from(self.out_rate) * SINK_RING_SECONDS).ceil() as usize;
        let (prod, cons) = rtrb::RingBuffer::new(2 * frames.max(TAP_FRAMES * 2));
        let render = StereoRender {
            ring: cons,
            left,
            channels: usize::from(channels),
            prime: self.prime,
            primed: false,
            shared: self.shared.clone(),
        };
        let errors = self.shared.clone();
        let stream = open_output(device, &config, render, move || {
            errors.errors.fetch_add(1, Ordering::Relaxed);
        })?;
        *lock(&self.own) = Some(prod);
        self.stream = Some(stream);
        self.progress = (
            self.shared.device_frames.load(Ordering::Relaxed),
            Instant::now(),
        );
        Ok(())
    }

    /// Closes the stream of its own (a main pair then plays only through
    /// the main output callbacks).
    pub fn close_stream(&mut self) {
        *lock(&self.own) = None;
        self.stream = None;
    }

    /// Whether the stream of its own is open.
    pub fn has_stream(&self) -> bool {
        self.stream.is_some()
    }

    /// Where it plays.
    pub fn target(&self) -> StereoTarget {
        self.target
    }

    /// Sets the master level as a linear gain (ramped).
    pub fn set_master_gain(&self, gain: f32) {
        let g = if gain.is_finite() { gain.max(0.0) } else { 0.0 };
        self.shared.master.store(g.to_bits(), Ordering::Relaxed);
    }

    /// Left and right meters, after the master and limiter.
    pub fn meters(&self) -> &Arc<Meters> {
        &self.shared.meters
    }

    /// Counters and the current latency.
    pub fn status(&self) -> StereoStatus {
        let s = &self.shared;
        StereoStatus {
            sample_rate: self.out_rate,
            latency_ms: f64::from_bits(s.latency.load(Ordering::Relaxed)) * 1000.0
                / f64::from(self.out_rate),
            correction_ppm: (f64::from_bits(s.correction.load(Ordering::Relaxed)) - 1.0) * 1e6,
            limited_frames: s.limited.load(Ordering::Relaxed),
            underrun_frames: s.underrun_frames.load(Ordering::Relaxed)
                + self.bus.pair_underrun_frames(),
            overflow_frames: s.overflow_frames.load(Ordering::Relaxed),
            dropped_frames: self
                .bus
                .dropped_frames()
                .saturating_sub(self.dropped_before)
                + s.skew_frames.load(Ordering::Relaxed),
            errors: s.errors.load(Ordering::Relaxed),
        }
    }

    /// Why the stereo output stopped working, if it did: the device
    /// reported an error, or its stream stopped taking audio. The caller
    /// then drops it and reopens later (FR-39); the main device carries on.
    pub fn failure(&mut self) -> Option<String> {
        if self.shared.errors.load(Ordering::Relaxed) > 0 {
            return Some("the stereo mix device reported an error".into());
        }
        if self.stream.is_some() && matches!(self.runner, Runner::Thread { .. }) {
            let frames = self.shared.device_frames.load(Ordering::Relaxed);
            if frames != self.progress.0 {
                self.progress = (frames, Instant::now());
            } else if self.progress.1.elapsed() > STALL {
                return Some("the stereo mix device stopped playing".into());
            }
        }
        None
    }

    /// Runs the engine once on a manually stepped fake device (tests);
    /// returns the frames mixed.
    pub fn pump(&mut self) -> usize {
        match &mut self.runner {
            Runner::Manual(e) => e.pump(),
            Runner::Thread { .. } => 0,
        }
    }

    /// Plays `frames` frames on a manually stepped fake stereo device and
    /// returns its interleaved output (tests).
    pub fn step_device(&mut self, frames: usize) -> Result<Vec<f32>> {
        match &mut self.stream {
            Some(s) => s.step_frames(frames),
            None => Err(EngineError::NotSteppable),
        }
    }

    /// Test hook: counts a stream error, as a removed device reports.
    #[cfg(feature = "fake-device")]
    pub fn simulate_error(&self) {
        self.shared.errors.fetch_add(1, Ordering::Relaxed);
    }
}

impl Drop for StereoOut {
    fn drop(&mut self) {
        self.bus.set_enabled(false);
        self.bus.set_pair(None, 0);
        self.close_stream();
        if let Runner::Thread { stop, handle } = &mut self.runner {
            stop.store(true, Ordering::Relaxed);
            if let Some(h) = handle.take() {
                let _ = h.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pair_out_waits_then_plays_and_counts_underruns() {
        let bus = MixBus::new();
        let mut pair = bus.pair_out(48_000);
        let mut mix = vec![9.0f32; 4 * 3];
        // Not on the pair: untouched.
        pair.write(&mut mix, 3, 4);
        assert!(mix.iter().all(|&v| v == 9.0));
        bus.set_enabled(true);
        bus.set_pair(Some(1), 2);
        {
            let mut sinks = lock(&bus.inner.sinks);
            let p = &mut sinks[0];
            for v in [0.1, 0.2, 0.3, 0.4, 0.5, 0.6] {
                p.push(v).unwrap();
            }
        }
        assert_no_alloc::assert_no_alloc(|| pair.write(&mut mix, 3, 4));
        assert_eq!(
            mix,
            [9.0, 0.1, 0.2, 9.0, 0.3, 0.4, 9.0, 0.5, 0.6, 9.0, 0.0, 0.0]
        );
        assert_eq!(bus.pair_underrun_frames(), 1);
    }

    #[test]
    fn the_engine_adds_two_taps_frame_by_frame() {
        // An input in blocks of 100 and a play output in blocks of 64: the
        // sum before the master pairs frame f of one with frame f of the
        // other, whatever they are cut into.
        let bus = MixBus::new();
        let own = Arc::new(Mutex::new(None));
        let mut e = StereoEngine::new(
            bus.inner.clone(),
            Arc::new(StereoShared::new()),
            48_000,
            48_000,
            own,
            false,
            Duration::ZERO,
            30.0,
        )
        .unwrap();
        let (mut a, mut b) = (bus.tap(1, 48_000), bus.tap(2, 48_000));
        a.gains().set(0, 0.3, 0.6);
        b.gains().set(1, 0.7, 0.1);
        bus.set_enabled(true);
        let mut send = |from: usize| {
            for k in 0..16 {
                assert!(a.begin(100));
                for (f, s) in a.samples().iter_mut().enumerate() {
                    *s = (from + k * 100 + f) as f32 / 9000.0;
                }
                a.end();
            }
            for k in 0..25 {
                assert!(b.begin(64));
                for (f, s) in b.samples().chunks_mut(2).enumerate() {
                    s[1] = 1.0 - (from + k * 64 + f) as f32 / 7000.0;
                }
                b.end();
            }
        };
        let mut frame = 0;
        for from in [0, 1600, 3200] {
            send(from);
            loop {
                let n = e.gather();
                if n == 0 {
                    break;
                }
                for s in e.sum[..2 * n].chunks(2) {
                    let (x, y) = (frame as f32 / 9000.0, 1.0 - frame as f32 / 7000.0);
                    if frame >= 100 {
                        // Past the fade in.
                        assert_eq!(s, [x * 0.3 + y * 0.7, x * 0.6 + y * 0.1], "{frame}");
                    }
                    frame += 1;
                }
            }
        }
        assert_eq!(frame, 4800);
    }

    /// An engine without a device, and a one-slot tap at gain 1.
    fn bare() -> (MixBus, StereoEngine, MixTap) {
        let bus = MixBus::new();
        let e = StereoEngine::new(
            bus.inner.clone(),
            Arc::new(StereoShared::new()),
            48_000,
            48_000,
            Arc::new(Mutex::new(None)),
            false,
            Duration::ZERO,
            30.0,
        )
        .unwrap();
        let tap = bus.tap(1, 48_000);
        tap.gains().set(0, 1.0, 1.0);
        bus.set_enabled(true);
        (bus, e, tap)
    }

    #[test]
    fn a_late_strip_in_one_tap_delays_the_other() {
        use crate::slot_mixer::WantedStrip;
        use osmt_core::{Strip, StripKind};
        let (bus, mut e, mut a) = bare();
        let mut b = bus.tap(1, 48_000);
        b.gains().set(0, 1.0, 1.0);
        b.gains().set_strips(&[WantedStrip {
            track_id: 1,
            slot: 0,
            gains: None,
            strip: &Strip::new(StripKind::SChannel),
        }]);
        let mut out = Vec::new();
        for k in 0..40 {
            for t in [&mut a, &mut b] {
                assert!(t.begin(100));
                if k == 20 {
                    t.samples()[7] = 0.25;
                }
                t.end();
            }
            let n = e.gather();
            out.extend(e.sum[..2 * n].chunks(2).map(|f| f[0]));
        }
        // Both impulses together, as late as the strip.
        let top = (0..out.len()).max_by(|&x, &y| out[x].total_cmp(&out[y]));
        assert_eq!(top, Some(2007 + 111));
        assert!(out[2118] > 0.45, "{}", out[2118]);
    }

    #[test]
    fn a_standing_backlog_is_dropped_but_not_a_large_buffer() {
        let (_bus, mut e, mut tap) = bare();
        let mut send = |frames: usize| {
            for _ in 0..frames / 256 {
                assert!(tap.begin(256));
                tap.end();
            }
        };
        // Buffers of 8192 frames, caught up with each time.
        for _ in 0..20 {
            send(8192);
            while e.gather() > 0 {}
        }
        let dropped = |e: &StereoEngine| e.shared.skew_frames.load(Ordering::Relaxed);
        assert_eq!(dropped(&e), 0);
        // Only 3/4 of what comes is mixed.
        let mut most = 0;
        for _ in 0..300 {
            send(1280);
            assert!(e.gather() > 0);
            let waiting = lock(&e.bus.sources)[0].mix.available();
            most = most.max(waiting);
        }
        assert!(dropped(&e) > 40_000, "{}", dropped(&e));
        assert!(most < 10_000, "never far behind: {most}");
        assert_eq!(e.bus.tap_dropped.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn the_limiter_never_passes_full_scale() {
        let bus = MixBus::new();
        let shared = Arc::new(StereoShared::new());
        let own = Arc::new(Mutex::new(None));
        let mut e = StereoEngine::new(
            bus.inner.clone(),
            shared.clone(),
            48_000,
            48_000,
            own,
            false,
            Duration::ZERO,
            30.0,
        )
        .unwrap();
        for f in 0..256 {
            let v = 3.0 * ((f as f32) * 0.1).sin();
            e.sum[2 * f] = v;
            e.sum[2 * f + 1] = -v;
        }
        e.master_and_limit(256);
        assert!(e.sum[..512].iter().all(|v| v.abs() <= 1.0));
        assert!(shared.limited.load(Ordering::Relaxed) > 0);
    }
}
