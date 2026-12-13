// SPDX-License-Identifier: GPL-3.0-or-later

//! The show report (FR-44): one self-contained HTML page (styles inline, no
//! script, no external resources) with the recording's facts, its setlist
//! timing, markers and every recorded track's levels, warnings first.
//!
//! [`report_html`] only renders; the engine measures files that have no
//! stored `stats` and writes the page into `Reports/`.

use std::fmt::Write as _;
use std::path::Path;

use chrono::{DateTime, FixedOffset, NaiveDateTime};

use crate::session::{MarkerKind, Session};
use crate::setlist::{ahead_text, format_duration, pacing};
use crate::stats::{FileStats, SILENCE_DB};
use crate::SampleFormat;

/// What only the recorder knows about the recording that just stopped
/// (absent in a report made later).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReportRun {
    /// Frames lost to dropouts (written as silence).
    pub dropout_frames: u64,
    /// The backup copy: `None` without one, `Some(true)` if it stopped
    /// during the recording, `Some(false)` if it kept up to the end.
    pub backup_stopped: Option<bool>,
    /// Printed frames written as silence because the print audio did not
    /// arrive in time (FR-33).
    pub print_silence_frames: u64,
    /// What a schedule did (FR-46): arming, the start and what started it,
    /// the stop, each with its local time; empty without one.
    pub schedule: Vec<String>,
}

/// Everything a report shows.
#[derive(Debug, Clone)]
pub struct ReportInput<'a> {
    /// The session, with `stats` on every file that could be measured.
    pub session: &'a Session,
    /// The recording folder.
    pub folder: &'a Path,
    /// When the report is made, in the local time zone; all times in the
    /// report are shown in this offset.
    pub made_at: DateTime<FixedOffset>,
    /// The recording that just stopped, if the report is made at its stop.
    pub run: Option<ReportRun>,
    /// Files that could not be read (`Audio/T001/Kick_001.wav: reason`).
    pub unreadable: Vec<String>,
    /// The file name of the folder's latest preflight report (FR-45), in
    /// the same `Reports/`, linked from this one.
    pub preflight: Option<String>,
}

/// `Show report yyyy-mm-dd hh-mm.html` for local time `at`.
pub fn report_file_name(at: NaiveDateTime) -> String {
    format!("Show report {}.html", at.format("%Y-%m-%d %H-%M"))
}

/// One recorded track's line in the report.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackReport {
    /// Track number (position in the show).
    pub number: usize,
    /// Name.
    pub name: String,
    /// Channel.
    pub channel: u32,
    /// A printed play track (FR-33).
    pub printed: bool,
    /// Levels over all its files (`None`: none could be measured).
    pub stats: Option<FileStats>,
}

impl TrackReport {
    /// Whether it clipped.
    pub fn clipped(&self) -> bool {
        self.stats.is_some_and(|s| s.clips > 0)
    }

    /// Whether it never had a signal (a recorded track, not a printed one).
    pub fn no_signal(&self) -> bool {
        !self.printed && self.stats.is_some_and(|s| !s.signal)
    }
}

/// Every track with files in the session, in track order, with its levels
/// over all its files (weighted by the takes' lengths).
pub fn track_reports(session: &Session) -> Vec<TrackReport> {
    session
        .show
        .tracks()
        .iter()
        .enumerate()
        .filter_map(|(i, t)| {
            let mut parts = Vec::new();
            let mut any = false;
            for take in &session.takes {
                for f in take.files.iter().filter(|f| f.track_id == t.id) {
                    any = true;
                    if let Some(s) = f.stats {
                        parts.push((s, take.length_samples));
                    }
                }
            }
            any.then(|| TrackReport {
                number: i + 1,
                name: t.name.clone(),
                channel: t.channel,
                printed: t.mode == crate::TrackMode::Play,
                stats: FileStats::combine(&parts),
            })
        })
        .collect()
}

