#!/usr/bin/env python3
"""Load a verified Plink ABI 4 release and bind UIO IRQ devices. All MMIO clients MUST be stopped first."""
import argparse
import ctypes
import mmap
import os
from pathlib import Path
import shutil
import struct
import subprocess

from release_manifest import verify
from plink_gpio_clock import ensure_gpio_clock

CLIENTS = ("t9-cmsis-dap", "t9-uart-bridge", "t9-io-daemon", "plink-uartlite",
           "t9-openocd", "plink-stlink", "t9-programmer")
READY = Path("/run/plink/fpga-ready")
OVERLAY_DIR = Path("/sys/kernel/config/device-tree/overlays/plink-abi4-uio")
LEGACY_OVERLAY_DIR = Path("/sys/kernel/config/device-tree/overlays/plink-uartlite")
UIO_NODES = (
    ("axi_swd_0", 0x43C00000, 29),
    ("axi_swd_1", 0x43C10000, 30),
    ("axi_swd_2", 0x43C20000, 31),
    ("axi_uart_1", 0x42C00000, 32),
    ("axi_gpio_0", 0x41200000, 33),
)


def _read_u32_be(path: Path) -> int:
    return struct.unpack(">I", path.read_bytes())[0]


def _find_gic_phandle(dt_root: Path) -> int:
    for compat in dt_root.rglob("compatible"):
        data = compat.read_bytes()
        if b"arm,cortex-a9-gic" in data or b"arm,gic-400" in data:
            node = compat.parent
            if (node / "#interrupt-cells").exists() and (node / "phandle").exists():
                return _read_u32_be(node / "phandle")
    raise RuntimeError("Could not locate Zynq GIC interrupt-controller phandle in device tree")


def overlay_source(dt_root: Path = Path("/sys/firmware/devicetree/base")) -> str:
    bus = dt_root / "axi"
    if not (bus / "#address-cells").exists() or not (bus / "#size-cells").exists():
        raise ValueError("Missing /axi address-cells/size-cells in device tree")
    if _read_u32_be(bus / "#address-cells") != 1 or _read_u32_be(bus / "#size-cells") != 1:
        raise ValueError("Unsupported /axi address-cells/size-cells layout")
    gic_phandle = _find_gic_phandle(dt_root)

    entries = []
    for name, addr, spi in UIO_NODES:
        entries.append(
            f"            {name}@{addr:08x} {{\n"
            f"                compatible = \"generic-uio\";\n"
            f"                reg = <0x{addr:08x} 0x10000>;\n"
            f"                interrupt-parent = <0x{gic_phandle:x}>;\n"
            f"                interrupts = <0 {spi} 4>;\n"
            f"            }};"
        )
    body = "\n".join(entries)
    return (
        "/dts-v1/;\n"
        "/plugin/;\n\n"
        "/ {\n"
        "    fragment@0 {\n"
        "        target-path = \"/axi\";\n"
        "        __overlay__ {\n"
        "            #address-cells = <1>;\n"
        "            #size-cells = <1>;\n"
        f"{body}\n"
        "        };\n"
        "    };\n"
        "};\n"
    )


