# Decisions

Decisions made by the maintainers during development, newest last. `SPEC.md` stays the source of truth. Entries here record how open questions and ambiguities were resolved, and why.

| Date | Decision | Reason |
| --- | --- | --- |
| 2026-11-30 | Maximum track count is **256** (FR-19: 1 to 256). | FR-19 and CLAUDE.md both say 1–256. This settles the SPEC open question "128 or 256?" in favour of large MADI rigs. NFR-02's 128 ch throughput target is unchanged. |
| 2026-11-30 | Default sample format is **24-bit PCM** (`pcm24`); 32-bit float is optional. | Settles the SPEC open question as CLAUDE.md already specifies: smaller files, and it is what most DAWs expect. |
| 2026-11-30 | `osmt-app` has no eframe/egui dependency until Milestone 7. | Keeps the scaffold and engine milestones quick to build. The GUI is not needed before M7. |
| 2026-11-30 | Minimum supported Rust version is **1.85** (`rust-version` in the workspace). CI uses latest stable. | Matches cpal 0.18's MSRV. This is recent enough without pinning contributors to the newest toolchain. |
| 2026-11-30 | All commits in this repository are authored and committed as the **CraftedAudio-dev** account. The maintainer creates the GitHub repo and pushes. | Maintainer instruction. |
| 2026-11-30 | **ASIO temporarily opt-in** (temporary exception to FR-01 and CLAUDE.md "ASIO"). `osmt-engine` has an `asio` feature, off by default. Windows CI builds without ASIO (`OSMT_ASIO: "false"` in `ci.yml`), and the ASIO host test runs only with the feature. To be made unconditional on Windows again no later than Milestone 4, whose acceptance needs ASIO meters. | Maintainer decision: proceed while the GitHub repo is being set up and ASIO is untested. It also lets local Windows builds work without LLVM and the ASIO SDK. |
| 2026-11-30 | Windows CI downloads the ASIO SDK from Steinberg at build time into `CPAL_ASIO_DIR`. A Windows-only test (`osmt-engine::asio_host_compiled_in`) fails if the ASIO host is missing. | FR-01 requires ASIO in every Windows build, and the SDK must not be committed to the repo. |
