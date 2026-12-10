// SPDX-License-Identifier: GPL-3.0-or-later

//! Import preview and apply (FR-28).
//!
//! [`ImportPlan::new`] works out, without changing the show, which track
//! each console channel goes to and what changes; [`ImportPlan::apply`]
//! makes those changes through the show's editing methods, so the track
//! rules hold: IDs and lane order never change, raising the track count
//! only adds tracks (FR-19), an empty name restores the default (FR-18), and
//! tracks above the device's channel count keep their channel (FR-22).

use osmt_core::{CoreError, ShowConfig, MAX_TRACKS};

use crate::ConsoleChannel;

/// Which track each console channel goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mapping {
    /// Console channel N → every track whose console channel is set to N
    /// ([`osmt_core::ConsoleRoute`]), and the first track on channel N
    /// without one. Channel numbers do not change.
    #[default]
    ByChannel,
    /// The Nth console channel in the list → track N, which also takes that
    /// channel number.
    TrackOrder,
}

/// Positions of the tracks that take console channel `channel`: those
/// whose console channel is set to it, and the first track on that channel
/// without one (several tracks on one channel record the same input).
pub(crate) fn tracks_on(show: &ShowConfig, channel: u32) -> Vec<usize> {
    let mut first_default = true;
    show.tracks()
        .iter()
        .enumerate()
        .filter(|(_, t)| match t.console {
            Some(_) => t.console_channel() == Some(channel),
            None if t.channel == channel => std::mem::replace(&mut first_default, false),
            None => false,
        })
        .map(|(p, _)| p)
        .collect()
}

/// Import choices, set in the preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImportOptions {
    /// How console channels map to tracks.
    pub mapping: Mapping,
    /// Add a track for every console channel that has none, on that
    /// channel (FR-19: only adds, existing tracks unchanged).
    pub raise_track_count: bool,
    /// Take names.
    pub names: bool,
    /// Take colors (a console channel without a color leaves the track's
    /// color alone).
    pub colors: bool,
    /// Leave a track's name alone when the console's name is empty (else it
    /// is reset to its default name).
    pub skip_empty_names: bool,
}

impl Default for ImportOptions {
    fn default() -> Self {
        ImportOptions {
            mapping: Mapping::ByChannel,
            raise_track_count: false,
            names: true,
            colors: true,
            skip_empty_names: true,
        }
    }
}

/// One console channel in the preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportRow {
    /// The console channel.
    pub console: ConsoleChannel,
    /// Target track ID, if any track takes this channel.
    pub track_id: Option<u32>,
    /// 1-based track number of the target.
    pub track_number: Option<usize>,
    /// The target is a track the import adds.
    pub new_track: bool,
    /// Track name before the import.
    pub old_name: String,
    /// New name, if it changes.
    pub new_name: Option<String>,
    /// Track color before the import.
    pub old_color: Option<String>,
    /// New color, if it changes.
    pub new_color: Option<String>,
    /// Track channel before the import.
    pub old_channel: Option<u32>,
    /// New channel, if it changes ([`Mapping::TrackOrder`], or a track the
    /// import adds).
    pub new_channel: Option<u32>,
}

impl ImportRow {
    /// Whether this row changes anything.
    pub fn changes(&self) -> bool {
        self.new_track
            || self.new_name.is_some()
            || self.new_color.is_some()
            || self.new_channel.is_some()
    }
}

/// What an import will do to a show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportPlan {
    /// One row per console channel and track it goes to (one without a
    /// track if none takes it), in the order given.
    pub rows: Vec<ImportRow>,
    /// Track count before the import.
    pub old_track_count: usize,
    /// Track count after the import (only ever higher or equal).
    pub new_track_count: usize,
    options: ImportOptions,
}

