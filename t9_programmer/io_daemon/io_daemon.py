#!/usr/bin/env python3
"""
io_daemon.py - Plink Programmer & Target I/O Controller
Antminer T9+ Control Board V1.2 (Zynq-7000 XC7Z010)

Exposes:
  - Web UI & REST API on port 8080
  - Multi-engine target flashing:
      * STM32 SWD (Hardware accelerated OpenOCD)
      * STM32 UART Bootloader (stm32flash with auto BOOT0/nRST sequence)
      * ESP32 / ESP8266 UART Bootloader (esptool with auto IO0/EN sequence)
  - Real-time Server-Sent Events (SSE) execution log streaming
  - Live J3/J4 header pin telemetry & hardware control
  - Embedded web serial terminal bridge for UART0 (:2000)
"""
import os
import sys
import json
import time
import socket
import select
import hashlib
import threading
import subprocess
import logging
import codecs
import signal
from pathlib import Path
from socketserver import ThreadingMixIn
from http.server import HTTPServer, BaseHTTPRequestHandler
from urllib.parse import urlparse, parse_qs
from safety import upload_bytes, MAX_UPLOAD_BYTES
from ownership import ResourceLease, ResourceBusy

logging.basicConfig(
    level=logging.INFO,
    format='%(asctime)s [%(levelname)s] %(name)s: %(message)s'
)
logger = logging.getLogger("plink_io_daemon")

CONFIG_PATH = os.path.join(os.path.dirname(os.path.abspath(__file__)), "pins.json")
UPLOAD_DIR = "/var/lib/plink/uploads"
PORT = 8080
BIND_ADDRESS = os.environ.get("PLINK_BIND_ADDRESS", "127.0.0.1")

GPIO_D3_RED = 549   # MIO 37
GPIO_D3_GREEN = 550 # MIO 38

# Ring buffer for execution logs
LOG_LOCK = threading.Lock()
LOG_HISTORY = []
LOG_SUBSCRIBERS = []

def emit_log(msg: str):
    ts = time.strftime("%H:%M:%S")
    formatted = f"[{ts}] {msg}"
    with LOG_LOCK:
        LOG_HISTORY.append(formatted)
        if len(LOG_HISTORY) > 1000:
            LOG_HISTORY.pop(0)
        dead = []
        for q in LOG_SUBSCRIBERS:
            try:
                q.put_nowait(formatted)
            except Exception:
                dead.append(q)
        for d in dead:
            if d in LOG_SUBSCRIBERS:
                LOG_SUBSCRIBERS.remove(d)

# ==============================================================================
# Low-Level Sysfs GPIO Controller
# ==============================================================================
class SysfsGPIO:
    @staticmethod
    def export(gpio_num):
        path = f"/sys/class/gpio/gpio{gpio_num}"
        if not os.path.exists(path):
            try:
                with open("/sys/class/gpio/export", "w") as f:
                    f.write(str(gpio_num))
            except Exception:
                pass

    @staticmethod
    def unexport(gpio_num):
        path = f"/sys/class/gpio/gpio{gpio_num}"
        if os.path.exists(path):
            try:
                with open("/sys/class/gpio/unexport", "w") as f:
                    f.write(str(gpio_num))
            except Exception:
                pass

    @staticmethod
    def set_direction(gpio_num, direction):
        SysfsGPIO.export(gpio_num)
        path = f"/sys/class/gpio/gpio{gpio_num}/direction"
        try:
            with open(path, "w") as f:
                f.write(direction)
        except Exception as e:
            logger.error(f"Set direction {direction} on GPIO {gpio_num}: {e}")
            raise

    @staticmethod
    def write(gpio_num, value):
        SysfsGPIO.export(gpio_num)
        path = f"/sys/class/gpio/gpio{gpio_num}/value"
        try:
            with open(path, "w") as f:
                f.write("1" if value else "0")
        except Exception as e:
            logger.error(f"Write {value} to GPIO {gpio_num}: {e}")
            raise

    @staticmethod
    def read(gpio_num, unexport_after=False):
        path = f"/sys/class/gpio/gpio{gpio_num}/value"
        was_exported = os.path.exists(path)
        if not was_exported:
            SysfsGPIO.export(gpio_num)
        val = None
        try:
            if os.path.exists(path):
                with open(path, "r") as f:
                    val = int(f.read().strip())
        except Exception:
            val = None
        finally:
            if unexport_after:
                SysfsGPIO.unexport(gpio_num)
        return val


