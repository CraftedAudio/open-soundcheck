// SPDX-License-Identifier: GPL-3.0-or-later

//! DAW project export (FR-37): a Reaper `.RPP` or a DAWproject
//! `.dawproject` that places a recording's WAVs on a DAW timeline.
//!
//! - [`DawProject::for_recording`]: every take of every track at its
//!   `start_sample`, audio referenced as `../Audio/T###/<file>.wav` from a
//!   project in `Exports/`.
//! - [`DawProject::for_stems`]: the stems of a selection export (FR-16) at
//!   0, referenced next to the project in the export folder.
//! - One track per track with audio, in lane order (FR-26), with its name,
//!   color (FR-25) and, when the mix is included, its base mix (FR-38) as
//!   volume, pan, mute and polarity; in Reaper, section mixes (FR-40, when
//!   on) become volume, pan and mute envelopes that step at each marker
//!   with a snapshot. Markers; regions from song start to song end
//!   (Reaper); a tempo map from the markers' tempos (FR-30).
//! - Audio is only referenced, never copied; the project file is created
//!   new and never overwrites anything ([`write_daw_project`]).
//!
//! Positions are in samples in the model and written as seconds, using the
//! shortest decimal that reads back as the same `f64`, so each item starts
//! on its exact sample.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs::OpenOptions;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{io_err, CoreError, Result};
use crate::mix::TrackMix;
use crate::naming::sanitize;
use crate::session::{Marker, MarkerKind, Session};

/// Tempo of a project with no marker tempos (SPEC "DAW export").
pub const DEFAULT_BPM: f64 = 120.0;

/// Which DAW project to write.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DawFormat {
    /// Reaper 6 and later: a `.RPP` text project.
    #[default]
    Reaper,
    /// DAWproject 1.0 (Bitwig Studio, Studio One, Cubase, Nuendo…): a
    /// `.dawproject` zip.
    #[serde(rename = "dawproject")]
    DawProject,
}

impl DawFormat {
    /// Both formats, for menus.
    pub const ALL: [DawFormat; 2] = [DawFormat::Reaper, DawFormat::DawProject];

    /// File extension, without the dot.
    pub fn extension(self) -> &'static str {
        match self {
            DawFormat::Reaper => "RPP",
            DawFormat::DawProject => "dawproject",
        }
    }

    /// Name for the user.
    pub fn label(self) -> &'static str {
        match self {
            DawFormat::Reaper => "Reaper (.RPP)",
            DawFormat::DawProject => "DAWproject (.dawproject)",
        }
    }

    /// Parses `reaper` or `dawproject` (command line).
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "reaper" | "rpp" => Some(DawFormat::Reaper),
            "dawproject" => Some(DawFormat::DawProject),
            _ => None,
        }
    }
}

/// What a DAW export writes (FR-37): the format, and whether the mix is
/// included (**Include the mix**, on by default). Without the mix every
/// track is at 0 dB, centred, unmuted and not inverted, with no envelopes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DawOptions {
    /// Project format.
    pub format: DawFormat,
    /// Include the mix (FR-38, FR-40).
    pub mix: bool,
}

impl DawOptions {
    /// `format` with the mix included (the default).
    pub fn new(format: DawFormat) -> Self {
        DawOptions { format, mix: true }
    }
}

/// A project to write, positions in samples.
#[derive(Debug, Clone, PartialEq)]
pub struct DawProject {
    /// Project title (DAWproject metadata).
    pub title: String,
    /// Sample rate of the recording.
    pub sample_rate: u32,
    /// Tracks in lane order.
    pub tracks: Vec<DawTrack>,
    /// Markers, by position.
    pub markers: Vec<DawMarker>,
    /// Song regions, by start.
    pub regions: Vec<DawRegion>,
    /// Tempo map: never empty, the first point at 0.
    pub tempo: Vec<DawTempo>,
}

/// One audio track.
#[derive(Debug, Clone, PartialEq)]
pub struct DawTrack {
    /// Track name.
    pub name: String,
    /// `[r, g, b]`, if the track has a color.
    pub color: Option<[u8; 3]>,
    /// The base mix (FR-38): volume, pan, mute and polarity; the default
    /// (unity, centre) when the mix is left out. A play track's send level
    /// (FR-34) is never part of it.
    pub mix: TrackMix,
    /// Section mixes (FR-40), for Reaper envelopes: the mix at each marker
    /// with a snapshot in the range, by position, with a point at 0 when a
    /// section's mix is in effect at the start. Empty without section
    /// mixes or without the mix.
    pub sections: Vec<(u64, TrackMix)>,
    /// Its audio files on the timeline, by position.
    pub items: Vec<DawItem>,
}

