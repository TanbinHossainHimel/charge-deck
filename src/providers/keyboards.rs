//! Keyboards and mice on EVision-style (Akko, Cherry) and YJX-style (MCHOSE,
//! VGN) dongles that answer one battery request on a vendor channel.
//!
//! Protocol facts come from the MIT-licensed battery-hub project (drivers
//! `akko`, `cherry` and `yjx`, which cite the vendors' own web drivers and
//! tray tools that read them on real hardware). Facts only, no code copied.
//! NOT TESTED on real hardware. Every model is listed by explicit VID/PID
//! (rule 6), only vendor collections are opened (rule 4), each request is a
//! read-only battery query (rule 5).
//!
//! EVision (usage page 0xFF1C, usage 0x92), report 4, bytes 1-2 = 16-bit
//! little-endian sum of bytes 3.. (Akko's own form leaves them 0):
//!   request  04 <sum> <cmd> <len> ...   cmd 0x1A (older) or 0x9A (Cherry)
//!   reply    04 .. .. <cmd> .. .. .. <status> <percent> <charging>
//!            status 0xFF/0xFE = form refused, percent 0 = device off
//!
//! YJX (usage page 0xFF01, usage 0x10), unnumbered 64-byte report:
//!   request  55 30 A5 0B 2E 01 01 01 00 ...
//!   reply    AA 30 .. .. .. .. .. .. <percent> <charging>   (0 = off)
//!   The receiver may keep returning its last level after the mouse is off.

use super::Provider;
use super::headsets::Parsed;
use crate::hid_util::{flush, open_if_allowed, read_until, write_report};
use crate::model::{DeviceBattery, DeviceKind, Reading, Status};
use hidapi::{DeviceInfo, HidApi};

const SOURCE: &str = "Wireless dongle";
const REPLY_MS: u64 = 1500;

fn level(percent: u8, charging: bool) -> Option<Parsed> {
    (1..=100).contains(&percent).then_some(Parsed::Level { percent, charging })
}

fn pad(mut v: Vec<u8>, len: usize) -> Vec<u8> {
    v.resize(len, 0);
    v
}

/// EVision frame: report 4, checksum of bytes 3.. at bytes 1-2 when `summed`.
fn evision(cmd: u8, len: u8, summed: bool, total: usize) -> Vec<u8> {
    let mut v = pad(vec![0x04, 0, 0, cmd, len], total);
    if summed {
        let sum: u16 = v[3..].iter().map(|&b| b as u16).sum();
        v[1] = (sum & 0xFF) as u8;
        v[2] = (sum >> 8) as u8;
    }
    v
}

pub fn parse_evision(f: &[u8]) -> Option<Parsed> {
    if f.len() < 10 || f[0] != 0x04 || (f[3] != 0x1A && f[3] != 0x9A) {
        return None;
    }
    if f[7] == 0xFF || f[7] == 0xFE {
        return None; // this request form was refused
    }
    if f[8] > 100 {
        return None;
    }
    if f[8] == 0 {
        return Some(Parsed::Offline);
    }
    level(f[8], f[9] == 1)
}

pub fn parse_yjx(f: &[u8]) -> Option<Parsed> {
    if f.len() < 10 || (f[0] != 0xAA && f[0] != 0xF0) || f[1] != 0x30 {
        return None;
    }
    if f[8] == 0 || f[8] > 100 {
        return Some(Parsed::Offline);
    }
    level(f[8], f[9] == 1)
}

struct Entry {
    name: &'static str,
    vid: u16,
    pids: &'static [u16],
    page: u16,
    usage: u16,
    kind: DeviceKind,
    requests: fn() -> Vec<Vec<u8>>,
    parse: fn(&[u8]) -> Option<Parsed>,
}

fn akko_requests() -> Vec<Vec<u8>> {
    vec![evision(0x1A, 0x06, false, 8), evision(0x1A, 0x06, true, 8)]
}

fn cherry_requests() -> Vec<Vec<u8>> {
    vec![evision(0x9A, 0x06, true, 64), evision(0x1A, 0x06, true, 64)]
}

fn yjx_requests() -> Vec<Vec<u8>> {
    vec![pad(vec![0x00, 0x55, 0x30, 0xA5, 0x0B, 0x2E, 0x01, 0x01, 0x01], 65)]
}