# ==============================================================================
# Bicolor LED D3 Manager (Red: MIO37 = UART TX, Green: MIO38 = UART RX)
# ==============================================================================
class D3LedManager:
    AXI_GPIO_STATUS_BASE = 0x41200000

    def __init__(self, start_thread=True, clock=time.monotonic, activity_reader=None):
        self.mode = "idle"
        self._clock = clock
        self._activity_reader = activity_reader
        self._lock = threading.Lock()
        self._stop = threading.Event()
        self._thread = None
        self._last_state = None
        self._devmem_fd = None
        self._gpio_map = None
        SysfsGPIO.set_direction(GPIO_D3_RED, "out")
        SysfsGPIO.set_direction(GPIO_D3_GREEN, "out")
        if activity_reader is None:
            try:
                import mmap
                self._devmem_fd = os.open("/dev/mem", os.O_RDONLY | getattr(os, "O_SYNC", 0))
                self._gpio_map = mmap.mmap(
                    self._devmem_fd, 4096, mmap.MAP_SHARED, mmap.PROT_READ,
                    offset=self.AXI_GPIO_STATUS_BASE
                )
            except OSError:
                if self._devmem_fd is not None:
                    os.close(self._devmem_fd)
                    self._devmem_fd = None
                logger.warning("AXI GPIO 0x41200000 unavailable; D3 UART LED will remain idle")
        self.set_uart_activity(False, False)
        if start_thread:
            self._thread = threading.Thread(target=self._run, daemon=True,
                                            name="plink-d3")
            self._thread.start()

    def _apply_raw(self, red, green):
        try:
            with ResourceLease("d3"):
                SysfsGPIO.write(GPIO_D3_RED, 0)
                SysfsGPIO.write(GPIO_D3_GREEN, 0)
                if red:
                    SysfsGPIO.write(GPIO_D3_RED, 1)
                if green:
                    SysfsGPIO.write(GPIO_D3_GREEN, 1)
        except ResourceBusy:
            pass

    def _read_uart_activity(self):
        if self._activity_reader is not None:
            tx, rx = self._activity_reader()
            return bool(tx), bool(rx)
        if self._gpio_map is not None:
            import struct
            val = struct.unpack_from("<I", self._gpio_map, 0)[0]
            return bool(val & 0x01), bool(val & 0x02)
        return False, False

    def set_uart_activity(self, tx_active, rx_active):
        state = (bool(tx_active), bool(rx_active))
        if state == (True, True):
            mode = "tx_rx"
        elif state[0]:
            mode = "tx"
        elif state[1]:
            mode = "rx"
        else:
            mode = "idle"
        with self._lock:
            if state == self._last_state:
                return
            self.mode = mode
            self._last_state = state
            self._apply_raw(state[0], state[1])

    def _tick(self):
        tx_active, rx_active = self._read_uart_activity()
        self.set_uart_activity(tx_active, rx_active)

    def _run(self):
        while not self._stop.wait(0.015):
            try:
                self._tick()
            except OSError:
                logger.exception("D3 LED update failed")
                return

    def close(self):
        self._stop.set()
        if self._thread:
            self._thread.join(timeout=1)
        self._last_state = None
        self.set_uart_activity(False, False)
        if self._gpio_map is not None:
            self._gpio_map.close()
            self._gpio_map = None
        if self._devmem_fd is not None:
            os.close(self._devmem_fd)
            self._devmem_fd = None


