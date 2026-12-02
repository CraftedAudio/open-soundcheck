// SPDX-License-Identifier: GPL-3.0-or-later
//! Embeds the application icon and version info into the Windows `.exe`,
//! so Explorer, the taskbar and shortcuts show the app icon (NFR-06).

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../assets/icon.ico");
    #[cfg(windows)]
    windows_resources();
}

/// Adds the icon and file properties when the target is Windows.
#[cfg(windows)]
fn windows_resources() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = winresource::WindowsResource::new();
    res.set_icon("../../assets/icon.ico")
        // "Crafted Audio" is a trademark, not licensed under the GPL
        // (TRADEMARKS.md): replace it in a modified version you distribute.
        .set("CompanyName", "Crafted Audio")
        .set("ProductName", "Open Soundcheck MT")
        .set("FileDescription", "Open Soundcheck MT")
        .set("OriginalFilename", "Open Soundcheck MT.exe")
        .set(
            "LegalCopyright",
            "Copyright (C) Crafted Audio and contributors. GPL-3.0-or-later.",
        );
    // A missing resource compiler is a build error: a release without the
    // icon should not pass unnoticed.
    if let Err(e) = res.compile() {
        panic!("could not embed the Windows icon and version info: {e}");
    }
}
