//! 2.4 GHz mice on HS6209-chip receivers (many cheap brands, incl. A4Tech).
//!
//! Protocol facts come from the MIT-licensed battery-hub project (driver
//! `hs6209`, which cites two projects that read it on real hardware). Facts
//! only, no code copied. The receiver has a vendor collection 0xFFB5 usage 1
//! with an 8-byte report id 0xB5:
//!
//!   request  B5 01 00 00 00 00 00 00
//!   reply    B5 01 01 PP ...      PP & 0x7F = percent 1..100
//!
//! No charging flag exists in this protocol. A plain write works on some
//! receivers; others (e.g. 1EA7:0064) only answer a HidD_SetOutputReport
//! control transfer, which is not implemented here, so they show "asleep".
//!
//! Safety: only the listed VID/PID pairs (rule 6), only the vendor collection
//! 0xFFB5 (rule 4), one read-only status request (rule 5).

use super::Provider;
use crate::hid_util::{flush, open_if_allowed, read_until, write_report};
use crate::model::{DeviceBattery, DeviceKind, Reading, Status};
use hidapi::{DeviceInfo, HidApi};

const SOURCE: &str = "2.4G receiver";
const USAGE_PAGE: u16 = 0xFFB5;
const REQUEST: [u8; 8] = [0xB5, 0x01, 0, 0, 0, 0, 0, 0];
const REPLY_MS: u64 = 500;
const ATTEMPTS: usize = 3;

/// (vendor, product) pairs known to use this chip, from battery-hub's list.
/// 09DA:0025 is the A4Tech FB35CS dongle (product string "HS6209").
const KNOWN: &[(u16, u16)] = &[
    (0x09DA, 0x0025),
    (0x1EA7, 0x0064),
    (0x1EA7, 0x0066),
    (0x1EA7, 0x0169),
    (0x32C2, 0x0018),
    (0x32C2, 0x0064),
    (0x32C2, 0x0066),
    (0x145F, 0x0326),
    (0x2B89, 0x0043),
];

/// Percent from a reply to our status request. None = not our answer.
pub fn parse_reply(r: &[u8]) -> Option<u8> {
    if r.len() < 4 || r[0] != 0xB5 || r[1] != 0x01 {
        return None;
    }
    let level = r[3] & 0x7F;
    (1..=100).contains(&level).then_some(level)
}

pub struct Hs6209;

impl Hs6209 {
    fn is_ours(info: &DeviceInfo) -> bool {
        KNOWN.contains(&(info.vendor_id(), info.product_id())) && info.usage_page() == USAGE_PAGE && info.usage() == 1
    }
}

impl Provider for Hs6209 {
    fn name(&self) -> &'static str {
        SOURCE
    }

    fn claims(&self, info: &DeviceInfo) -> bool {
        // Claim every interface of a known receiver so the fallbacks leave it alone.
        KNOWN.contains(&(info.vendor_id(), info.product_id()))
    }

    fn scan(&mut self, hid: &HidApi) -> Vec<DeviceBattery> {
        let mut out = Vec::new();
        for info in hid.device_list().filter(|i| Hs6209::is_ours(i)) {
            let Some(dev) = open_if_allowed(hid, info) else { continue };
            flush(&dev);
            let mut percent = None;
            for _ in 0..ATTEMPTS {
                // READ-ONLY: one status request (B5 01).
                if !write_report(&dev, &REQUEST) {
                    break;
                }
                percent = read_until(&dev, REPLY_MS, parse_reply);
                if percent.is_some() {
                    break;
                }
            }
            let name = info.product_string().unwrap_or("").trim();
            out.push(DeviceBattery {
                id: format!("hs6209:{:04x}:{:04x}:{}", info.vendor_id(), info.product_id(), info.serial_number().unwrap_or("")),
                name: if name.is_empty() { "2.4G wireless mouse".into() } else { name.to_string() },
                kind: DeviceKind::Mouse,
                source: SOURCE,
                // No answer = the mouse is off or asleep (the receiver is present).
                status: percent.map(|p| Status::Ok(Reading::exact(p, false))).unwrap_or(Status::Asleep),
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_status_reply() {
        assert_eq!(parse_reply(&[0xB5, 0x01, 0x01, 73, 0, 0, 0, 0]), Some(73));
        // top bit is masked off
        assert_eq!(parse_reply(&[0xB5, 0x01, 0x01, 0x80 | 55]), Some(55));
    }

    #[test]
    fn ignores_other_frames() {
        assert_eq!(parse_reply(&[0xB5, 0x67, 0, 0, 0, 0, 0, 1]), None); // heartbeat
        assert_eq!(parse_reply(&[0xB5, 0x01, 0x01, 0]), None); // 0 % is not a reading
        assert_eq!(parse_reply(&[0xB5, 0x01, 0x01, 101]), None);
        assert_eq!(parse_reply(&[0xB5]), None);
    }
}