# ==============================================================================
# Pin Manager
# ==============================================================================
class PinManager:
    def __init__(self, config_file):
        self.config_file = config_file
        self.lock = threading.Lock()
        self.pins = {}
        self.load_config()
        self.apply_initial_states()

    def load_config(self):
        with self.lock:
            if os.path.isfile(self.config_file):
                with open(self.config_file, "r") as f:
                    self.pins = json.load(f)
            else:
                self.pins = {}
            try:
                with open("/var/lib/plink/pin_labels.json") as labels_file:
                    for key, labels in json.load(labels_file).items():
                        if key in self.pins:
                            for field in ("alias", "role"):
                                if field in labels:
                                    self.pins[key][field] = str(labels[field])[:64]
            except FileNotFoundError:
                pass

    def save_config(self):
        with self.lock:
            path = "/var/lib/plink/pin_labels.json"
            with open(path + ".tmp", "w") as f:
                json.dump({key: {field: pin.get(field, "") for field in ("alias", "role")}
                           for key, pin in self.pins.items()}, f, indent=2)
            os.replace(path + ".tmp", path)

    def apply_initial_states(self):
        for name, pin in self.pins.items():
            if pin.get("shared_swd"):
                continue
            gpio = pin["sysfs_gpio"]
            direction = pin.get("direction", "out")
            try:
                with ResourceLease(pin.get("pod", "pod1")):
                    if direction == "out":
                        val = pin.get("current_val", 1 if pin.get("active_low") else 0)
                        SysfsGPIO.set_direction(gpio, "high" if val else "low")
                    else:
                        SysfsGPIO.set_direction(gpio, direction)
            except ResourceBusy:
                logger.warning("Skipping initial state for owned pin %s", name)

    NRST_HW_BASES = {
        "nrst0": 0x43C00000,
        "target_nrst": 0x43C00000,
        "nrst1": 0x43C10000,
        "nrst2": 0x43C20000,
    }

    def resolve_pin(self, query):
        query = query.strip().lower()
        if query in self.pins:
            return query, self.pins[query]
        for key, pin in self.pins.items():
            if pin.get("alias", "").lower() == query:
                return key, pin
        for key, pin in self.pins.items():
            if pin.get("role", "").lower() == query:
                return key, pin
        if query in ("rst", "nrst"):
            for candidate in ("nrst0", "target_nrst"):
                if candidate in self.pins:
                    return candidate, self.pins[candidate]
        return None, None

    def set_value(self, key, val):
        real_key, pin = self.resolve_pin(key)
        if not pin:
            raise KeyError(f"Pin '{key}' not found")
        if pin.get("shared_swd"):
            raise RuntimeError("Use a reset pulse, not a direct write to a debug pin")
        if pin.get("direction", "in") != "out":
            raise RuntimeError("Refusing to drive an input pin")
        val = 1 if val else 0
        pin["current_val"] = val
        SysfsGPIO.write(pin["sysfs_gpio"], val)
        return real_key, pin

    def _pulse_hw_nrst(self, real_key, ms, active_low):
        base = self.NRST_HW_BASES.get(real_key)
        if base is None:
            return False
        import mmap
        import struct
        fd = None
        mm = None
        try:
            fd = os.open("/dev/mem", os.O_RDWR | getattr(os, "O_SYNC", 0))
            mm = mmap.mmap(fd, 4096, mmap.MAP_SHARED, mmap.PROT_READ | mmap.PROT_WRITE, offset=base)
            ctrl = struct.unpack_from("<I", mm, 0x00)[0]
            if not (ctrl & (1 << 15)):
                return False
            pin_ctrl = struct.unpack_from("<I", mm, 0x20)[0]
            assert_bits = (pin_ctrl | 1) if active_low else (pin_ctrl & ~1)
            release_bits = (pin_ctrl & ~1) if active_low else (pin_ctrl | 1)
            struct.pack_into("<I", mm, 0x20, assert_bits)
            try:
                time.sleep(ms / 1000.0)
            finally:
                struct.pack_into("<I", mm, 0x20, release_bits)
            return True
        except OSError:
            return False
        finally:
            if mm is not None:
                mm.close()
            if fd is not None:
                os.close(fd)

    def pulse(self, key, ms=50, active_low=True):
        real_key, pin = self.resolve_pin(key)
        if not pin:
            raise KeyError(f"Pin '{key}' not found")
        is_nrst = real_key in self.NRST_HW_BASES
        if pin.get("shared_swd") and not is_nrst:
            raise RuntimeError("Cannot pulse an SWD clock/data pin")
        if pin.get("direction") != "out" and not is_nrst:
            raise RuntimeError("Refusing to pulse an input pin")
        release_val = 1 if active_low else 0
        if not (is_nrst and self._pulse_hw_nrst(real_key, ms, active_low)):
            gpio = pin["sysfs_gpio"]
            assert_val = 0 if active_low else 1
            SysfsGPIO.set_direction(gpio, "high" if assert_val else "low")
            try:
                time.sleep(ms / 1000.0)
            finally:
                if is_nrst:
                    SysfsGPIO.set_direction(gpio, "in")  # Open drain: never drive nRST high.
                else:
                    SysfsGPIO.write(gpio, release_val)
        pin["current_val"] = release_val
        return real_key, pin


