<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# Building Open Soundcheck MT

How to build, test and release the app from source. To use the app, download a release instead: see the [README](../README.md).

## Workspace

| Crate | Purpose |
| --- | --- |
| `crates/osmt-core` | Show config and session model, naming and take rules. No audio deps. |
| `crates/osmt-wav` | WAV / BWF / RF64 writer and reader. No audio deps. |
| `crates/osmt-engine` | Audio devices (cpal), ring buffers, disk threads, transport, fake test device. |
| `crates/osmt-cli` | Headless binary `osmt-cli`: devices, meter, record, play, export, console and MIDI tools ([CLI.md](CLI.md)). |
| `crates/osmt-app` | Desktop GUI "Open Soundcheck MT" (eframe/egui). |
| `crates/osmt-remote` | Remote control over OSC and a phone web page, and MIDI input: servers, phone page, network addresses and QR code. No audio or GUI deps. |
| `crates/osmt-console` | Console channel names and scene recalls: CSV, Behringer X32/M32 and Wing, Yamaha, Allen & Heath. Read-only. No audio or GUI deps. |

## Building

You need stable Rust 1.95 or newer (see [rustup.rs](https://rustup.rs)).

```sh
cargo build --workspace
cargo test --workspace
cargo run -p osmt-app --release      # the desktop app; the "Fake" host needs no audio hardware
```

The first build downloads [VST_Craft](https://github.com/CraftedAudio/VST_Craft) at its tag `v0.2.0` from GitHub, for the channel strips' DSP (`breakers_dsp`, FR-48).

[`SPEC.md`](../SPEC.md) is the specification, [`CLAUDE.md`](../CLAUDE.md) the working rules for this repository, and [`decisions.md`](decisions.md) the log of design decisions.

### Linux

```sh
sudo apt-get install libasound2-dev libjack-jackd2-dev   libxkbcommon-dev libgl1-mesa-dev libwayland-dev libx11-dev libxcursor-dev libxrandr-dev libxi-dev
```

The last line is for the GUI (`osmt-app`).

### Windows (ASIO)

Every Windows build includes ASIO (FR-01), so building on Windows needs:

1. **LLVM/Clang** for bindgen: `winget install LLVM.LLVM`, or a release from <https://github.com/llvm/llvm-project/releases>. The default install folder (`C:\Program Files\LLVM\bin`) is found automatically; for another folder, set `LIBCLANG_PATH`.
2. **The Steinberg ASIO SDK.** cpal's `asio-sys` build script downloads it on the first build. To use a copy you downloaded from <https://www.steinberg.net/asiosdk>, set `CPAL_ASIO_DIR` to the unzipped folder (the one containing `common\asio.h`).

ASIO is the default host whenever an ASIO driver is installed; WASAPI is the fallback.

The ASIO SDK is not part of this repository. Windows releases use it under its GPLv3 option and include its license (`ASIO-SDK-LICENSE.txt`); the SDK source used for a release is attached to it as `asio-sdk-source.zip`. ASIO is a trademark and software of Steinberg Media Technologies GmbH.

## Release builds

The [Release workflow](../.github/workflows/release.yml) builds the Windows zip (ASIO), a universal macOS app and a Linux AppImage, plus the third-party license notices ([`about.toml`](../about.toml)). It runs by hand only (Actions → Release → Run workflow). Without *Create draft release* it builds a release candidate whose packages stay as workflow artifacts. With it, from `main`, it also creates a draft GitHub Release `v<workspace version>` for that commit, which the maintainer signs and publishes; publishing creates the tag. Pushing a tag does not start a release. The app icon is drawn by [`assets/make_icon.py`](../assets/make_icon.py); on Windows, the `build.rs` of `osmt-app` and `osmt-cli` embeds it in both `.exe` files.

## User manual

[`docs/manual/OpenSoundcheckMT-Manual.pdf`](manual/OpenSoundcheckMT-Manual.pdf) is built from the real app. The release packages bundle it (next to the Windows exe, in the macOS app's `Resources`, in the AppImage's `usr/share/doc/osmt`). To rebuild it after a UI change (needs Python with Pillow and ReportLab, and the [Inter](https://github.com/rsms/inter/releases) and DejaVu Sans Mono fonts in one folder):

```sh
cargo run --release -p osmt-app --example manual_shots -- <work dir> <shots dir>   # screenshots of an 18-track demo show
python docs/manual/make_images.py <shots dir> <font dir>                            # crops, window tour
python docs/manual/build_manual.py <font dir>                                       # the PDF
```

## README screenshots

The README's images come from the same script in its `readme` scenario: a fuller show with a setlist, Go, pre-roll, auto-markers, a backup copy, a click and a backing track on play tracks, a base mix and section mixes; it also shoots the mixer, the stereo mix window and a grab preview. Run it from an empty folder, since the status bar shows the recording folder's path:

```sh
cargo build --release -p osmt-app --example manual_shots
cd <empty folder>
<repo>/target/release/examples/manual_shots Shows shots readme
python <repo>/assets/screenshots/make_readme_images.py shots
```

The two phone pages are headless-browser shots of the real page served by `remote_demo`, saved into the same `shots` folder; the steps are at the top of [`make_readme_images.py`](../assets/screenshots/make_readme_images.py). The page opens on a given tab with `#page=show` or `#page=playback` in its address.

## Checks run in CI

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check licenses bans sources
```
