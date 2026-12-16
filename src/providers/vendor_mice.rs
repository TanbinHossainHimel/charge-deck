//! Wireless mice whose dongle answers a small vendor-channel request.
//!
//! Protocol facts come from the MIT-licensed battery-hub project (drivers
//! `bytech` and `atk-holtek`). Facts only, no code copied. NOT TESTED on real
//! hardware. Each model is listed by explicit VID/PID (rule 6).
//!
//! BY Tech / MCHOSE G7 (usage page 0xFF00, usage 1):
//!   feature report 3 (64 bytes) `03 22 50 00 02 4F 81 ...` asks for basic info;
//!   the reply, read back as feature report 3, is `03 .. .. .. 02 .. LL`
//!   where `LL & 0x7F` is the percent and bit 7 means charging.
//!
//! ATK Holtek dongles (usage page 0xFF10, usage 1):
//!   feature report 0, 8 bytes `82 00 ..` (get config); the input reply is
//!   `82 .. .. .. .. .. .. .. BB LS` where `BB & 0x7F` is the percent, bit 7
//!   means charging and `LS` = 0 means the mouse is not linked.
//!
//! Safety: vendor collections only (rule 4), one read-only request (rule 5).

use super::Provider;
use crate::hid_util::{flush, get_feature, open_if_allowed, read_until, send_feature};
use crate::model::{DeviceBattery, DeviceKind, Reading, Status};
use hidapi::{DeviceInfo, HidApi};
use std::thread::sleep;
use std::time::Duration;

const SOURCE: &str = "Wireless mouse dongle";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Protocol {
    Bytech,
    AtkHoltek,
}

struct Model {
    vid: u16,
    pid: u16,
    protocol: Protocol,
    usage_page: u16,
    brand: &'static str,
}

const MODELS: &[Model] = &[
    Model { vid: 0x372E, pid: 0x1014, protocol: Protocol::Bytech, usage_page: 0xFF00, brand: "BY Tech mouse" },
    Model { vid: 0x372E, pid: 0x1026, protocol: Protocol::Bytech, usage_page: 0xFF00, brand: "BY Tech mouse" },
    Model { vid: 0x41E4, pid: 0x1001, protocol: Protocol::Bytech, usage_page: 0xFF00, brand: "MCHOSE G7 Max" },
    Model { vid: 0x41E4, pid: 0x1003, protocol: Protocol::Bytech, usage_page: 0xFF00, brand: "MCHOSE G7 Max" },
    Model { vid: 0x373B, pid: 0x10F0, protocol: Protocol::AtkHoltek, usage_page: 0xFF10, brand: "ATK mouse" },
    Model { vid: 0x373B, pid: 0x10F1, protocol: Protocol::AtkHoltek, usage_page: 0xFF10, brand: "ATK mouse" },
    Model { vid: 0x373B, pid: 0x1178, protocol: Protocol::AtkHoltek, usage_page: 0xFF10, brand: "ATK mouse" },
    Model { vid: 0x373B, pid: 0x100F, protocol: Protocol::AtkHoltek, usage_page: 0xFF10, brand: "MAD G mouse" },
    Model { vid: 0x373B, pid: 0x1010, protocol: Protocol::AtkHoltek, usage_page: 0xFF10, brand: "MAD G mouse" },
];

const BYTECH_REQUEST: [u8; 64] = {
    let mut r = [0u8; 64];
    r[0] = 0x03;
    r[1] = 0x22;
    r[2] = 0x50;
    r[4] = 0x02;
    r[5] = 0x4F;
    r[6] = 0x81;
    r
};
const ATK_REQUEST: [u8; 9] = [0x00, 0x82, 0, 0, 0, 0, 0, 0, 0];

/// Outcome of parsing one reply frame.
#[derive(Debug, PartialEq)]
pub enum Parsed {
    Level { percent: u8, charging: bool },
    Offline,
}

pub fn parse_bytech(f: &[u8]) -> Option<Parsed> {
    if f.len() < 7 || f[0] != 0x03 || f[4] != 0x02 {
        return None;
    }
    let level = f[6] & 0x7F;
    if !(1..=100).contains(&level) {
        return None;
    }
    Some(Parsed::Level { percent: level, charging: f[6] & 0x80 != 0 && level < 100 })
}