const ENTRIES: &[Entry] = &[
    Entry {
        name: "Akko / Wobkey wireless device", vid: 0x38EE, pids: &[0x0024, 0x000F],
        page: 0xFF1C, usage: 0x92, kind: DeviceKind::Mouse,
        requests: akko_requests, parse: parse_evision,
    },
    Entry {
        name: "CHERRY XTRFY K63W Pro", vid: 0x046A, pids: &[0x0144],
        page: 0xFF1C, usage: 0x92, kind: DeviceKind::Keyboard,
        requests: cherry_requests, parse: parse_evision,
    },
    Entry {
        name: "MCHOSE wireless mouse", vid: 0x3837, pids: &[0x4245, 0x418C, 0x4042],
        page: 0xFF01, usage: 0x10, kind: DeviceKind::Mouse,
        requests: yjx_requests, parse: parse_yjx,
    },
    Entry {
        name: "MCHOSE wireless mouse", vid: 0xA8A5, pids: &[0x2255],
        page: 0xFF01, usage: 0x10, kind: DeviceKind::Mouse,
        requests: yjx_requests, parse: parse_yjx,
    },
    Entry {
        name: "VGN wireless mouse", vid: 0x391D,
        pids: &[0x1001, 0x1A01, 0x1003, 0x1A03, 0x100A, 0x1A09, 0x100B, 0x1A0A, 0x1017, 0x1A14, 0x1019, 0x1A16],
        page: 0xFF01, usage: 0x10, kind: DeviceKind::Mouse,
        requests: yjx_requests, parse: parse_yjx,
    },
];

fn entry_of(info: &DeviceInfo) -> Option<&'static Entry> {
    ENTRIES.iter().find(|e| e.vid == info.vendor_id() && e.pids.contains(&info.product_id()))
}

fn kind_of(e: &Entry, product: &str) -> DeviceKind {
    let p = product.to_lowercase();
    if p.contains("keyboard") || p.contains("kbd") {
        DeviceKind::Keyboard
    } else if p.contains("mouse") {
        DeviceKind::Mouse
    } else {
        e.kind.clone()
    }
}

pub struct Keyboards;

impl Provider for Keyboards {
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
            if info.usage_page() != e.page || info.usage() != e.usage {
                continue;
            }
            let id = format!("kbd:{:04x}:{:04x}:{}", info.vendor_id(), info.product_id(), info.serial_number().unwrap_or(""));
            if out.iter().any(|o| o.id == id) {
                continue;
            }
            let Some(dev) = open_if_allowed(hid, info) else { continue };
            let mut parsed = None;
            'forms: for request in (e.requests)() {
                flush(&dev);
                // READ-ONLY: one battery query per request form.
                if !write_report(&dev, &request) {
                    continue;
                }
                parsed = read_until(&dev, REPLY_MS, e.parse);
                if parsed.is_some() {
                    break 'forms;
                }
            }
            let status = match parsed {
                Some(Parsed::Level { percent, charging }) => Status::Ok(Reading::exact(percent, charging)),
                _ => Status::Asleep,
            };
            let product = info.product_string().unwrap_or("");
            out.push(DeviceBattery {
                id,
                name: e.name.to_string(),
                kind: kind_of(e, product),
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
    fn evision_requests() {
        assert_eq!(evision(0x1A, 6, false, 8), vec![4, 0, 0, 0x1A, 6, 0, 0, 0]);
        // Cherry's documented frame: 04 A0 00 9A 06
        assert_eq!(&evision(0x9A, 6, true, 64)[..5], &[0x04, 0xA0, 0x00, 0x9A, 0x06]);
        assert_eq!(evision(0x9A, 6, true, 64).len(), 64);
    }

    #[test]
    fn evision_replies() {
        let mut f = [0u8; 10];
        f[0] = 4;
        f[3] = 0x1A;
        f[8] = 93;
        f[9] = 1;
        assert_eq!(parse_evision(&f), Some(Parsed::Level { percent: 93, charging: true }));
        f[8] = 0;
        assert_eq!(parse_evision(&f), Some(Parsed::Offline));
        f[7] = 0xFF;
        assert_eq!(parse_evision(&f), None);
        f[7] = 0;
        f[8] = 150;
        assert_eq!(parse_evision(&f), None);
    }

    #[test]
    fn yjx_replies() {
        let mut f = [0u8; 10];
        f[0] = 0xAA;
        f[1] = 0x30;
        f[8] = 89;
        assert_eq!(parse_yjx(&f), Some(Parsed::Level { percent: 89, charging: false }));
        f[9] = 1;
        assert_eq!(parse_yjx(&f), Some(Parsed::Level { percent: 89, charging: true }));
        f[8] = 0;
        assert_eq!(parse_yjx(&f), Some(Parsed::Offline));
        f[1] = 0xED;
        assert_eq!(parse_yjx(&f), None);
    }

    #[test]
    fn no_duplicate_ids() {
        let mut seen = std::collections::HashSet::new();
        for e in ENTRIES {
            for p in e.pids {
                assert!(seen.insert((e.vid, *p)));
            }
        }
    }
}
