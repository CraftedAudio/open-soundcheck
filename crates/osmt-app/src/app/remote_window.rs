// SPDX-License-Identifier: GPL-3.0-or-later

//! Options → Remote control (FR-17): switch, phone address with QR code,
//! PIN, OSC address and ports; Share (FR-43): switch, Files page address
//! with QR code and share code; and the status-bar indicators.

use std::net::{IpAddr, Ipv4Addr};
use std::time::{Duration, Instant};

use eframe::egui::{self, vec2, Color32, CornerRadius, RichText, Sense, Ui};
use osmt_remote::{
    generate_pin, lan_addresses, phone_address, phone_url, valid_pin, valid_share_code, QrMatrix,
};

use super::OsmtApp;
use crate::controller::{RemoteState, ShareState};

/// How often the list of network addresses is read again while the window
/// is open (adapters come and go, e.g. Wi-Fi joining).
const ADDRESS_REFRESH: Duration = Duration::from_secs(3);
/// White modules around a QR code (the standard quiet zone).
const QR_QUIET: usize = 4;
/// Size of the QR code on screen, in points.
const QR_SIZE: f32 = 190.0;

const ON_GREEN: Color32 = Color32::from_rgb(90, 200, 110);
const ERROR_RED: Color32 = Color32::from_rgb(255, 90, 90);
const WARN_AMBER: Color32 = Color32::from_rgb(240, 160, 40);

/// State of the Remote control window.
#[derive(Debug, Default)]
pub struct RemoteWindow {
    /// Whether the window is open.
    pub open: bool,
    /// Shown instead of this computer's addresses (manual screenshots, so
    /// they show no real address).
    pub fixed_addresses: Option<Vec<Ipv4Addr>>,
    ips: Vec<Ipv4Addr>,
    ips_read: Option<Instant>,
    pin_edit: Option<String>,
    code_edit: Option<String>,
    ports_edit: Option<(u16, u16)>,
    qr: Option<(String, Option<QrMatrix>)>,
    share_qr: QrCache,
}

/// A QR code, made again only when its text changes.
#[derive(Debug, Default)]
pub struct QrCache(Option<(String, Option<QrMatrix>)>);

impl QrCache {
    /// The QR code of `text`.
    pub fn get(&mut self, text: &str) -> Option<&QrMatrix> {
        if self.0.as_ref().is_none_or(|(t, _)| t != text) {
            self.0 = Some((text.to_string(), QrMatrix::new(text)));
        }
        self.0.as_ref().and_then(|(_, q)| q.as_ref())
    }
}

impl RemoteWindow {
    /// This computer's addresses, read again every few seconds.
    pub(super) fn addresses(&mut self, now: Instant) -> &[Ipv4Addr] {
        if let Some(f) = &self.fixed_addresses {
            return f;
        }
        if self
            .ips_read
            .is_none_or(|t| now.duration_since(t) >= ADDRESS_REFRESH)
        {
            self.ips = lan_addresses();
            self.ips_read = Some(now);
        }
        &self.ips
    }

    /// The QR code for `url`, made again only when the link changes.
    fn qr(&mut self, url: &str) -> Option<&QrMatrix> {
        if self.qr.as_ref().is_none_or(|(u, _)| u != url) {
            self.qr = Some((url.to_string(), QrMatrix::new(url)));
        }
        self.qr.as_ref().and_then(|(_, q)| q.as_ref())
    }
}

/// The address to show for the phone: the chosen one if this computer
/// still has it, else the first one.
pub fn phone_ip(ips: &[Ipv4Addr], chosen: Option<Ipv4Addr>) -> Option<Ipv4Addr> {
    chosen
        .filter(|c| ips.contains(c))
        .or_else(|| ips.first().copied())
}