# Initialized only by run_server(), never by imports or unit tests.
d3_manager = None
pin_manager = None

# ==============================================================================
# Flashing Workers
# ==============================================================================
def run_flash_command(cmd, timeout=300):
    """Bound subprocess lifetime and line size while keeping live log output."""
    emit_log(f"Executing: {' '.join(cmd)}")
    process = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                               text=True, errors="replace", start_new_session=True)
    expired = threading.Event()
    def terminate():
        if process.poll() is None:
            expired.set()
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
    timer = threading.Timer(timeout, terminate)
    timer.daemon = True
    timer.start()
    try:
        while True:
            line = process.stdout.readline(4096)
            if not line:
                break
            emit_log(line.rstrip("\r\n"))
        result = process.wait()
        if expired.is_set():
            raise TimeoutError(f"Programming command exceeded {timeout} seconds")
        return result
    finally:
        timer.cancel()
        if process.poll() is None:
            terminate()
            process.wait(timeout=5)
        process.stdout.close()


def flash_stm32_uart(firmware_path, baud=115200, verify=True, reset_after=True, boot0_pin=None, nrst_pin="nrst0"):
    emit_log(f"Starting STM32 UART Bootloader engine on {firmware_path} @ {baud} baud...")
    if not boot0_pin:
        raise RuntimeError("STM32 UART bootloader requires an explicit J4 boot0_pin (T10 is SWD2 nRST)")

    # 1. Assert BOOT0=1, pulse nRST low (50ms) to enter system ROM bootloader
    emit_log(f"Hardware Handshake: Asserting {boot0_pin}=HIGH, pulsing {nrst_pin}=LOW (50ms)...")
    try:
        pin_manager.set_value(boot0_pin, 1)
        time.sleep(0.05)
        pin_manager.pulse(nrst_pin, 50, active_low=True)
        time.sleep(0.1)
    except Exception as e:
        raise RuntimeError(f"Unsafe or failed GPIO sequence: {e}") from e

    # 2. Execute stm32flash
    cmd = ["stm32flash", "-b", str(baud), "-w", firmware_path]
    if verify:
        cmd.append("-v")
    if reset_after:
        cmd.extend(["-g", "0x08000000"])
    cmd.append("/dev/ttyPS1")

    returncode = run_flash_command(cmd)

    # 3. Post-flash sequence: Deassert BOOT0=0, pulse nRST
    if reset_after and returncode == 0:
        emit_log("Resetting target into user flash mode (BOOT0=LOW, nRST pulse)...")
        try:
            pin_manager.set_value(boot0_pin, 0)
            time.sleep(0.05)
            pin_manager.pulse(nrst_pin, 50, active_low=True)
        except Exception as e:
            emit_log(f"Warning on reset: {e}")

    if returncode == 0:
        emit_log("[+] SUCCESS: STM32 UART flash and verification complete!")
    else:
        emit_log(f"[-] ERROR: stm32flash failed with exit code {returncode}")


def flash_esp32_uart(firmware_path, address="0x1000", baud=115200, verify=True, reset_after=True, io0_pin="io0", nrst_pin="nrst0"):
    emit_log(f"Starting ESP32 / ESP8266 esptool engine on {firmware_path} @ {address}...")

    # 1. Hardware sequence: IO0=LOW, pulse EN/nRST (50ms), IO0=HIGH
    emit_log(f"Hardware Handshake: Asserting {io0_pin}=LOW, pulsing {nrst_pin}=LOW (50ms)...")
    try:
        pin_manager.set_value(io0_pin, 0)
        time.sleep(0.05)
        pin_manager.pulse(nrst_pin, 50, active_low=True)
        time.sleep(0.05)
        pin_manager.set_value(io0_pin, 1)
        time.sleep(0.1)
    except Exception as e:
        raise RuntimeError(f"Failed ESP32 handshake: {e}") from e

    # 2. Execute esptool
    cmd = [
        "/usr/local/bin/esptool.py",
        "--port", "/dev/ttyPS1",
        "--baud", str(baud),
        "--before", "no_reset",
        "--after", "no_reset",
        "write_flash", address, firmware_path
    ]
    if verify:
        cmd.append("--verify")

    returncode = run_flash_command(cmd)

    # 3. Post-flash reset
    if reset_after and returncode == 0:
        emit_log("Resetting ESP32 into normal execution mode (IO0=HIGH, EN pulse)...")
        try:
            pin_manager.set_value(io0_pin, 1)
            time.sleep(0.05)
            pin_manager.pulse(nrst_pin, 50, active_low=True)
        except Exception as e:
            emit_log(f"Warning on ESP32 reset: {e}")

    if returncode == 0:
        emit_log("[+] SUCCESS: ESP32 flashing complete!")
    else:
        emit_log(f"[-] ERROR: esptool failed with exit code {returncode}")


