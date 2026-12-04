// SPDX-License-Identifier: GPL-3.0-or-later

//! The phone's way in (FR-17): this computer's network addresses, the
//! phone link with its PIN, and that link as a QR code.

use std::net::{IpAddr, Ipv4Addr};

/// This computer's IPv4 addresses a phone could reach: every network
/// adapter's, without loopback. Private LAN addresses (192.168.x, 10.x,
/// 172.16–31.x) come first, then others, then link-local (169.254.x, an
/// adapter without a DHCP server). Empty if there is no network or the
/// list cannot be read.
pub fn lan_addresses() -> Vec<Ipv4Addr> {
    let ifaces = match if_addrs::get_if_addrs() {
        Ok(i) => i,
        Err(e) => {
            tracing::warn!("cannot list network addresses: {e}");
            return Vec::new();
        }
    };
    let mut ips: Vec<Ipv4Addr> = ifaces
        .iter()
        .filter_map(|i| match i.ip() {
            IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_unspecified() => Some(ip),
            _ => None,
        })
        .collect();
    sort_addresses(&mut ips);
    ips
}

/// Sorts addresses for [`lan_addresses`] and removes duplicates.
pub fn sort_addresses(ips: &mut Vec<Ipv4Addr>) {
    let rank = |ip: &Ipv4Addr| {
        if ip.is_private() {
            0
        } else if ip.is_link_local() {
            2
        } else {
            1
        }
    };
    ips.sort_by_key(|ip| (rank(ip), *ip));
    ips.dedup();
}

/// The phone page link, with the PIN after `#` so a scanned QR code logs
/// straight in (the part after `#` never reaches the network).
pub fn phone_url(ip: IpAddr, port: u16, pin: &str) -> String {
    format!("{}#pin={pin}", phone_address(ip, port))
}

/// The phone page address without the PIN, e.g. `http://192.168.1.20:8010`.
pub fn phone_address(ip: IpAddr, port: u16) -> String {
    match ip {
        IpAddr::V4(ip) => format!("http://{ip}:{port}"),
        IpAddr::V6(ip) => format!("http://[{ip}]:{port}"),
    }
}

/// A QR code as a square of modules (true = dark), without the quiet zone
/// around it (drawers leave 4 modules of white on each side).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrMatrix {
    width: usize,
    dark: Vec<bool>,
}

impl QrMatrix {
    /// Encodes `text` (medium error correction). `None` if it is too long
    /// for a QR code.
    pub fn new(text: &str) -> Option<Self> {
        let code = qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::M).ok()?;
        let width = code.width();
        let dark = code
            .to_colors()
            .into_iter()
            .map(|c| c == qrcode::Color::Dark)
            .collect();
        Some(QrMatrix { width, dark })
    }

    /// Modules per side.
    pub fn width(&self) -> usize {
        self.width
    }

    /// Whether the module at column `x`, row `y` is dark (false outside).
    pub fn dark(&self, x: usize, y: usize) -> bool {
        x < self.width && y < self.width && self.dark[y * self.width + x]
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn links_carry_the_pin_after_the_hash() {
        let ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20));
        assert_eq!(phone_address(ip, 8010), "http://192.168.1.20:8010");
        assert_eq!(
            phone_url(ip, 8010, "0427"),
            "http://192.168.1.20:8010#pin=0427"
        );
        let v6 = IpAddr::V6(std::net::Ipv6Addr::LOCALHOST);
        assert_eq!(phone_address(v6, 80), "http://[::1]:80");
    }

    #[test]
    fn private_addresses_come_first() {
        let mut ips = vec![
            Ipv4Addr::new(169, 254, 3, 4),
            Ipv4Addr::new(84, 12, 1, 2),
            Ipv4Addr::new(192, 168, 1, 20),
            Ipv4Addr::new(10, 0, 0, 5),
            Ipv4Addr::new(192, 168, 1, 20),
        ];
        sort_addresses(&mut ips);
        assert_eq!(
            ips,
            [
                Ipv4Addr::new(10, 0, 0, 5),
                Ipv4Addr::new(192, 168, 1, 20),
                Ipv4Addr::new(84, 12, 1, 2),
                Ipv4Addr::new(169, 254, 3, 4),
            ]
        );
    }

    #[test]
    fn qr_code_has_finder_patterns() {
        let q = QrMatrix::new("http://192.168.1.20:8010#pin=0427").unwrap();
        let w = q.width();
        assert!((21..=57).contains(&w), "width {w}");
        assert_eq!((w - 17) % 4, 0, "QR widths are 17 + 4 × version");
        // The three 7×7 finder squares: dark corners, light ring inside.
        for (x0, y0) in [(0, 0), (w - 7, 0), (0, w - 7)] {
            assert!(q.dark(x0, y0) && q.dark(x0 + 6, y0 + 6));
            assert!(!q.dark(x0 + 1, y0 + 1));
            assert!(q.dark(x0 + 3, y0 + 3));
        }
        assert!(!q.dark(w, 0));
    }

    #[test]
    fn lan_addresses_never_lists_loopback() {
        assert!(lan_addresses().iter().all(|ip| !ip.is_loopback()));
    }
}
