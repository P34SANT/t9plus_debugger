use crate::mmio::RegBus;
use std::time::{Duration, Instant};

pub const SWD_HW_BASE_POD0: u32 = 0x43C0_0000;
pub const SWD_HW_BASE_POD1: u32 = 0x43C1_0000;
pub const SWD_HW_BASE_POD2: u32 = 0x43C2_0000;
pub const SWD_CORE_ABI4_ID: u32 = 0x5357_4404;

pub const SWD_REG_CTRL: usize = 0x00;
pub const SWD_REG_CLK_DIV: usize = 0x04;
pub const SWD_REG_WDATA: usize = 0x08;
pub const SWD_REG_RDATA: usize = 0x0C;
pub const SWD_REG_STATUS: usize = 0x10;
pub const SWD_REG_RAW_LEN: usize = 0x14;
pub const SWD_REG_ID: usize = 0x18;
pub const SWD_REG_COMPLETED: usize = 0x1C;
pub const SWD_REG_PIN_CTRL: usize = 0x20;
pub const SWD_REG_DIAG: usize = 0x24;
pub const SWD_REG_DIAG2: usize = 0x28;
pub const SWD_REG_BATCH_WDATA: usize = 0x2C;
pub const SWD_REG_BATCH_PUSH: usize = 0x30;
pub const SWD_REG_BATCH_CTRL: usize = 0x34;
pub const SWD_REG_BATCH_STAT: usize = 0x38;
pub const SWD_REG_BATCH_RX: usize = 0x3C;
pub const SWD_REG_FIFO_COUNTS: usize = 0x40;
pub const SWD_REG_SEQ_CTRL: usize = 0x44;
pub const SWD_REG_WDOG_CTRL: usize = 0x48;

pub const SWD_TRANSFER_OK: u8 = 0x01;
pub const SWD_TRANSFER_WAIT: u8 = 0x02;
pub const SWD_TRANSFER_FAULT: u8 = 0x04;
pub const SWD_TRANSFER_ERROR: u8 = 0x08;

#[derive(Debug, Clone, Copy)]
pub struct BatchItem {
    pub req: u8,
    pub wdata: u32,
    pub push_rx: bool,
    pub raw_mode: bool,
    pub raw_len: u8,
}

#[derive(Debug, Clone, Copy)]
pub struct BatchResult {
    pub err: bool,
    pub err_ack: u8,
    pub err_parity: bool,
    pub exec_count: u8,
    pub waits_total: u16,
}

pub struct AxiSwdEngine<B: RegBus> {
    pub bus: B,
    pub clock_hz: u32,
}

impl<B: RegBus> AxiSwdEngine<B> {
    pub fn new(bus: B) -> Result<Self, String> {
        let id = bus.read32(SWD_REG_ID);
        if id != SWD_CORE_ABI4_ID {
            return Err(format!(
                "Unexpected SWD engine ID 0x{:08X} (expected 0x{:08X})",
                id, SWD_CORE_ABI4_ID
            ));
        }
        // Reset FSM released, 1 MHz default clock, nRST Hi-Z
        bus.write32(SWD_REG_CLK_DIV, 49);
        bus.write32(SWD_REG_CTRL, (1 << 17) | (1 << 15) | (8 << 8));
        bus.write32(SWD_REG_PIN_CTRL, 0x0C);
        bus.write32(SWD_REG_BATCH_CTRL, 1 << 17); // clear FIFOs
        bus.write32(SWD_REG_WDOG_CTRL, 1 << 17); // clear tripped flag, disable until session sets
        Ok(Self {
            bus,
            clock_hz: 1_000_000,
        })
    }

    pub fn set_clock(&mut self, requested_hz: u32) -> u32 {
        let freq = requested_hz.clamp(1_000, 25_000_000) as u64;
        let div = (((100_000_000u64 + 2 * freq - 1) / (2 * freq)).saturating_sub(1))
            .clamp(1, 65535) as u32;
        self.bus.write32(SWD_REG_CLK_DIV, div);
        self.clock_hz = 100_000_000u32 / (2 * (div + 1));
        self.clock_hz
    }

    pub fn recommended_idle(&self, user_idle: u8) -> u8 {
        let hz = self.clock_hz.max(1_000_000) as u64;
        let min_idle = ((1250u64 * hz + 999_999_999) / 1_000_000_000).clamp(8, 31) as u8;
        user_idle.max(min_idle).min(31)
    }

    pub fn enable_watchdog(&self, timeout_ms: u16) {
        if timeout_ms == 0 {
            self.bus.write32(SWD_REG_WDOG_CTRL, 1 << 17);
        } else {
            self.bus
                .write32(SWD_REG_WDOG_CTRL, (1 << 17) | (1 << 16) | (timeout_ms as u32));
        }
    }

