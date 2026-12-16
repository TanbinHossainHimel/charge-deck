//! Wireless headsets whose dongle answers one battery request on a vendor channel.
//!
//! Protocol facts come from the MIT-licensed battery-hub project (its
//! `table.js` and `inzone.js`, which cite HeadsetControl, HyperHeadset and
//! several tray tools that read them on real hardware). Facts only, no code
//! copied. NOT TESTED on real hardware. Every model is listed by explicit
//! VID/PID (rule 6), only vendor collections are opened (rule 4) and each
//! request is one read-only battery query (rule 5).
//!
//! Offsets below are what hidapi returns (byte 0 = report id when numbered).

use super::Provider;
use crate::hid_util::{flush, open_if_allowed, read_until, write_report};
use crate::model::{DeviceBattery, DeviceKind, Reading, Status};
use hidapi::{DeviceInfo, HidApi};

const SOURCE: &str = "Wireless headset";
const REPLY_MS: u64 = 1000;
const ATTEMPTS: usize = 2;

const STEELSERIES: u16 = 0x1038;
const HP: u16 = 0x03F0;
const KINGSTON: u16 = 0x0951;
const SONY: u16 = 0x054C;

#[derive(Debug, PartialEq)]
pub enum Parsed {
    Level { percent: u8, charging: bool },
    Offline,
}

fn level(percent: u8, charging: bool) -> Option<Parsed> {
    (1..=100).contains(&percent).then_some(Parsed::Level { percent, charging })
}

fn scale(v: u8, min: u8, max: u8) -> u8 {
    let v = v.clamp(min, max) as f32;
    (((v - min as f32) / (max - min) as f32) * 100.0).round() as u8
}

// ---- parsers (frame -> Parsed) ----

fn arctis1(f: &[u8]) -> Option<Parsed> {
    if f.len() < 4 {
        return None;
    }
    if f[2] == 1 { Some(Parsed::Offline) } else { level(f[3].min(100), false) }
}

fn arctis7(f: &[u8]) -> Option<Parsed> {
    if f.len() < 3 { None } else { level(f[2].min(100), false) }
}

fn arctis7_plus(f: &[u8]) -> Option<Parsed> {
    if f.len() < 4 {
        return None;
    }
    if f[1] == 1 { Some(Parsed::Offline) } else { level(scale(f[2], 0, 4), f[3] == 1) }
}

fn nova_wireless(f: &[u8]) -> Option<Parsed> {
    if f.len() < 5 {
        return None;
    }
    if f[1] == 2 { Some(Parsed::Offline) } else { level(f[3].min(100), f[4] == 1) }
}

fn nova7(f: &[u8]) -> Option<Parsed> {
    if f.len() < 4 {
        return None;
    }
    if f[3] == 0 {
        return Some(Parsed::Offline);
    }
    level(f[2].min(100), f[3] == 1 || f[3] == 2)
}

fn nova_pro(f: &[u8]) -> Option<Parsed> {
    if f.len() < 16 || f[0] != 0x06 || f[1] != 0xB0 {
        return None;
    }
    if f[15] == 1 {
        return Some(Parsed::Offline);
    }
    if f[6] > 8 { None } else { level(scale(f[6], 0, 8), f[15] == 2) }
}

fn cloud3(f: &[u8]) -> Option<Parsed> {
    if f.len() < 5 || f[0] != 0x66 || f[1] != 0x89 {
        return None;
    }
    if f[4] > 100 { Some(Parsed::Offline) } else { level(f[4], false) }
}

fn cloud_flight_s(f: &[u8]) -> Option<Parsed> {
    if f.len() < 8 || f[0] == 0x0A || f[2] != 0xBB || f[3] != 0x02 {
        return None;
    }
    if f[7] == 0 || f[7] > 100 { Some(Parsed::Offline) } else { level(f[7], false) }
}

fn cloud_flight2(f: &[u8]) -> Option<Parsed> {
    if f.len() >= 4 && f[0] == 0x51 && f[1] == 0x02 && (1..=100).contains(&f[2]) {
        return level(f[2], f[3] == 1);
    }
    None
}

const INZONE_TID: u16 = 0x4000;

fn low_byte(b: &[u8]) -> u8 {
    b.iter().fold(0u8, |a, &x| a.wrapping_add(x))
}

fn inzone_request() -> Vec<u8> {
    let mut body = vec![0x02, 0x0C, 0x01, 0x00, 0xFC, 0x08, 0x96, 0xC3, 0x41, 0x04, 0x01];
    body.push((INZONE_TID & 0xFF) as u8);
    body.push((INZONE_TID >> 8) as u8);
    body.push(low_byte(&body[6..]));
    body.resize(64, 0);
    body
}

