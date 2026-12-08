// SPDX-License-Identifier: GPL-3.0-or-later

//! Audio hosts and devices (FR-01, FR-02).
//!
//! Hosts are named by their cpal name ("ASIO", "WASAPI", "CoreAudio",
//! "ALSA", "JACK") plus "Fake" with the `fake-device` feature. On Windows
//! with ASIO compiled in, ASIO is the default host whenever an ASIO driver is
//! installed; otherwise the platform default is used.

use cpal::traits::{DeviceTrait, HostTrait};

use crate::error::{EngineError, Result};

/// Sample rates probed and reported for each device.
pub const STANDARD_RATES: [u32; 6] = [44_100, 48_000, 88_200, 96_000, 176_400, 192_000];

/// An audio host API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostInfo {
    /// Host name, e.g. "ASIO".
    pub name: String,
    /// Whether this is the host the app uses by default.
    pub is_default: bool,
}

/// What a device offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    /// Host the device belongs to.
    pub host: String,
    /// Position in the host's device list (stable while the hardware is unchanged).
    pub index: usize,
    /// Device name (for ASIO, the driver name).
    pub name: String,
    /// Maximum input channels.
    pub input_channels: u16,
    /// Maximum output channels.
    pub output_channels: u16,
    /// Standard sample rates the device supports.
    pub sample_rates: Vec<u32>,
    /// The device's default input sample rate, if known.
    pub default_sample_rate: Option<u32>,
    /// Whether the host reports this as its default input device.
    pub is_default_input: bool,
}

/// A device ready to open streams on.
pub struct Device {
    /// What the device offers.
    pub info: DeviceInfo,
    pub(crate) inner: DeviceInner,
}

pub(crate) enum DeviceInner {
    Cpal(cpal::Device),
    #[cfg(feature = "fake-device")]
    Fake(crate::fake::FakeConfig),
}

