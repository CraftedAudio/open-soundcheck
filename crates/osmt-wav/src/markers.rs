// SPDX-License-Identifier: GPL-3.0-or-later

//! Markers stored as `cue ` points with `LIST/adtl` `labl` names (FR-10).

use std::collections::HashMap;

/// A marker inside one WAV file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Marker {
    /// Cue point ID, unique within the file (use the session marker ID).
    pub id: u32,
    /// Position in sample frames from the start of this file's audio.
    pub position: u64,
    /// Marker name, e.g. "Song 1".
    pub label: String,
}

/// Serializes the `cue ` chunk body.
pub(crate) fn cue_body(markers: &[Marker]) -> Vec<u8> {
    let mut b = Vec::with_capacity(4 + 24 * markers.len());
    b.extend_from_slice(&(markers.len() as u32).to_le_bytes());
    for m in markers {
        // Position was range-checked in WavWriter::add_marker.
        let pos = m.position as u32;
        b.extend_from_slice(&m.id.to_le_bytes()); // dwName
        b.extend_from_slice(&pos.to_le_bytes()); // dwPosition
        b.extend_from_slice(b"data"); // fccChunk
        b.extend_from_slice(&0u32.to_le_bytes()); // dwChunkStart
        b.extend_from_slice(&0u32.to_le_bytes()); // dwBlockStart
        b.extend_from_slice(&pos.to_le_bytes()); // dwSampleOffset
    }
    b
}

/// Serializes the `LIST` chunk body (`adtl` + one `labl` per marker).
pub(crate) fn adtl_body(markers: &[Marker]) -> Vec<u8> {
    let mut b = Vec::from(*b"adtl");
    for m in markers {
        let size = 4 + m.label.len() + 1; // cue id + text + NUL
        b.extend_from_slice(b"labl");
        b.extend_from_slice(&(size as u32).to_le_bytes());
        b.extend_from_slice(&m.id.to_le_bytes());
        b.extend_from_slice(m.label.as_bytes());
        b.push(0);
        if size % 2 == 1 {
            b.push(0);
        }
    }
    b
}

/// Parses a `cue ` chunk body into (id, sample offset) pairs.
pub(crate) fn parse_cue(body: &[u8]) -> Vec<(u32, u64)> {
    let Some(count) = body.get(0..4) else {
        return Vec::new();
    };
    let count = u32_at(count, 0) as usize;
    body[4..]
        .as_chunks::<24>()
        .0
        .iter()
        .take(count)
        .map(|p| (u32_at(p, 0), u64::from(u32_at(p, 20))))
        .collect()
}

/// Parses a `LIST` chunk body; returns `labl` names by cue id if it is `adtl`.
pub(crate) fn parse_adtl(body: &[u8]) -> HashMap<u32, String> {
    let mut labels = HashMap::new();
    if body.get(0..4) != Some(b"adtl") {
        return labels;
    }
    let mut off = 4;
    while off + 8 <= body.len() {
        let id = &body[off..off + 4];
        let size = u32_at(body, off + 4) as usize;
        let start = off + 8;
        let end = start.saturating_add(size).min(body.len());
        if id == b"labl" && end >= start + 4 {
            let cue = u32_at(body, start);
            let text = &body[start + 4..end];
            let text = &text[..text.iter().position(|&c| c == 0).unwrap_or(text.len())];
            labels.insert(cue, String::from_utf8_lossy(text).into_owned());
        }
        off = start.saturating_add(size).saturating_add(size % 2);
    }
    labels
}

fn u32_at(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cue_and_labels_round_trip() {
        let markers = vec![
            Marker {
                id: 1,
                position: 0,
                label: "Intro".into(),
            },
            Marker {
                id: 7,
                position: 480_000,
                label: "Song 1".into(),
            },
        ];
        let cues = parse_cue(&cue_body(&markers));
        assert_eq!(cues, vec![(1, 0), (7, 480_000)]);
        let labels = parse_adtl(&adtl_body(&markers));
        assert_eq!(labels[&1], "Intro");
        assert_eq!(labels[&7], "Song 1");
    }
}