/// INZONE Buds: lowest earbud level, or Offline when neither reports.
fn inzone_buds(f: &[u8]) -> Option<Parsed> {
    if f.len() < 20 || f[0] != 0x02 || f[9] != 0x04 || f[10] != 0x10 {
        return None;
    }
    if f[11] != (INZONE_TID & 0xFF) as u8 || f[12] != (INZONE_TID >> 8) as u8 || f[19] != low_byte(&f[5..19]) {
        return None;
    }
    let lowest = [f[14], f[16]].into_iter().filter(|&v| v <= 100).min();
    match lowest {
        Some(p) if p >= 1 => level(p, false),
        _ => Some(Parsed::Offline),
    }
}

// ---- table ----

fn pad(mut v: Vec<u8>, len: usize) -> Vec<u8> {
    v.resize(len, 0);
    v
}

struct Entry {
    name: &'static str,
    vid: u16,
    pids: &'static [u16],
    page: u16,
    usage: u16,         // 0 = any usage on that page
    interface: i32,     // -1 = any
    request: fn() -> Vec<u8>,
    parse: fn(&[u8]) -> Option<Parsed>,
}

const ENTRIES: &[Entry] = &[
    Entry {
        name: "SteelSeries Arctis 1", vid: STEELSERIES, pids: &[0x12B3, 0x12B6, 0x12D5, 0x12D7],
        page: 0xFF43, usage: 0x0202, interface: 3,
        request: || vec![0x06, 0x12], parse: arctis1,
    },
    Entry {
        name: "SteelSeries Arctis 7", vid: STEELSERIES, pids: &[0x1252, 0x1260, 0x1280, 0x12AD],
        page: 0xFF43, usage: 0x0202, interface: 5,
        request: || vec![0x06, 0x18], parse: arctis7,
    },
    Entry {
        name: "SteelSeries Arctis 7+", vid: STEELSERIES, pids: &[0x220E, 0x2212, 0x2216, 0x2236],
        page: 0xFFC0, usage: 1, interface: 3,
        request: || vec![0x00, 0xB0], parse: arctis7_plus,
    },
    Entry {
        name: "SteelSeries Arctis Nova 3P/5", vid: STEELSERIES, pids: &[0x2269, 0x226D, 0x2232, 0x2253, 0x2255, 0x2264],
        page: 0xFFC0, usage: 1, interface: 3,
        request: || vec![0x00, 0xB0], parse: nova_wireless,
    },
    Entry {
        name: "SteelSeries Arctis Nova 7", vid: STEELSERIES,
        pids: &[0x2202, 0x2206, 0x223A, 0x2258, 0x227A, 0x227E, 0x229E, 0x22A1, 0x22A4, 0x22A5, 0x22A9, 0x22AD, 0x220A, 0x22A7, 0x2298],
        page: 0xFFC0, usage: 1, interface: 3,
        request: || vec![0x00, 0xB0], parse: nova7,
    },
    Entry {
        name: "SteelSeries Arctis Nova Pro Wireless", vid: STEELSERIES, pids: &[0x12E0, 0x12E5, 0x225D],
        page: 0xFFC0, usage: 1, interface: 4,
        request: || vec![0x06, 0xB0], parse: nova_pro,
    },
    Entry {
        name: "HyperX Cloud III Wireless", vid: HP, pids: &[0x05B7, 0x0C9D, 0x0FCC],
        page: 0xFF13, usage: 1, interface: -1,
        request: || pad(vec![0x66, 0x89], 52), parse: cloud3,
    },
    Entry {
        name: "HyperX Cloud Flight S", vid: KINGSTON, pids: &[0x16EA, 0x16EB, 0x1718, 0x0B92],
        page: 0xFF13, usage: 1, interface: -1,
        request: || pad(vec![0x06, 0x00, 0x02, 0x00, 0x9A, 0x00, 0x00, 0x68, 0x4A, 0x8E, 0x0A, 0x00, 0x00, 0x00, 0xBB, 0x02], 62),
        parse: cloud_flight_s,
    },
    Entry {
        name: "HyperX Cloud Flight 2 Wireless", vid: HP, pids: &[0x0AC1],
        page: 0xFF90, usage: 0xFF00, interface: -1,
        request: || vec![0x50, 0x02], parse: cloud_flight2,
    },
    Entry {
        name: "Sony INZONE Buds", vid: SONY, pids: &[0x0EC2],
        page: 0xFF04, usage: 1, interface: -1,
        request: inzone_request, parse: inzone_buds,
    },
];

fn entry_of(info: &DeviceInfo) -> Option<&'static Entry> {
    ENTRIES.iter().find(|e| e.vid == info.vendor_id() && e.pids.contains(&info.product_id()))
}

pub struct Headsets;