/// One audio file on the timeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DawItem {
    /// Timeline position of the file's first sample.
    pub position: u64,
    /// Length in samples.
    pub length: u64,
    /// Path relative to the project file, with `/` separators.
    pub path: String,
    /// Item name (the file name).
    pub name: String,
}

/// A project marker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DawMarker {
    /// Timeline position.
    pub position: u64,
    /// Name.
    pub name: String,
}

/// A region (song start to song end).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DawRegion {
    /// Start.
    pub start: u64,
    /// End.
    pub end: u64,
    /// Name (the song start's).
    pub name: String,
}

/// A tempo and time-signature change.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DawTempo {
    /// Timeline position.
    pub position: u64,
    /// Beats per minute.
    pub bpm: f64,
    /// Time signature (beats, note value).
    pub time_sig: [u8; 2],
}

impl DawProject {
    /// The whole recording: every take's file of every track with audio,
    /// at the take's `start_sample`, for a project in `Exports/` (paths
    /// `../Audio/T###/<file>`). Uses the track names, colors and mix of
    /// `session.show`; the mix only if `mix` (Include the mix).
    pub fn for_recording(session: &Session, title: &str, mix: bool) -> Self {
        let end = session.timeline_length();
        let sections = mix_points(session, mix, 0, end);
        let mut takes: Vec<_> = session.takes.iter().collect();
        takes.sort_by_key(|t| t.start_sample);
        let tracks = session
            .show
            .lanes()
            .into_iter()
            .filter_map(|track| {
                let items: Vec<DawItem> = takes
                    .iter()
                    .filter_map(|take| {
                        let f = take.files.iter().find(|f| f.track_id == track.id)?;
                        Some(DawItem {
                            position: take.start_sample,
                            length: take.length_samples,
                            path: format!("../{}/{}", take.folder.trim_matches('/'), f.file),
                            name: f.file.clone(),
                        })
                    })
                    .filter(|i| i.length > 0)
                    .collect();
                (!items.is_empty()).then(|| track_of(track, items, mix, &sections))
            })
            .collect();
        DawProject {
            title: title.to_owned(),
            sample_rate: session.show.sample_rate,
            tracks,
            markers: markers_in(session, 0, end),
            regions: regions_in(session, 0, end),
            tempo: tempo_map(session, 0, end),
        }
    }

    /// The stems of a selection export of `[start, end)` (FR-16): `stems`
    /// maps track IDs to stem file names in the export folder, where the
    /// project is written. Each stem is at 0; markers, regions and tempos
    /// in the range are moved by `-start`, and so are section mixes (the
    /// one in effect at `start` from 0). The mix only if `mix`.
    pub fn for_stems(
        session: &Session,
        title: &str,
        (start, end): (u64, u64),
        stems: &[(u32, String)],
        mix: bool,
    ) -> Self {
        let sections = mix_points(session, mix, start, end);
        let tracks = session
            .show
            .lanes()
            .into_iter()
            .filter_map(|track| {
                let (_, file) = stems.iter().find(|(id, _)| *id == track.id)?;
                let item = DawItem {
                    position: 0,
                    length: end.saturating_sub(start),
                    path: file.clone(),
                    name: file.clone(),
                };
                Some(track_of(track, vec![item], mix, &sections))
            })
            .collect();
        DawProject {
            title: title.to_owned(),
            sample_rate: session.show.sample_rate,
            tracks,
            markers: markers_in(session, start, end),
            regions: regions_in(session, start, end),
            tempo: tempo_map(session, start, end),
        }
    }

