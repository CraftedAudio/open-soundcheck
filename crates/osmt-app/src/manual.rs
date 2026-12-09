// SPDX-License-Identifier: GPL-3.0-or-later

//! Help → User manual: finds the bundled PDF and opens it in the system's
//! default PDF viewer.
//!
//! Where release packages put it (`.github/workflows/release.yml`):
//! - Windows zip: next to `Open Soundcheck MT.exe`.
//! - macOS: `Open Soundcheck MT.app/Contents/Resources/`.
//! - Linux AppImage: `usr/share/doc/osmt/` (the exe is in `usr/bin/`).
//!
//! Development builds also find `docs/manual/` in the source tree.

use std::path::{Path, PathBuf};

/// File name of the user manual.
pub const MANUAL_FILE: &str = "OpenSoundcheckMT-Manual.pdf";

/// Places to look for the manual, given the folder of the running exe.
pub fn candidates(exe_dir: &Path) -> Vec<PathBuf> {
    vec![
        exe_dir.join(MANUAL_FILE),
        exe_dir.join("../Resources").join(MANUAL_FILE),
        exe_dir.join("../share/doc/osmt").join(MANUAL_FILE),
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/manual")
            .join(MANUAL_FILE),
    ]
}

/// The bundled manual, if it can be found.
pub fn find() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    candidates(dir).into_iter().find(|p| p.is_file())
}

/// Opens the manual in the default PDF viewer. The error says where it
/// was looked for.
pub fn open() -> Result<PathBuf, String> {
    let Some(path) = find() else {
        let dir = std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(Path::to_path_buf))
            .unwrap_or_default();
        return Err(format!(
            "The user manual ({MANUAL_FILE}) was not found next to the app ({}).",
            dir.display()
        ));
    };
    open_with_default_app(&path)
        .map(|()| path.clone())
        .map_err(|e| format!("Could not open {}: {e}", path.display()))
}

pub(crate) fn open_with_default_app(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    let mut cmd = std::process::Command::new("explorer");
    #[cfg(target_os = "macos")]
    let mut cmd = std::process::Command::new("open");
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = std::process::Command::new("xdg-open");
    // The viewer runs on its own; the child handle is not needed.
    cmd.arg(path).spawn().map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looks_next_to_the_exe_in_the_bundle_and_in_the_source_tree() {
        let c = candidates(Path::new("app/bin"));
        assert_eq!(c[0], Path::new("app/bin").join(MANUAL_FILE));
        assert!(c[1].ends_with(Path::new("Resources").join(MANUAL_FILE)));
        assert!(c[2].ends_with(Path::new("share/doc/osmt").join(MANUAL_FILE)));
        assert!(c[3].ends_with(Path::new("docs/manual").join(MANUAL_FILE)));
    }
}
