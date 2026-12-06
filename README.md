# Plink (ABI 4)

Network-attached **3-channel parallel CMSIS-DAP SWD debugger**, **dual programmable-baud USB-UART**, and **GPIO/reset controller** built on an Antminer T9+ control board (Xilinx Zynq-7000 `XC7Z010-1CLG400C`).

Connect three targets simultaneously over Ethernet/USB-IP from Windows without opening JTAG/SWD cables on each desk:

- **3 Independent Hardware SWD Probes** (`1-1`, `1-2`, `1-3` — **Plink SWD1 CMSIS-DAP**, **Plink SWD2 CMSIS-DAP**, **Plink SWD3 CMSIS-DAP**) supporting **up to 25 MHz** SWCLK.
- **2 Live-Baud USB CDC Serial Ports** (`Plink UART 0`, `Plink UART 1` exposed on `1-1`) supporting runtime host baud changes from `300` up to `3,000,000` baud (`SET_LINE_CODING`).
- **Built-in Web Console** (`http://192.168.2.99:8080`) for pin inspection, open-drain `nRST` pulses, live dual serial console, STM32/ESP32 UART firmware upload, and telemetry.
- **Zero Board Compiler/Runtime Overhead**: all board services run as tiny static cross-compiled **ARMv7 Rust binaries** paired with **Zynq PL hardware engines** and **Linux UIO interrupts**.

---

## How Plink Works (ABI 4 Architecture)

Most hot-path work runs directly in Zynq FPGA fabric instead of CPU bit-banging or polling loops:

| Subsystem | Address / Device | Hardware Offload & Host Role |
|---|---|---|
| `axi_swd_0` (Pod 1) | `0x43C00000`, SPI `29` | 256-entry TX/RX BRAM batch FIFO, deterministic hardware `WAIT` retries + adaptive idle backoff, open-drain `nRST` pulse sequencer, 5 s safety watchdog, glitch/fault telemetry, UIO IRQ (`IRQ_F2P[0]`) |
| `axi_swd_1` (Pod 2) | `0x43C10000`, SPI `30` | Identical parallel SWD engine & UIO IRQ (`IRQ_F2P[1]`) |
| `axi_swd_2` (Pod 3) | `0x43C20000`, SPI `31` | Identical parallel SWD engine & UIO IRQ (`IRQ_F2P[2]`) |
| `UART0` (PS UART1) | `/dev/ttyPS1` | Kernel TTY -> TCP `:2000` -> `Plink UART 0` CDC-ACM + Web UI |
| `axi_uart_1` (`UART1`) | `0x42C00000`, SPI `32` | Custom PL UART (`axi_uart_engine.v`) with 1024-byte TX/RX BRAM FIFOs, 3-sample RX majority voting, programmable baud/parity/stop, UIO watermark + idle IRQ (`IRQ_F2P[3]`) -> TCP `:2001` -> `Plink UART 1` |
| `axi_gpio_0` (LEDs) | `0x41200000`, SPI `33` | Interrupt-on-change (`IRQ_F2P[4]`) wakes `t9-io-daemon` immediately to drive PS `D3` (**Red = UART TX**, **Green = UART RX**); PL active-low `D5..D8` flash during active SWD/prog and stay dark when idle |

Four user-mode daemons + one CLI binary run on the Zynq Linux PS (static ARMv7 Rust ELF binaries via `musl`, plus `libplink_hid_shim.so` compiled natively against `glibc` for `/usr/bin/openocd`):