    /// The project as a Reaper `.RPP` text.
    pub fn to_rpp(&self) -> String {
        let rate = self.sample_rate;
        let mut o = String::new();
        let first = self.tempo.first().copied().unwrap_or(DawTempo {
            position: 0,
            bpm: DEFAULT_BPM,
            time_sig: [4, 4],
        });
        let _ = writeln!(o, "<REAPER_PROJECT 0.1 \"6.0\" 0");
        let _ = writeln!(o, "  RIPPLE 0");
        let _ = writeln!(o, "  SAMPLERATE {rate} 0 0");
        let _ = writeln!(
            o,
            "  TEMPO {} {} {}",
            first.bpm, first.time_sig[0], first.time_sig[1]
        );
        for (i, m) in self.markers.iter().enumerate() {
            let _ = writeln!(
                o,
                "  MARKER {} {} {} 0",
                i + 1,
                secs(m.position, rate),
                rpp_str(&m.name)
            );
        }
        for (i, r) in self.regions.iter().enumerate() {
            let n = i + 1;
            let _ = writeln!(
                o,
                "  MARKER {n} {} {} 1",
                secs(r.start, rate),
                rpp_str(&r.name)
            );
            let _ = writeln!(o, "  MARKER {n} {} \"\" 1", secs(r.end, rate));
        }
        let _ = writeln!(o, "  <TEMPOENVEX");
        let _ = writeln!(o, "    ACT 1 -1");
        for t in &self.tempo {
            // Time signature as beats + 65536 * note value.
            let sig = u32::from(t.time_sig[0]) + 65_536 * u32::from(t.time_sig[1]);
            let _ = writeln!(o, "    PT {} {} 1 {sig} 0 1", secs(t.position, rate), t.bpm);
        }
        let _ = writeln!(o, "  >");
        for t in &self.tracks {
            let _ = writeln!(o, "  <TRACK");
            let _ = writeln!(o, "    NAME {}", rpp_str(&t.name));
            if let Some([r, g, b]) = t.color {
                // Reaper's color: 0x01BBGGRR (the 0x01000000 bit = custom).
                let c = 0x0100_0000u32 | u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16);
                let _ = writeln!(o, "    PEAKCOL {c}");
            }
            let env = RppEnvelopes::of(t);
            let _ = writeln!(
                o,
                "    VOLPAN {} {} -1 -1 1",
                if env.volume {
                    1.0
                } else {
                    mix_gain(&env.start)
                },
                if env.pan { 0.0 } else { env.start.pan }
            );
            if env.start.mute && !env.mute {
                let _ = writeln!(o, "    MUTESOLO 1 0 0");
            }
            if env.start.invert {
                let _ = writeln!(o, "    IPHASE 1");
            }
            let _ = writeln!(o, "    NCHAN 2");
            env.write(&mut o, rate);
            for i in &t.items {
                let _ = writeln!(o, "    <ITEM");
                let _ = writeln!(o, "      POSITION {}", secs(i.position, rate));
                let _ = writeln!(o, "      LENGTH {}", secs(i.length, rate));
                let _ = writeln!(o, "      NAME {}", rpp_str(&i.name));
                let _ = writeln!(o, "      <SOURCE WAVE");
                let _ = writeln!(o, "        FILE {}", rpp_str(&i.path));
                let _ = writeln!(o, "      >");
                let _ = writeln!(o, "    >");
            }
            let _ = writeln!(o, "  >");
        }
        let _ = writeln!(o, ">");
        o
    }

    /// The DAWproject `project.xml`, with the base mix only (no section
    /// mixes). DAWproject 1.0 has no regions and no polarity switch: an
    /// inverted track says so in its comment.
    pub fn to_dawproject_xml(&self) -> String {
        let rate = self.sample_rate;
        let first = self.tempo.first().copied().unwrap_or(DawTempo {
            position: 0,
            bpm: DEFAULT_BPM,
            time_sig: [4, 4],
        });
        let mut o = String::new();
        o.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n");
        o.push_str("<Project version=\"1.0\">\n");
        let _ = writeln!(
            o,
            "  <Application name=\"Open Soundcheck MT\" version=\"{}\"/>",
            env!("CARGO_PKG_VERSION")
        );
        o.push_str("  <Transport>\n");
        let _ = writeln!(
            o,
            "    <Tempo id=\"tempo\" name=\"Tempo\" unit=\"bpm\" min=\"20\" max=\"999\" value=\"{}\"/>",
            first.bpm
        );
        let _ = writeln!(
            o,
            "    <TimeSignature id=\"timesig\" numerator=\"{}\" denominator=\"{}\"/>",
            first.time_sig[0], first.time_sig[1]
        );
        o.push_str("  </Transport>\n");
        o.push_str("  <Structure>\n");
        for (n, t) in self.tracks.iter().enumerate() {
            let n = n + 1;
            let color = t
                .color
                .map(|[r, g, b]| format!(" color=\"#{r:02x}{g:02x}{b:02x}\""))
                .unwrap_or_default();
            let comment = if t.mix.invert {
                " comment=\"Polarity inverted in Open Soundcheck MT\""
            } else {
                ""
            };
            let _ = writeln!(
                o,
                "    <Track id=\"track{n}\" name=\"{}\" contentType=\"audio\" loaded=\"true\"{color}{comment}>",
                xml(&t.name)
            );
            let _ = writeln!(
                o,
                "      <Channel id=\"channel{n}\" role=\"regular\" audioChannels=\"1\" destination=\"master\" solo=\"false\">"
            );
            let _ = writeln!(o, "        <Mute id=\"mute{n}\" value=\"{}\"/>", t.mix.mute);
            let _ = writeln!(
                o,
                "        <Pan id=\"pan{n}\" unit=\"normalized\" min=\"0\" max=\"1\" value=\"{}\"/>",
                (t.mix.pan + 1.0) / 2.0
            );
            let gain = mix_gain(&t.mix);
            let _ = writeln!(
                o,
                "        <Volume id=\"volume{n}\" unit=\"linear\" min=\"0\" max=\"{}\" value=\"{gain}\"/>",
                gain.max(2.0)
            );
            o.push_str("      </Channel>\n");
            o.push_str("    </Track>\n");
        }
        o.push_str(
            "    <Track id=\"mastertrack\" name=\"Master\" contentType=\"audio\" loaded=\"true\">\n",
        );
        o.push_str(
            "      <Channel id=\"master\" role=\"master\" audioChannels=\"2\" solo=\"false\">\n",
        );
        o.push_str("        <Mute id=\"mastermute\" value=\"false\"/>\n");
        o.push_str("        <Pan id=\"masterpan\" unit=\"normalized\" min=\"0\" max=\"1\" value=\"0.5\"/>\n");
        o.push_str("        <Volume id=\"mastervolume\" unit=\"linear\" min=\"0\" max=\"2\" value=\"1\"/>\n");
        o.push_str("      </Channel>\n");
        o.push_str("    </Track>\n");
        o.push_str("  </Structure>\n");

        o.push_str("  <Arrangement id=\"arrangement\">\n");
        o.push_str("    <Lanes id=\"lanes\" timeUnit=\"seconds\">\n");
        for (n, t) in self.tracks.iter().enumerate() {
            let n = n + 1;
            let _ = writeln!(o, "      <Lanes id=\"lanes{n}\" track=\"track{n}\">");
            let _ = writeln!(o, "        <Clips id=\"clips{n}\">");
            for (k, i) in t.items.iter().enumerate() {
                let k = k + 1;
                let len = secs(i.length, rate);
                let _ = writeln!(
                    o,
                    "          <Clip time=\"{}\" duration=\"{len}\" playStart=\"0\" contentTimeUnit=\"seconds\" name=\"{}\">",
                    secs(i.position, rate),
                    xml(&i.name)
                );
                let _ = writeln!(
                    o,
                    "            <Warps id=\"warps{n}_{k}\" timeUnit=\"seconds\" contentTimeUnit=\"seconds\">"
                );
                let _ = writeln!(
                    o,
                    "              <Audio id=\"audio{n}_{k}\" channels=\"1\" sampleRate=\"{rate}\" duration=\"{len}\">"
                );
                let _ = writeln!(
                    o,
                    "                <File path=\"{}\" external=\"true\"/>",
                    xml(&i.path)
                );
                o.push_str("              </Audio>\n");
                o.push_str("              <Warp time=\"0\" contentTime=\"0\"/>\n");
                let _ = writeln!(
                    o,
                    "              <Warp time=\"{len}\" contentTime=\"{len}\"/>"
                );
                o.push_str("            </Warps>\n");
                o.push_str("          </Clip>\n");
            }
            o.push_str("        </Clips>\n");
            o.push_str("      </Lanes>\n");
        }
        o.push_str("    </Lanes>\n");
        if !self.markers.is_empty() {
            o.push_str("    <Markers id=\"markers\" timeUnit=\"seconds\">\n");
            for m in &self.markers {
                let _ = writeln!(
                    o,
                    "      <Marker time=\"{}\" name=\"{}\"/>",
                    secs(m.position, rate),
                    xml(&m.name)
                );
            }
            o.push_str("    </Markers>\n");
        }
        o.push_str(
            "    <TempoAutomation id=\"tempoautomation\" timeUnit=\"seconds\" unit=\"bpm\">\n",
        );
        o.push_str("      <Target parameter=\"tempo\"/>\n");
        for t in &self.tempo {
            let _ = writeln!(
                o,
                "      <RealPoint time=\"{}\" value=\"{}\" interpolation=\"hold\"/>",
                secs(t.position, rate),
                t.bpm
            );
        }
        o.push_str("    </TempoAutomation>\n");
        o.push_str("    <TimeSignatureAutomation id=\"timesigautomation\" timeUnit=\"seconds\">\n");
        o.push_str("      <Target parameter=\"timesig\"/>\n");
        for t in &self.tempo {
            let _ = writeln!(
                o,
                "      <TimeSignaturePoint time=\"{}\" numerator=\"{}\" denominator=\"{}\"/>",
                secs(t.position, rate),
                t.time_sig[0],
                t.time_sig[1]
            );
        }
        o.push_str("    </TimeSignatureAutomation>\n");
        o.push_str("  </Arrangement>\n");
        o.push_str("</Project>\n");
        o
    }

    /// The DAWproject `metadata.xml`.
    pub fn metadata_xml(&self) -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<MetaData>\n  <Title>{}</Title>\n  <Comment>Exported by Open Soundcheck MT</Comment>\n</MetaData>\n",
            xml(&self.title)
        )
    }

    /// The file contents for `format`: the RPP text, or the zip with
    /// `metadata.xml` and `project.xml`.
    pub fn render(&self, format: DawFormat) -> Result<Vec<u8>> {
        match format {
            DawFormat::Reaper => Ok(self.to_rpp().into_bytes()),
            DawFormat::DawProject => self.to_zip(),
        }
    }

    fn to_zip(&self) -> Result<Vec<u8>> {
        let zip_err = |e: zip::result::ZipError| CoreError::Io {
            path: PathBuf::from("project.dawproject"),
            source: io::Error::other(e),
        };
        let mut w = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        // Stored (small XML); a fixed date keeps the file the same for the
        // same project.
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored)
            .last_modified_time(zip::DateTime::default());
        for (name, text) in [
            ("metadata.xml", self.metadata_xml()),
            ("project.xml", self.to_dawproject_xml()),
        ] {
            w.start_file(name, opts).map_err(zip_err)?;
            w.write_all(text.as_bytes()).map_err(|e| CoreError::Io {
                path: PathBuf::from(name),
                source: e,
            })?;
        }
        Ok(w.finish().map_err(zip_err)?.into_inner())
    }
}

