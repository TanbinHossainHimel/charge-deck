//! A4Tech Bloody wireless mice (USB vendor 0x1956). UNTESTED: please report.
//!
//! Protocol facts come from the MIT-licensed battery-hub project (which in turn
//! credits mouse_tray), checked there on a Bloody SG5 Pro. Only facts were
//! learned; no code was copied. Two 8-byte feature reports go to the vendor
//! collection FF02:0001, and the answer arrives as input report 6 on the
//! vendor collection FF01:0001 of the same device:
//!
//!   request  80 00 00 00 00 00 00 7F, then 80 FF 00 00 00 00 00 80
//!   reply    06 56 PP CB     PP = level 1..100, FF = no radio link;
//!                            CB = 1 while on the charging cable
//!
//! Safety: vendor collections only (rule 4), only the two documented queries
//! (rules 5 and 6). A device that does not answer in this exact format gets no
//! card, so wired-only mice never appear (rule 10). Only the Bloody mice line
//! (A4Tech Fstyler/other lines use a different, unknown protocol) is covered.

use super::Provider;
use crate::hid_util::{flush, open_if_allowed, read_until, send_feature};
use crate::model::{DeviceBattery, DeviceKind, Reading, Status};
use hidapi::{DeviceInfo, HidApi};

const BLOODY_VID: u16 = 0x1956;
const SOURCE: &str = "Bloody dongle";
const COMMAND_PAGE: u16 = 0xFF02;
const STATUS_PAGE: u16 = 0xFF01;
const USAGE: u16 = 0x0001;
const REPLY_MS: u64 = 700;
const ATTEMPTS: usize = 3;

/// Report id 0 first (the device has none), then the 8 documented bytes.
const REQUESTS: [[u8; 9]; 2] = [
    [0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x7F],
    [0x00, 0x80, 0xFF, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80],
];

/// Some(Status) when this is the answer to our question, None otherwise.
pub fn parse_reply(r: &[u8]) -> Option<Status> {
    if r.len() < 4 || r[..2] != [0x06, 0x56] {
        return None;
    }
    match r[2] {
        // No radio link: the mouse is off or out of range.
        0xFF => Some(Status::Asleep),
        level @ 1..=100 => Some(Status::Ok(Reading::exact(level, r[3] == 1 && level < 100))),
        _ => None,
    }
}

pub struct Bloody;

impl Bloody {
    fn is_command(info: &DeviceInfo) -> bool {
        info.vendor_id() == BLOODY_VID && info.usage_page() == COMMAND_PAGE && info.usage() == USAGE
    }

    fn is_status(info: &DeviceInfo) -> bool {
        info.vendor_id() == BLOODY_VID && info.usage_page() == STATUS_PAGE && info.usage() == USAGE
    }
}

impl Provider for Bloody {
    fn name(&self) -> &'static str {
        SOURCE
    }

    fn claims(&self, info: &DeviceInfo) -> bool {
        Bloody::is_command(info) || Bloody::is_status(info)
    }

    fn scan(&mut self, hid: &HidApi) -> Vec<DeviceBattery> {
        let mut out = Vec::new();
        let mut seen: Vec<(u16, String)> = Vec::new();
        for command in hid.device_list().filter(|i| Bloody::is_command(i)) {
            let serial = command.serial_number().unwrap_or("").to_string();
            let key = (command.product_id(), serial.clone());
            if seen.contains(&key) {
                continue;
            }
            let Some(status_info) = hid.device_list().find(|i| {
                Bloody::is_status(i)
                    && i.product_id() == command.product_id()
                    && i.serial_number().unwrap_or("") == serial
            }) else {
                continue;
            };
            seen.push(key);
            // Open the input side first: Windows keeps reports only for an open handle.
            let (Some(input), Some(output)) = (open_if_allowed(hid, status_info), open_if_allowed(hid, command))
            else {
                continue;
            };
            flush(&input);
            let mut answer = None;
            for _ in 0..ATTEMPTS {
                // READ-ONLY: both feature reports only ask for the battery.
                if !REQUESTS.iter().all(|r| send_feature(&output, r)) {
                    break;
                }
                answer = read_until(&input, REPLY_MS, parse_reply);
                if answer.is_some() {
                    break;
                }
            }
            let Some(status) = answer else { continue };
            let name = command.product_string().unwrap_or("").trim();
            out.push(DeviceBattery {
                id: format!("bloody:{:04x}:{serial}", command.product_id()),
                name: if name.is_empty() { "Bloody mouse".into() } else { name.to_string() },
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
    fn parses_levels() {
        assert_eq!(parse_reply(&[0x06, 0x56, 63, 0]), Some(Status::Ok(Reading::exact(63, false))));
        assert_eq!(parse_reply(&[0x06, 0x56, 63, 1]), Some(Status::Ok(Reading::exact(63, true))));
        // full and on the cable: not "charging"
        assert_eq!(parse_reply(&[0x06, 0x56, 100, 1]), Some(Status::Ok(Reading::exact(100, false))));
    }

    #[test]
    fn no_link_and_unrelated_reports() {
        assert_eq!(parse_reply(&[0x06, 0x56, 0xFF, 0]), Some(Status::Asleep));
        assert_eq!(parse_reply(&[0x06, 0x56, 0, 0]), None);
        assert_eq!(parse_reply(&[0x06, 0x55, 63, 0]), None);
        assert_eq!(parse_reply(&[0x06, 0x56]), None);
    }
}