pub fn parse_atk(f: &[u8]) -> Option<Parsed> {
    if f.len() < 9 || f[0] != 0x82 {
        return None;
    }
    if f.len() >= 10 && f[9] == 0 {
        return Some(Parsed::Offline);
    }
    let level = f[8] & 0x7F;
    if !(1..=100).contains(&level) {
        return Some(Parsed::Offline);
    }
    Some(Parsed::Level { percent: level, charging: f[8] >= 0x80 })
}

fn model_of(info: &DeviceInfo) -> Option<&'static Model> {
    MODELS.iter().find(|m| m.vid == info.vendor_id() && m.pid == info.product_id())
}

pub struct VendorMice;

impl VendorMice {
    fn read(model: &Model, dev: &hidapi::HidDevice) -> Option<Parsed> {
        match model.protocol {
            Protocol::Bytech => {
                // READ-ONLY: one "basic info" request, then poll for the answer.
                if !send_feature(dev, &BYTECH_REQUEST) {
                    return None;
                }
                for wait in [20u64, 40, 40, 40, 40, 300, 300, 300] {
                    sleep(Duration::from_millis(wait));
                    if let Some(p) = get_feature(dev, 3, 64).and_then(|f| parse_bytech(&f)) {
                        return Some(p);
                    }
                }
                None
            }
            Protocol::AtkHoltek => {
                flush(dev);
                // READ-ONLY: "get config data" (0x82) only.
                if !send_feature(dev, &ATK_REQUEST) {
                    return None;
                }
                read_until(dev, 1500, parse_atk)
            }
        }
    }
}

impl Provider for VendorMice {
    fn name(&self) -> &'static str {
        SOURCE
    }

    fn claims(&self, info: &DeviceInfo) -> bool {
        model_of(info).is_some()
    }

    fn scan(&mut self, hid: &HidApi) -> Vec<DeviceBattery> {
        let mut out = Vec::new();
        for info in hid.device_list() {
            let Some(model) = model_of(info) else { continue };
            if info.usage_page() != model.usage_page || info.usage() != 1 {
                continue;
            }
            let Some(dev) = open_if_allowed(hid, info) else { continue };
            let status = match Self::read(model, &dev) {
                Some(Parsed::Level { percent, charging }) => Status::Ok(Reading::exact(percent, charging)),
                _ => Status::Asleep,
            };
            let name = info.product_string().unwrap_or("").trim();
            out.push(DeviceBattery {
                id: format!("vmice:{:04x}:{:04x}:{}", model.vid, model.pid, info.serial_number().unwrap_or("")),
                name: if name.is_empty() { model.brand.into() } else { name.to_string() },
                kind: DeviceKind::Mouse,
                source: SOURCE,
                status,
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytech_level_and_charging() {
        let f = [0x03, 0x22, 0x50, 0x00, 0x02, 0x4F, 0x50];
        assert_eq!(parse_bytech(&f), Some(Parsed::Level { percent: 80, charging: false }));
        let f = [0x03, 0, 0, 0, 0x02, 0, 0x80 | 55];
        assert_eq!(parse_bytech(&f), Some(Parsed::Level { percent: 55, charging: true }));
        // 0xE4 = charging at 100 -> full, not "charging"
        let f = [0x03, 0, 0, 0, 0x02, 0, 0xE4];
        assert_eq!(parse_bytech(&f), Some(Parsed::Level { percent: 100, charging: false }));
    }

    #[test]
    fn bytech_rejects_others() {
        assert_eq!(parse_bytech(&[0x03, 0, 0, 0, 0x01, 0, 50]), None);
        assert_eq!(parse_bytech(&[0x03, 0, 0, 0, 0x02, 0, 0]), None);
        assert_eq!(parse_bytech(&[0x03]), None);
    }

    #[test]
    fn atk_reply() {
        let mut f = [0u8; 10];
        f[0] = 0x82;
        f[8] = 66;
        f[9] = 1;
        assert_eq!(parse_atk(&f), Some(Parsed::Level { percent: 66, charging: false }));
        f[8] = 0x80 | 40;
        assert_eq!(parse_atk(&f), Some(Parsed::Level { percent: 40, charging: true }));
        f[9] = 0;
        assert_eq!(parse_atk(&f), Some(Parsed::Offline));
        assert_eq!(parse_atk(&[0x81; 10]), None);
    }
}