def apply_uio_overlay(dt_root: Path = Path("/sys/firmware/devicetree/base")):
    uio_drv = Path("/sys/bus/platform/drivers/uio_pdrv_genirq")
    if not uio_drv.exists():
        subprocess.run(["modprobe", "uio_pdrv_genirq"], check=False,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    if not uio_drv.exists():
        raise RuntimeError("Kernel driver uio_pdrv_genirq is unavailable")

    for legacy in (LEGACY_OVERLAY_DIR, OVERLAY_DIR):
        if legacy.exists():
            try:
                legacy.rmdir()
            except OSError:
                pass
    subprocess.run(["rmmod", "uartlite"], check=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    dts = overlay_source(dt_root)
    compiled = subprocess.run(
        ["dtc", "-I", "dts", "-O", "dtb"],
        input=dts.encode("utf-8"),
        capture_output=True,
        check=True,
    )
    OVERLAY_DIR.mkdir(parents=True, exist_ok=True)
    try:
        (OVERLAY_DIR / "dtbo").write_bytes(compiled.stdout)
    except Exception:
        try:
            OVERLAY_DIR.rmdir()
        except OSError:
            pass
        raise

    plat_devs = Path("/sys/bus/platform/devices")
    for _, addr, _ in UIO_NODES:
        prefix = f"{addr:08x}."
        matches = [p for p in plat_devs.iterdir() if p.name.lower().startswith(prefix)]
        if not matches:
            raise RuntimeError(f"Platform device for 0x{addr:08X} did not appear after overlay")
        dev = matches[0]
        drv_link = dev / "driver"
        if drv_link.exists():
            if drv_link.resolve().name == "uio_pdrv_genirq":
                continue
            (drv_link / "unbind").write_text(dev.name)
        override = dev / "driver_override"
        if override.exists():
            override.write_text("uio_pdrv_genirq")
        (uio_drv / "bind").write_text(dev.name)

    bound = set()
    for uio in Path("/sys/class/uio").glob("uio*"):
        addr_file = uio / "maps/map0/addr"
        if addr_file.exists():
            val = int(addr_file.read_text().strip(), 16)
            bound.add(val)
    missing = [f"0x{addr:08X}" for _, addr, _ in UIO_NODES if addr not in bound]
    if missing:
        raise RuntimeError(f"UIO nodes missing after bind: {', '.join(missing)}")


def configure_fclk0_100mhz():
    fd = os.open("/dev/mem", os.O_RDWR | os.O_SYNC)
    try:
        with mmap.mmap(fd, 4096, offset=0xF8000000) as registers:
            def write(offset, value):
                ctypes.c_uint32.from_buffer(registers, offset).value = value
            write(0x008, 0xDF0D)
            try:
                write(0x170, 0x00100A00)
                value = ctypes.c_uint32.from_buffer(registers, 0x170).value
            finally:
                write(0x004, 0x767B)
            if value != 0x00100A00:
                raise RuntimeError(f"FCLK0 readback mismatch: 0x{value:08X}")
    finally:
        os.close(fd)


def load_bit(filepath):
    filepath = Path(filepath).resolve()
    if filepath.name != "t9_programmer_pcap.bin":
        raise ValueError("Load only the PCAP from a verified release directory")
    verify(filepath.parent, filepath.parent.parent)
    for service in CLIENTS:
        if subprocess.run(["systemctl", "is-active", "--quiet", service],
                          check=False).returncode == 0:
            raise RuntimeError(f"Refusing FPGA reload while {service} is active")
    READY.parent.mkdir(mode=0o755, parents=True, exist_ok=True)
    READY.unlink(missing_ok=True)
    firmware = Path("/lib/firmware/plink-release.bin")
    firmware.parent.mkdir(parents=True, exist_ok=True)
    temporary = firmware.with_suffix(".bin.new")
    shutil.copyfile(filepath, temporary)
    temporary.replace(firmware)
    Path("/sys/class/fpga_manager/fpga0/firmware").write_text(firmware.name)
    state = Path("/sys/class/fpga_manager/fpga0/state").read_text().strip()
    if state != "operating":
        raise RuntimeError(f"FPGA state is {state!r}")
    configure_fclk0_100mhz()
    ensure_gpio_clock()
    apply_uio_overlay()
    temporary = READY.with_suffix(".new")
    temporary.write_text("plink-abi-4\n")
    temporary.replace(READY)
    print("Verified Plink ABI 4 loaded, UIO IRQs bound, FCLK0 = 100 MHz")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("pcap", type=Path)
    parser.add_argument("--allow-live-hardware", action="store_true")
    args = parser.parse_args()
    if not args.allow_live_hardware:
        parser.error("FPGA reload requires explicit approval and --allow-live-hardware")
    load_bit(args.pcap)


if __name__ == "__main__":
    main()