    pub fn kick_watchdog(&self) {
        // Any AXI write to WDOG_CTRL or CTRL resets the hardware elapsed timer.
        let cur = self.bus.read32(SWD_REG_WDOG_CTRL);
        if (cur & (1 << 16)) != 0 {
            self.bus.write32(SWD_REG_WDOG_CTRL, cur & !(1 << 17));
        }
    }

    pub fn release_pins(&self) {
        self.bus.write32(SWD_REG_PIN_CTRL, 0x0C);
        self.bus.write32(SWD_REG_CTRL, (1 << 17) | (1 << 15) | (8 << 8));
        self.enable_watchdog(0);
    }

    pub fn set_nrst(&self, high: bool) {
        let mut reg = self.bus.read32(SWD_REG_PIN_CTRL);
        if high {
            reg &= !1;
        } else {
            reg |= 1;
        }
        self.bus.write32(SWD_REG_PIN_CTRL, reg);
    }

    pub fn trigger_nrst_pulse(&self, ms: u16) {
        let clamped = ms.clamp(1, 10_000) as u32;
        self.bus.write32(SWD_REG_SEQ_CTRL, (1 << 16) | clamped);
    }

    pub fn set_prog_hint(&self, active: bool) {
        let mut reg = self.bus.read32(SWD_REG_PIN_CTRL);
        if active {
            reg |= 1 << 5;
        } else {
            reg &= !(1 << 5);
        }
        self.bus.write32(SWD_REG_PIN_CTRL, reg);
    }

    pub fn set_pin_override(&self, enable: bool, swclk: bool, swdio_o: bool, swdio_t: bool) {
        let mut reg = self.bus.read32(SWD_REG_PIN_CTRL) & !(0xF << 1);
        if enable {
            reg |= 1 << 1;
            if swclk {
                reg |= 1 << 2;
            }
            if swdio_o {
                reg |= 1 << 3;
            }
            if swdio_t {
                reg |= 1 << 4;
            }
        }
        self.bus.write32(SWD_REG_PIN_CTRL, reg);
    }

    pub fn exit_override_to_hw(&self) {
        let mut ctrl = self.bus.read32(SWD_REG_CTRL);
        ctrl |= 1 << 15;
        ctrl &= !(1 << 17);
        self.bus.write32(SWD_REG_CTRL, ctrl);
        let pin = self.bus.read32(SWD_REG_PIN_CTRL) & !(1 << 1);
        self.bus.write32(SWD_REG_PIN_CTRL, pin);
    }

    pub fn read_pins(&self) -> (bool, bool, bool) {
        let st = self.bus.read32(SWD_REG_STATUS);
        let nrst = ((st >> 5) & 1) != 0;
        let swclk = ((st >> 6) & 1) != 0;
        let swdio = ((st >> 7) & 1) != 0;
        (swclk, swdio, nrst)
    }

    pub fn diag_snapshot(&self) -> (u16, u16, u16, u16) {
        let d1 = self.bus.read32(SWD_REG_DIAG);
        let d2 = self.bus.read32(SWD_REG_DIAG2);
        (
            (d1 & 0xFFFF) as u16,
            (d1 >> 16) as u16,
            (d2 & 0xFFFF) as u16,
            (d2 >> 16) as u16,
        )
    }

    fn wait_single_done(&self, prev_completed: u32) -> Result<u32, ()> {
        let deadline = Instant::now() + Duration::from_millis(250);
        let mut spins = 0u32;
        loop {
            let st = self.bus.read32(SWD_REG_STATUS);
            if (st & 1) == 0 && self.bus.read32(SWD_REG_COMPLETED) != prev_completed {
                return Ok(st);
            }
            spins = spins.wrapping_add(1);
            if (spins & 63) == 0 && Instant::now() >= deadline {
                return Err(());
            }
        }
    }

    pub fn transfer(
        &self,
        request: u8,
        data: &mut u32,
        idle: u8,
        turnaround: u8,
        data_phase: bool,
    ) -> u8 {
        if idle > 31 || !(1..=4).contains(&turnaround) {
            return SWD_TRANSFER_ERROR;
        }
        let is_read = (request & 2) != 0;
        let prev = self.bus.read32(SWD_REG_COMPLETED);
        if !is_read {
            self.bus.write32(SWD_REG_WDATA, *data);
        }
        let req_u32 = request as u32;
        let ctrl = (1u32 << 15)
            | ((idle as u32) << 8)
            | (((req_u32 >> 2) & 3) << 3)
            | ((req_u32 & 2) << 1)
            | ((req_u32 & 1) << 1)
            | (((turnaround as u32) - 1) << 18)
            | (if data_phase { 1u32 << 20 } else { 0 })
            | 1u32;
        self.bus.write32(SWD_REG_CTRL, ctrl);
        let Ok(st) = self.wait_single_done(prev) else {
            return SWD_TRANSFER_ERROR;
        };
        let ack = ((st >> 1) & 7) as u8;
        if !matches!(ack, 1 | 2 | 4) {
            return SWD_TRANSFER_ERROR;
        }
        if ack == 1 && is_read {
            if (st & 16) != 0 {
                return SWD_TRANSFER_ERROR;
            }
            *data = self.bus.read32(SWD_REG_RDATA);
        }
        ack
    }

