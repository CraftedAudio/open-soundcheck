// SPDX-License-Identifier: GPL-3.0-or-later

//! The ASIO driver's control panel (FR-01).
//!
//! cpal's asio-sys does not expose the SDK's `ASIOControlPanel()`, but it
//! compiles the SDK's `asio.cpp`, which defines it, into the static library
//! it links. This calls that function directly instead of forking asio-sys
//! (docs/decisions.md). The function acts on the SDK's one loaded driver,
//! which is the driver of the device's open stream: ASIO allows only one
//! loaded driver at a time, and asio-sys keeps it loaded while a stream
//! exists.
#![allow(unsafe_code)] // the one FFI call below; see the SAFETY comment

use crate::{Device, EngineError, Result};

/// Name of the ASIO host.
const ASIO_HOST: &str = "ASIO";

/// `ASE_OK` and `ASE_NotPresent` from the SDK's `asio.h`.
const ASE_OK: i32 = 0;
const ASE_NOT_PRESENT: i32 = -1000;

#[cfg(target_env = "msvc")]
extern "C" {
    // `ASIOError ASIOControlPanel(void)` from the SDK's common/asio.h, a C++
    // function, so its MSVC-decorated name (`long __cdecl (void)`).
    // `ASIOError` is `long`, 32 bits on Windows.
    #[link_name = "?ASIOControlPanel@@YAJXZ"]
    fn asio_control_panel() -> i32;
}

/// Opens the driver's own settings window for an ASIO `device`, whose
/// input stream must be open (the app keeps one open while a device is
/// selected). Most drivers show it without blocking. Changing the buffer
/// size or sample rate there makes the driver ask for a reset, which ends
/// the open streams; they must then be reopened.
pub fn open_asio_control_panel(device: &Device) -> Result<()> {
    if !device.info.host.eq_ignore_ascii_case(ASIO_HOST) {
        return Err(EngineError::UnsupportedConfig(format!(
            "{} is not an ASIO device",
            device.info.name
        )));
    }
    let code = {
        let _host = crate::device::host_lock();
        call_control_panel()
    };
    match code {
        ASE_OK => Ok(()),
        ASE_NOT_PRESENT => Err(EngineError::Backend(
            "no ASIO driver is loaded (open the device's input first)".into(),
        )),
        code => Err(EngineError::Backend(format!(
            "the ASIO driver's control panel returned error {code}"
        ))),
    }
}

#[cfg(target_env = "msvc")]
fn call_control_panel() -> i32 {
    // SAFETY: the function takes no arguments and returns an integer. It
    // checks the SDK's global driver pointer itself and returns
    // ASE_NotPresent when no driver is loaded; otherwise it forwards to the
    // loaded driver's COM `controlPanel()` method, which asio-sys keeps
    // valid while a stream holds the driver. The symbol is defined in the
    // static library asio-sys links into every Windows build.
    unsafe { asio_control_panel() }
}

#[cfg(not(target_env = "msvc"))]
fn call_control_panel() -> i32 {
    // Only MSVC builds are supported on Windows (asio-sys builds the SDK with
    // the MSVC toolchain there); report the panel as unavailable otherwise.
    ASE_NOT_PRESENT
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Not an ASIO device: refused before any driver call. (Linking this
    /// test binary also proves the SDK symbol resolves.)
    #[test]
    fn non_asio_devices_are_refused() {
        let dev = Device::fake(crate::FakeConfig::default());
        assert!(matches!(
            open_asio_control_panel(&dev),
            Err(EngineError::UnsupportedConfig(_))
        ));
    }
}
