//! Bluetooth LE devices that Windows shows no battery value for, but that
//! offer the standard GATT Battery Service (0x180F, Battery Level 0x2A19).
//!
//! Gentle by design (rule 8):
//!   * only devices that are ALREADY connected are touched: we never start a
//!     connection (that would wake the device and drain it);
//!   * one standard read of the Battery Level characteristic, then everything
//!     is closed again;
//!   * devices that the Windows-property Bluetooth provider already shows are
//!     skipped, so nothing appears twice.
//!
//! Read-only: no writes, no notifications, nothing else is touched.

use super::Provider;
use crate::model::{DeviceBattery, Reading, Status};
use hidapi::HidApi;
use windows::Devices::Bluetooth::GenericAttributeProfile::{GattCharacteristicProperties, GattCommunicationStatus};
use windows::Devices::Bluetooth::{BluetoothCacheMode, BluetoothConnectionStatus, BluetoothLEDevice};
use windows::Devices::Enumeration::DeviceInformation;
use windows::Storage::Streams::DataReader;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
use windows::core::GUID;

const SOURCE: &str = "Bluetooth LE";
/// Battery Service 0x180F and Battery Level 0x2A19 (Bluetooth base UUID).
const BATTERY_SERVICE: GUID = GUID::from_u128(0x0000180F_0000_1000_8000_00805F9B34FB);
const BATTERY_LEVEL: GUID = GUID::from_u128(0x00002A19_0000_1000_8000_00805F9B34FB);

/// A Battery Level value is one byte, 0..=100.
pub fn level_from_byte(b: u8) -> Option<u8> {
    (b <= 100).then_some(b)
}

#[derive(Default)]
pub struct BleBattery {
    ro_initialised: bool,
}

/// Read the battery level of one connected LE device, if it has the service.
fn read_level(device: &BluetoothLEDevice) -> Option<u8> {
    let services = device
        .GetGattServicesForUuidWithCacheModeAsync(BATTERY_SERVICE, BluetoothCacheMode::Uncached)
        .ok()?
        .join()
        .ok()?;
    if services.Status().ok()? != GattCommunicationStatus::Success {
        return None;
    }
    let mut level = None;
    for service in services.Services().ok()? {
        if level.is_none() {
            level = read_service_level(&service);
        }
        let _ = service.Close();
    }
    level
}

fn read_service_level(service: &windows::Devices::Bluetooth::GenericAttributeProfile::GattDeviceService) -> Option<u8> {
    let chars = service
        .GetCharacteristicsForUuidWithCacheModeAsync(BATTERY_LEVEL, BluetoothCacheMode::Uncached)
        .ok()?
        .join()
        .ok()?;
    if chars.Status().ok()? != GattCommunicationStatus::Success {
        return None;
    }
    for ch in chars.Characteristics().ok()? {
        if !ch.CharacteristicProperties().ok()?.contains(GattCharacteristicProperties::Read) {
            continue;
        }
        // READ-ONLY: one standard read of the Battery Level characteristic.
        let result = ch.ReadValueWithCacheModeAsync(BluetoothCacheMode::Uncached).ok()?.join().ok()?;
        if result.Status().ok()? != GattCommunicationStatus::Success {
            continue;
        }
        let reader = DataReader::FromBuffer(&result.Value().ok()?).ok()?;
        if reader.UnconsumedBufferLength().ok()? >= 1 {
            return level_from_byte(reader.ReadByte().ok()?);
        }
    }
    None
}

impl Provider for BleBattery {
    fn name(&self) -> &'static str {
        SOURCE
    }

    fn scan(&mut self, _hid: &HidApi) -> Vec<DeviceBattery> {
        if !self.ro_initialised {
            // SAFETY: plain WinRT init for this thread; "already initialised" is fine.
            let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
            self.ro_initialised = true;
        }
        let mut out: Vec<DeviceBattery> = Vec::new();
        let Ok(selector) = BluetoothLEDevice::GetDeviceSelectorFromConnectionStatus(BluetoothConnectionStatus::Connected)
        else {
            return out;
        };
        let Some(infos) = DeviceInformation::FindAllAsyncAqsFilter(&selector).ok().and_then(|o| o.join().ok()) else {
            return out;
        };
        // Names the Windows-property provider already shows.
        let known: Vec<String> = super::bluetooth::enumerate(None)
            .into_iter()
            .filter(|d| d.battery.is_some())
            .map(|d| d.name.to_lowercase())
            .collect();
        for info in infos {
            let name = info.Name().map(|s| s.to_string()).unwrap_or_default();
            if name.is_empty() || known.iter().any(|k| k.contains(&name.to_lowercase())) {
                continue;
            }
            let Some(id) = info.Id().ok() else { continue };
            let Some(device) = BluetoothLEDevice::FromIdAsync(&id).ok().and_then(|o| o.join().ok()) else { continue };
            // Never start a connection: only read devices that are connected right now.
            let connected = device.ConnectionStatus().is_ok_and(|s| s == BluetoothConnectionStatus::Connected);
            let level = if connected { read_level(&device) } else { None };
            let _ = device.Close();
            let Some(percent) = level else { continue };
            out.push(DeviceBattery {
                id: format!("ble:{id}"),
                kind: super::unsupported::guess_kind(&name),
                name,
                source: SOURCE,
                status: Status::Ok(Reading::exact(percent, false)),
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_level_byte() {
        assert_eq!(level_from_byte(0), Some(0));
        assert_eq!(level_from_byte(100), Some(100));
        assert_eq!(level_from_byte(101), None);
        assert_eq!(level_from_byte(255), None);
    }
}