impl Provider for Headsets {
    fn name(&self) -> &'static str {
        SOURCE
    }

    fn claims(&self, info: &DeviceInfo) -> bool {
        entry_of(info).is_some()
    }

    fn scan(&mut self, hid: &HidApi) -> Vec<DeviceBattery> {
        let mut out: Vec<DeviceBattery> = Vec::new();
        for info in hid.device_list() {
            let Some(e) = entry_of(info) else { continue };
            if info.usage_page() != e.page
                || (e.usage != 0 && info.usage() != e.usage)
                || (e.interface >= 0 && info.interface_number() != e.interface)
            {
                continue;
            }
            let id = format!("headset:{:04x}:{:04x}:{}", info.vendor_id(), info.product_id(), info.serial_number().unwrap_or(""));
            if out.iter().any(|o| o.id == id) {
                continue;
            }
            let Some(dev) = open_if_allowed(hid, info) else { continue };
            let mut parsed = None;
            for _ in 0..ATTEMPTS {
                flush(&dev);
                // READ-ONLY: one battery query.
                if !write_report(&dev, &(e.request)()) {
                    break;
                }
                parsed = read_until(&dev, REPLY_MS, e.parse);
                if parsed.is_some() {
                    break;
                }
            }
            let status = match parsed {
                Some(Parsed::Level { percent, charging }) => Status::Ok(Reading::exact(percent, charging)),
                _ => Status::Asleep,
            };
            out.push(DeviceBattery { id, name: e.name.to_string(), kind: DeviceKind::Headset, source: SOURCE, status });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lv(percent: u8, charging: bool) -> Option<Parsed> {
        Some(Parsed::Level { percent, charging })
    }

    #[test]
    fn steelseries_replies() {
        assert_eq!(arctis1(&[6, 0x12, 0, 80]), lv(80, false));
        assert_eq!(arctis1(&[6, 0x12, 1, 80]), Some(Parsed::Offline));
        assert_eq!(arctis7(&[6, 0x18, 55]), lv(55, false));
        assert_eq!(arctis7_plus(&[0, 0, 2, 1]), lv(50, true));
        assert_eq!(arctis7_plus(&[0, 1, 2, 0]), Some(Parsed::Offline));
        assert_eq!(nova_wireless(&[0, 0, 0, 64, 1]), lv(64, true));
        assert_eq!(nova_wireless(&[0, 2, 0, 64, 0]), Some(Parsed::Offline));
        assert_eq!(nova7(&[0, 0, 90, 0]), Some(Parsed::Offline));
        assert_eq!(nova7(&[0, 0, 90, 1]), lv(90, true));
    }

    #[test]
    fn nova_pro_reply() {
        let mut f = [0u8; 16];
        f[0] = 6;
        f[1] = 0xB0;
        f[6] = 4;
        assert_eq!(nova_pro(&f), lv(50, false));
        f[15] = 2;
        assert_eq!(nova_pro(&f), lv(50, true));
        f[15] = 1;
        assert_eq!(nova_pro(&f), Some(Parsed::Offline));
        f[15] = 0;
        f[6] = 9;
        assert_eq!(nova_pro(&f), None);
    }

    #[test]
    fn hyperx_replies() {
        assert_eq!(cloud3(&[0x66, 0x89, 0, 0, 72]), lv(72, false));
        assert_eq!(cloud3(&[0x66, 0x89, 0, 0, 255]), Some(Parsed::Offline));
        assert_eq!(cloud3(&[0x67, 0x89, 0, 0, 72]), None);
        let mut f = [0u8; 20];
        f[2] = 0xBB;
        f[3] = 2;
        f[7] = 61;
        assert_eq!(cloud_flight_s(&f), lv(61, false));
        f[7] = 0;
        assert_eq!(cloud_flight_s(&f), Some(Parsed::Offline));
        assert_eq!(cloud_flight2(&[0x51, 0x02, 40, 1]), lv(40, true));
        assert_eq!(cloud_flight2(&[0xFB, 0x13, 0, 40]), None);
    }

    #[test]
    fn inzone_request_and_reply() {
        let r = inzone_request();
        assert_eq!(r.len(), 64);
        assert_eq!(r[13], low_byte(&r[6..13]));
        let mut f = vec![0u8; 20];
        f[0] = 2;
        f[9] = 4;
        f[10] = 0x10;
        f[11] = 0x00;
        f[12] = 0x40;
        f[14] = 80;
        f[16] = 0xFF; // right bud not reporting
        f[19] = low_byte(&f[5..19]);
        assert_eq!(inzone_buds(&f), lv(80, false));
        f[14] = 0xFF;
        f[19] = low_byte(&f[5..19]);
        assert_eq!(inzone_buds(&f), Some(Parsed::Offline));
        f[19] ^= 1; // bad checksum
        assert_eq!(inzone_buds(&f), None);
    }

    #[test]
    fn table_has_no_duplicate_ids() {
        let mut seen = std::collections::HashSet::new();
        for e in ENTRIES {
            for p in e.pids {
                assert!(seen.insert((e.vid, *p)), "duplicate {:04x}:{:04x}", e.vid, p);
            }
        }
    }
}
