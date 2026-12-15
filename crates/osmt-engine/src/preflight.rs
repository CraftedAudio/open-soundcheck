// SPDX-License-Identifier: GPL-3.0-or-later

//! Preflight (FR-45, NFR-14): measures what the checks need and writes the
//! report into `Reports/`.
//!
//! - Runs on its own thread ([`PreflightJob`]), never on the audio
//!   callbacks or the disk writer. It listens through the input meters'
//!   own Preflight peaks ([`Meters::take_listen_peak`]), so the meters on
//!   screen keep working.
//! - The write test writes only its own temporary file in the recording
//!   folder's `Recovery/` (and the backup copy's), flushed to the drive
//!   and then removed, also when it fails or is cancelled. It never
//!   touches `Audio/`.
//! - The front end refuses Preflight while recording and cancels a
//!   running one at Record (dropping the job removes its file and writes
//!   no report).

use std::io::Write;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use chrono::Local;
use crossbeam_channel::{unbounded, Receiver};
use osmt_core::preflight::{
    bytes_per_second, check_device, check_drive, check_media, check_memory, check_power,
    check_signal, check_strips, check_tracks, is_network_fs, planned_show_s, track_levels,
    WRITE_TEST_FACTOR, WRITE_TEST_SECONDS,
};
use osmt_core::{
    preflight_file_name, preflight_html, Check, CheckKind, DeviceFacts, DriveFacts, DriveRole,
    PreflightResult, RecordingFolder, ShowConfig,
};

use crate::error::{EngineError, Result};
use crate::meters::Meters;
use crate::preroll::pre_roll_plan;
use crate::report::{latest_named, write_new};

/// A file the write test writes (a real file, or a test double).
pub trait TestFile: Write + Send {
    /// Flushes everything written to the drive.
    fn sync(&mut self) -> std::io::Result<()>;
}

impl TestFile for std::fs::File {
    fn sync(&mut self) -> std::io::Result<()> {
        self.sync_all()
    }
}

/// Opens the write test's new file at a path (it must not exist).
pub type OpenTestFile = Arc<dyn Fn(&Path) -> std::io::Result<Box<dyn TestFile>> + Send + Sync>;

/// Extra checks only the front end can make (console, stereo-mix device,
/// MIDI, ports), run on the Preflight thread after the others. The flag is
/// set when Preflight is cancelled.
pub type ExtraChecks = Box<dyn FnOnce(&AtomicBool) -> Vec<Check> + Send>;

/// How the write test runs.
#[derive(Clone)]
pub struct WriteTest {
    /// How many seconds of the armed tracks' data it writes (at
    /// [`WRITE_TEST_FACTOR`] × their rate), and so the longest it may take.
    pub seconds: f64,
    /// Opens the file; `None`: a real file.
    pub open: Option<OpenTestFile>,
}

impl Default for WriteTest {
    fn default() -> Self {
        WriteTest {
            seconds: WRITE_TEST_SECONDS,
            open: None,
        }
    }
}

impl std::fmt::Debug for WriteTest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WriteTest")
            .field("seconds", &self.seconds)
            .field("open", &self.open.as_ref().map(|_| "custom"))
            .finish()
    }
}

/// What Preflight checks.
pub struct PreflightRequest {
    /// The show.
    pub show: ShowConfig,
    /// Where the show file is (for its play-track media), if saved.
    pub show_path: Option<PathBuf>,
    /// The recording folder (its `Recovery/` and `Reports/` are used).
    pub folder: RecordingFolder,
    /// The backup folder (FR-32), if a backup is set: the copy goes into
    /// `<backup>/<recording folder's name>`.
    pub backup: Option<PathBuf>,
    /// The device's input as it runs, if it opened.
    pub device: Option<DeviceFacts>,
    /// Why the device did not open.
    pub device_error: Option<String>,
    /// Device output channels, if known (for the click's track).
    pub outputs: Option<u32>,
    /// The input meters to listen on (the device's inputs, 0-based).
    pub meters: Option<Arc<Meters>>,
    /// How long to listen.
    pub listen: Duration,
    /// The write test.
    pub write_test: WriteTest,
    /// Front-end checks.
    pub extra: Option<ExtraChecks>,
}

impl std::fmt::Debug for PreflightRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreflightRequest")
            .field("folder", &self.folder.root())
            .field("backup", &self.backup)
            .field("device", &self.device)
            .field("listen", &self.listen)
            .finish_non_exhaustive()
    }
}

/// What a Preflight job reports.
#[derive(Debug)]
pub enum PreflightEvent {
    /// Fraction done and what it is doing (`Listening…`).
    Progress(f64, String),
    /// The result and the report's path (`None` if the report could not be
    /// written: the reason is in the error).
    Done(Result<Box<(PreflightResult, Option<PathBuf>)>>),
}

