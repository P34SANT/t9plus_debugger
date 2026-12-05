use plink_hal::gpio::SysfsGpio;
use plink_hal::lock::ResourceLease;
use plink_hal::mmio::{is_fpga_operating, MmioRegion};
use plink_hal::pinmap::{PinRegistry, PIN_LABELS_PATH};
use plink_hal::swd::AxiSwdEngine;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

fn resolve_pins_json() -> PathBuf {
    let mut candidates = Vec::new();
    if let Ok(root) = std::env::var("PLINK_ROOT") {
        candidates.push(PathBuf::from(root).join("io_daemon/pins.json"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(p) = exe.parent().and_then(|p| p.parent()) {
            candidates.push(p.join("io_daemon/pins.json"));
            if let Some(pp) = p.parent() {
                candidates.push(pp.join("t9_programmer/io_daemon/pins.json"));
            }
        }
    }
    candidates.push(PathBuf::from("/opt/t9_programmer/io_daemon/pins.json"));
    candidates.push(PathBuf::from("/opt/plink/t9_programmer/io_daemon/pins.json"));
    candidates
        .into_iter()
        .find(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from("/opt/t9_programmer/io_daemon/pins.json"))
}

fn pulse_pin(reg: &PinRegistry, query: &str, ms: u64) -> Result<(), String> {
    let key = reg
        .resolve_key(query)
        .ok_or_else(|| format!("Unknown pin: {}", query))?;
    let pin = &reg.pins[&key];
    let _lease = if let Some(ref pod) = pin.pod {
        Some(ResourceLease::acquire(&[pod.as_str()])?)
    } else {
        None
    };
    let clamped = ms.clamp(1, 10_000);
    if let Some(base) = pin.hw_nrst_base() {
        if let Ok(mmio) = MmioRegion::open_devmem(base, 0x1000) {
            if let Ok(eng) = AxiSwdEngine::new(mmio) {
                eng.set_nrst(true);
                eng.trigger_nrst_pulse(clamped as u16);
                thread::sleep(Duration::from_millis(clamped + 2));
                println!("Hardware nRST pulse {} ms on {} ({})", clamped, key, pin.fpga_pin);
                return Ok(());
            }
        }
        SysfsGpio::set_direction(pin.sysfs_gpio, "low")?;
        thread::sleep(Duration::from_millis(clamped));
        let _ = SysfsGpio::set_direction(pin.sysfs_gpio, "in");
        println!("Open-drain GPIO pulse {} ms on {} ({})", clamped, key, pin.fpga_pin);
        return Ok(());
    }
    if pin.shared_swd || pin.direction != "out" {
        return Err(format!("Cannot pulse pin {}", key));
    }
    let a = if pin.active_low { 0 } else { 1 };
    let r = if pin.active_low { 1 } else { 0 };
    SysfsGpio::write(pin.sysfs_gpio, a)?;
    thread::sleep(Duration::from_millis(clamped));
    SysfsGpio::write(pin.sysfs_gpio, r)?;
    println!("Pulsed {} ({}) for {} ms", key, pin.fpga_pin, clamped);
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(|s| s.as_str()).unwrap_or("list");
    let reg = match PinRegistry::load(&resolve_pins_json(), Path::new(PIN_LABELS_PATH)) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("t9-io: {}", e);
            std::process::exit(1);
        }
    };

    let res: Result<(), String> = match cmd {
        "list" | "ls" => {
            println!("FPGA operating (ABI 4): {}", is_fpga_operating());
            println!(
                "{:<10} {:<4} {:<4} {:<6} {:<6} {:<14} {}",
                "KEY", "HDR", "PIN", "FPGA", "DIR", "ALIAS", "VAL"
            );
            for (k, p) in &reg.pins {
                let val = if p.shared_swd {
                    "SWD".to_string()
                } else {
                    SysfsGpio::read(p.sysfs_gpio)
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "?".into())
                };
                println!(
                    "{:<10} {:<4} {:<4} {:<6} {:<6} {:<14} {}",
                    k, p.header, p.pin_num, p.fpga_pin, p.direction, p.alias, val
                );
            }
            Ok(())
        }
        "get" => {
            let q = args.get(2).ok_or_else(|| "Usage: t9-io get <pin>".to_string());
            q.and_then(|q| {
                let key = reg
                    .resolve_key(q)
                    .ok_or_else(|| format!("Unknown pin: {}", q))?;
                let p = &reg.pins[&key];
                let val = if p.shared_swd {
                    None
                } else {
                    SysfsGpio::read(p.sysfs_gpio)
                };
                println!(
                    "{} ({}:{} {}) = {}",
                    key,
                    p.header,
                    p.pin_num,
                    p.fpga_pin,
                    val.map(|v| v.to_string()).unwrap_or_else(|| "SWD".into())
                );
                Ok(())
            })
        }
        "set" => (|| {
            let q = args.get(2).ok_or("Usage: t9-io set <pin> <0|1>")?;
            let v = args.get(3).ok_or("Usage: t9-io set <pin> <0|1>")?;
            let bit: u8 = if v == "1" || v.eq_ignore_ascii_case("high") {
                1
            } else if v == "0" || v.eq_ignore_ascii_case("low") {
                0
            } else {
                return Err("Value must be 0 or 1".into());
            };
            let key = reg
                .resolve_key(q)
                .ok_or_else(|| format!("Unknown pin: {}", q))?;
            let p = &reg.pins[&key];
            if p.shared_swd || p.direction != "out" {
                return Err(format!("Pin {} is not a writable GPIO output", key));
            }
            SysfsGpio::write(p.sysfs_gpio, bit)?;
            println!("Set {} ({}) = {}", key, p.fpga_pin, bit);
            Ok(())
        })(),
        "pulse" => (|| {
            let q = args.get(2).ok_or("Usage: t9-io pulse <pin> [ms]")?;
            let ms = args
                .get(3)
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(50);
            pulse_pin(&reg, q, ms)
        })(),
        "reset" => {
            let target = args.get(2).map(|s| s.as_str()).unwrap_or("nrst0");
            let ms = args
                .get(3)
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(50);
            pulse_pin(&reg, target, ms)
        }
        "tag" => (|| {
            let q = args.get(2).ok_or("Usage: t9-io tag <pin> <alias> [role]")?;
            let alias = args.get(3).ok_or("Usage: t9-io tag <pin> <alias> [role]")?;
            let mut reg_mut = PinRegistry::load(&resolve_pins_json(), Path::new(PIN_LABELS_PATH))?;
            let key = reg_mut
                .resolve_key(q)
                .ok_or_else(|| format!("Unknown pin: {}", q))?;
            if let Some(pin) = reg_mut.pins.get_mut(&key) {
                pin.alias = alias.clone();
                if let Some(role) = args.get(4) {
                    pin.role = role.clone();
                }
            }
            reg_mut.save_labels(Path::new(PIN_LABELS_PATH))?;
            println!("Updated label for {}", key);
            Ok(())
        })(),
        "status" => {
            println!("fpga_operating={}", is_fpga_operating());
            Ok(())
        }
        _ => {
            eprintln!("Usage: t9-io <list|get|set|pulse|reset|tag|status> [args...]");
            std::process::exit(2);
        }
    };

    if let Err(e) = res {
        eprintln!("Error: {}", e);
        std::process::exit(1);
    }
}