    pub fn raw(&self, data: &mut u32, bits: u8, input: bool) -> Result<(), ()> {
        if !(1..=32).contains(&bits) {
            return Err(());
        }
        let prev = self.bus.read32(SWD_REG_COMPLETED);
        self.bus.write32(SWD_REG_WDATA, *data);
        self.bus.write32(SWD_REG_RAW_LEN, bits as u32);
        let ctrl = (1u32 << 15) | (1u32 << 14) | (if input { 1u32 << 16 } else { 0 }) | 1u32;
        self.bus.write32(SWD_REG_CTRL, ctrl);
        self.wait_single_done(prev)?;
        if input {
            *data = self.bus.read32(SWD_REG_RDATA);
        }
        Ok(())
    }

    /// Execute up to 256 SWD items natively in the FPGA BRAM FIFO using hardware
    /// WAIT retries, adaptive idle backoff, and UIO interrupt notification.
    pub fn run_batch(
        &self,
        items: &[BatchItem],
        idle: u8,
        wait_limit: u8,
        turnaround: u8,
        data_phase: bool,
        rx_out: &mut Vec<u32>,
    ) -> Result<BatchResult, String> {
        if items.is_empty() {
            return Ok(BatchResult {
                err: false,
                err_ack: 1,
                err_parity: false,
                exec_count: 0,
                waits_total: 0,
            });
        }
        if items.len() > 255 {
            return Err("Batch exceeds 255 hardware TX FIFO limit".into());
        }
        // Configure turnaround/data_phase + clear FIFOs
        let base_ctrl = (1u32 << 15)
            | ((idle.min(31) as u32) << 8)
            | ((((turnaround.clamp(1, 4) as u32) - 1) & 3) << 18)
            | (if data_phase { 1u32 << 20 } else { 0 });
        self.bus.write32(SWD_REG_CTRL, base_ctrl);
        self.bus.write32(SWD_REG_BATCH_CTRL, 1u32 << 17);

        let mut last_wdata = 0u32;
        self.bus.write32(SWD_REG_BATCH_WDATA, 0);
        for item in items {
            if item.wdata != last_wdata {
                self.bus.write32(SWD_REG_BATCH_WDATA, item.wdata);
                last_wdata = item.wdata;
            }
            let desc = ((item.raw_len.clamp(1, 32) as u32) << 6)
                | (if item.raw_mode { 1u32 << 5 } else { 0 })
                | (if item.push_rx { 1u32 << 4 } else { 0 })
                | ((item.req & 0x0F) as u32);
            self.bus.write32(SWD_REG_BATCH_PUSH, desc);
        }

        let cfg = (wait_limit as u32)
            | ((idle.min(31) as u32) << 8)
            | (1u32 << 13) // auto_idle_backoff
            | (1u32 << 14) // abort_on_err
            | (if self.bus.has_irq() { 1u32 << 15 } else { 0 });
        if self.bus.has_irq() {
            self.bus.drain_and_unmask_irq();
        }
        self.bus.write32(SWD_REG_BATCH_CTRL, cfg | (1u32 << 16));

        let stat = if self.bus.has_irq() {
            let mut waited = 0i32;
            loop {
                let s = self.bus.read32(SWD_REG_BATCH_STAT);
                if (s & 1) == 0 && (s & 2) != 0 {
                    break s;
                }
                if self.bus.wait_irq(100)? {
                    let s2 = self.bus.read32(SWD_REG_BATCH_STAT);
                    if (s2 & 1) == 0 {
                        break s2;
                    }
                }
                waited += 100;
                if waited >= 1000 {
                    return Err("SWD batch UIO interrupt timeout".into());
                }
            }
        } else {
            let deadline = Instant::now() + Duration::from_millis(500);
            loop {
                let s = self.bus.read32(SWD_REG_BATCH_STAT);
                if (s & 1) == 0 && (s & 2) != 0 {
                    break s;
                }
                if Instant::now() >= deadline {
                    return Err("SWD batch polling timeout".into());
                }
            }
        };

        // Acknowledge IRQ
        self.bus.write32(SWD_REG_BATCH_STAT, 1 << 1);

        let rx_cnt = ((self.bus.read32(SWD_REG_FIFO_COUNTS) >> 16) & 0x1FF) as usize;
        rx_out.reserve(rx_cnt);
        for _ in 0..rx_cnt {
            rx_out.push(self.bus.read32(SWD_REG_BATCH_RX));
        }

        Ok(BatchResult {
            err: (stat & (1 << 2)) != 0,
            err_ack: ((stat >> 3) & 7) as u8,
            err_parity: (stat & (1 << 6)) != 0,
            exec_count: ((stat >> 8) & 0xFF) as u8,
            waits_total: ((stat >> 16) & 0xFFFF) as u16,
        })
    }
}