/// Writes `project` as `<dir>/<name>.<ext>`, a new file: if the name is in
/// use, ` 2`, ` 3`… is added (nothing is ever overwritten). The name is
/// sanitized like a track name. Returns the path written.
pub fn write_daw_project(
    dir: &Path,
    name: &str,
    format: DawFormat,
    project: &DawProject,
) -> Result<PathBuf> {
    let bytes = project.render(format)?;
    let base = match sanitize(name) {
        s if s.is_empty() => "Project".to_owned(),
        s => s,
    };
    let ext = format.extension();
    let mut k = 1u32;
    loop {
        let file = if k == 1 {
            format!("{base}.{ext}")
        } else {
            format!("{base} {k}.{ext}")
        };
        let path = dir.join(file);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                let r = f.write_all(&bytes).and_then(|()| f.sync_all());
                if let Err(e) = r {
                    drop(f);
                    // Our own new, partial file.
                    let _ = std::fs::remove_file(&path);
                    return Err(io_err(&path)(e));
                }
                return Ok(path);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                k = k.checked_add(1).ok_or(CoreError::ExportNamesExhausted)?;
            }
            Err(e) => return Err(io_err(&path)(e)),
        }
    }
}

fn track_of(
    track: &crate::Track,
    items: Vec<DawItem>,
    mix: bool,
    sections: &[(u64, &crate::MixSnapshot)],
) -> DawTrack {
    DawTrack {
        name: track.name.clone(),
        color: track.color.as_deref().and_then(parse_color),
        mix: if mix { *track.mix } else { TrackMix::default() },
        sections: sections
            .iter()
            .map(|(p, s)| (*p, s.mix_for(track)))
            .collect(),
        items,
    }
}

