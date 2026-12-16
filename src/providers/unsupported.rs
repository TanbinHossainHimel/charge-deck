//! Fallback: wireless gear that Charge Deck can SEE but cannot read yet.
//!
//! Nothing is opened or sent here. It only reads Windows' HID device list
//! (the same list the probe prints) and shows a card saying "battery not
//! supported yet", so users know the device was found and can ask for support
//! (they paste the VID:PID shown on the card, or the probe output).
//!
//! Rule 10 still holds: a device is listed only if it looks wireless (its name
//! says so) and no provider already claims it. Wired-only devices stay out.

use super::Provider;
use crate::model::{DeviceBattery, DeviceKind, Status};
use hidapi::{BusType, DeviceInfo, HidApi};

const SOURCE: &str = "Not supported yet";

/// Does the product name say it is a wireless dongle / receiver?
pub fn looks_wireless(name: &str) -> bool {
    let n = name.to_lowercase();
    ["wireless", "2.4g", "2.4 g", "2.4ghz", "receiver", "dongle", "transceiver"].iter().any(|k| n.contains(k))
}

/// Icon guess from the product name only (we never open the device).
pub fn guess_kind(name: &str) -> DeviceKind {
    let n = name.to_lowercase();
    if n.contains("mouse") || n.contains("mice") {
        DeviceKind::Mouse
    } else if n.contains("keyboard") {
        DeviceKind::Keyboard
    } else if n.contains("headset") || n.contains("headphone") {
        DeviceKind::Headset
    } else if n.contains("controller") || n.contains("gamepad") {
        DeviceKind::Controller
    } else {
        DeviceKind::Other
    }
}

pub struct Unsupported {
    /// Every other provider, only used to ask "do you handle this interface?".
    others: Vec<Box<dyn Provider>>,
    /// Devices the generic reader already shows with a real battery value.
    already_read: super::generic_hid::FoundIds,
}

impl Unsupported {
    pub fn new(others: Vec<Box<dyn Provider>>, already_read: super::generic_hid::FoundIds) -> Self {
        Unsupported { others, already_read }
    }

    fn claimed(&self, info: &DeviceInfo) -> bool {
        self.others.iter().any(|p| p.claims(info))
    }
}

impl Provider for Unsupported {
    fn name(&self) -> &'static str {
        SOURCE
    }

    fn scan(&mut self, hid: &HidApi) -> Vec<DeviceBattery> {
        // One card per physical device = (vendor, product, serial).
        let mut groups: Vec<((u16, u16, String), Vec<&DeviceInfo>)> = Vec::new();
        for info in hid.device_list() {
            if matches!(info.bus_type(), BusType::Bluetooth) {
                continue; // the Bluetooth provider owns these
            }
            let key = (info.vendor_id(), info.product_id(), info.serial_number().unwrap_or("").to_string());
            match groups.iter_mut().find(|(k, _)| *k == key) {
                Some((_, v)) => v.push(info),
                None => groups.push((key, vec![info])),
            }
        }

        let mut out = Vec::new();
        for ((vid, pid, serial), infos) in groups {
            if infos.iter().any(|i| self.claimed(i)) {
                continue;
            }
            let key = super::generic_hid::device_key(vid, pid, &serial);
            if self.already_read.lock().unwrap_or_else(|e| e.into_inner()).contains(&key) {
                continue;
            }
            let name = infos
                .iter()
                .find_map(|i| i.product_string().filter(|s| !s.trim().is_empty()))
                .unwrap_or("")
                .trim()
                .to_string();
            if !looks_wireless(&name) {
                continue;
            }
            out.push(DeviceBattery {
                id: format!("unsupported:{vid:04x}:{pid:04x}:{serial}"),
                kind: guess_kind(&name),
                name,
                source: SOURCE,
                status: Status::Unsupported(format!("{vid:04X}:{pid:04X}")),
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wireless_names() {
        assert!(looks_wireless("A4tech 2.4G Wireless Device"));
        assert!(looks_wireless("USB Receiver"));
        assert!(looks_wireless("Microsoft 2.4GHz Transceiver v8.0"));
        // wired gear stays out
        assert!(!looks_wireless("Logitech G502 HERO Gaming Mouse"));
        assert!(!looks_wireless("USB Optical Mouse"));
        assert!(!looks_wireless("AURA LED Controller"));
    }

    #[test]
    fn kinds() {
        assert_eq!(guess_kind("Wireless Mouse Receiver"), DeviceKind::Mouse);
        assert_eq!(guess_kind("A4tech 2.4G Wireless Device"), DeviceKind::Other);
    }
}