- `t9-cmsis-dap`: Multi-pod `:3240` USB/IP server (`fork()` per attached pod) with **1024-byte CMSIS-DAP packets**, `TCP_QUICKACK` + `TCP_NODELAY`, **SWD protocol-error auto-derating**, and **lazy hardware locking** (`usb-pod{1,2,3}` kept during 24/7 USB/IP attach; `pod{1,2,3}` FPGA lock acquired only between `DAP_Connect` and `DAP_Disconnect`), bridging CDC TX/RX and `SET_LINE_CODING` baud changes over `/run/plink/uart-ctrl.sock`.
- `t9-openocd`: Alternative on-board multi-channel OpenOCD server driving all 3 PL SWD engines (`0.0.0.0`) via OpenOCD's CMSIS-DAP HID backend preloaded with `libplink_hid_shim.so` (`AF_UNIX SOCK_SEQPACKET` -> Rust `DapProcessor` -> `/dev/uio{0,1,2}` MMIO, **zero CPU bit-banging**). Holds **zero hardware locks when idle**, acquires `pod{1..3}` on client TCP connect, exposes GDB / Telnet / TCL / RTT per channel (`3331..3333` / `4441..4443` / `6661..6663` / `9091..9093`), and releases the lock ~1 s after disconnect so `plink-tray` can stay attached 24/7 without conflicts.
- `t9-uart-bridge`: Bridges `/dev/ttyPS1` (`:2000`) and UIO-IRQ `axi_uart_1` (`:2001`) simultaneously to USB/IP CDC and the Web UI, updating `/run/plink/uart.json`.
- `t9-io-daemon`: HTTP/1.1 + SSE server (`:8080`), IRQ-driven `D3` LED controller, hardware `nRST` pulse sequencer controls, GPIO configurator, and firmware flash worker (`stm32flash` / `esptool`).
- `t9-io`: CLI utility (`list`, `get`, `set`, `pulse`, `reset`, `tag`, `status`).

---

## Easy Installation

### 1. Windows USB/IP Driver Setup (one time)

