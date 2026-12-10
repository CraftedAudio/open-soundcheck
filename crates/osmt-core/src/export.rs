// SPDX-License-Identifier: GPL-3.0-or-later

//! Export model (FR-16, FR-24): the sections a selection or a batch export
//! covers, the tracks that have audio there, and the export folder and file
//! names. Writing the stems is the engine's job.
//!
//! ```text
//! <recording folder>/Exports/Song 1/Kick In_Song 1.wav …
//! ```

use std::io;
use std::path::PathBuf;

use crate::error::{io_err, CoreError, Result};
use crate::folder::RecordingFolder;
use crate::naming::sanitize;
use crate::session::Session;

/// Longest export file name we produce, in bytes (common file-system limit
/// is 255).
const MAX_FILE_NAME_BYTES: usize = 250;

/// A range of the session timeline to export, with an optional name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportSection {
    /// Export name (folder name and file-name suffix). `None` or an empty
    /// name gets the next free `Export NNN`.
    pub name: Option<String>,
    /// First timeline sample.
    pub start: u64,
    /// One past the last timeline sample.
    pub end: u64,
}

/// An export folder claimed on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportDir {
    /// Final export name, as used for the folder and the file names.
    pub name: String,
    /// Absolute folder path (already created, empty).
    pub dir: PathBuf,
}

impl Session {
    /// Name of a marker exactly at timeline position `pos` (the lowest
    /// marker ID if several are there), for the default export name.
    pub fn marker_name_at(&self, pos: u64) -> Option<&str> {
        self.markers
            .iter()
            .filter(|m| self.marker_timeline_position(m) == Some(pos))
            .min_by_key(|m| m.id)
            .map(|m| m.name.as_str())
    }

    /// Every marker-to-marker section, for batch export (FR-16): from each
    /// marker to the next one, the last one running to the end of the
    /// timeline. The part before the first marker is not a section. Named
    /// after the marker at the section start.
    pub fn marker_sections(&self) -> Vec<ExportSection> {
        let end = self.timeline_length();
        let marks = self.marker_positions();
        marks
            .iter()
            .enumerate()
            .filter_map(|(i, &start)| {
                let stop = marks.get(i + 1).copied().unwrap_or(end);
                (start < stop).then(|| ExportSection {
                    name: self.marker_name_at(start).map(str::to_owned),
                    start,
                    end: stop,
                })
            })
            .collect()
    }

    /// Tracks that have audio in `[start, end)`: a file in a take
    /// overlapping the range, and still in the show. In track order (FR-16:
    /// one stem per track with audio in the range; mute and solo do not
    /// matter).
    pub fn tracks_with_audio(&self, start: u64, end: u64) -> Vec<u32> {
        self.show
            .tracks()
            .iter()
            .map(|t| t.id)
            .filter(|&id| {
                self.takes.iter().any(|t| {
                    t.start_sample < end
                        && t.start_sample + t.length_samples > start
                        && t.files.iter().any(|f| f.track_id == id)
                })
            })
            .collect()
    }
}

/// `Export NNN` (at least three digits).
pub fn numbered_export_name(n: u32) -> String {
    format!("Export {n:03}")
}

/// Stem file name: `<track stem>_<export name>.wav`, e.g.
/// `Kick In_Song 1.wav`. The track part is shortened if the whole name
/// would be too long for the file system.
pub fn export_file_name(track_stem: &str, export_name: &str) -> String {
    let suffix = format!("_{export_name}.wav");
    let room = MAX_FILE_NAME_BYTES.saturating_sub(suffix.len()).max(1);
    let mut stem = track_stem;
    if stem.len() > room {
        let mut end = room;
        while !stem.is_char_boundary(end) {
            end -= 1;
        }
        stem = &stem[..end];
    }
    format!("{stem}{suffix}")
}

/// Text for a stem's BWF `bext` description.
pub fn export_bext_description(track_name: &str, export_name: &str) -> String {
    format!("{track_name} - {export_name}")
}

/// Longest export name, so `<track>_<name>.wav` still fits.
const MAX_EXPORT_NAME_BYTES: usize = 120;

impl RecordingFolder {
    /// The name a new export would get by default: the next `Export NNN`
    /// with no folder yet (not claimed).
    pub fn next_export_name(&self) -> String {
        let dir = self.exports_dir();
        (1u32..)
            .map(numbered_export_name)
            .find(|n| !dir.join(n).exists())
            .unwrap_or_else(|| numbered_export_name(u32::MAX))
    }