/// The report page.
pub fn report_html(input: &ReportInput) -> String {
    let s = input.session;
    let rate = s.show.sample_rate.max(1);
    let tz = *input.made_at.offset();
    let local = |rfc: &str| -> Option<DateTime<FixedOffset>> {
        DateTime::parse_from_rfc3339(rfc)
            .ok()
            .map(|t| t.with_timezone(&tz))
    };
    let clock = |t: DateTime<FixedOffset>| t.format("%Y-%m-%d %H:%M:%S").to_string();
    let show_name = if s.show.name.trim().is_empty() {
        "Show"
    } else {
        s.show.name.trim()
    };
    let tracks = track_reports(s);

    let mut h = String::new();
    h.push_str("<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n");
    let _ = writeln!(h, "<title>Show report: {}</title>", esc(show_name));
    h.push_str(STYLE);
    h.push_str("</head>\n<body>\n");
    let _ = writeln!(h, "<h1>Show report: {}</h1>", esc(show_name));
    let _ = writeln!(
        h,
        "<p class=\"sub\">Made {} by Open Soundcheck MT</p>",
        clock(input.made_at)
    );

    // ---- warnings
    let mut warnings = Vec::new();
    for t in tracks.iter().filter(|t| t.clipped()) {
        let st = t.stats.unwrap_or(ZERO);
        warnings.push(format!(
            "{} (ch {}) clipped: {} clipped run{}, peak {}",
            track_label(t),
            t.channel,
            st.clips,
            if st.clips == 1 { "" } else { "s" },
            db(st.peak_db, "dBFS")
        ));
    }
    for t in tracks.iter().filter(|t| t.no_signal()) {
        warnings.push(format!("{} (ch {}): no signal", track_label(t), t.channel));
    }
    if let Some(run) = &input.run {
        if run.dropout_frames > 0 {
            warnings.push(format!(
                "Dropouts: {} frames ({}) written as silence",
                run.dropout_frames,
                seconds(run.dropout_frames, rate)
            ));
        }
        if run.backup_stopped == Some(true) {
            warnings.push("The backup copy stopped during the recording".to_owned());
        }
        if run.print_silence_frames > 0 {
            warnings.push(format!(
                "Printed play tracks: {} frames ({}) written as silence",
                run.print_silence_frames,
                seconds(run.print_silence_frames, rate)
            ));
        }
    }
    for u in &input.unreadable {
        warnings.push(format!("Not measured: {u}"));
    }
    if warnings.is_empty() {
        h.push_str("<p class=\"ok\">No warnings: no clipping, every track had a signal.</p>\n");
    } else {
        h.push_str("<div class=\"warn\"><h2>Warnings</h2>\n<ul>\n");
        for w in &warnings {
            let _ = writeln!(h, "<li>{}</li>", esc(w));
        }
        h.push_str("</ul></div>\n");
    }

    // ---- recording
    h.push_str("<h2>Recording</h2>\n<table class=\"facts\">\n");
    let mut fact = |k: &str, v: String| {
        let _ = writeln!(h, "<tr><th>{k}</th><td>{}</td></tr>", esc(&v));
    };
    fact("Recording folder", input.folder.display().to_string());
    fact(
        "Device",
        s.device.as_ref().map_or("not recorded".to_owned(), |d| {
            format!("{} ({}, {} inputs)", d.name, d.host, d.channels)
        }),
    );
    fact(
        "Format",
        format!(
            "{} Hz, {}",
            s.show.sample_rate,
            match s.show.sample_format {
                SampleFormat::Pcm24 => "24-bit PCM",
                SampleFormat::F32 => "32-bit float",
            }
        ),
    );
    let first = s.takes.first().and_then(|t| local(&t.started_at));
    let stop = s.takes.last().and_then(|t| {
        let at = local(&t.started_at)?;
        let ms = (t.length_samples.saturating_sub(t.pre_roll_samples)) * 1000 / u64::from(rate);
        Some(at + chrono::Duration::milliseconds(i64::try_from(ms).ok()?))
    });
    fact("Started", first.map_or("–".to_owned(), clock));
    fact("Stopped", stop.map_or("–".to_owned(), clock));
    fact("Length", length(s.timeline_length(), rate));
    let splices = s.takes.iter().filter(|t| t.spliced).count();
    fact(
        "Takes",
        format!(
            "{} ({} splice{})",
            s.takes.len(),
            splices,
            if splices == 1 { "" } else { "s" }
        ),
    );
    match &input.run {
        Some(run) => {
            fact(
                "Dropouts",
                if run.dropout_frames == 0 {
                    "none".to_owned()
                } else {
                    format!("{} frames", run.dropout_frames)
                },
            );
            fact(
                "Backup copy",
                match run.backup_stopped {
                    None => "none".to_owned(),
                    Some(true) => "stopped during the recording".to_owned(),
                    Some(false) => s
                        .backup
                        .as_ref()
                        .and_then(|b| b.path.as_ref())
                        .map_or("complete".to_owned(), |p| {
                            format!("complete, {}", p.display())
                        }),
                },
            );
            if run.print_silence_frames > 0 {
                fact(
                    "Printed silence",
                    format!("{} frames", run.print_silence_frames),
                );
            }
            if !run.schedule.is_empty() {
                let lines: Vec<String> = run.schedule.iter().map(|l| esc(l)).collect();
                let _ = writeln!(
                    h,
                    "<tr><th>Schedule</th><td>{}</td></tr>",
                    lines.join("<br>")
                );
            }
        }
        None => fact(
            "Dropouts, backup",
            "not known: this report was made after the recording".to_owned(),
        ),
    }
    if let Some(p) = &input.preflight {
        let _ = writeln!(
            h,
            "<tr><th>Preflight</th><td><a href=\"{}\">{}</a></td></tr>",
            esc(&href(p)),
            esc(p)
        );
    }
    h.push_str("</table>\n");

    // ---- takes
    if !s.takes.is_empty() {
        h.push_str("<h2>Takes</h2>\n<table>\n<tr><th>Take</th><th>Name</th><th>Started</th><th class=\"n\">At</th><th class=\"n\">Length</th><th></th></tr>\n");
        for t in &s.takes {
            let _ = writeln!(
                h,
                "<tr><td>{:03}</td><td>{}</td><td>{}</td><td class=\"n\">{}</td><td class=\"n\">{}</td><td>{}</td></tr>",
                t.id,
                esc(t.name.as_deref().unwrap_or("")),
                local(&t.started_at).map_or("–".to_owned(), |x| x.format("%H:%M:%S").to_string()),
                length(t.start_sample, rate),
                length(t.length_samples, rate),
                if t.spliced { "splice" } else if t.pre_roll_samples > 0 { "pre-roll" } else { "" }
            );
        }
        h.push_str("</table>\n");
    }

    // ---- setlist
    if let Some(list) = s.show.setlist.as_ref().filter(|l| !l.songs.is_empty()) {
        let ranges = s.song_ranges();
        let starts = s.song_starts();
        h.push_str("<h2>Setlist</h2>\n<table>\n<tr><th>#</th><th>Song</th><th class=\"n\">Planned</th><th class=\"n\">Actual</th><th class=\"n\">Difference</th><th>At its start</th></tr>\n");
        for (pos, song) in list.songs.iter().enumerate() {
            let played: Vec<&(u32, u64, u64)> = ranges.iter().filter(|r| r.0 == song.id).collect();
            let planned = song.target_s.map_or("–".to_owned(), format_duration);
            if played.is_empty() {
                let _ = writeln!(
                    h,
                    "<tr class=\"dim\"><td>{}</td><td>{}</td><td class=\"n\">{planned}</td><td colspan=\"3\">not played</td></tr>",
                    pos + 1,
                    esc(&song.name)
                );
            }
            for &&(_, a, b) in &played {
                let actual = (b - a) as f64 / f64::from(rate);
                let diff = song.target_s.map_or("–".to_owned(), |t| {
                    let d = actual - f64::from(t);
                    let secs = d.abs().round() as u32;
                    if secs == 0 {
                        "0:00".to_owned()
                    } else {
                        format!(
                            "{}{}",
                            if d > 0.0 { "+" } else { "−" },
                            format_duration(secs)
                        )
                    }
                });
                let k = starts
                    .iter()
                    .position(|&(_, p)| p == a)
                    .map_or(0, |k| k + 1);
                let ahead = pacing(list, &starts[..k], a, rate)
                    .ahead_s
                    .map_or("–".to_owned(), ahead_text);
                let _ = writeln!(
                    h,
                    "<tr><td>{}</td><td>{}</td><td class=\"n\">{planned}</td><td class=\"n\">{}</td><td class=\"n\">{diff}</td><td>{}</td></tr>",
                    pos + 1,
                    esc(&song.name),
                    format_duration(actual.round() as u32),
                    esc(&ahead)
                );
            }
        }
        h.push_str("</table>\n");
    }

    // ---- markers
    if !s.markers.is_empty() {
        h.push_str("<h2>Markers</h2>\n<table>\n<tr><th class=\"n\">At</th><th>Name</th><th>Kind</th><th>From</th></tr>\n");
        let mut ms: Vec<(u64, &crate::Marker)> = s
            .markers
            .iter()
            .filter_map(|m| Some((s.marker_timeline_position(m)?, m)))
            .collect();
        ms.sort_by_key(|&(p, m)| (p, m.id));
        for (p, m) in ms {
            let kind = match m.kind {
                Some(MarkerKind::SongStart) => "song start",
                Some(MarkerKind::SongEnd) => "song end",
                None => "",
            };
            let from = match m.via {
                Some(crate::MarkerVia::Midi) => format!("{} (MIDI)", m.source.label()),
                None => m.source.label().to_owned(),
            };
            let _ = writeln!(
                h,
                "<tr><td class=\"n\">{}</td><td>{}</td><td>{kind}</td><td>{}</td></tr>",
                length(p, rate),
                esc(&m.name),
                esc(&from)
            );
        }
        h.push_str("</table>\n");
    }

    // ---- tracks
    h.push_str("<h2>Tracks</h2>\n");
    if tracks.is_empty() {
        h.push_str("<p>No tracks were recorded.</p>\n");
    } else {
        h.push_str("<table>\n<tr><th>#</th><th>Name</th><th class=\"n\">Ch</th><th class=\"n\">Peak</th><th class=\"n\">Average</th><th class=\"n\">Clipped runs</th><th>Signal</th></tr>\n");
        for t in &tracks {
            let (peak, avg, clips, signal) = match t.stats {
                Some(st) => (
                    db(st.peak_db, "dBFS"),
                    db(st.rms_db, "dBFS"),
                    st.clips.to_string(),
                    if st.signal {
                        "yes".to_owned()
                    } else if t.printed {
                        "silent".to_owned()
                    } else {
                        "No signal".to_owned()
                    },
                ),
                None => (
                    "–".to_owned(),
                    "–".to_owned(),
                    "–".to_owned(),
                    "not measured".to_owned(),
                ),
            };
            let class = if t.clipped() || t.no_signal() {
                " class=\"bad\""
            } else {
                ""
            };
            let _ = writeln!(
                h,
                "<tr{class}><td>{}</td><td>{}</td><td class=\"n\">{}</td><td class=\"n\">{}</td><td class=\"n\">{}</td><td class=\"n\">{}</td><td>{}</td></tr>",
                t.number,
                esc(&track_label(t)),
                t.channel,
                peak,
                avg,
                clips,
                signal
            );
        }
        h.push_str("</table>\n");
        h.push_str("<p class=\"note\">Peak: highest sample. Average: RMS over the whole recording. Clipped run: two or more samples in a row at or above −0.1 dBFS. No signal: never reached −60 dBFS.</p>\n");
    }
    h.push_str("</body>\n</html>\n");
    h
}