impl ImportPlan {
    /// Works out the import of `channels` into `show` (the show is not
    /// changed).
    pub fn new(show: &ShowConfig, channels: &[ConsoleChannel], options: ImportOptions) -> Self {
        let old_track_count = show.track_count();
        // (console channel index, target track position): one pair per
        // track a channel goes to, or one without a track.
        let mut targets: Vec<(usize, Option<usize>)> = match options.mapping {
            Mapping::ByChannel => channels
                .iter()
                .enumerate()
                .flat_map(|(i, c)| {
                    let mut to: Vec<(usize, Option<usize>)> = tracks_on(show, c.channel)
                        .into_iter()
                        .map(|p| (i, Some(p)))
                        .collect();
                    if to.is_empty() {
                        to.push((i, None));
                    }
                    to
                })
                .collect(),
            Mapping::TrackOrder => (0..channels.len())
                .map(|i| (i, (i < old_track_count).then_some(i)))
                .collect(),
        };
        let mut after = show.clone();
        if options.raise_track_count {
            // One new track for every console channel without a track; it
            // takes that console channel's number.
            let missing = targets.iter().filter(|(_, t)| t.is_none()).count();
            let want = (old_track_count + missing).min(MAX_TRACKS);
            if want > old_track_count {
                // `want` is within 1..=256, so this cannot fail.
                let _ = after.set_track_count(want);
                let mut next = old_track_count;
                for (_, t) in targets.iter_mut().filter(|(_, t)| t.is_none()) {
                    if next < want {
                        *t = Some(next);
                        next += 1;
                    }
                }
            }
        }
        let tracks = after.tracks();
        let rows = targets
            .iter()
            .map(|&(i, target)| {
                let c = &channels[i];
                let Some(pos) = target else {
                    return ImportRow {
                        console: c.clone(),
                        track_id: None,
                        track_number: None,
                        new_track: false,
                        old_name: String::new(),
                        new_name: None,
                        old_color: None,
                        new_color: None,
                        old_channel: None,
                        new_channel: None,
                    };
                };
                let t = &tracks[pos];
                let new_track = pos >= old_track_count;
                let name = c.name.trim();
                let new_name = if !options.names || (name.is_empty() && options.skip_empty_names) {
                    None
                } else if name.is_empty() {
                    after.default_name_for(t.id)
                } else {
                    Some(name.to_owned())
                }
                .filter(|n| *n != t.name);
                let new_color = c
                    .color
                    .clone()
                    .filter(|col| options.colors && t.color.as_ref() != Some(col));
                let new_channel = ((options.mapping == Mapping::TrackOrder || new_track)
                    && c.channel != t.channel)
                    .then_some(c.channel);
                ImportRow {
                    console: c.clone(),
                    track_id: Some(t.id),
                    track_number: Some(pos + 1),
                    new_track,
                    old_name: t.name.clone(),
                    new_name,
                    old_color: t.color.clone(),
                    new_color,
                    old_channel: Some(t.channel),
                    new_channel,
                }
            })
            .collect();
        ImportPlan {
            rows,
            old_track_count,
            new_track_count: after.track_count(),
            options,
        }
    }

    /// The options the plan was made with.
    pub fn options(&self) -> ImportOptions {
        self.options
    }

    /// How many tracks the import changes or adds.
    pub fn change_count(&self) -> usize {
        let changed = self
            .rows
            .iter()
            .filter(|r| r.changes() && !r.new_track)
            .count();
        changed + self.new_track_count - self.old_track_count
    }

    /// Console channels that no track takes.
    pub fn unmatched(&self) -> impl Iterator<Item = &ImportRow> {
        self.rows.iter().filter(|r| r.track_id.is_none())
    }

    /// Applies the plan to `show` (the show it was made from). Returns how
    /// many tracks changed or were added. On an error the show may be partly
    /// changed; tracks that no longer exist are skipped.
    pub fn apply(&self, show: &mut ShowConfig) -> Result<usize, CoreError> {
        if self.new_track_count > show.track_count() {
            show.set_track_count(self.new_track_count)?;
        }
        for row in &self.rows {
            let Some(id) = row.track_id.filter(|id| show.track(*id).is_some()) else {
                continue;
            };
            if let Some(name) = &row.new_name {
                show.rename(id, name)?;
            }
            if let Some(color) = &row.new_color {
                show.set_color(&[id], Some(color))?;
            }
            if let Some(ch) = row.new_channel {
                show.set_channel(id, ch)?;
            }
        }
        Ok(self.change_count())
    }
}
