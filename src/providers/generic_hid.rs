//! Vendor-neutral fallback: any HID device that reports its battery through the
//! STANDARD HID battery usages, whatever the brand:
//!   * Generic Device Controls page 0x06, usage 0x20 "Battery Strength"
//!   * Battery System page 0x85, usage 0x65 "Absolute State Of Charge"
//! in a FEATURE report.
//!
//! How it stays safe (rules 3, 4, 5, 6):
//!   * Each collection is opened with ZERO access rights (no read, no write).
//!     A handle like that cannot receive input reports, so keypresses, mouse
//!     movement and button state can never be read. It is only good for
//!     `HidD_GetFeature` / the descriptor.
//!   * We read the descriptor first (local, nothing is sent). A device is only
//!     asked if its descriptor itself declares one of the two usages above.
//!   * Exactly one standard "get feature report" is sent: that battery report.
//!   * Power Device collections (page 0x84, e.g. UPS units) are skipped.
//!   * Interfaces another provider already handles are skipped.

use super::Provider;
use super::unsupported::guess_kind;
use crate::model::{DeviceBattery, DeviceKind, Reading, Status};
use hidapi::{BusType, DeviceInfo, HidApi};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use windows::Win32::Devices::HumanInterfaceDevice::{
    HIDP_CAPS, HIDP_REPORT_TYPE, PHIDP_PREPARSED_DATA, HIDP_STATUS_SUCCESS, HIDP_VALUE_CAPS, HidD_FreePreparsedData, HidD_GetFeature,
    HidD_GetPreparsedData, HidP_Feature, HidP_GetCaps, HidP_GetUsageValue, HidP_GetValueCaps,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows::core::PCWSTR;

const SOURCE: &str = "Standard HID battery";
const PAGE_GENERIC_DEVICE: u16 = 0x06;
const USAGE_BATTERY_STRENGTH: u16 = 0x20;
const PAGE_BATTERY_SYSTEM: u16 = 0x85;
const USAGE_ABSOLUTE_STATE_OF_CHARGE: u16 = 0x65;
const PAGE_POWER_DEVICE: u16 = 0x84;

/// Ids ("vid:pid:serial") this provider found, shared with the "not supported
/// yet" fallback so it does not list the same device twice.
pub type FoundIds = Arc<Mutex<HashSet<String>>>;

pub fn device_key(vid: u16, pid: u16, serial: &str) -> String {
    format!("{vid:04x}:{pid:04x}:{serial}")
}

/// Is this (page, usage) one of the two standard battery level usages?
pub fn is_battery_usage(page: u16, usage: u16) -> bool {
    (page == PAGE_GENERIC_DEVICE && usage == USAGE_BATTERY_STRENGTH)
        || (page == PAGE_BATTERY_SYSTEM && usage == USAGE_ABSOLUTE_STATE_OF_CHARGE)
}

/// Raw value + logical range -> (percent, exact?). None for nonsense ranges.
pub fn to_percent(raw: u32, min: i32, max: i32) -> Option<(u8, bool)> {
    if max <= min {
        return None;
    }
    let raw = raw as i64;
    if raw < min as i64 || raw > max as i64 {
        return None; // out of the declared range: not a real reading
    }
    let pct = ((raw - min as i64) * 100 / (max as i64 - min as i64)) as u8;
    Some((pct, min == 0 && max == 100))
}

pub struct GenericHid {
    others: Vec<Box<dyn Provider>>,
    found: FoundIds,
}

impl GenericHid {
    pub fn new(others: Vec<Box<dyn Provider>>, found: FoundIds) -> Self {
        GenericHid { others, found }
    }
}

/// Open a collection with zero access: it can ask for feature reports but can
/// never receive input reports (rules 3 and 4).
fn open_zero_access(info: &DeviceInfo) -> Option<HANDLE> {
    let path = info.path().to_str().ok()?;
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` is a valid NUL-terminated path that lives through the call.
    unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            0, // NO read, NO write access
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
        .ok()
    }
}

/// Look for a declared standard battery usage and read it once.
fn read_battery(handle: HANDLE) -> Option<(u8, bool)> {
    // SAFETY: plain Win32 HID calls on a handle we own, with buffers sized
    // from the device's own capabilities. Preparsed data is freed on every path.
    unsafe {
        let mut pre = PHIDP_PREPARSED_DATA::default();
        if !HidD_GetPreparsedData(handle, &mut pre) {
            return None;
        }
        let result = (|| {
            let mut caps = HIDP_CAPS::default();
            if HidP_GetCaps(pre, &mut caps) != HIDP_STATUS_SUCCESS {
                return None;
            }
            if caps.UsagePage == PAGE_POWER_DEVICE {
                return None; // UPS / power device
            }
            let n = caps.NumberFeatureValueCaps as usize;
            if n == 0 || caps.FeatureReportByteLength == 0 {
                return None;
            }
            let mut value_caps = vec![HIDP_VALUE_CAPS::default(); n];
            let mut len = n as u16;
            let report_type: HIDP_REPORT_TYPE = HidP_Feature;
            if HidP_GetValueCaps(report_type, value_caps.as_mut_ptr(), &mut len, pre) != HIDP_STATUS_SUCCESS {
                return None;
            }
            for vc in value_caps.iter().take(len as usize) {
                if vc.IsRange || !is_battery_usage(vc.UsagePage, vc.Anonymous.NotRange.Usage) {
                    continue;
                }
                let mut buf = vec![0u8; caps.FeatureReportByteLength as usize];
                buf[0] = vc.ReportID;
                // READ-ONLY: one standard "get feature report" for the battery usage.
                if !HidD_GetFeature(handle, buf.as_mut_ptr().cast(), buf.len() as u32) {
                    continue;
                }
                let mut raw = 0u32;
                let usage = vc.Anonymous.NotRange.Usage;
                if HidP_GetUsageValue(report_type, vc.UsagePage, Some(vc.LinkCollection), usage, &mut raw, pre, &buf)
                    != HIDP_STATUS_SUCCESS
                {
                    continue;
                }
                if let Some(p) = to_percent(raw, vc.LogicalMin, vc.LogicalMax) {
                    return Some(p);
                }
            }
            None
        })();
        let _ = HidD_FreePreparsedData(pre);
        result
    }
}

impl Provider for GenericHid {
    fn name(&self) -> &'static str {
        SOURCE
    }

    fn scan(&mut self, hid: &HidApi) -> Vec<DeviceBattery> {
        let mut found_now = HashSet::new();
        let mut out = Vec::new();
        for info in hid.device_list() {
            if matches!(info.bus_type(), BusType::Bluetooth) || self.others.iter().any(|p| p.claims(info)) {
                continue;
            }
            let serial = info.serial_number().unwrap_or("");
            let key = device_key(info.vendor_id(), info.product_id(), serial);
            if found_now.contains(&key) {
                continue; // one card per physical device
            }
            let Some(handle) = open_zero_access(info) else { continue };
            let reading = read_battery(handle);
            // SAFETY: closing the handle we opened above.
            unsafe {
                let _ = CloseHandle(handle);
            }
            let Some((percent, exact)) = reading else { continue };
            found_now.insert(key.clone());
            let name = info.product_string().unwrap_or("").trim().to_string();
            out.push(DeviceBattery {
                id: format!("hid:{key}"),
                kind: if name.is_empty() { DeviceKind::Other } else { guess_kind(&name) },
                name: if name.is_empty() { "HID device".into() } else { name },
                source: SOURCE,
                status: Status::Ok(if exact { Reading::exact(percent, false) } else { Reading::estimated(percent, false) }),
            });
        }
        *self.found.lock().unwrap_or_else(|e| e.into_inner()) = found_now;
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_usages() {
        assert!(is_battery_usage(0x06, 0x20));
        assert!(is_battery_usage(0x85, 0x65));
        assert!(!is_battery_usage(0x01, 0x20));
        assert!(!is_battery_usage(0x84, 0x65));
    }

    #[test]
    fn percent_conversion() {
        assert_eq!(to_percent(73, 0, 100), Some((73, true)));
        assert_eq!(to_percent(255, 0, 255), Some((100, false)));
        assert_eq!(to_percent(128, 0, 255), Some((50, false)));
        assert_eq!(to_percent(5, 10, 10), None); // empty range
        assert_eq!(to_percent(200, 0, 100), None); // out of range = junk
    }
}
