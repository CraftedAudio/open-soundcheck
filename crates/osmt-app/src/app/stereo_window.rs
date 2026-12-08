// SPDX-License-Identifier: GPL-3.0-or-later

//! Options → Stereo mix (FR-39): where the stereo mix plays (another output
//! device or a pair of the main device's outputs) and its state; the
//! **Stereo mix** switch for the transport and the Mixer view; and the
//! status-bar indicator.

use eframe::egui::{self, Button, Color32, RichText, Ui};
use osmt_engine::{DeviceInfo, HostInfo};

use super::OsmtApp;
use crate::controller::{Mode, StereoLink};

const OK_GREEN: Color32 = Color32::from_rgb(90, 200, 110);
const WARN_AMBER: Color32 = Color32::from_rgb(240, 160, 40);
const ERROR_RED: Color32 = Color32::from_rgb(255, 90, 90);
const SWITCH_ON: Color32 = Color32::from_rgb(40, 110, 150);

/// State of the Stereo mix window.
#[derive(Debug, Default)]
pub struct StereoWindow {
    /// Whether the window is open.
    pub open: bool,
    hosts: Option<Vec<HostInfo>>,
    /// Output devices (two or more outputs) of the chosen host.
    devices: Option<(String, Result<Vec<DeviceInfo>, String>)>,
}

impl OsmtApp {
    pub(super) fn stereo_window(&mut self, ctx: &egui::Context) {
        if !self.stereo.open {
            self.stereo.hosts = None;
            self.stereo.devices = None;
            return;
        }
        let mut open = true;
        egui::Window::new("Stereo mix")
            .open(&mut open)
            .default_width(440.0)
            .resizable(false)
            .show(ctx, |ui| self.stereo_body(ui));
        self.stereo.open = open;
    }