/// Runs Preflight now, on this thread, and writes its report. `progress`
/// gets the fraction done and the step. Returns the result and the
/// report's path (`None` if writing it failed; the result still holds).
pub fn run_preflight(
    req: PreflightRequest,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f64, &str),
) -> Result<(PreflightResult, Option<PathBuf>)> {
    let PreflightRequest {
        show,
        show_path,
        folder,
        backup,
        device,
        device_error,
        outputs,
        meters,
        listen,
        write_test,
        extra,
    } = req;
    let cancelled = || -> Result<()> {
        if cancel.load(Ordering::Relaxed) {
            Err(EngineError::PreflightCancelled)
        } else {
            Ok(())
        }
    };
    let mut checks = vec![
        check_device(
            device.as_ref(),
            device_error.as_deref(),
            show.sample_rate,
            cfg!(windows),
        ),
        check_tracks(&show, device.as_ref().map_or(0, |d| d.inputs)),
    ];

    // ---- signal
    progress(0.0, "Listening");
    let listen_s = u32::try_from(listen.as_secs()).unwrap_or(u32::MAX);
    let levels = match &meters {
        Some(m) => {
            let peaks = listen_peaks(m, listen, cancel, &mut |f| progress(f * 0.6, "Listening"))?;
            let levels = track_levels(&show, &peaks);
            checks.push(check_signal(&levels, listen_s));
            levels
        }
        None => {
            checks.push(Check::warning(
                CheckKind::Signal,
                "Not checked: the device did not open.",
            ));
            Vec::new()
        }
    };
    cancelled()?;

    // ---- drives
    progress(0.6, "Testing the drives");
    let need = bytes_per_second(&show);
    let (planned, from_setlist) = planned_show_s(&show);
    let disks = sysinfo::Disks::new_with_refreshed_list().ok();
    let mut drives = Vec::new();
    let main_recovery = folder.recovery_dir();
    let mut main = drive_facts(DriveRole::Main, folder.root(), disks.as_ref());
    main.write_bytes_per_s = match measure_write(&main_recovery, need, &write_test, cancel) {
        Ok(r) => Some(r),
        Err(e) if cancel.load(Ordering::Relaxed) => return Err(e),
        Err(e) => {
            main.error = Some(format!("The write test failed: {e}"));
            None
        }
    };
    checks.push(check_drive(&main, need, planned, from_setlist, false));
    cancelled()?;
    if let Some(root) = &backup {
        progress(0.75, "Testing the backup drive");
        let name = folder
            .root()
            .file_name()
            .map(|n| n.to_owned())
            .unwrap_or_default();
        let copy = root.join(&name);
        let mut b = drive_facts(DriveRole::Backup, &copy, disks.as_ref());
        if !root.is_dir() {
            b.error = Some(format!(
                "The backup folder {} is not there: is the backup drive connected?",
                root.display()
            ));
        } else {
            match measure_write(&copy.join("Recovery"), need, &write_test, cancel) {
                Ok(r) => b.write_bytes_per_s = Some(r),
                Err(e) if cancel.load(Ordering::Relaxed) => return Err(e),
                Err(e) => b.error = Some(format!("The write test failed: {e}")),
            }
        }
        let same = main.mount.is_some() && main.mount == b.mount;
        checks.push(check_drive(&b, need, planned, from_setlist, same));
        drives.push(main);
        drives.push(b);
    } else {
        drives.push(main);
    }
    cancelled()?;

    // ---- memory and power
    progress(0.9, "Checking memory and power");
    let inputs = device.as_ref().map_or(0, |d| d.inputs);
    let pre_roll = show.pre_roll_s.and_then(|s| {
        pre_roll_plan(s, show.pre_roll_channels(inputs).len(), show.sample_rate).map(|p| p.bytes)
    });
    checks.push(check_memory(pre_roll, free_memory()));
    checks.push(check_power(can_keep_awake(), on_battery()));

    // ---- media and the front end's checks
    let show_folder = show_path.as_deref().and_then(Path::parent);
    if let Some(c) = check_media(&show, show_folder, outputs, &|p| p.is_file()) {
        checks.push(c);
    }
    // The stereo mix runs at the device's rate; without a device, the
    // show's.
    let rate = device.as_ref().map_or(show.sample_rate, |d| d.sample_rate);
    if let Some(c) = check_strips(&show, rate, crate::strip_run::strip_threads()) {
        checks.push(c);
    }
    if let Some(extra) = extra {
        progress(0.95, "Checking the console and ports");
        checks.extend(extra(cancel));
    }
    cancelled()?;
    checks.sort_by_key(|c| c.kind);

    let now = Local::now();
    let result = PreflightResult {
        made_at: now.fixed_offset(),
        show_name: show.name.clone(),
        folder: folder.root().to_path_buf(),
        listen_s,
        checks,
        levels,
        device,
        drives,
    };
    let path = match write_new(
        &folder.reports_dir(),
        &preflight_file_name(now.naive_local()),
        preflight_html(&result).as_bytes(),
    ) {
        Ok(p) => Some(p),
        Err(e) => {
            tracing::warn!("preflight report: {e}");
            None
        }
    };
    progress(1.0, "Done");
    Ok((result, path))
}

