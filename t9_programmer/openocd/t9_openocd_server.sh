#!/bin/bash
# ==============================================================================
# t9_openocd_server.sh - Manual launcher for ABI 4 multi-channel t9-openocd
# ==============================================================================
# Normally managed by systemd (`systemctl status t9-openocd`).
# Coexists cleanly with USB/IP CMSIS-DAP (`t9-cmsis-dap`) by acquiring per-pod
# FPGA SWD locks lazily only while a TCP client (GDB/Telnet/TCL/RTT) connects.
#
# Ports:
#   SWD1: GDB :3331 | Telnet :4441 | TCL :6661 | RTT :9091
#   SWD2: GDB :3332 | Telnet :4442 | TCL :6662 | RTT :9092
#   SWD3: GDB :3333 | Telnet :4443 | TCL :6663 | RTT :9093
# ==============================================================================
set -euo pipefail

BIN_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../bin" && pwd)"
export PLINK_HID_SHIM="${PLINK_HID_SHIM:-$BIN_DIR/libplink_hid_shim.so}"
exec "$BIN_DIR/t9-openocd" "$@"