/// Section-mix snapshots for `[start, end)` moved by `-start` (FR-40): the
/// one in effect at `start` at 0, then each later one. Empty without the
/// mix or with section mixes off.
fn mix_points(
    session: &Session,
    mix: bool,
    start: u64,
    end: u64,
) -> Vec<(u64, &crate::MixSnapshot)> {
    if !mix || !session.show.section_mixes {
        return Vec::new();
    }
    let all = session.mix_sections();
    let mut out = Vec::new();
    if let Some((_, s)) = all.iter().rev().find(|(p, _)| *p <= start) {
        out.push((0, *s));
    }
    out.extend(
        all.iter()
            .filter(|(p, _)| *p > start && *p < end)
            .map(|(p, s)| (p - start, *s)),
    );
    out
}

/// One value of a track's mix, for an envelope.
type MixValue = dyn Fn(&TrackMix) -> f64;

/// Reaper mute envelope values (SPEC "DAW export"; checked in Reaper).
const RPP_UNMUTED: f64 = 1.0;
const RPP_MUTED: f64 = 0.0;

/// Which of a track's volume, pan and mute change between its sections
/// (and get a Reaper envelope), and its mix at the project's start.
struct RppEnvelopes {
    start: TrackMix,
    points: Vec<(u64, TrackMix)>,
    volume: bool,
    pan: bool,
    mute: bool,
}