const ZERO: FileStats = FileStats {
    peak_db: SILENCE_DB,
    rms_db: SILENCE_DB,
    clips: 0,
    signal: false,
};

pub(crate) const STYLE: &str = "<style>
@page { margin: 14mm; }
body { font-family: -apple-system, 'Segoe UI', Helvetica, Arial, sans-serif; font-size: 10pt; color: #111; max-width: 180mm; margin: 0 auto; padding: 8px; }
h1 { font-size: 16pt; margin: 0 0 2px; }
h2 { font-size: 11.5pt; margin: 14px 0 4px; border-bottom: 1px solid #999; }
.sub { color: #555; margin: 0 0 10px; }
table { border-collapse: collapse; width: 100%; page-break-inside: auto; }
tr { page-break-inside: avoid; }
th, td { text-align: left; padding: 2px 6px; border-bottom: 1px solid #ddd; vertical-align: top; }
th { font-weight: 600; background: #f1f1f1; }
.facts th { width: 32%; background: none; }
.n { text-align: right; font-variant-numeric: tabular-nums; white-space: nowrap; }
.warn { border: 2px solid #c22; background: #fff3f3; padding: 2px 10px; margin: 8px 0; }
.warn h2 { border: none; color: #a00; margin-top: 6px; }
.ok { border: 2px solid #2a2; background: #f3fff3; padding: 6px 10px; }
tr.bad td { background: #fff0f0; font-weight: 600; }
tr.dim td { color: #888; }
.note { color: #555; font-size: 8.5pt; }
</style>
";

fn track_label(t: &TrackReport) -> String {
    if t.printed {
        format!("{} (printed)", t.name)
    } else {
        t.name.clone()
    }
}

/// `-3.2 dBFS`, or `−∞` for silence.
pub(crate) fn db(v: f64, unit: &str) -> String {
    if v <= SILENCE_DB {
        format!("−∞ {unit}")
    } else {
        // No "-0.0" for a full-scale peak.
        let v = if v.abs() < 0.05 { 0.0 } else { v };
        format!("{v:.1} {unit}")
    }
}

/// `m:ss` or `h:mm:ss` of `samples`.
fn length(samples: u64, rate: u32) -> String {
    let secs = samples / u64::from(rate.max(1));
    format_duration(u32::try_from(secs).unwrap_or(u32::MAX))
}

/// `0.250 s` of `frames`.
fn seconds(frames: u64, rate: u32) -> String {
    format!("{:.3} s", frames as f64 / f64::from(rate.max(1)))
}

/// A file name as a relative link (spaces and `%`, `#`, `?` encoded).
fn href(name: &str) -> String {
    let mut o = String::with_capacity(name.len());
    for c in name.chars() {
        match c {
            ' ' => o.push_str("%20"),
            '%' => o.push_str("%25"),
            '#' => o.push_str("%23"),
            '?' => o.push_str("%3F"),
            _ => o.push(c),
        }
    }
    o
}

/// Escapes text for HTML.
pub(crate) fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            _ => o.push(c),
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_name_and_escaping() {
        let at = chrono::NaiveDate::from_ymd_opt(2026, 12, 5)
            .unwrap()
            .and_hms_opt(23, 12, 40)
            .unwrap();
        assert_eq!(report_file_name(at), "Show report 2026-12-05 23-12.html");
        assert_eq!(esc("<a & \"b\">"), "&lt;a &amp; &quot;b&quot;&gt;");
        assert_eq!(db(SILENCE_DB, "dBFS"), "−∞ dBFS");
        assert_eq!(length(48_000 * 3725, 48_000), "1:02:05");
    }
}