impl OsmtApp {
    /// The remote item in the status bar: nothing when off, green when on,
    /// red when it could not start. A click opens the Remote window.
    pub(super) fn remote_indicator(&mut self, ui: &mut Ui) {
        let (text, color, hover) = match self.ctl.remote_state() {
            RemoteState::Off => return,
            RemoteState::On { osc, web } => {
                let ip = phone_ip(
                    self.remote.addresses(std::time::Instant::now()),
                    self.ctl.settings().remote.address,
                );
                let hover = match ip {
                    Some(ip) => format!(
                        "Phone: {}\nOSC: UDP {ip}:{}\nClick for the QR code and PIN.",
                        phone_address(IpAddr::V4(ip), web.port()),
                        osc.port()
                    ),
                    None => format!(
                        "Phone page on TCP port {}, OSC on UDP port {}.\nNo network address found.",
                        web.port(),
                        osc.port()
                    ),
                };
                ("Remote on", ON_GREEN, hover)
            }
            RemoteState::Failed(e) => ("Remote: error", ERROR_RED, e),
        };
        if ui
            .add(egui::Button::new(RichText::new(text).color(color)).small())
            .on_hover_text(hover)
            .clicked()
        {
            self.remote.open = true;
        }
        ui.separator();
    }

    /// Options → Remote control.
    pub(super) fn remote_window(&mut self, ctx: &egui::Context, now: Instant) {
        if !self.remote.open {
            return;
        }
        let mut open = true;
        // Tall enough for the remote and the Share part with its QR code;
        // it scrolls on a small screen.
        let tall = (ctx.content_rect().height() - 120.0).max(300.0);
        egui::Window::new("Remote control")
            .open(&mut open)
            .default_width(460.0)
            .resizable(false)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .max_height(tall)
                    .min_scrolled_height(tall)
                    .show(ui, |ui| {
                        self.remote_body(ui, now);
                        ui.separator();
                        self.share_ui(ui, now);
                    });
            });
        self.remote.open = open;
        if !open {
            self.remote.pin_edit = None;
            self.remote.code_edit = None;
            self.remote.ports_edit = None;
        }
    }

    /// The Share item in the status bar (FR-43): nothing when off.
    pub(super) fn share_indicator(&mut self, ui: &mut Ui) {
        let (text, color, hover) = match self.ctl.share_state() {
            ShareState::Off => return,
            ShareState::On { code, .. } => (
                "Share on",
                ON_GREEN,
                format!("Bounces and reports can be downloaded with the code {code}.\nClick for the QR code."),
            ),
            ShareState::Failed(e) => ("Share: error", ERROR_RED, e),
        };
        if ui
            .add(egui::Button::new(RichText::new(text).color(color)).small())
            .on_hover_text(hover)
            .clicked()
        {
            self.remote.open = true;
        }
        ui.separator();
    }

    /// Share (FR-43) in Options → Remote.
    fn share_ui(&mut self, ui: &mut Ui, now: Instant) {
        let state = self.ctl.share_state();
        let settings = self.ctl.settings().remote.clone();
        ui.horizontal(|ui| {
            let mut on = settings.share;
            if ui
                .checkbox(&mut on, RichText::new("Share files to phones").strong())
                .changed()
            {
                self.ctl.set_share_enabled(on);
            }
            match &state {
                ShareState::Off => ui.weak("Off"),
                ShareState::On { .. } => ui.colored_label(ON_GREEN, "Sharing"),
                ShareState::Failed(_) => ui.colored_label(ERROR_RED, "Not running"),
            };
        });
        if let ShareState::Failed(e) = &state {
            ui.colored_label(ERROR_RED, e);
        }
        ui.label(
            "The band downloads this recording's bounces and show reports on \
             their phones, with a share code that opens nothing else: no \
             transport, no markers, no commands. Downloads stop while recording.",
        );
        let ShareState::On { web, code } = state else {
            return;
        };
        let ips = self.remote.addresses(now).to_vec();
        let ip = phone_ip(&ips, settings.address);
        if ips.len() > 1 && !settings.enabled {
            ui.horizontal(|ui| {
                ui.label("Network:");
                let mut pick = ip;
                egui::ComboBox::from_id_salt("share-ip")
                    .selected_text(pick.map_or(String::new(), |i| i.to_string()))
                    .show_ui(ui, |ui| {
                        for a in &ips {
                            ui.selectable_value(&mut pick, Some(*a), a.to_string());
                        }
                    });
                if pick != ip {
                    let r = self.ctl.edit_remote(|r| r.address = pick);
                    self.report(r);
                }
            });
        }
        match (ip, self.ctl.share_link(&ips)) {
            (Some(ip), Some(url)) => {
                let address = format!("{}/files", phone_address(IpAddr::V4(ip), web.port()));
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&address).monospace().size(16.0));
                    if ui
                        .small_button("Copy link")
                        .on_hover_text("Copies the link with the share code")
                        .clicked()
                    {
                        ui.ctx().copy_text(url.clone());
                    }
                });
                ui.horizontal(|ui| {
                    if let Some(q) = self.remote.share_qr.get(&url) {
                        draw_qr(ui, q);
                    }
                    ui.vertical(|ui| {
                        ui.label("Show this to the band: scan with the phone's camera.");
                        ui.label("The code is in the QR code, so the Files page opens at once.");
                        ui.add_space(6.0);
                        ui.label("Phones must be on the same network.");
                    });
                });
                let clock = url.replacen("/files#", "/clock#", 1);
                ui.horizontal(|ui| {
                    ui.label("Big clock on a phone (read-only):");
                    ui.label(
                        RichText::new(format!(
                            "{}/clock",
                            phone_address(IpAddr::V4(ip), web.port())
                        ))
                        .monospace(),
                    );
                    if ui
                        .small_button("Copy link")
                        .on_hover_text("Copies the Clock page's link with the share code")
                        .clicked()
                    {
                        ui.ctx().copy_text(clock);
                    }
                });
            }
            _ => {
                ui.colored_label(
                    WARN_AMBER,
                    "No network address found. Connect this computer to the network \
                     the phones are on.",
                );
            }
        }
        self.code_ui(ui, &code);
    }

    fn code_ui(&mut self, ui: &mut Ui, code: &str) {
        ui.horizontal(|ui| {
            ui.label("Share code:");
            match &mut self.remote.code_edit {
                None => {
                    ui.label(RichText::new(code).monospace().size(20.0).strong());
                    if ui.small_button("Change").clicked() {
                        self.remote.code_edit = Some(code.to_string());
                    }
                    if ui
                        .small_button("New code")
                        .on_hover_text("A new random code; phones must scan or type it again")
                        .clicked()
                    {
                        let r = self.ctl.new_share_code();
                        self.report(r);
                    }
                }
                Some(edit) => {
                    let resp = ui.add(
                        egui::TextEdit::singleline(edit)
                            .char_limit(6)
                            .desired_width(80.0)
                            .font(egui::TextStyle::Monospace),
                    );
                    *edit = edit.to_ascii_uppercase();
                    let ok = valid_share_code(edit);
                    let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    let set = ui.add_enabled(ok, egui::Button::new("Set")).clicked();
                    let cancel = ui.button("Cancel").clicked();
                    if !ok {
                        ui.weak("6 letters and digits, no I, L, O, 0 or 1");
                    }
                    if (set || enter) && ok {
                        let new = edit.clone();
                        self.remote.code_edit = None;
                        let r = self.ctl.edit_remote(|r| r.share_code = Some(new));
                        self.report(r);
                    } else if cancel {
                        self.remote.code_edit = None;
                    }
                }
            }
        });
        ui.weak("Separate from the remote's PIN. After 5 wrong codes, a phone is locked out for 60 seconds.");
    }

    fn remote_body(&mut self, ui: &mut Ui, now: Instant) {
        let state = self.ctl.remote_state();
        let settings = self.ctl.settings().remote.clone();

        ui.horizontal(|ui| {
            let mut on = settings.enabled;
            if ui
                .checkbox(&mut on, RichText::new("Remote on").strong())
                .changed()
            {
                self.ctl.set_remote_enabled(on);
            }
            match &state {
                RemoteState::Off => ui.weak("Off: no network port is open."),
                RemoteState::On { .. } => ui.colored_label(ON_GREEN, "Listening"),
                RemoteState::Failed(_) => ui.colored_label(ERROR_RED, "Not running"),
            };
        });
        if let RemoteState::Failed(e) = &state {
            ui.colored_label(ERROR_RED, e);
            if ui.button("Try again").clicked() {
                self.ctl.restart_remote();
            }
        }
        ui.label(
            "Run play, markers, record, splice and stop from a phone or an OSC \
             controller. Stopping a recording needs a confirmation: hold Stop \
             for 1 second on the phone, or send /osmt/record/stop 1.",
        );
        ui.colored_label(
            WARN_AMBER,
            "⚠ OSC has no PIN: anyone on this network who knows the port can \
             control the recorder. Switch the remote on only on a network you trust.",
        );

        let RemoteState::On { osc, web } = state else {
            ui.add_space(4.0);
            self.ports_ui(ui, &settings);
            return;
        };
        let ips = self.remote.addresses(now).to_vec();
        let ip = phone_ip(&ips, settings.address);
        let pin = settings.pin.clone().unwrap_or_default();

        ui.separator();
        ui.heading("Phone");
        if ips.len() > 1 {
            ui.horizontal(|ui| {
                ui.label("Network:");
                let mut pick = ip;
                egui::ComboBox::from_id_salt("remote-ip")
                    .selected_text(pick.map_or(String::new(), |i| i.to_string()))
                    .show_ui(ui, |ui| {
                        for a in &ips {
                            ui.selectable_value(&mut pick, Some(*a), a.to_string());
                        }
                    });
                if pick != ip {
                    let r = self.ctl.edit_remote(|r| r.address = pick);
                    self.report(r);
                }
            })
            .response
            .on_hover_text("This computer is on several networks. Pick the one the phone is on.");
        }
        match ip {
            Some(ip) => {
                let ip = IpAddr::V4(ip);
                let address = phone_address(ip, web.port());
                let url = phone_url(ip, web.port(), &pin);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&address).monospace().size(16.0));
                    if ui
                        .small_button("Copy link")
                        .on_hover_text("Copies the link with the PIN")
                        .clicked()
                    {
                        ui.ctx().copy_text(url.clone());
                    }
                });
                ui.horizontal(|ui| {
                    if let Some(q) = self.remote.qr(&url) {
                        draw_qr(ui, q);
                    }
                    ui.vertical(|ui| {
                        ui.label("Scan with the phone's camera.");
                        ui.label("The code includes the PIN, so the phone logs in at once.");
                        ui.add_space(6.0);
                        ui.label("The phone must be on the same network.");
                    });
                });
            }
            None => {
                ui.colored_label(
                    WARN_AMBER,
                    "No network address found. Connect this computer to the network \
                     the phone is on.",
                );
            }
        }
        self.pin_ui(ui, &pin);

        ui.separator();
        ui.heading("OSC");
        match ip {
            Some(ip) => ui.label(RichText::new(format!("UDP {ip}:{}", osc.port())).monospace()),
            None => ui.label(format!("UDP port {}", osc.port())),
        };
        egui::CollapsingHeader::new("OSC commands").show(ui, |ui| {
            egui::Grid::new("osc-commands")
                .striped(true)
                .show(ui, |ui| {
                    for (addr, what) in OSC_HELP {
                        ui.label(RichText::new(*addr).monospace());
                        ui.label(*what);
                        ui.end_row();
                    }
                });
        });

        ui.separator();
        self.ports_ui(ui, &settings);
    }

    fn pin_ui(&mut self, ui: &mut Ui, pin: &str) {
        ui.horizontal(|ui| {
            ui.label("PIN:");
            match &mut self.remote.pin_edit {
                None => {
                    ui.label(RichText::new(pin).monospace().size(20.0).strong());
                    if ui.small_button("Change").clicked() {
                        self.remote.pin_edit = Some(pin.to_string());
                    }
                    if ui
                        .small_button("New PIN")
                        .on_hover_text("A new random PIN; phones must log in again")
                        .clicked()
                    {
                        let new = generate_pin();
                        let r = self.ctl.edit_remote(|r| r.pin = Some(new));
                        self.report(r);
                    }
                }
                Some(edit) => {
                    let resp = ui.add(
                        egui::TextEdit::singleline(edit)
                            .char_limit(4)
                            .desired_width(60.0)
                            .font(egui::TextStyle::Monospace),
                    );
                    edit.retain(|c| c.is_ascii_digit());
                    let ok = valid_pin(edit);
                    let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    let set = ui.add_enabled(ok, egui::Button::new("Set")).clicked();
                    let cancel = ui.button("Cancel").clicked();
                    if !ok {
                        ui.weak("4 digits");
                    }
                    if (set || enter) && ok {
                        let new = edit.clone();
                        self.remote.pin_edit = None;
                        let r = self.ctl.edit_remote(|r| r.pin = Some(new));
                        self.report(r);
                    } else if cancel {
                        self.remote.pin_edit = None;
                    }
                }
            }
        });
        ui.weak("After 5 wrong PINs, a phone is locked out for 60 seconds.");
    }

    fn ports_ui(&mut self, ui: &mut Ui, settings: &crate::settings::RemoteSettings) {
        let current = (settings.web_port, settings.osc_port);
        let (mut web, mut osc) = self.remote.ports_edit.unwrap_or(current);
        egui::CollapsingHeader::new("Ports").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("Phone page (TCP)");
                ui.add(egui::DragValue::new(&mut web).range(1024..=65535));
                ui.label("OSC (UDP)");
                ui.add(egui::DragValue::new(&mut osc).range(1024..=65535));
            });
            let changed = (web, osc) != current;
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(changed, egui::Button::new("Apply"))
                    .clicked()
                {
                    let r = self.ctl.edit_remote(|r| {
                        r.web_port = web;
                        r.osc_port = osc;
                    });
                    self.report(r);
                    self.remote.ports_edit = None;
                    return;
                }
                if ui
                    .add_enabled(
                        current != (osmt_remote::DEFAULT_WEB_PORT, osmt_remote::DEFAULT_OSC_PORT),
                        egui::Button::new("Defaults"),
                    )
                    .clicked()
                {
                    let r = self.ctl.edit_remote(|r| {
                        r.web_port = osmt_remote::DEFAULT_WEB_PORT;
                        r.osc_port = osmt_remote::DEFAULT_OSC_PORT;
                    });
                    self.report(r);
                    self.remote.ports_edit = None;
                    return;
                }
                self.remote.ports_edit = changed.then_some((web, osc));
            });
        });
    }
}

