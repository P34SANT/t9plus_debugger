#!/usr/bin/env python3
"""Keep Zynq GPIO awake and repair its APER clock gate without changing FCLK0."""
import argparse
import ctypes
import mmap
import os
from pathlib import Path

GPIO_CLOCK = 1 << 22
GPIO_POWER = Path("/sys/devices/soc0/axi/e000a000.gpio/power/control")
GPIO_COMPATIBLE = Path("/sys/firmware/devicetree/base/axi/gpio@e000a000/compatible")


def ensure_gpio_clock():
    if b"xlnx,zynq-gpio-1.0\0" not in GPIO_COMPATIBLE.read_bytes():
        raise RuntimeError("Unexpected GPIO controller; refusing a clock write")
    # Retain the Linux runtime-PM reference before reconciling the hardware gate.
    GPIO_POWER.write_text("on")
    fd = os.open("/dev/mem", os.O_RDWR | getattr(os, "O_SYNC", 0))
    try:
        with mmap.mmap(fd, 4096, offset=0xF8000000) as registers:
            def read(offset):
                return ctypes.c_uint32.from_buffer(registers, offset).value
            def write(offset, value):
                ctypes.c_uint32.from_buffer(registers, offset).value = value
            before = read(0x12C)
            fclk0 = read(0x170)
            if not before & GPIO_CLOCK:
                write(0x008, 0xDF0D)
                try:
                    write(0x12C, read(0x12C) | GPIO_CLOCK)
                finally:
                    write(0x004, 0x767B)
            after = read(0x12C)
            if after != before | GPIO_CLOCK or read(0x170) != fclk0:
                raise RuntimeError("GPIO clock repair failed or another clock changed")
    finally:
        os.close(fd)
    return before, after


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--allow-live-hardware", action="store_true")
    args = parser.parse_args()
    if not args.allow_live_hardware:
        parser.error("Clock changes require --allow-live-hardware")
    before, after = ensure_gpio_clock()
    print(f"GPIO APER clock enabled: 0x{before:08x} -> 0x{after:08x}; FCLK0 unchanged")