impl std::fmt::Debug for Device {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Device")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "fake-device")]
impl Device {
    /// A fake device with the given settings (`fake-device` feature).
    pub fn fake(cfg: crate::fake::FakeConfig) -> Self {
        Device {
            info: fake_info(&cfg),
            inner: DeviceInner::Fake(cfg),
        }
    }
}

#[cfg(feature = "fake-device")]
fn fake_info(cfg: &crate::fake::FakeConfig) -> DeviceInfo {
    DeviceInfo {
        host: crate::fake::FAKE_HOST.to_owned(),
        index: 0,
        name: cfg.name.clone(),
        input_channels: cfg.channels,
        output_channels: cfg.channels,
        sample_rates: vec![44_100, 48_000, 96_000],
        default_sample_rate: Some(cfg.sample_rate),
        is_default_input: true,
    }
}

/// Serializes calls into the real audio hosts (device lists, driver checks,
/// stream creation, the ASIO control panel). ASIO drivers and asio-sys's
/// driver loading are not thread-safe: two threads enumerating ASIO drivers
/// at once can corrupt the heap. Never taken in the audio callback (NFR-01).
static HOST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Takes [`HOST_LOCK`]. Not re-entrant: hold it only around one host call.
pub(crate) fn host_lock() -> std::sync::MutexGuard<'static, ()> {
    // The lock guards no data, so a panic while it was held leaves nothing
    // inconsistent; recover from poisoning.
    HOST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Name of the host used by default (FR-01).
pub fn default_host_name() -> String {
    #[cfg(windows)]
    if asio_has_drivers() {
        return cpal::HostId::Asio.name().to_owned();
    }
    cpal::default_host().id().name().to_owned()
}

/// Whether any ASIO driver is installed.
#[cfg(windows)]
pub fn asio_has_drivers() -> bool {
    let _host = host_lock();
    cpal::host_from_id(cpal::HostId::Asio)
        .ok()
        .and_then(|h| h.devices().ok())
        .is_some_and(|mut d| d.next().is_some())
}

/// All hosts compiled into this build, with the default marked.
pub fn list_hosts() -> Vec<HostInfo> {
    let default = default_host_name();
    #[allow(unused_mut)]
    let mut hosts: Vec<HostInfo> = cpal::available_hosts()
        .into_iter()
        .map(|id| HostInfo {
            name: id.name().to_owned(),
            is_default: id.name() == default,
        })
        .collect();
    #[cfg(feature = "fake-device")]
    hosts.push(HostInfo {
        name: crate::fake::FAKE_HOST.to_owned(),
        is_default: false,
    });
    hosts
}

fn cpal_host(name: &str) -> Result<cpal::Host> {
    let id = cpal::available_hosts()
        .into_iter()
        .find(|id| id.name().eq_ignore_ascii_case(name))
        .ok_or_else(|| EngineError::UnknownHost(name.to_owned()))?;
    Ok(cpal::host_from_id(id)?)
}

#[cfg(feature = "fake-device")]
fn is_fake(host: &str) -> bool {
    host.eq_ignore_ascii_case(crate::fake::FAKE_HOST)
}

/// Lists a host's devices with their channel counts and sample rates.
/// Devices whose details cannot be read are listed with zero channels.
pub fn list_devices(host: &str) -> Result<Vec<DeviceInfo>> {
    #[cfg(feature = "fake-device")]
    if is_fake(host) {
        return Ok(vec![fake_info(&crate::fake::FakeConfig::default())]);
    }
    Ok(cpal_devices(host)?.into_iter().map(|d| d.info).collect())
}

fn cpal_devices(host_name: &str) -> Result<Vec<Device>> {
    let _host = host_lock();
    let host = cpal_host(host_name)?;
    // Some hosts (e.g. WASAPI) return the default input as a handle that
    // follows the system default and never compares equal to a specific
    // device, so match by device ID, then by name.
    let default_in = host.default_input_device();
    let default_id = default_in.as_ref().and_then(|d| d.id().ok());
    let default_name = default_in
        .as_ref()
        .and_then(|d| d.description().ok())
        .map(|d| d.name().to_owned());
    let host_label = host.id().name().to_owned();
    let mut devices: Vec<Device> = host
        .devices()?
        .enumerate()
        .map(|(index, dev)| {
            let is_default = default_in.as_ref() == Some(&dev)
                || (default_id.is_some() && dev.id().ok() == default_id);
            Device {
                info: describe(&host_label, index, &dev, is_default),
                inner: DeviceInner::Cpal(dev),
            }
        })
        .collect();
    if !devices.iter().any(|d| d.info.is_default_input) {
        if let Some(name) = default_name {
            if let Some(d) = devices
                .iter_mut()
                .find(|d| d.info.input_channels > 0 && d.info.name == name)
            {
                d.info.is_default_input = true;
            }
        }
    }
    Ok(devices)
}

fn describe(host: &str, index: usize, dev: &cpal::Device, is_default_input: bool) -> DeviceInfo {
    let name = dev
        .description()
        .map(|d| d.name().to_owned())
        .unwrap_or_else(|_| format!("<device {index}>"));
    let inputs: Vec<_> = dev
        .supported_input_configs()
        .map(|c| c.collect())
        .unwrap_or_default();
    let outputs: Vec<_> = dev
        .supported_output_configs()
        .map(|c| c.collect())
        .unwrap_or_default();
    let max_ch =
        |r: &[cpal::SupportedStreamConfigRange]| r.iter().map(|c| c.channels()).max().unwrap_or(0);
    let (input_channels, output_channels) = (max_ch(&inputs), max_ch(&outputs));
    let probe = if inputs.is_empty() { &outputs } else { &inputs };
    let sample_rates = STANDARD_RATES
        .into_iter()
        .filter(|&r| probe.iter().any(|c| c.contains_rate(r)))
        .collect();
    DeviceInfo {
        host: host.to_owned(),
        index,
        name,
        input_channels,
        output_channels,
        sample_rates,
        default_sample_rate: dev.default_input_config().ok().map(|c| c.sample_rate()),
        is_default_input,
    }
}

/// The host for a stereo mix on another device (FR-39): the default host,
/// except on Windows with an ASIO default, where only one ASIO driver can
/// run at a time: then WASAPI, the computer's normal output.
pub fn stereo_default_host() -> String {
    let host = default_host_name();
    if host == "ASIO" {
        "WASAPI".to_owned()
    } else {
        host
    }
}

/// Finds an output device for the stereo mix (FR-39). `host` defaults to
/// [`stereo_default_host`]; `device` is a list index or a name (exact,
/// then a unique substring, ignoring case); without it the host's default
/// output device.
pub fn open_output_device(host: Option<&str>, device: Option<&str>) -> Result<Device> {
    let host = host.map_or_else(stereo_default_host, str::to_owned);
    #[cfg(feature = "fake-device")]
    if is_fake(&host) {
        return Ok(Device::fake(crate::fake::FakeConfig::default()));
    }
    let default_name = {
        let _lock = host_lock();
        let h = cpal_host(&host)?;
        h.default_output_device()
            .and_then(|d| d.description().ok())
            .map(|d| d.name().to_owned())
    };
    let devices: Vec<Device> = cpal_devices(&host)?
        .into_iter()
        .filter(|d| d.info.output_channels >= 2)
        .collect();
    let not_found = |q: &str| EngineError::UnknownDevice(q.to_owned(), host.clone());
    let pos = match device {
        Some(q) => {
            let ql = q.to_lowercase();
            q.parse::<usize>()
                .ok()
                .and_then(|i| devices.iter().position(|d| d.info.index == i))
                .or_else(|| {
                    devices
                        .iter()
                        .position(|d| d.info.name.to_lowercase() == ql)
                })
                .or_else(|| {
                    let mut hits = devices
                        .iter()
                        .enumerate()
                        .filter(|(_, d)| d.info.name.to_lowercase().contains(&ql));
                    match (hits.next(), hits.next()) {
                        (Some((i, _)), None) => Some(i),
                        _ => None,
                    }
                })
                .ok_or_else(|| not_found(q))?
        }
        None => default_name
            .and_then(|n| devices.iter().position(|d| d.info.name == n))
            .or(if devices.is_empty() { None } else { Some(0) })
            .ok_or_else(|| not_found("default output"))?,
    };
    devices
        .into_iter()
        .nth(pos)
        .ok_or_else(|| not_found("default output"))
}

/// Finds a device. `host` defaults to [`default_host_name`]. `device` is a
/// list index or a name (exact, then a unique substring, ignoring case);
/// without it the host's default input device is used, else the first device
/// with inputs.
pub fn open_device(host: Option<&str>, device: Option<&str>) -> Result<Device> {
    let host = host.map_or_else(default_host_name, str::to_owned);
    #[cfg(feature = "fake-device")]
    if is_fake(&host) {
        return Ok(Device::fake(crate::fake::FakeConfig::default()));
    }
    let devices = cpal_devices(&host)?;
    let not_found = |q: &str| EngineError::UnknownDevice(q.to_owned(), host.clone());
    let pos = match device {
        Some(q) => if let Ok(i) = q.parse::<usize>() {
            (i < devices.len()).then_some(i)
        } else {
            let ql = q.to_lowercase();
            devices
                .iter()
                .position(|d| d.info.name.to_lowercase() == ql)
                .or_else(|| {
                    let mut hits = devices
                        .iter()
                        .enumerate()
                        .filter(|(_, d)| d.info.name.to_lowercase().contains(&ql));
                    match (hits.next(), hits.next()) {
                        (Some((i, _)), None) => Some(i),
                        _ => None,
                    }
                })
        }
        .ok_or_else(|| not_found(q))?,
        None => devices
            .iter()
            .position(|d| d.info.is_default_input)
            .or_else(|| devices.iter().position(|d| d.info.input_channels > 0))
            .ok_or_else(|| EngineError::NoInputDevice(host.clone()))?,
    };
    devices
        .into_iter()
        .nth(pos)
        .ok_or_else(|| EngineError::NoInputDevice(host.clone()))
}
