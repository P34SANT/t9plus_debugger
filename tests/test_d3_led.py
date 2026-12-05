"""Offline LED patterns and checked GPIO clock writes; no board access."""
from contextlib import nullcontext
import importlib.util
from pathlib import Path
import struct
import sys
import unittest
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "t9_programmer/io_daemon"))
import io_daemon as daemon

spec = importlib.util.spec_from_file_location("plink_gpio_clock",
    ROOT / "scripts/plink_gpio_clock.py")
clock_module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(clock_module)


class D3LedTests(unittest.TestCase):
    def test_d3_tracks_uart_tx_rx_and_idles_off(self):
        activity = [(False, False)]
        values = {daemon.GPIO_D3_RED: 0, daemon.GPIO_D3_GREEN: 0}
        writes = []
        def write(pin, value):
            values[pin] = int(value)
            writes.append((pin, int(value)))
        with patch.object(daemon.SysfsGPIO, "set_direction"), \
                patch.object(daemon.SysfsGPIO, "write", side_effect=write), \
                patch.object(daemon, "ResourceLease", side_effect=lambda *args: nullcontext()):
            led = daemon.D3LedManager(start_thread=False, activity_reader=lambda: activity[0])
            self.assertEqual(led.mode, "idle")
            self.assertEqual((values[daemon.GPIO_D3_RED], values[daemon.GPIO_D3_GREEN]), (0, 0))
            writes_after_init = len(writes)
            led._tick()
            self.assertEqual(len(writes), writes_after_init)

            activity[0] = (True, False)
            led._tick()
            self.assertEqual(led.mode, "tx")
            self.assertEqual((values[daemon.GPIO_D3_RED], values[daemon.GPIO_D3_GREEN]), (1, 0))

            activity[0] = (False, True)
            led._tick()
            self.assertEqual(led.mode, "rx")
            self.assertEqual((values[daemon.GPIO_D3_RED], values[daemon.GPIO_D3_GREEN]), (0, 1))

            activity[0] = (True, True)
            led._tick()
            self.assertEqual(led.mode, "tx_rx")
            self.assertEqual((values[daemon.GPIO_D3_RED], values[daemon.GPIO_D3_GREEN]), (1, 1))

            activity[0] = (False, False)
            led._tick()
            self.assertEqual(led.mode, "idle")
            self.assertEqual((values[daemon.GPIO_D3_RED], values[daemon.GPIO_D3_GREEN]), (0, 0))
            led.close()

    def test_gpio_clock_preserves_all_other_clocks_and_is_idempotent(self):
        registers = bytearray(4096)
        initial = 0x01300440
        struct.pack_into("<I", registers, 0x12C, initial)
        struct.pack_into("<I", registers, 0x170, 0x00100A00)
        compatible, power = Mock(), Mock()
        compatible.read_bytes.return_value = b"xlnx,zynq-gpio-1.0\0"
        with patch.object(clock_module, "GPIO_COMPATIBLE", compatible), \
                patch.object(clock_module, "GPIO_POWER", power), \
                patch.object(clock_module.os, "open", return_value=123), \
                patch.object(clock_module.os, "close"), \
                patch.object(clock_module.mmap, "mmap",
                             side_effect=lambda *args, **kwargs: nullcontext(registers)):
            self.assertEqual(clock_module.ensure_gpio_clock(),
                             (initial, initial | clock_module.GPIO_CLOCK))
            power.write_text.assert_called_with("on")
            self.assertEqual(struct.unpack_from("<I", registers, 0x170)[0], 0x00100A00)
            self.assertEqual(struct.unpack_from("<I", registers, 4)[0], 0x767B)
            self.assertEqual(clock_module.ensure_gpio_clock(),
                             (initial | clock_module.GPIO_CLOCK,) * 2)

    def test_gpio_clock_rejects_another_controller_before_writing(self):
        compatible = Mock()
        compatible.read_bytes.return_value = b"not-a-zynq-gpio\0"
        with patch.object(clock_module, "GPIO_COMPATIBLE", compatible), \
                patch.object(clock_module, "GPIO_POWER") as power, \
                patch.object(clock_module.os, "open") as opened:
            with self.assertRaises(RuntimeError):
                clock_module.ensure_gpio_clock()
            power.write_text.assert_not_called()
            opened.assert_not_called()


if __name__ == "__main__":
    unittest.main()