# ==============================================================================
# REST API & HTTP Server
# ==============================================================================
class RestApiHandler(BaseHTTPRequestHandler):
    def end_headers(self):
        self.send_header("X-Content-Type-Options", "nosniff")
        self.send_header("Referrer-Policy", "no-referrer")
        self.send_header("Content-Security-Policy", "default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'")
        super().end_headers()

    def send_event(self, data):
        self.wfile.write(("data: " + json.dumps(data) + "\n\n").encode("utf-8"))
        self.wfile.flush()

    def setup(self):
        super().setup()
        self.connection.settimeout(10)

    def send_json(self, data, code=200):
        body = json.dumps(data).encode('utf-8')
        self.send_response(code)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_OPTIONS(self):
        self.send_error(403, "Cross-origin control is disabled")

    def do_GET(self):
        url = urlparse(self.path)
        path = url.path.rstrip('/')

        assets = {"": ("index.html", "text/html; charset=utf-8"),
                  "/index.html": ("index.html", "text/html; charset=utf-8"),
                  "/app.css": ("app.css", "text/css; charset=utf-8"),
                  "/app.js": ("app.js", "text/javascript; charset=utf-8")}
        if path in assets:
            filename, content_type = assets[path]
            body = (Path(__file__).parent / "web" / filename).read_bytes()
            self.send_response(200)
            self.send_header('Content-Type', content_type)
            self.send_header('Cache-Control', 'no-cache')
            self.send_header('Content-Length', str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return

        elif path == "/api/log_stream":
            self.send_response(200)
            self.send_header('Content-Type', 'text/event-stream')
            self.send_header('Cache-Control', 'no-cache')
            self.send_header('Connection', 'keep-alive')
            self.end_headers()

            import queue
            q = queue.Queue(maxsize=100)
            with LOG_LOCK:
                LOG_SUBSCRIBERS.append(q)
                for line in LOG_HISTORY[-30:]:
                    q.put_nowait(line)

            try:
                while True:
                    try:
                        line = q.get(timeout=20.0)
                        self.send_event({"text": line})
                    except queue.Empty:
                        self.wfile.write(b": heartbeat\n\n")
                        self.wfile.flush()
            except Exception:
                pass
            finally:
                with LOG_LOCK:
                    if q in LOG_SUBSCRIBERS:
                        LOG_SUBSCRIBERS.remove(q)
            return

        elif path == "/api/serial/stream":
            channel = parse_qs(url.query).get("channel", ["0"])[0]
            if channel not in ("0", "1"):
                self.send_json({"error": "channel must be 0 or 1"}, 400)
                return
            self.send_response(200)
            self.send_header('Content-Type', 'text/event-stream')
            self.send_header('Cache-Control', 'no-cache')
            self.send_header('Connection', 'keep-alive')
            self.end_headers()

            s = None
            decoder = codecs.getincrementaldecoder("utf-8")(errors="replace")
            try:
                s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
                s.settimeout(2.0)
                s.connect(("127.0.0.1", 2000 + int(channel)))
                s.setblocking(False)
                while True:
                    r, _, _ = select.select([s], [], [], 10.0)
                    if r:
                        data = s.recv(1024)
                        if not data:
                            break
                        text = decoder.decode(data)
                        if text:
                            self.send_event({"text": text})
                    else:
                        self.wfile.write(b": keepalive\n\n")
                        self.wfile.flush()
            except OSError:
                try:
                    self.send_event({"error": "UART bridge unavailable or stream closed"})
                except OSError:
                    pass
            finally:
                if s is not None:
                    s.close()
            return

        elif path == "/api/pinmap":
            self.send_json(json.loads((Path(__file__).resolve().parents[2] / "hardware" / "pinmap.json").read_text()))
            return

        elif path == "/api/status":
            try:
                with open("/sys/class/fpga_manager/fpga0/state") as state_file:
                    fpga_state = state_file.read().strip()
            except OSError:
                fpga_state = "unknown"
            try:
                abi_ready = Path("/run/plink/fpga-ready").read_text() == "plink-abi-3\n"
            except OSError:
                abi_ready = False
            self.send_json({
                "status": "ok",
                "pod": "Plink",
                "fpga_state": fpga_state,
                "abi_ready": abi_ready,
                "required_abi": 3,
                "d3_led": d3_manager.mode
            })
            return

        elif path == "/api/metrics":
            result = {}
            for name in ("pod1", "pod2", "pod3", "uart"):
                filename = f"/run/plink/{name}.json"
                try:
                    with open(filename) as snapshot:
                        result[name] = {"age_seconds": max(0, time.time() - os.stat(filename).st_mtime),
                                        "metrics": json.load(snapshot)}
                except (OSError, ValueError):
                    result[name] = {"state": "unknown"}
            self.send_json(result)
            return

        elif path == "/api/pins":
            res = {}
            for k, pin in pin_manager.pins.items():
                if pin.get("shared_swd"):
                    res[k] = dict(pin, current_val=None, state="owned_by_debug_backend")
                    continue
                pin["current_val"] = SysfsGPIO.read(pin["sysfs_gpio"], unexport_after=pin.get("shared_swd", False))
                res[k] = pin
            self.send_json(res)
            return

        if path.startswith("/api/pins/") and path.endswith("/get"):
            key, pin = pin_manager.resolve_pin(path.split("/")[-2])
            if pin is None:
                self.send_json({"error": "Unknown pin"}, 404)
            else:
                value = None if pin.get("shared_swd") else SysfsGPIO.read(pin["sysfs_gpio"])
                self.send_json({"pin": key, "val": value})
            return
        self.send_json({"error": f"Endpoint not found: {self.path}"}, 404)

    def do_POST(self):
        # Local controls need no token. Still reject requests from other sites.
        origin = self.headers.get("Origin")
        if origin and urlparse(origin).netloc != self.headers.get("Host"):
            self.send_json({"error": "Cross-origin control is disabled"}, 403)
            self.close_connection = True
            return
        if urlparse(self.path).path.rstrip("/") in (
                "/api/programmer/bootloader", "/api/esp32/reset"):
            try:
                with ResourceLease("pod1"):
                    return self._do_POST()
            except ResourceBusy as error:
                self.send_json({"error": str(error)}, 409)
                return
        if urlparse(self.path).path.rstrip("/") == "/api/serial/send":
            try:
                with ResourceLease("uart0"):
                    return self._do_POST()
            except ResourceBusy as error:
                self.send_json({"error": str(error)}, 409)
                return
        return self._do_POST()

    def _do_POST(self):
        try:
            content_len = int(self.headers.get("Content-Length", "0"))
            if not 0 <= content_len <= MAX_UPLOAD_BYTES:
                raise ValueError("Payload exceeds 16 MiB")
        except ValueError:
            self.send_json({"error": "Invalid Content-Length"}, 413)
            self.close_connection = True
            return
        url = urlparse(self.path)
        path = url.path.rstrip('/')

        if path == "/api/upload":
            content_type = self.headers.get('Content-Type', '')
            content_len = int(self.headers.get('Content-Length', 0))
            if content_len == 0:
                self.send_json({"error": "No file payload received"}, 400)
                return

            raw_data = self.rfile.read(content_len)
            try:
                if len(raw_data) != content_len:
                    raise ValueError("Truncated upload")
                filename, file_bytes = upload_bytes(content_type, raw_data)
            except (ValueError, UnicodeError) as error:
                self.send_json({"error": str(error)}, 400)
                return

            # A unique immutable upload prevents concurrent jobs overwriting a file.
            import secrets
            save_path = os.path.join(UPLOAD_DIR, secrets.token_hex(8) + "-" + filename)
            with open(save_path, "xb") as f:
                f.write(file_bytes)

            sha = hashlib.sha256(file_bytes).hexdigest()
            self.send_json({
                "status": "ok",
                "filename": filename,
                "path": save_path,
                "size": len(file_bytes),
                "sha256": sha
            })
            return

        content_len = int(self.headers.get('Content-Length', 0))
        try:
            raw = self.rfile.read(content_len)
            if len(raw) != content_len:
                raise ValueError("Truncated request")
            body = raw.decode('utf-8') if content_len else "{}"
            payload = json.loads(body) if body else {}
        except (ValueError, UnicodeError):
            self.send_json({"error": "Valid UTF-8 JSON required"}, 400)
            return

        if not isinstance(payload, dict):
            self.send_json({"error": "JSON object required"}, 400)
            return
        if path == "/api/pins/configure":
            key, pin = pin_manager.resolve_pin(str(payload.get("pin", "")))
            if pin is None:
                self.send_json({"error": "Unknown pin"}, 404)
                return
            for field in ("alias", "role"):
                if field in payload:
                    pin[field] = str(payload[field])[:64]
            pin_manager.save_config()
            self.send_json({"pin": key, "config": pin})
            return
        if path.startswith("/api/pins/"):
            parts = path.split("/")
            if len(parts) != 5 or parts[4] not in ("set", "pulse"):
                self.send_json({"error": "Unknown pin operation"}, 404)
                return
            key, pin = pin_manager.resolve_pin(parts[3])
            if pin is None:
                self.send_json({"error": "Unknown pin"}, 404)
                return
            try:
                with ResourceLease(pin.get("pod", "pod1")):
                    if parts[4] == "set":
                        value = int(payload.get("val", -1))
                        if value not in (0, 1):
                            raise ValueError("val must be 0 or 1")
                        pin_manager.set_value(key, value)
                    else:
                        duration = int(payload.get("ms", 50))
                        if not 1 <= duration <= 1000:
                            raise ValueError("Pulse must be 1..1000 ms")
                        pin_manager.pulse(key, duration, active_low=pin.get("active_low", False))
            except ResourceBusy as error:
                self.send_json({"error": str(error)}, 409)
                return
            except (ValueError, RuntimeError) as error:
                self.send_json({"error": str(error)}, 400)
                return
            self.send_json({"pin": key, "status": "ok"})
            return

        if path == "/api/flash":
            engine = payload.get("engine", "stm32_uart")
            filename = payload.get("filename")
            address = payload.get("address", "0x08000000")
            baud = payload.get("baud", 115200)
            verify = payload.get("verify", True)
            reset_after = payload.get("reset_after", True)
            if (not isinstance(filename, str) or
                    type(baud) is not int or baud not in (9600, 19200, 38400, 57600, 115200) or
                    type(verify) is not bool or type(reset_after) is not bool or
                    not isinstance(address, str)):
                self.send_json({"error": "Invalid programming parameters"}, 400)
                return
            try:
                numeric_address = int(address, 0)
                if not 0 <= numeric_address <= 0xFFFFFFFF:
                    raise ValueError()
                if engine == "stm32_uart" and numeric_address != 0x08000000:
                    raise ValueError()
            except ValueError:
                self.send_json({"error": "Invalid start address (STM32 requires 0x08000000)"}, 400)
                return

            from pathlib import Path
            root = Path(UPLOAD_DIR).resolve()
            candidate = Path(filename).resolve() if filename else None
            if not candidate or candidate.parent != root or not candidate.is_file():
                self.send_json({"error": f"Firmware file not found on device: {filename}"}, 400)
                return

            boot0_pin = payload.get("boot0_pin")
            nrst_pin = payload.get("nrst_pin", "nrst0")
            if boot0_pin is not None and not isinstance(boot0_pin, str):
                self.send_json({"error": "Invalid boot0_pin"}, 400)
                return
            if not isinstance(nrst_pin, str):
                self.send_json({"error": "Invalid nrst_pin"}, 400)
                return
            real_nrst, nrst_obj = pin_manager.resolve_pin(nrst_pin)
            if nrst_obj is None or real_nrst not in PinManager.NRST_HW_BASES:
                self.send_json({"error": f"Invalid reset pin: {nrst_pin}"}, 400)
                return
            if engine == "stm32_uart":
                worker = flash_stm32_uart
                arguments = (str(candidate), baud, verify, reset_after, boot0_pin, real_nrst)
            elif engine == "esp32_uart":
                worker = flash_esp32_uart
                io0_pin = boot0_pin or "io0"
                arguments = (str(candidate), address, baud, verify, reset_after, io0_pin, real_nrst)
            else:
                self.send_json({"error": f"Unknown engine: {engine}"}, 400)
                return
            try:
                lease = ResourceLease(nrst_obj.get("pod", "pod1"), "uart0")
            except ResourceBusy as error:
                self.send_json({"error": str(error)}, 409)
                return
            def run_job():
                with lease:
                    try:
                        worker(*arguments)
                    except Exception as error:
                        emit_log(f"Flash job aborted: {error}")
            try:
                threading.Thread(target=run_job, daemon=True).start()
            except Exception:
                lease.close()
                raise

            self.send_json({"status": "started", "engine": engine, "file": filename})
            return

        elif path == "/api/serial/send":
            text = payload.get("text", "")
            channel = payload.get("channel", 0)
            if (type(channel) is not int or channel not in (0, 1) or
                    not isinstance(text, str) or len(text.encode("utf-8")) > 16384):
                self.send_json({"error": "Invalid serial channel or text"}, 400)
                return
            try:
                with socket.create_connection(("127.0.0.1", 2000 + channel), timeout=2) as s:
                    s.sendall(text.encode('utf-8'))
                self.send_json({"status": "ok"})
            except Exception as e:
                self.send_json({"error": str(e)}, 500)
            return

        elif path == "/api/programmer/reset":
            target_pin = str(payload.get("pin", "nrst0"))
            real_key, pin = pin_manager.resolve_pin(target_pin)
            if not pin or real_key not in PinManager.NRST_HW_BASES:
                self.send_json({"error": f"Unknown reset pin '{target_pin}' (expected nrst0, nrst1, or nrst2)"}, 400)
                return
            pod_lock = pin.get("pod", "pod1")
            try:
                with ResourceLease(pod_lock):
                    pin_manager.pulse(real_key, 50, active_low=True)
                emit_log(f"[TARGET] Target reset triggered ({real_key} on {pod_lock}, nRST 50ms)")
                self.send_json({"status": "ok", "action": "target_reset", "pin": real_key, "pod": pod_lock})
            except ResourceBusy as error:
                self.send_json({"error": str(error)}, 409)
            except Exception as e:
                self.send_json({"error": str(e)}, 500)
            return

        elif path == "/api/programmer/bootloader":
            boot0_pin = payload.get("boot0_pin")
            nrst_pin = str(payload.get("nrst_pin", "nrst0"))
            if not boot0_pin:
                self.send_json({"error": "No fixed BOOT0 pin on ABI 3 (T10 is SWD2 nRST); pass boot0_pin on J4"}, 400)
                return
            try:
                pin_manager.set_value(str(boot0_pin), 1)
                time.sleep(0.05)
                pin_manager.pulse(nrst_pin, 50, active_low=True)
                emit_log(f"[TARGET] Target bootloader pulse ({boot0_pin}=1, {nrst_pin} pulsed)")
                self.send_json({"status": "ok", "action": "enter_bootloader", "boot0_pin": boot0_pin, "nrst_pin": nrst_pin})
            except Exception as e:
                self.send_json({"error": str(e)}, 400)
            return

        elif path == "/api/esp32/reset":
            io0_pin = str(payload.get("io0_pin", "io0"))
            nrst_pin = str(payload.get("nrst_pin", "nrst0"))
            try:
                pin_manager.set_value(io0_pin, 1)
                time.sleep(0.02)
                pin_manager.pulse(nrst_pin, 50, active_low=True)
                emit_log(f"[TARGET] Target reset to user execution mode ({io0_pin}=1, {nrst_pin} pulsed)")
                self.send_json({"status": "ok", "action": "normal_run", "nrst_pin": nrst_pin})
            except Exception as e:
                self.send_json({"error": str(e)}, 400)
            return

        self.send_json({"error": f"Endpoint not found: {self.path}"}, 404)


class ThreadedHTTPServer(ThreadingMixIn, HTTPServer):
    daemon_threads = True

def run_server():
    global d3_manager, pin_manager
    os.makedirs(UPLOAD_DIR, mode=0o700, exist_ok=True)
    d3_manager = D3LedManager()
    pin_manager = PinManager(CONFIG_PATH)
    server_address = (BIND_ADDRESS, PORT)
    httpd = ThreadedHTTPServer(server_address, RestApiHandler)
    logger.info(f"Plink Server active on http://0.0.0.0:{PORT}")
    try:
        httpd.serve_forever()
    except KeyboardInterrupt:
        logger.info("Stopping Plink server.")
    finally:
        httpd.server_close()
        d3_manager.close()

if __name__ == '__main__':
    run_server()