impl RppEnvelopes {
    fn of(t: &DawTrack) -> Self {
        let mut points = Vec::with_capacity(t.sections.len() + 1);
        if t.sections.first().is_none_or(|(p, _)| *p > 0) {
            points.push((0, t.mix));
        }
        points.extend(t.sections.iter().copied());
        let start = points[0].1;
        let varies = |f: &dyn Fn(&TrackMix) -> f64| points.iter().any(|(_, m)| f(m) != f(&start));
        RppEnvelopes {
            start,
            volume: varies(&mix_gain),
            pan: varies(&|m| m.pan),
            mute: varies(&|m| f64::from(u8::from(m.mute))),
            points,
        }
    }

    /// The envelopes: square points at 0 and at each section, the fader,
    /// pan or mute they replace left neutral.
    fn write(&self, o: &mut String, rate: u32) {
        let envs: [(bool, &str, &MixValue); 3] = [
            (self.volume, "VOLENV2", &mix_gain),
            // Reaper's pan envelope runs from +1 (left) to −1 (right).
            (self.pan, "PANENV2", &|m| -m.pan),
            (self.mute, "MUTEENV", &|m| {
                if m.mute {
                    RPP_MUTED
                } else {
                    RPP_UNMUTED
                }
            }),
        ];
        for (on, tag, value) in envs {
            if !on {
                continue;
            }
            let _ = writeln!(o, "    <{tag}");
            let _ = writeln!(o, "      ACT 1 -1");
            let _ = writeln!(o, "      VIS 1 1 1");
            let _ = writeln!(o, "      LANEHEIGHT 0 0");
            let _ = writeln!(o, "      ARM 0");
            let _ = writeln!(o, "      DEFSHAPE 1 -1 -1");
            for (p, m) in &self.points {
                let v = value(m);
                // No negative zero in the file.
                let v = if v == 0.0 { 0.0 } else { v };
                let _ = writeln!(o, "      PT {} {v} 1", secs(*p, rate));
            }
            let _ = writeln!(o, "    >");
        }
    }
}

/// A mix's linear volume: 0 when off, exactly 1 at 0 dB.
fn mix_gain(m: &TrackMix) -> f64 {
    if m.is_off() {
        0.0
    } else {
        db_to_gain(m.level_db)
    }
}

fn parse_color(c: &str) -> Option<[u8; 3]> {
    let hex = c.strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(hex, 16).ok()?;
    Some([(v >> 16) as u8, (v >> 8) as u8, v as u8])
}

/// Markers on the timeline, sorted by position then ID.
fn positioned(session: &Session) -> Vec<(u64, &Marker)> {
    let mut v: Vec<(u64, &Marker)> = session
        .markers
        .iter()
        .filter_map(|m| Some((session.marker_timeline_position(m)?, m)))
        .collect();
    v.sort_by_key(|&(p, m)| (p, m.id));
    v
}

fn markers_in(session: &Session, start: u64, end: u64) -> Vec<DawMarker> {
    positioned(session)
        .into_iter()
        .filter(|&(p, _)| p >= start && p < end)
        .map(|(p, m)| DawMarker {
            position: p - start,
            name: m.name.clone(),
        })
        .collect()
}

