#!/usr/bin/env python3
"""Fail offline if canonical pin mapping, XDC, GPIO configuration or Rust HAL diverge."""
import json
from pathlib import Path
import re


def check(root):
    mapping = json.loads((root / "hardware/pinmap.json").read_text())
    gpio = json.loads((root / "t9_programmer/io_daemon/pins.json").read_text())
    xdc = (root / "constraints/t9_programmer.xdc").read_text()
    assigned = dict((port, pin) for pin, port in re.findall(
        r"set_property PACKAGE_PIN (\w+) \[get_ports \{(\w+)\}\]", xdc))
    seen = set()
    for pin in mapping["pins"]:
        physical = pin["header"], pin["pin"]
        if physical in seen:
            raise ValueError(f"Duplicate physical pin: {physical}")
        seen.add(physical)
        if assigned.get(pin["port"]) != pin["fpga"]:
            raise ValueError(f"XDC mismatch: {pin['name']}")
        if pin["name"] in gpio:
            entry = gpio[pin["name"]]
            expected = (pin["header"], pin["pin"], pin["fpga"], pin["line"],
                        mapping["gpio_base"] + pin["line"])
            actual = (entry["header"], entry["pin_num"], entry["fpga_pin"],
                      entry["line"], entry["sysfs_gpio"])
            if actual != expected:
                raise ValueError(f"GPIO configuration mismatch: {pin['name']}")
    swd_rs = (root / "t9_programmer/plink-rs/crates/plink-hal/src/swd.rs").read_text()
    mmio_rs = (root / "t9_programmer/plink-rs/crates/plink-hal/src/mmio.rs").read_text()
    for name, expected in (("SWD_HW_BASE_POD0", "0x43C0_0000"),
                           ("SWD_HW_BASE_POD1", "0x43C1_0000"),
                           ("SWD_HW_BASE_POD2", "0x43C2_0000")):
        match = re.search(r"pub const\s+" + name + r":\s*u32\s*=\s*(0x[0-9A-Fa-f_]+);", swd_rs)
        if not match or match[1] != expected:
            raise ValueError(f"Rust HAL hardware-base mismatch: {name}")
    if '"plink-abi-4\\n"' not in mmio_rs:
        raise ValueError("Rust HAL ABI readiness string mismatch")


if __name__ == "__main__":
    check(Path(__file__).resolve().parents[1])
    print("Pin map: OK")
