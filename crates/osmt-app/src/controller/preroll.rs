// SPDX-License-Identifier: GPL-3.0-or-later

//! Pre-roll in the controller (FR-35): the show's setting goes to the
//! recorder with the channels of the available record tracks whenever
//! either changes (or a new recorder opens), and the memory it uses is
//! shown, with a notice when it had to be shortened.

use osmt_engine::PreRollInfo;

use super::Controller;

/// What was last sent to the recorder.
#[derive(Debug, Default)]
pub(super) struct PreRollCtl {
    /// The length (as bits) and the channels sent, `None` before the
    /// first send to this recorder.
    sent: Option<(Option<u64>, Vec<u16>)>,
    /// What the recorder made of it.
    info: Option<PreRollInfo>,
}

impl PreRollCtl {
    /// A new recorder: the setting is sent again.
    pub(super) fn reset(&mut self) {
        self.sent = None;
        self.info = None;
    }
}

impl Controller {
    /// Switches pre-roll off (`None`) or sets its length in seconds, 1 to
    /// 60 (FR-35). A show setting, like auto-markers.
    pub fn set_pre_roll(&mut self, seconds: Option<f64>) {
        if self.show.pre_roll_s != seconds {
            self.edit_show(|s| s.set_pre_roll(seconds));
        }
        self.sync_pre_roll();
    }

    /// The pre-roll on the open device: its length (after shortening) and
    /// the memory it uses. `None` when off or no record track is available.
    pub fn pre_roll(&self) -> Option<PreRollInfo> {
        self.pre_roll.info
    }

    /// Whether the pre-roll is on but nothing is kept yet because no kept
    /// input has had a signal (FR-35): no cable, or the wrong device.
    pub fn pre_roll_waiting(&self) -> bool {
        self.pre_roll.info.is_some() && self.recorder.as_ref().is_some_and(|r| r.pre_roll_waiting())
    }

    /// Sends the pre-roll to the recorder when the setting, the track
    /// channels or the recorder changed.
    pub(super) fn sync_pre_roll(&mut self) {
        let Some(rec) = &self.recorder else {
            return;
        };
        let channels = self
            .show
            .pre_roll_channels(u32::from(rec.input().channels()));
        // At least 10 s while a schedule is armed (FR-46).
        let seconds = self.effective_pre_roll();
        let key = (seconds.map(f64::to_bits), channels);
        if self.pre_roll.sent.as_ref() == Some(&key) {
            return;
        }
        let info = match rec.set_pre_roll(seconds, &key.1) {
            Ok(info) => info,
            Err(e) => {
                self.error(format!("Pre-roll: {e}"));
                None
            }
        };
        self.pre_roll.sent = Some(key);
        self.pre_roll.info = info;
        if let Some(i) = info.filter(|i| i.shortened) {
            self.warn(format!(
                "Pre-roll shortened to {:.1} s to stay under 1 GiB of memory.",
                i.seconds
            ));
        }
    }
}