/// A song start and the next song end of the same song (or both without a
/// song), with no other song start between them, make a region; clipped
/// to `[start, end)`.
fn regions_in(session: &Session, start: u64, end: u64) -> Vec<DawRegion> {
    let mut out = Vec::new();
    let mut open: Option<(u64, &Marker)> = None;
    for (p, m) in positioned(session) {
        match m.kind {
            Some(MarkerKind::SongStart) => open = Some((p, m)),
            Some(MarkerKind::SongEnd) => {
                if let Some((a, s)) = open.take() {
                    if s.song == m.song && p > a {
                        let (a, b) = (a.max(start), p.min(end));
                        if a < b {
                            out.push(DawRegion {
                                start: a - start,
                                end: b - start,
                                name: s.name.clone(),
                            });
                        }
                    }
                }
            }
            None => {}
        }
    }
    out
}

/// Tempo changes from the markers' tempos (FR-30) for `[start, end)`,
/// moved by `-start`. At 0: the tempo in effect at `start` (the latest one
/// at or before it), else the first one after it, else 120 BPM 4/4.
fn tempo_map(session: &Session, start: u64, end: u64) -> Vec<DawTempo> {
    let all: Vec<(u64, crate::MarkerTempo)> = positioned(session)
        .into_iter()
        .filter_map(|(p, m)| Some((p, m.tempo()?)))
        .collect();
    let first = all
        .iter()
        .rev()
        .find(|(p, _)| *p <= start)
        .or_else(|| all.first())
        .map_or(
            DawTempo {
                position: 0,
                bpm: DEFAULT_BPM,
                time_sig: [4, 4],
            },
            |(_, t)| DawTempo {
                position: 0,
                bpm: t.bpm,
                time_sig: t.time_sig,
            },
        );
    let mut out = vec![first];
    let mut seen = HashSet::new();
    for (p, t) in all.iter().filter(|(p, _)| *p > start && *p < end) {
        let point = DawTempo {
            position: p - start,
            bpm: t.bpm,
            time_sig: t.time_sig,
        };
        // Two tempos at one spot: the later marker wins.
        if !seen.insert(point.position) {
            out.pop();
        }
        out.push(point);
    }
    out
}

/// Samples as seconds, the shortest decimal for the exact `f64`.
fn secs(samples: u64, rate: u32) -> String {
    let s = samples as f64 / f64::from(rate.max(1));
    format!("{s}")
}

fn db_to_gain(db: f64) -> f64 {
    if db == 0.0 {
        1.0
    } else {
        10f64.powf(db / 20.0)
    }
}

/// A Reaper string: in double quotes, or single quotes or back quotes if
/// it holds double quotes (Reaper has no escapes; a back quote is then
/// replaced by a single quote).
fn rpp_str(s: &str) -> String {
    let s: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if !s.contains('"') {
        format!("\"{s}\"")
    } else if !s.contains('\'') {
        format!("'{s}'")
    } else {
        format!("`{}`", s.replace('`', "'"))
    }
}

fn xml(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            c if c.is_control() => o.push(' '),
            c => o.push(c),
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_parse_and_name() {
        assert_eq!(DawFormat::parse("Reaper"), Some(DawFormat::Reaper));
        assert_eq!(DawFormat::parse("dawproject"), Some(DawFormat::DawProject));
        assert_eq!(DawFormat::parse("logic"), None);
        assert_eq!(DawFormat::DawProject.extension(), "dawproject");
        assert_eq!(
            serde_json::to_string(&DawFormat::DawProject).unwrap(),
            "\"dawproject\""
        );
    }

    #[test]
    fn strings_and_times() {
        assert_eq!(rpp_str("Kick"), "\"Kick\"");
        assert_eq!(rpp_str("12\" snare"), "'12\" snare'");
        assert_eq!(rpp_str("it's 12\""), "`it's 12\"`");
        assert_eq!(xml("a<b & \"c\""), "a&lt;b &amp; &quot;c&quot;");
        assert_eq!(secs(48_000, 48_000), "1");
        assert_eq!(secs(1, 48_000), "0.000020833333333333333");
        // Every sample reads back as itself.
        for n in [1u64, 47_999, 48_001, 123_456_789, 10 * 3600 * 48_000 + 7] {
            let s: f64 = secs(n, 48_000).parse().unwrap();
            assert_eq!((s * 48_000.0).round() as u64, n);
        }
        assert_eq!(parse_color("#FF8000"), Some([255, 128, 0]));
        assert_eq!(parse_color("red"), None);
    }
}
