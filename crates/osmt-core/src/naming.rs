// SPDX-License-Identifier: GPL-3.0-or-later

//! File and folder names for takes (SPEC "Data formats", FR-05).

use std::collections::{HashMap, HashSet};

use crate::show::{default_track_name, ShowConfig};

/// Characters illegal in file names on at least one supported OS.
const ILLEGAL: &[char] = &['/', '\\', ':', '*', '?', '"', '<', '>', '|'];
/// Longest file stem we produce, in bytes, leaving room for `_NNN.wav` and
/// suffixes within the common 255-byte file-name limit.
const MAX_STEM_BYTES: usize = 200;

/// Makes a track name safe as a file name on every OS: illegal characters
/// (`/ \ : * ? " < > |`) and control characters become `-`; leading and
/// trailing spaces and dots are trimmed; overlong names are shortened.
/// May return an empty string (the caller falls back to the default name).
pub fn sanitize(name: &str) -> String {
    let replaced: String = name
        .chars()
        .map(|c| {
            if ILLEGAL.contains(&c) || c.is_control() {
                '-'
            } else {
                c
            }
        })
        .collect();
    let mut s = trim_spaces_dots(&replaced).to_owned();
    if s.len() > MAX_STEM_BYTES {
        let mut end = MAX_STEM_BYTES;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        s = trim_spaces_dots(&s).to_owned();
    }
    s
}

fn trim_spaces_dots(s: &str) -> &str {
    s.trim_matches(|c| c == ' ' || c == '.')
}

/// File stems (name without `_NNN.wav`) for every track in the show, by track
/// ID. Names are sanitized; an empty result falls back to the default track
/// name. Duplicates get a numeric suffix in track order (`Vocal`, `Vocal 2`),
/// compared case-insensitively because macOS and Windows file systems are,
/// and never colliding with another track's own name.
pub fn file_stems(show: &ShowConfig) -> HashMap<u32, String> {
    let count = show.track_count();
    let bases: Vec<(u32, String)> = show
        .tracks()
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let s = sanitize(&t.name);
            let s = if s.is_empty() {
                default_track_name(i + 1, count)
            } else {
                s
            };
            (t.id, s)
        })
        .collect();
    let all_bases: HashSet<String> = bases.iter().map(|(_, b)| b.to_lowercase()).collect();

    let mut used = HashSet::new();
    let mut stems = HashMap::new();
    for (id, base) in bases {
        let mut stem = base.clone();
        if used.contains(&stem.to_lowercase()) {
            // A suffix must be free and must not be another track's own name.
            // Terminates: only finitely many (≤ 256) names are taken.
            let mut k = 2u32;
            loop {
                let candidate = format!("{base} {k}").to_lowercase();
                if !used.contains(&candidate) && !all_bases.contains(&candidate) {
                    stem = format!("{base} {k}");
                    break;
                }
                k += 1;
            }
        }
        used.insert(stem.to_lowercase());
        stems.insert(id, stem);
    }
    stems
}

/// Take number as text: at least three digits (`001`).
pub fn take_label(take: u32) -> String {
    format!("{take:03}")
}

/// Audio file name for a track stem in a take: `Vocal Mic_003.wav`.
pub fn take_file_name(stem: &str, take: u32) -> String {
    format!("{stem}_{}.wav", take_label(take))
}

/// Take folder name: `T003`.
pub fn take_folder_name(take: u32) -> String {
    format!("T{}", take_label(take))
}

/// `bext` description of a printed play track (FR-33): says it was printed.
pub fn bext_description_printed(track_name: &str, take: u32) -> String {
    format!(
        "{track_name} - take {} - printed play track",
        take_label(take)
    )
}

/// Text for the BWF `bext` description, so the track name and take survive a
/// file rename (SPEC "Data formats").
pub fn bext_description(track_name: &str, take: u32) -> String {
    format!("{track_name} - take {}", take_label(take))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_illegal_characters_and_trims() {
        assert_eq!(sanitize("Kick In"), "Kick In");
        assert_eq!(sanitize(r#"a/b\c:d*e?f"g<h>i|j"#), "a-b-c-d-e-f-g-h-i-j");
        assert_eq!(sanitize("  ..Vox. . "), "Vox");
        assert_eq!(sanitize("tab\there"), "tab-here");
        assert_eq!(sanitize(" . "), "");
        assert_eq!(sanitize("Gesang Ü ✓"), "Gesang Ü ✓");
        let long = sanitize(&"é".repeat(150));
        assert!(long.len() <= MAX_STEM_BYTES);
        assert_eq!(long, "é".repeat(100));
    }

    #[test]
    fn names_and_numbers() {
        assert_eq!(take_file_name("Vocal Mic", 3), "Vocal Mic_003.wav");
        assert_eq!(take_file_name("Kick In", 1000), "Kick In_1000.wav");
        assert_eq!(take_folder_name(12), "T012");
        assert_eq!(bext_description("Vocal Mic", 3), "Vocal Mic - take 003");
        assert_eq!(
            bext_description_printed("Click", 3),
            "Click - take 003 - printed play track"
        );
    }

    fn show_named(names: &[&str]) -> ShowConfig {
        let mut s = ShowConfig::new("x", names.len()).unwrap();
        for (i, n) in names.iter().enumerate() {
            s.rename(i as u32 + 1, n).unwrap();
        }
        s
    }

    #[test]
    fn duplicate_names_get_suffixes() {
        let s = show_named(&["Vocal", "Vocal", "vocal", "Kick"]);
        let st = file_stems(&s);
        assert_eq!(st[&1], "Vocal");
        assert_eq!(st[&2], "Vocal 2");
        assert_eq!(st[&3], "vocal 3");
        assert_eq!(st[&4], "Kick");
        assert_eq!(take_file_name(&st[&2], 1), "Vocal 2_001.wav");
    }

    #[test]
    fn suffix_never_collides_with_a_real_track_name() {
        let s = show_named(&["Vocal", "Vocal", "Vocal 2"]);
        let st = file_stems(&s);
        assert_eq!(st[&1], "Vocal");
        assert_eq!(st[&2], "Vocal 3");
        assert_eq!(st[&3], "Vocal 2");
    }

    #[test]
    fn names_that_sanitize_alike_are_duplicates_and_empty_falls_back() {
        let s = show_named(&["A/B", "A:B", "..."]);
        let st = file_stems(&s);
        assert_eq!(st[&1], "A-B");
        assert_eq!(st[&2], "A-B 2");
        assert_eq!(st[&3], "Track-03");
    }
}