    /// Claims a new folder under `Exports/` (FR-16) and returns it.
    ///
    /// The name is sanitized like a track name. An empty or missing name
    /// gets the next free `Export NNN`. If the folder already exists, a
    /// suffix is added (`Song 1 2`): an existing export is never written
    /// into. Creating the folder is what claims the name.
    pub fn create_export_dir(&self, name: Option<&str>) -> Result<ExportDir> {
        let exports = self.exports_dir();
        std::fs::create_dir_all(&exports).map_err(io_err(&exports))?;
        let base = name.map(sanitize).map(|s| shorten(&s)).unwrap_or_default();
        let mut k = 1u32;
        loop {
            let name = match (base.is_empty(), k) {
                (true, _) => numbered_export_name(k),
                (false, 1) => base.clone(),
                (false, _) => format!("{base} {k}"),
            };
            let dir = exports.join(&name);
            match std::fs::create_dir(&dir) {
                Ok(()) => return Ok(ExportDir { name, dir }),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    k = k.checked_add(1).ok_or(CoreError::ExportNamesExhausted)?;
                }
                Err(e) => return Err(io_err(&dir)(e)),
            }
        }
    }
}

fn shorten(s: &str) -> String {
    if s.len() <= MAX_EXPORT_NAME_BYTES {
        return s.to_owned();
    }
    let mut end = MAX_EXPORT_NAME_BYTES;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    sanitize(&s[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::show::ShowConfig;
    use crate::{Take, TakeFile};

    fn take(id: u32, start: u64, len: u64, tracks: &[u32]) -> Take {
        Take {
            id,
            name: None,
            started_at: "2026-12-05T20:01:13Z".into(),
            start_sample: start,
            length_samples: len,
            folder: format!("Audio/T{id:03}"),
            spliced: id > 1,
            pre_roll_samples: 0,
            files: tracks
                .iter()
                .map(|&t| TakeFile {
                    track_id: t,
                    file: format!("T{t}_{id:03}.wav"),
                    stats: None,
                })
                .collect(),
        }
    }

    fn session() -> Session {
        let mut s = Session::new(ShowConfig::new("x", 4).unwrap(), None);
        s.add_take(take(1, 0, 1000, &[1, 2]));
        s.add_take(take(2, 1000, 1000, &[1, 2, 3]));
        s
    }

    #[test]
    fn sections_run_marker_to_marker_and_last_to_the_end() {
        let mut s = session();
        assert!(s.marker_sections().is_empty());
        s.add_marker(1, 200, "Song 1").unwrap();
        s.add_marker(2, 100, "Song 2").unwrap(); // timeline 1100
        s.add_marker(1, 200, "Same spot").unwrap();
        let sec = s.marker_sections();
        assert_eq!(
            sec,
            vec![
                ExportSection {
                    name: Some("Song 1".into()),
                    start: 200,
                    end: 1100
                },
                ExportSection {
                    name: Some("Song 2".into()),
                    start: 1100,
                    end: 2000
                },
            ]
        );
        assert_eq!(s.marker_name_at(1100), Some("Song 2"));
        assert_eq!(s.marker_name_at(1101), None);
        // A marker at the very end makes no empty section.
        s.add_marker(2, 1000, "End").unwrap();
        assert_eq!(s.marker_sections().len(), 2);
    }

    #[test]
    fn only_tracks_with_audio_in_the_range() {
        let s = session();
        assert_eq!(s.tracks_with_audio(0, 1000), [1, 2]);
        assert_eq!(s.tracks_with_audio(999, 1001), [1, 2, 3]);
        assert_eq!(s.tracks_with_audio(1000, 2000), [1, 2, 3]);
        assert!(s.tracks_with_audio(2000, 3000).is_empty());
    }

    #[test]
    fn file_names() {
        assert_eq!(export_file_name("Kick In", "Song 1"), "Kick In_Song 1.wav");
        let long = export_file_name(&"é".repeat(100), &"x".repeat(120));
        assert!(long.len() <= MAX_FILE_NAME_BYTES, "{}", long.len());
        assert!(long.ends_with(&format!("_{}.wav", "x".repeat(120))));
        assert_eq!(export_bext_description("Vocal", "Song 1"), "Vocal - Song 1");
    }

    #[test]
    fn export_dirs_are_new_and_never_reused() {
        let root = std::env::temp_dir().join(format!("osmt-core-export-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let f = RecordingFolder::create(&root).unwrap();
        assert_eq!(f.next_export_name(), "Export 001");
        let a = f.create_export_dir(None).unwrap();
        assert_eq!(a.name, "Export 001");
        assert_eq!(f.next_export_name(), "Export 002");
        assert_eq!(f.create_export_dir(Some("  ")).unwrap().name, "Export 002");
        let s1 = f.create_export_dir(Some("Song: 1")).unwrap();
        assert_eq!(s1.name, "Song- 1");
        assert!(s1.dir.is_dir());
        assert_eq!(
            f.create_export_dir(Some("Song: 1")).unwrap().name,
            "Song- 1 2"
        );
        let long = f.create_export_dir(Some(&"y".repeat(300))).unwrap();
        assert_eq!(long.name.len(), MAX_EXPORT_NAME_BYTES);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