    fn stereo_body(&mut self, ui: &mut Ui) {
        ui.label(
            "The mixer's stereo mix, for headphones or a second output. It is only for \
             listening: never recorded, never written to a file. In playback it plays instead \
             of the device outputs; while recording it plays alongside them.",
        );
        ui.weak(
            "Live inputs reach it about 20 to 50 ms late: fine for checking, not for performing to.",
        );
        ui.add_space(6.0);
        let mut on = self.ctl.stereo_on();
        if ui
            .checkbox(&mut on, RichText::new("Stereo mix on").strong())
            .on_hover_text("Off at each start of the app")
            .changed()
        {
            self.ctl.set_stereo_on(on);
        }
        ui.add_space(4.0);

        let mut s = self.ctl.stereo_settings().clone();
        let main_name = self
            .ctl
            .device_info()
            .map_or_else(|| "the main device".to_owned(), |d| d.name.clone());
        ui.radio_value(&mut s.main_pair, false, "Another output device");
        ui.add_enabled_ui(!s.main_pair, |ui| {
            ui.indent("stereo-device", |ui| {
                let host = s
                    .host
                    .clone()
                    .unwrap_or_else(osmt_engine::stereo_default_host);
                if self.stereo.hosts.is_none() {
                    self.stereo.hosts = Some(osmt_engine::list_hosts());
                }
                if self.stereo.devices.as_ref().is_none_or(|(h, _)| *h != host) {
                    let list = osmt_engine::list_devices(&host)
                        .map(|d| d.into_iter().filter(|d| d.output_channels >= 2).collect())
                        .map_err(|e| e.to_string());
                    self.stereo.devices = Some((host.clone(), list));
                }
                ui.horizontal(|ui| {
                    ui.label("Host:");
                    egui::ComboBox::from_id_salt("stereo-host")
                        .selected_text(&host)
                        .show_ui(ui, |ui| {
                            for h in self.stereo.hosts.iter().flatten() {
                                if ui.selectable_label(h.name == host, &h.name).clicked() {
                                    s.host = Some(h.name.clone());
                                    s.device = None;
                                }
                            }
                        });
                    if ui.button("Refresh").clicked() {
                        self.stereo.hosts = None;
                        self.stereo.devices = None;
                    }
                });
                let asio_main = self.ctl.device_info().is_some_and(|d| d.host == "ASIO");
                if asio_main && host == "ASIO" {
                    ui.colored_label(
                        WARN_AMBER,
                        "Only one ASIO driver runs at a time: use a WASAPI device, or a pair of \
                         the main device's outputs.",
                    );
                }
                ui.horizontal(|ui| {
                    ui.label("Device:");
                    let current = s
                        .device
                        .clone()
                        .unwrap_or_else(|| "Default output".to_owned());
                    egui::ComboBox::from_id_salt("stereo-device")
                        .selected_text(current)
                        .width(260.0)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut s.device, None, "Default output");
                            match self.stereo.devices.as_ref().map(|(_, d)| d) {
                                Some(Ok(list)) => {
                                    for d in list {
                                        ui.selectable_value(
                                            &mut s.device,
                                            Some(d.name.clone()),
                                            format!("{} ({} outputs)", d.name, d.output_channels),
                                        );
                                    }
                                }
                                Some(Err(e)) => {
                                    ui.colored_label(ERROR_RED, e);
                                }
                                None => {}
                            }
                        });
                });
            });
        });
        ui.radio_value(
            &mut s.main_pair,
            true,
            format!("A pair of {main_name}'s outputs"),
        );
        ui.horizontal(|ui| {
            ui.label("Outputs:");
            let outs = if s.main_pair {
                self.ctl.output_channels()
            } else {
                self.stereo.devices.as_ref().and_then(|(_, d)| {
                    let list = d.as_ref().ok()?;
                    let dev = match &s.device {
                        Some(n) => list.iter().find(|d| &d.name == n),
                        None => list.first(),
                    }?;
                    Some(u32::from(dev.output_channels))
                })
            }
            .unwrap_or(2)
            .clamp(2, 256);
            let max_left = u16::try_from(outs - 1).unwrap_or(1);
            let text = |l: u16| format!("{}–{}", l, l + 1);
            egui::ComboBox::from_id_salt("stereo-pair")
                .selected_text(text(s.left))
                .show_ui(ui, |ui| {
                    for l in (1..=max_left).step_by(2) {
                        ui.selectable_value(&mut s.left, l, text(l));
                    }
                });
        });
        if s != *self.ctl.stereo_settings() {
            self.ctl.set_stereo_settings(s);
        }
        let overlap = self.ctl.stereo_pair_overlap();
        if !overlap.is_empty() {
            ui.colored_label(
                WARN_AMBER,
                format!(
                    "Outputs {} are also used by: {}.",
                    self.ctl.stereo_pair_text(),
                    overlap.join(", ")
                ),
            );
        }

        ui.add_space(6.0);
        ui.separator();
        match self.ctl.stereo_link() {
            StereoLink::Off => {
                ui.weak("Off.");
            }
            StereoLink::Waiting => {
                ui.colored_label(WARN_AMBER, "Waiting for the audio device.");
            }
            StereoLink::Lost(why) => {
                ui.colored_label(
                    ERROR_RED,
                    format!("Stopped: {why}. It starts again when the device returns."),
                );
            }
            StereoLink::Playing => {
                if let Some(st) = self.ctl.stereo_status() {
                    let text = if self.ctl.stereo_settings().main_pair {
                        format!(
                            "Playing on outputs {} of the main device, about {:.0} ms behind.",
                            self.ctl.stereo_pair_text(),
                            st.latency_ms
                        )
                    } else {
                        format!(
                            "Playing at {} Hz, about {:.0} ms behind (clock correction {:+.0} ppm).",
                            st.sample_rate, st.latency_ms, st.correction_ppm
                        )
                    };
                    ui.colored_label(OK_GREEN, text);
                    ui.label(format!(
                        "Limited: {} frames · gaps: {} frames · dropped: {} frames · errors: {}",
                        st.limited_frames,
                        st.underrun_frames,
                        st.overflow_frames + self.ctl.stereo_dropped_frames(),
                        st.errors
                    ));
                }
            }
        }
    }

    /// The **Stereo mix** switch (transport and Mixer view).
    pub(super) fn stereo_switch(&mut self, ui: &mut Ui) {
        let on = self.ctl.stereo_on();
        let fill = if on {
            SWITCH_ON
        } else {
            ui.visuals().widgets.inactive.weak_bg_fill
        };
        let hover = if self.ctl.mode() == Mode::Recording {
            "Stereo mix of the live inputs and play tracks, alongside the device outputs (FR-39)"
        } else {
            "Play back to the stereo mix instead of the device outputs (FR-39). Options → Stereo mix chooses where it plays."
        };
        let resp = ui
            .add(Button::new("🎧 Stereo mix").selected(on).fill(fill))
            .on_hover_text(hover);
        if resp.clicked() {
            self.ctl.set_stereo_on(!on);
        }
        resp.context_menu(|ui| {
            if ui.button("Stereo mix settings…").clicked() {
                self.stereo.open = true;
                ui.close();
            }
        });
    }

    /// The status-bar stereo-mix indicator (when on); click opens the
    /// window.
    pub(super) fn stereo_indicator(&mut self, ui: &mut Ui) {
        let (text, color, hover) = match self.ctl.stereo_link() {
            StereoLink::Off => return,
            StereoLink::Waiting => (
                "Stereo mix…",
                WARN_AMBER,
                "Waiting for the audio device.".to_owned(),
            ),
            StereoLink::Playing => {
                let hover = self.ctl.stereo_status().map_or_else(String::new, |s| {
                    format!("Playing, about {:.0} ms behind.", s.latency_ms)
                });
                ("Stereo mix", OK_GREEN, hover)
            }
            StereoLink::Lost(why) => (
                "Stereo mix: lost",
                ERROR_RED,
                format!("{why}. It starts again when the device returns."),
            ),
        };
        if ui
            .add(Button::new(RichText::new(text).color(color)).small())
            .on_hover_text(hover)
            .clicked()
        {
            self.stereo.open = true;
        }
        ui.separator();
    }
}