/// The highest sample heard on each input while listening for `listen`.
fn listen_peaks(
    meters: &Meters,
    listen: Duration,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f64),
) -> Result<Vec<f32>> {
    let n = meters.channels();
    // Forget what came before.
    for ch in 0..n {
        meters.take_listen_peak(ch);
    }
    let mut peaks = vec![0.0f32; n];
    let start = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(20));
        for (ch, p) in peaks.iter_mut().enumerate() {
            *p = p.max(meters.take_listen_peak(ch));
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(EngineError::PreflightCancelled);
        }
        let t = start.elapsed();
        if t >= listen {
            break;
        }
        progress(t.as_secs_f64() / listen.as_secs_f64().max(1e-3));
    }
    progress(1.0);
    Ok(peaks)
}

/// Removes the write test's file when the test ends, however it ends.
struct RemoveOnDrop(PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

static TEST_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Writes `test.seconds` × [`WRITE_TEST_FACTOR`] × `need` bytes into a new
/// temporary file in `dir` (created if needed), flushes it to the drive and
/// removes it. Returns the bytes per second reached. Stops early (with the
/// rate so far) once it has taken longer than `test.seconds`.
fn measure_write(dir: &Path, need: f64, test: &WriteTest, cancel: &AtomicBool) -> Result<f64> {
    std::fs::create_dir_all(dir).map_err(|e| EngineError::Io(dir.to_path_buf(), e))?;
    let n = TEST_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!("preflight-{}-{n}.tmp", std::process::id()));
    let mut file: Box<dyn TestFile> = match &test.open {
        Some(open) => open(&path),
        None => std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map(|f| Box::new(f) as Box<dyn TestFile>),
    }
    .map_err(|e| EngineError::Io(path.clone(), e))?;
    let _remove = RemoveOnDrop(path.clone());

    let budget = test.seconds.max(0.01);
    let total = (need * WRITE_TEST_FACTOR * budget).ceil().max(1.0) as u64;
    // Not zeros: some file systems store those without writing them.
    let mut chunk = vec![0u8; 1 << 20];
    let mut x = 0x9E37_79B9u32;
    for b in &mut chunk {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        *b = x as u8;
    }
    let start = Instant::now();
    let mut written = 0u64;
    while written < total {
        if cancel.load(Ordering::Relaxed) {
            return Err(EngineError::PreflightCancelled);
        }
        let len = usize::try_from((total - written).min(chunk.len() as u64)).unwrap_or(chunk.len());
        file.write_all(&chunk[..len])
            .map_err(|e| EngineError::Io(path.clone(), e))?;
        written += len as u64;
        if start.elapsed().as_secs_f64() > budget {
            break;
        }
    }
    file.sync().map_err(|e| EngineError::Io(path.clone(), e))?;
    drop(file);
    let secs = start.elapsed().as_secs_f64().max(1e-6);
    Ok(written as f64 / secs)
}

/// The drive a folder is on: its mount point, file system, free space and
/// whether it is a network drive (or one the system does not list).
fn drive_facts(role: DriveRole, path: &Path, disks: Option<&sysinfo::Disks>) -> DriveFacts {
    let mut existing = path;
    while !existing.exists() {
        match existing.parent() {
            Some(p) => existing = p,
            None => break,
        }
    }
    let abs = std::fs::canonicalize(existing)
        .or_else(|_| std::path::absolute(existing))
        .unwrap_or_else(|_| existing.to_path_buf());
    let unc = is_unc(&abs);
    let plain = strip_verbatim(&abs);
    let disk = disks.and_then(|ds| {
        ds.iter()
            .filter(|d| path_starts_with(&plain, d.mount_point()))
            .max_by_key(|d| d.mount_point().as_os_str().len())
    });
    let file_system = disk.map(|d| d.file_system().to_string_lossy().into_owned());
    let network = unc || disk.is_none() || file_system.as_deref().is_some_and(is_network_fs);
    DriveFacts {
        role,
        path: path.to_path_buf(),
        mount: disk.map(|d| d.mount_point().to_path_buf()),
        file_system,
        network,
        free_bytes: fs4::available_space(existing).ok(),
        write_bytes_per_s: None,
        error: None,
    }
}