/// The OSC addresses, for the window's help table (SPEC "Remote control").
const OSC_HELP: &[(&str, &str)] = &[
    ("/osmt/play", "Play"),
    ("/osmt/pause", "Pause"),
    ("/osmt/toggle", "Play / pause"),
    ("/osmt/start", "Go to start"),
    ("/osmt/marker/prev", "Previous marker"),
    ("/osmt/marker/next", "Next marker"),
    ("/osmt/loop", "Loop on / off"),
    ("/osmt/marker", "Add a marker (optional name)"),
    ("/osmt/record", "Record"),
    ("/osmt/splice", "Splice"),
    ("/osmt/record/stop 1", "Stop recording (needs the 1)"),
    ("/osmt/status", "One status reply"),
    ("/osmt/subscribe", "Status updates for 60 s"),
];

/// Draws a QR code: black modules on white, with the quiet zone.
pub(super) fn draw_qr(ui: &mut Ui, q: &QrMatrix) {
    let n = q.width() + 2 * QR_QUIET;
    let (rect, _) = ui.allocate_exact_size(vec2(QR_SIZE, QR_SIZE), Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, CornerRadius::same(4), Color32::WHITE);
    let m = QR_SIZE / n as f32;
    for y in 0..q.width() {
        // One rectangle per run of dark modules keeps the shape count low.
        let mut x = 0;
        while x < q.width() {
            if !q.dark(x, y) {
                x += 1;
                continue;
            }
            let start = x;
            while x < q.width() && q.dark(x, y) {
                x += 1;
            }
            let min = rect.min + vec2((start + QR_QUIET) as f32 * m, (y + QR_QUIET) as f32 * m);
            let size = vec2((x - start) as f32 * m, m);
            // A hair of overlap hides seams between rows.
            p.rect_filled(
                egui::Rect::from_min_size(min, size + vec2(0.0, 0.5)),
                0.0,
                Color32::BLACK,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_ip_keeps_the_choice_while_it_exists() {
        let a = Ipv4Addr::new(10, 0, 0, 5);
        let b = Ipv4Addr::new(192, 168, 1, 20);
        assert_eq!(phone_ip(&[a, b], None), Some(a));
        assert_eq!(phone_ip(&[a, b], Some(b)), Some(b));
        // The chosen adapter is gone: fall back to the first.
        assert_eq!(phone_ip(&[a], Some(b)), Some(a));
        assert_eq!(phone_ip(&[], Some(b)), None);
    }
}