1. Download and install the signed **USB/IP Client for Windows** from [usbip-win2 releases](https://github.com/vadimgrn/usbip-win2/releases) to `C:\Program Files\USBip`.
   - Use the signed installer (test-signing mode is **not** required).
   - This is `usbip-win2` (USB/IP **client**), not `usbipd-win`.
2. Windows automatically binds:
   - **WinUSB** (`{CDB3B5AD-293B-4663-AA36-1AAE46463776}`) to each `Plink SWD{1,2,3} CMSIS-DAP` interface via embedded MS OS 2.0 / 1.0 descriptors (no `.inf` or Zadig needed).
   - **usbser.sys** to `Plink UART 0` and `Plink UART 1` COM ports.

### 2. Network & SSH Access

- Default board IP: **`192.168.2.99`** (SSH user `xilinx`, password `xilinx`).
- Set your PC Ethernet adapter on the same `/24` subnet (for example `192.168.2.10`, mask `255.255.255.0`) and verify:

```powershell
ping 192.168.2.99
```

### 3. Deploy Prebuilt Release to the Board (No Vivado or Compiler Needed)

1. Clone this repository (which already includes the cross-compiled static ARMv7 binaries + `libplink_hid_shim.so` in `t9_programmer/bin/`) and download the matched **GitHub Release (`v4.1.0`)** bitstream files (`t9_programmer.bit`, `t9_programmer.hwh`, `t9_programmer_pcap.bin`, `manifest.json`) into e.g. `.\releases\v4.1.0\`.
2. Verify offline without modifying the board:

```powershell
.\deploy_to_board.ps1 -ReleasePath .\releases\v4.1.0
```

3. Deploy to the live T9+ board (requires approval; enter sudo password `xilinx` when prompted):

```powershell
.\deploy_to_board.ps1 -ReleasePath .\releases\v4.1.0 -AllowLiveHardware
```

What `deploy_to_board.ps1` + `t9_programmer/deploy.sh` do automatically:
- Verifies release checksums against `manifest.json`.
- Streams files cleanly to the board, installs systemd units under `/opt/plink/releases/<hash>`, flips `/opt/plink/current`, and installs `/etc/plink/openocd.conf` if not already present.
- Unloads legacy `plink-uartlite` / `uartlite.ko`, loads the ABI 4 FPGA bitstream via `fpga_manager`, sets `FCLK0 = 100 MHz`, applies the `plink-abi4-uio` Device Tree overlay, binds `uio_pdrv_genirq` on all 5 PL blocks (`/dev/uio*`), writes `/run/plink/fpga-ready` = `plink-abi-4`, and starts all five systemd services (`t9-fpga`, `t9-uart-bridge`, `t9-io-daemon`, `t9-cmsis-dap`, `t9-openocd`).

Confirm health:

```powershell
ssh xilinx@192.168.2.99 "systemctl is-active t9-fpga t9-uart-bridge t9-io-daemon t9-cmsis-dap t9-openocd && cat /run/plink/fpga-ready && ls /dev/uio*"
```

### 4. Attach Probes in Windows

**Recommended:** Launch [`plink-tray/plink-tray.exe`](plink-tray/plink-tray.exe). It monitors `192.168.2.99` and attaches all three pods (`1-1`, `1-2`, `1-3`) automatically whenever the board is online.

Or attach manually from an Administrator PowerShell prompt:

```powershell
& "C:\Program Files\USBip\usbip.exe" list -r 192.168.2.99
& "C:\Program Files\USBip\usbip.exe" attach -r 192.168.2.99 -b 1-1   # SWD1 + UART 0 + UART 1
& "C:\Program Files\USBip\usbip.exe" attach -r 192.168.2.99 -b 1-2   # SWD2
& "C:\Program Files\USBip\usbip.exe" attach -r 192.168.2.99 -b 1-3   # SWD3
```

Before rebooting or re-deploying the board, close IDEs/terminals and detach cleanly via the tray menu (or `usbip.exe detach -p <port>`).

---

## Wiring Reference (`3.3 V` Logic Only)

All pins are `3.3 V` only (`XC7Z010` LVCMOS33). Connect common **GND** (`J3.1`, `J3.2`, `J3.9`, `J3.10`, `J3.13`, `J3.14`, `J3.19`, `J3.20`, `J3.23`, `J3.24`). Do **not** draw target VCC from the board without verifying current draw (`J3.16` is `3.3 V` reference/rail). Canonical mapping lives in [`hardware/pinmap.json`](hardware/pinmap.json).

### Header `J3` (Main Debug & Serial Header)

| Header Pin | Zynq Pad | Signal | USB Device / Channel | Notes |
|---|---|---|---|---|
| **J3.3** | `P16` | `SWCLK1` | `Plink SWD1 CMSIS-DAP` (`1-1`) | Channel 1 SWCLK (up to 25 MHz) |
| **J3.4** | `P15` | `SWDIO1` | `Plink SWD1 CMSIS-DAP` (`1-1`) | Channel 1 SWDIO |
| **J3.5** | `T14` | `nRST1` | `Plink SWD1 CMSIS-DAP` (`1-1`) | Open-drain reset + HW pulse timer |
| **J3.6** | `T10` | `nRST2` | `Plink SWD2 CMSIS-DAP` (`1-2`) | Open-drain reset + HW pulse timer |
| **J3.7** | `C20` | `UART0_TX` | `Plink UART 0` (`1-1`) | Probe TX -> Target RX |
| **J3.8** | `B20` | `UART0_RX` | `Plink UART 0` (`1-1`) | Probe RX <- Target TX |
| **J3.11** | `P14` | `UART1_TX` | `Plink UART 1` (`1-1`) | Probe TX -> Target RX (PL UART1) |
| **J3.12** | `R14` | `UART1_RX` | `Plink UART 1` (`1-1`) | Probe RX <- Target TX (PL UART1) |
| **J3.15** | `T15` | `SWCLK2` | `Plink SWD2 CMSIS-DAP` (`1-2`) | Channel 2 SWCLK (up to 25 MHz) |
| **J3.16** | `—` | `+3.3V` | Power rail | Logic reference |
| **J3.17** | `T17` | `nRST3` | `Plink SWD3 CMSIS-DAP` (`1-3`) | Open-drain reset + HW pulse timer |
| **J3.18** | `R18` | `SWDIO2` | `Plink SWD2 CMSIS-DAP` (`1-2`) | Channel 2 SWDIO |
| **J3.21** | `M14` | `SWCLK3` | `Plink SWD3 CMSIS-DAP` (`1-3`) | Channel 3 SWCLK (up to 25 MHz) |
| **J3.22** | `M15` | `SWDIO3` | `Plink SWD3 CMSIS-DAP` (`1-3`) | Channel 3 SWDIO |

### Header `J4` (Auxiliary User GPIO)

| Header Pin | Zynq Pad | Signal |
|---|---|---|
| `J4.3` .. `J4.8` | `V18, V17, Y16, T16, E17, D18` | `io0` .. `io5` (configurable input/output via Web UI or `t9-io`; e.g. assignable `boot0` role) |

---

## Using IDEs & CLI Tools

### Option A: On-Board OpenOCD Multi-Channel Server (`t9-openocd`, Zero USB/IP Overhead)

Even with `plink-tray.exe` running 24/7 on Windows, each pod's hardware lock is acquired lazily only when a session connects. You can point **GDB**, **VS Code Cortex-Debug**, **CLion**, **Telnet**, or an **RTT viewer** straight at `192.168.2.99` over Ethernet with minimal round-trip latency:

| Channel | FPGA SWD Base | GDB Port | Telnet Port | TCL Port | RTT Port |
|---|---|---|---|---|---|
| **SWD1** | `0x43C00000` | `3331` | `4441` | `6661` | `9091` |
| **SWD2** | `0x43C10000` | `3332` | `4442` | `6662` | `9092` |
| **SWD3** | `0x43C20000` | `3333` | `4443` | `6663` | `9093` |

Example GDB & Telnet commands (runs simultaneously on Ch1 while Windows USB/IP CMSIS-DAP uses Ch2, and vice versa):

```powershell
arm-none-eabi-gdb firmware.elf -ex "target extended-remote 192.168.2.99:3331" -ex "monitor reset halt" -ex "load"
# Telnet console + SEGGER RTT over TCP:
ncat 192.168.2.99 4441   # or telnet 192.168.2.99 4441
ncat 192.168.2.99 9091   # after `rtt setup 0x20000000 0x20000 "SEGGER RTT"; rtt start` in Telnet
```

To change target families or speeds (default: `stm32f4x` @ `12500 kHz`, `reset_mode = sysreset`), edit `/etc/plink/openocd.conf` on the board (settings reload automatically on the next client connection; see [`t9_programmer/openocd/openocd.conf`](t9_programmer/openocd/openocd.conf)):

```ini
target = stm32f4x
speed_khz = 25000
ch2_target = stm32f1x
ch2_speed_khz = 8000
```

### Option B: Windows OpenOCD / IAR / Keil / pyOCD via USB/IP

Select individual probes by serial number (`PLINK-SWD1-0001`, `PLINK-SWD2-0001`, `PLINK-SWD3-0001`) so multiple IDEs/debug sessions run cleanly in parallel:

```powershell
# Channel 1 @ 25 MHz
openocd -f interface/cmsis-dap.cfg -c "adapter serial PLINK-SWD1-0001; transport select swd; adapter speed 25000" -f target/stm32f4x.cfg -c "init; reset halt; targets; shutdown"

# Channel 2 @ 25 MHz simultaneously
openocd -f interface/cmsis-dap.cfg -c "adapter serial PLINK-SWD2-0001; transport select swd; adapter speed 25000" -f target/stm32f4x.cfg -c "init; reset halt; targets; shutdown"
```

### IAR Embedded Workbench / Keil MDK / pyOCD

- **IAR**: Set **Debugger -> Setup -> Driver** = **CMSIS DAP**, **JTAG/SWD** = **SWD**, desired frequency (e.g. 4–25 MHz depending on jumper length). Choose **`Plink SWD1 CMSIS-DAP`**, **`Plink SWD2 CMSIS-DAP`**, or **`Plink SWD3 CMSIS-DAP`** (serial `PLINK-SWD1-0001`, `PLINK-SWD2-0001`, `PLINK-SWD3-0001`).
- **pyOCD**: `pyocd list` displays all attached pods cleanly; target with `-u PLINK-SWD1-0001` (etc.).

---

## Building from Source (Developers)

### 1. Offline Tests & Pinmap Validation

```powershell
python -m unittest discover -s tests -p "test_*.py" -v
python scripts/check_pinmap.py
cd plink-tray; go test -count=1 ./...
```

### 2. Cross-Compile Static ARMv7 Rust Binaries (Windows -> Zynq)

Install the Rust target once (`rustup target add armv7-unknown-linux-musleabihf`, uses built-in `rust-lld`, zero external C cross-compiler required):

```powershell
cd t9_programmer\plink-rs
cargo test --target x86_64-pc-windows-msvc --workspace
cargo build --release --target armv7-unknown-linux-musleabihf --workspace
foreach ($b in @("t9-cmsis-dap","t9-uart-bridge","t9-io-daemon","t9-io","t9-openocd")) {
    Copy-Item "target\armv7-unknown-linux-musleabihf\release\$b" "..\bin\$b" -Force
}
```

### 3. Build FPGA Bitstream & Package Verified Release (Vivado)

Requires Vivado with Zynq-7000 support:

```powershell
python scripts/release_manifest.py snapshot --output build_source_snapshot.json
vivado -mode batch -source vivado/build_programmer_bitstream.tcl
python scripts/release_manifest.py package --bit t9_programmer.bit --hwh t9_programmer.hwh --snapshot build_source_snapshot.json --output .\releases\v4.1.0
```