/// Whether a path is a network share (`\\server\share`, `\\?\UNC\…`).
fn is_unc(p: &Path) -> bool {
    matches!(
        p.components().next(),
        Some(Component::Prefix(x)) if matches!(x.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..))
    )
}

/// `\\?\D:\x` as `D:\x` (Windows' canonical paths), else unchanged.
fn strip_verbatim(p: &Path) -> PathBuf {
    let mut it = p.components();
    match it.next() {
        Some(Component::Prefix(x)) => match x.kind() {
            Prefix::VerbatimDisk(d) => {
                let mut out = PathBuf::from(format!("{}:\\", char::from(d)));
                out.extend(it.filter(|c| !matches!(c, Component::RootDir)));
                out
            }
            _ => p.to_path_buf(),
        },
        _ => p.to_path_buf(),
    }
}

/// Whether `p` is under `mount` (case-insensitive on Windows and macOS).
fn path_starts_with(p: &Path, mount: &Path) -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        let p = p.to_string_lossy().to_lowercase();
        let m = mount.to_string_lossy().to_lowercase();
        Path::new(&p).starts_with(Path::new(&m))
    } else {
        p.starts_with(mount)
    }
}

fn free_memory() -> Option<u64> {
    let mut sys = sysinfo::System::new().ok()?;
    sys.refresh_memory();
    Some(sys.available_memory()).filter(|&m| m > 0)
}

/// Whether the system lets the app keep it awake (FR-46): asks, then lets
/// go at once (holding it while armed and recording comes with the
/// schedule).
fn can_keep_awake() -> std::result::Result<(), String> {
    crate::StayAwake::new("Open Soundcheck MT Preflight").map(drop)
}

/// Whether the computer runs on battery: `None` when it has none or does
/// not say.
fn on_battery() -> Option<bool> {
    let m = starship_battery::Manager::new().ok()?;
    let mut any = false;
    for b in m.batteries().ok()?.flatten() {
        any = true;
        if b.state() == starship_battery::State::Discharging {
            return Some(true);
        }
    }
    any.then_some(false)
}

/// The device check's facts for an open input on the device `info`.
pub fn device_facts(info: &crate::DeviceInfo, input: &crate::InputStream) -> DeviceFacts {
    DeviceFacts {
        host: info.host.clone(),
        name: info.name.clone(),
        sample_rate: input.sample_rate(),
        buffer_frames: input.buffer_frames(),
        inputs: u32::from(input.channels()),
    }
}

/// The newest preflight report in `folder`'s `Reports/`.
pub fn latest_preflight(folder: &RecordingFolder) -> Option<PathBuf> {
    latest_named(folder, "Preflight ")
}

/// Runs [`run_preflight`] on a background thread.
#[derive(Debug)]
pub struct PreflightJob {
    events: Receiver<PreflightEvent>,
    cancel: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl PreflightJob {
    /// Starts Preflight.
    pub fn spawn(req: PreflightRequest) -> Result<Self> {
        let (tx, rx) = unbounded();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let thread = std::thread::Builder::new()
            .name("osmt-preflight".into())
            .spawn(move || {
                let mut last = -1.0f64;
                let r = run_preflight(req, &flag, &mut |d, step| {
                    if d - last >= 0.01 || d >= 1.0 {
                        last = d;
                        let _ = tx.send(PreflightEvent::Progress(d, step.to_owned()));
                    }
                });
                if let Err(e) = &r {
                    tracing::warn!("preflight: {e}");
                }
                let _ = tx.send(PreflightEvent::Done(r.map(Box::new)));
            })
            .map_err(|e| EngineError::Backend(format!("preflight thread: {e}")))?;
        Ok(PreflightJob {
            events: rx,
            cancel,
            thread: Some(thread),
        })
    }

    /// Progress and the result.
    pub fn events(&self) -> &Receiver<PreflightEvent> {
        &self.events
    }

    /// Asks it to stop: its test file is removed and no report is written.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Drop for PreflightJob {
    fn drop(&mut self) {
        self.cancel();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verbatim_and_unc_paths() {
        if cfg!(windows) {
            assert_eq!(
                strip_verbatim(Path::new(r"\\?\D:\Shows\x")),
                PathBuf::from(r"D:\Shows\x")
            );
            assert!(is_unc(Path::new(r"\\server\share\x")));
            assert!(is_unc(Path::new(r"\\?\UNC\server\share\x")));
            assert!(!is_unc(Path::new(r"D:\x")));
            assert!(path_starts_with(Path::new(r"d:\Shows"), Path::new(r"D:\")));
        } else {
            assert!(path_starts_with(
                Path::new("/Volumes/Show/x"),
                Path::new("/Volumes/Show")
            ));
            assert!(!path_starts_with(
                Path::new("/Volumes/Showx"),
                Path::new("/Volumes/Show")
            ));
        }
    }
}
