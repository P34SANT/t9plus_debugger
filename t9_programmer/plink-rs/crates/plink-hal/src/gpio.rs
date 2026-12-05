use crate::lock::ResourceLease;
use crate::mmio::RegBus;
use std::path::Path;

pub const AXI_GPIO_STATUS_BASE: u32 = 0x4120_0000;
pub const GPIO_D3_RED: u32 = 549;   // MIO 37
pub const GPIO_D3_GREEN: u32 = 550; // MIO 38

pub const XGPIO_DATA_OFFSET: usize = 0x0000;
pub const XGPIO_GIER_OFFSET: usize = 0x011C;
pub const XGPIO_IPISR_OFFSET: usize = 0x0120;
pub const XGPIO_IPIER_OFFSET: usize = 0x0128;

pub struct SysfsGpio;

impl SysfsGpio {
    pub fn export(gpio_num: u32) {
        let dir = format!("/sys/class/gpio/gpio{}", gpio_num);
        if !Path::new(&dir).exists() {
            let _ = std::fs::write("/sys/class/gpio/export", gpio_num.to_string());
        }
    }

    pub fn set_direction(gpio_num: u32, direction: &str) -> Result<(), String> {
        Self::export(gpio_num);
        let path = format!("/sys/class/gpio/gpio{}/direction", gpio_num);
        std::fs::write(&path, direction)
            .map_err(|e| format!("Set direction '{}' on GPIO {}: {}", direction, gpio_num, e))
    }

    pub fn write(gpio_num: u32, value: u8) -> Result<(), String> {
        Self::export(gpio_num);
        let path = format!("/sys/class/gpio/gpio{}/value", gpio_num);
        std::fs::write(&path, if value != 0 { "1" } else { "0" })
            .map_err(|e| format!("Write {} to GPIO {}: {}", value, gpio_num, e))
    }

    pub fn read(gpio_num: u32) -> Option<u8> {
        let path = format!("/sys/class/gpio/gpio{}/value", gpio_num);
        if !Path::new(&path).exists() {
            Self::export(gpio_num);
        }
        std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| s.trim().parse::<u8>().ok())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum D3Mode {
    Idle,
    Tx,
    Rx,
    TxRx,
}

impl D3Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            D3Mode::Idle => "idle",
            D3Mode::Tx => "tx",
            D3Mode::Rx => "rx",
            D3Mode::TxRx => "tx_rx",
        }
    }

    pub fn from_bits(tx: bool, rx: bool) -> Self {
        match (tx, rx) {
            (true, true) => D3Mode::TxRx,
            (true, false) => D3Mode::Tx,
            (false, true) => D3Mode::Rx,
            (false, false) => D3Mode::Idle,
        }
    }
}

pub fn apply_d3_raw(red: bool, green: bool) {
    if let Ok(_lease) = ResourceLease::acquire(&["d3"]) {
        let _ = SysfsGpio::write(GPIO_D3_RED, 0);
        let _ = SysfsGpio::write(GPIO_D3_GREEN, 0);
        if red {
            let _ = SysfsGpio::write(GPIO_D3_RED, 1);
        }
        if green {
            let _ = SysfsGpio::write(GPIO_D3_GREEN, 1);
        }
    }
}

pub fn enable_gpio_irq<B: RegBus>(bus: &B) {
    bus.write32(XGPIO_IPISR_OFFSET, 0x01);
    bus.write32(XGPIO_IPIER_OFFSET, 0x01);
    bus.write32(XGPIO_GIER_OFFSET, 0x8000_0000);
    if bus.has_irq() {
        bus.drain_and_unmask_irq();
    }
}

pub fn ack_gpio_irq<B: RegBus>(bus: &B) {
    let isr = bus.read32(XGPIO_IPISR_OFFSET);
    if (isr & 0x01) != 0 {
        bus.write32(XGPIO_IPISR_OFFSET, 0x01);
    }
    if bus.has_irq() {
        bus.unmask_irq();
    }
}
