//! charge-deck-probe: console debug tool.
//!
//! Usage:
//!   charge-deck-probe            list HID interfaces from known peripheral brands
//!   charge-deck-probe --all      list every HID interface
//!   charge-deck-probe --verbose  also run every provider once, printing all bytes
//!
//! SAFETY (rules 4 and 6): listing only reads the Windows device list; it never
//! opens or sends anything. Providers run only in --verbose mode, and each one
//! only talks to devices it explicitly knows.

use charge_deck::hid_util::set_verbose;
use charge_deck::model::Status;
use charge_deck::providers::{registry, run_guarded};
use hidapi::HidApi;

/// Vendors of common wireless peripherals (used to hide unrelated HID noise).
const KNOWN_VENDORS: &[(u16, &str)] = &[
    (0x0B05, "ASUS"),
    (0x1532, "Razer"),
    (0x046D, "Logitech"),
    (0x1956, "A4Tech Bloody"),
    (0x09DA, "A4Tech"),
    (0x1038, "SteelSeries"),
    (0x1B1C, "Corsair"),
    (0x03F0, "HP / HyperX"),
    (0x0951, "Kingston / HyperX"),
    (0x258A, "Glorious"),
    (0x3554, "Pulsar / generic"),
    (0x093A, "Pixart (OEM mice)"),
    (0x045E, "Microsoft"),
    (0x054C, "Sony"),
    (0x057E, "Nintendo"),
];

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let all = args.iter().any(|a| a == "--all");
    let verbose = args.iter().any(|a| a == "--verbose");

    println!("Charge Deck probe v{}", env!("CARGO_PKG_VERSION"));
    println!("Paste this whole output into a GitHub issue.\n");

    let mut api = match HidApi::new() {
        Ok(a) => a,
        Err(e) => {
            println!("Could not start HID: {e}");
            return;
        }
    };
    let _ = api.refresh_devices();
    let providers = registry();

    println!("== HID interfaces ({}) ==", if all { "all" } else { "known brands; use --all for everything" });
    for d in api.device_list() {
        let vendor = KNOWN_VENDORS.iter().find(|(v, _)| *v == d.vendor_id()).map(|(_, n)| *n);
        if !all && vendor.is_none() {
            continue;
        }
        let claimed = providers
            .iter()
            .find(|p| p.claims(d))
            .map(|p| p.name())
            .unwrap_or("-");
        println!(
            "{:04X}:{:04X} if={:<2} usage_page={:#06x} usage={:#06x} | {} | {} | claimed by: {}",
            d.vendor_id(),
            d.product_id(),
            d.interface_number(),
            d.usage_page(),
            d.usage(),
            d.manufacturer_string().unwrap_or("?"),
            d.product_string().unwrap_or("?"),
            claimed
        );
    }

    // Read-only: only reads the Windows device list, talks to nothing.
    println!("\n== Bluetooth devices known to Windows ==");
    for enumerator in ["BTHENUM", "BTHLE"] {
        for d in charge_deck::providers::bluetooth::enumerate(Some(enumerator)) {
            if d.name.is_empty() {
                continue;
            }
            let battery = d.battery.map(|b| format!("battery {b}%")).unwrap_or_else(|| "no battery value".into());
            println!("{} | {} | {}", d.name, battery, d.instance_id);
        }
    }

    if args.iter().any(|a| a == "--listen") {
        listen(&api, all);
    }

    if verbose {
        set_verbose(true);
        println!("\n== Running providers (> sent, < received) ==");
        for mut p in providers {
            println!("[{}]", p.name());
            for dev in run_guarded(p.as_mut(), &api) {
                println!("  {} ({:?}) -> {}", dev.name, dev.kind, describe(&dev.status));
            }
        }
    } else {
        println!("\nRun with --verbose to query batteries and show every byte.");
    }
}

/// `--listen`: read-only look at vendor collections. Prints each report
/// descriptor, then listens for 20 s WITHOUT sending anything. Move the mouse,
/// click, switch it on/off or plug in the charger meanwhile. Input collections
/// (keyboard/mouse/gamepad) are never opened (rule 4).
fn listen(api: &HidApi, all: bool) {
    use charge_deck::hid_util::{hex, open_if_allowed};
    println!("
== Listening for 20 s (nothing is sent). Move/click the mouse, toggle its switch, plug in the charger ==");
    let mut open = Vec::new();
    for d in api.device_list() {
        if !all && !KNOWN_VENDORS.iter().any(|(v, _)| *v == d.vendor_id()) {
            continue;
        }
        let Some(dev) = open_if_allowed(api, d) else { continue };
        let mut desc = [0u8; 4096];
        match dev.get_report_descriptor(&mut desc) {
            Ok(n) => println!("{:04X}:{:04X} page={:#06x} usage={:#06x} descriptor ({n} bytes): {}",
                d.vendor_id(), d.product_id(), d.usage_page(), d.usage(), hex(&desc[..n])),
            Err(e) => println!("{:04X}:{:04X} page={:#06x} descriptor unavailable: {e}", d.vendor_id(), d.product_id(), d.usage_page()),
        }
        open.push((format!("{:04X}:{:04X} page={:#06x}", d.vendor_id(), d.product_id(), d.usage_page()), dev));
    }
    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let mut buf = [0u8; 256];
    while std::time::Instant::now() < end {
        for (label, dev) in &open {
            if let Ok(n) = dev.read_timeout(&mut buf, 30) {
                if n > 0 {
                    println!("  {label} < {}", hex(&buf[..n]));
                }
            }
        }
    }
}

fn describe(s: &Status) -> String {
    match s {
        Status::Ok(r) => format!(
            "{}{}%{}{}",
            if r.estimated { "~" } else { "" },
            r.percent,
            r.voltage_mv.map(|v| format!(" {:.2} V", v as f32 / 1000.0)).unwrap_or_default(),
            if r.charging { " (charging)" } else { "" }
        ),
        Status::Asleep => "asleep / off".into(),
        Status::Checking => "checking".into(),
        Status::Unsupported(ids) => format!("seen ({ids}) but battery not supported yet"),
    }
}
