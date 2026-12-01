// SPDX-License-Identifier: GPL-3.0-or-later

//! Broadcast Wave `bext` chunk (EBU Tech 3285, version 1).

use std::time::{SystemTime, UNIX_EPOCH};

/// Size of the fixed part of a `bext` chunk body, without coding history.
pub(crate) const BEXT_SIZE: usize = 602;
/// Originator written by Open Soundcheck MT.
pub const DEFAULT_ORIGINATOR: &str = "Open Soundcheck MT";

const DESCRIPTION_LEN: usize = 256;
const ORIGINATOR_LEN: usize = 32;
const ORIGINATOR_REF_LEN: usize = 32;
const DATE_LEN: usize = 10;
const TIME_LEN: usize = 8;
const BEXT_VERSION: u16 = 1;

/// Contents of a BWF `bext` chunk.
///
/// Text fields are stored as bytes, truncated to their fixed field length at a
/// UTF-8 character boundary.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Bext {
    /// Free-text description (max 256 bytes). Open Soundcheck MT writes the
    /// track name and take number here so they survive a file rename.
    pub description: String,
    /// Name of the originating application (max 32 bytes).
    pub originator: String,
    /// Originator's reference (max 32 bytes).
    pub originator_reference: String,
    /// Origination date, `yyyy-mm-dd`.
    pub origination_date: String,
    /// Origination time, `hh:mm:ss`.
    pub origination_time: String,
    /// Time reference: sample count since midnight, or since the session
    /// start, of the first sample. DAWs use it to line files up.
    pub time_reference: u64,
}

impl Bext {
    /// Builds a `bext` for Open Soundcheck MT with the given description and
    /// time reference, dated `at` (UTC).
    pub fn new(description: impl Into<String>, time_reference: u64, at: SystemTime) -> Self {
        let (date, time) = utc_date_time(at);
        Bext {
            description: description.into(),
            originator: DEFAULT_ORIGINATOR.to_owned(),
            originator_reference: String::new(),
            origination_date: date,
            origination_time: time,
            time_reference,
        }
    }

    /// Serializes the chunk body (602 bytes, no coding history).
    pub(crate) fn to_bytes(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(BEXT_SIZE);
        put_fixed(&mut b, &self.description, DESCRIPTION_LEN);
        put_fixed(&mut b, &self.originator, ORIGINATOR_LEN);
        put_fixed(&mut b, &self.originator_reference, ORIGINATOR_REF_LEN);
        put_fixed(&mut b, &self.origination_date, DATE_LEN);
        put_fixed(&mut b, &self.origination_time, TIME_LEN);
        b.extend_from_slice(&(self.time_reference as u32).to_le_bytes());
        b.extend_from_slice(&((self.time_reference >> 32) as u32).to_le_bytes());
        b.extend_from_slice(&BEXT_VERSION.to_le_bytes());
        // UMID (64) + reserved (190), all zero for version 1.
        b.resize(BEXT_SIZE, 0);
        b
    }

    /// Parses a chunk body. Returns `None` if it is shorter than 602 bytes.
    pub(crate) fn from_bytes(body: &[u8]) -> Option<Self> {
        if body.len() < BEXT_SIZE {
            return None;
        }
        let mut off = 0;
        let mut text = |len: usize| {
            let s = get_fixed(&body[off..off + len]);
            off += len;
            s
        };
        let description = text(DESCRIPTION_LEN);
        let originator = text(ORIGINATOR_LEN);
        let originator_reference = text(ORIGINATOR_REF_LEN);
        let origination_date = text(DATE_LEN);
        let origination_time = text(TIME_LEN);
        let lo = u32::from_le_bytes([body[off], body[off + 1], body[off + 2], body[off + 3]]);
        let hi = u32::from_le_bytes([body[off + 4], body[off + 5], body[off + 6], body[off + 7]]);
        Some(Bext {
            description,
            originator,
            originator_reference,
            origination_date,
            origination_time,
            time_reference: (u64::from(hi) << 32) | u64::from(lo),
        })
    }
}

/// Appends `s` as a fixed-length, NUL-padded field, truncated at a UTF-8
/// character boundary.
fn put_fixed(out: &mut Vec<u8>, s: &str, len: usize) {
    let mut end = s.len().min(len);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    out.extend_from_slice(&s.as_bytes()[..end]);
    out.resize(out.len() + (len - end), 0);
}

/// Reads a fixed-length, NUL-padded text field.
fn get_fixed(field: &[u8]) -> String {
    let end = field.iter().position(|&c| c == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

/// Formats `at` as UTC (`yyyy-mm-dd`, `hh:mm:ss`). Times before 1970 map to
/// the epoch.
pub fn utc_date_time(at: SystemTime) -> (String, String) {
    let secs = at
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let sod = secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    (
        format!("{y:04}-{m:02}-{d:02}"),
        format!("{:02}:{:02}:{:02}", sod / 3600, (sod / 60) % 60, sod % 60),
    )
}

/// Days since 1970-01-01 to (year, month, day) in the proleptic Gregorian
/// calendar (Howard Hinnant's `civil_from_days`).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn utc_dates() {
        let t = |s| utc_date_time(UNIX_EPOCH + Duration::from_secs(s));
        assert_eq!(t(0), ("1970-01-01".into(), "00:00:00".into()));
        // 2026-12-05T20:01:13Z, the SPEC example take start.
        assert_eq!(t(1_796_500_873), ("2026-12-05".into(), "20:01:13".into()));
        // Leap day.
        assert_eq!(t(951_782_400), ("2000-02-29".into(), "00:00:00".into()));
    }

    #[test]
    fn bext_round_trip_and_layout() {
        let b = Bext {
            description: "Vocal Mic take 003".into(),
            originator: DEFAULT_ORIGINATOR.into(),
            originator_reference: "ref".into(),
            origination_date: "2026-12-05".into(),
            origination_time: "20:01:13".into(),
            time_reference: 0x1_2345_6789,
        };
        let bytes = b.to_bytes();
        assert_eq!(bytes.len(), BEXT_SIZE);
        // Time reference low/high words and version at their EBU offsets.
        assert_eq!(&bytes[338..342], &0x2345_6789u32.to_le_bytes());
        assert_eq!(&bytes[342..346], &1u32.to_le_bytes());
        assert_eq!(&bytes[346..348], &1u16.to_le_bytes());
        assert_eq!(Bext::from_bytes(&bytes), Some(b));
    }

    #[test]
    fn long_text_truncates_on_char_boundary() {
        let mut out = Vec::new();
        // 31 ASCII bytes + a 2-byte char would be 33 bytes: drop the char.
        put_fixed(&mut out, &format!("{}é", "a".repeat(31)), 32);
        assert_eq!(out.len(), 32);
        assert_eq!(get_fixed(&out), "a".repeat(31));
    }
}
