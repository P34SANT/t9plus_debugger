use crate::mmio::RegBus;

pub const AXI_UART1_BASE: u32 = 0x42C0_0000;
pub const AXI_UART1_ID: u32 = 0x5541_5204;

pub const UART_REG_RX_POP: usize = 0x00;
pub const UART_REG_TX_PUSH: usize = 0x04;
pub const UART_REG_STATUS: usize = 0x08;
pub const UART_REG_CTRL: usize = 0x0C;
pub const UART_REG_BAUD_DIV: usize = 0x10;
pub const UART_REG_IRQ: usize = 0x14;
pub const UART_REG_ID: usize = 0x18;
pub const UART_REG_COUNTERS: usize = 0x1C;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineCoding {
    pub baud: u32,
    pub stop_bits: u8, // 0=1 stop, 2=2 stop (matches CDC bCharFormat)
    pub parity: u8,    // 0=none, 1=odd, 2=even (matches CDC bParityType)
    pub data_bits: u8, // 7 or 8
}

impl Default for LineCoding {
    fn default() -> Self {
        Self {
            baud: 115_200,
            stop_bits: 0,
            parity: 0,
            data_bits: 8,
        }
    }
}

pub struct AxiUartEngine<B: RegBus> {
    pub bus: B,
    pub coding: LineCoding,
}

impl<B: RegBus> AxiUartEngine<B> {
    pub fn new(bus: B) -> Result<Self, String> {
        let id = bus.read32(UART_REG_ID);
        if id != AXI_UART1_ID {
            return Err(format!(
                "Unexpected PL UART1 ID 0x{:08X} (expected 0x{:08X})",
                id, AXI_UART1_ID
            ));
        }
        // Reset TX+RX FIFOs, clear error stickies, enable UART, RX watermark=8, RX IRQ enabled
        bus.write32(UART_REG_CTRL, (8 << 16) | 0x0E | 0x01);
        bus.write32(UART_REG_BAUD_DIV, baud_to_div(115_200));
        bus.write32(UART_REG_IRQ, (1 << 16) | 0x07);
        Ok(Self {
            bus,
            coding: LineCoding::default(),
        })
    }

    pub fn set_line_coding(&mut self, coding: LineCoding) -> Result<(), String> {
        if !(300..=3_000_000).contains(&coding.baud) {
            return Err(format!("Unsupported UART1 baud rate: {}", coding.baud));
        }
        if !matches!(coding.data_bits, 7 | 8) || coding.parity > 2 || !matches!(coding.stop_bits, 0 | 2)
        {
            return Err("Unsupported UART1 framing".into());
        }
        let div = baud_to_div(coding.baud);
        self.bus.write32(UART_REG_BAUD_DIV, div);
        let par_hw = match coding.parity {
            1 => 1u32,
            2 => 2u32,
            _ => 0u32,
        };
        let two_stop = if coding.stop_bits == 2 { 1u32 << 6 } else { 0 };
        let seven_bits = if coding.data_bits == 7 { 1u32 << 7 } else { 0 };
        let ctrl = (8u32 << 16) | seven_bits | two_stop | (par_hw << 4) | 1u32;
        self.bus.write32(UART_REG_CTRL, ctrl);
        self.coding = coding;
        Ok(())
    }

    pub fn status(&self) -> (u16, u16, bool, bool, bool) {
        let st = self.bus.read32(UART_REG_STATUS);
        let rx_cnt = ((st >> 8) & 0x7FF) as u16;
        let tx_cnt = ((st >> 20) & 0x7FF) as u16;
        let ovr = (st & (1 << 4)) != 0;
        let ferr = (st & (1 << 5)) != 0;
        let perr = (st & (1 << 6)) != 0;
        (rx_cnt, tx_cnt, ovr, ferr, perr)
    }

    pub fn drain_rx(&self, out: &mut Vec<u8>, max_bytes: usize) -> (u32, u32) {
        let (rx_cnt, _, _, _, _) = self.status();
        let to_read = (rx_cnt as usize).min(max_bytes);
        let mut ferr_cnt = 0u32;
        let mut perr_cnt = 0u32;
        out.reserve(to_read);
        for _ in 0..to_read {
            let word = self.bus.read32(UART_REG_RX_POP);
            if (word & (1 << 31)) == 0 {
                break;
            }
            if (word & (1 << 8)) != 0 {
                ferr_cnt += 1;
            }
            if (word & (1 << 9)) != 0 {
                perr_cnt += 1;
            }
            out.push((word & 0xFF) as u8);
        }
        (ferr_cnt, perr_cnt)
    }

    pub fn push_tx(&self, data: &[u8]) -> usize {
        let mut written = 0usize;
        for &b in data {
            let st = self.bus.read32(UART_REG_STATUS);
            if (st & (1 << 1)) != 0 {
                break;
            }
            self.bus.write32(UART_REG_TX_PUSH, b as u32);
            written += 1;
        }
        written
    }

    pub fn hw_counters(&self) -> (u16, u16) {
        let c = self.bus.read32(UART_REG_COUNTERS);
        ((c & 0xFFFF) as u16, (c >> 16) as u16)
    }
}

pub fn baud_to_div(baud: u32) -> u32 {
    let b = baud.clamp(300, 3_000_000);
    ((100_000_000u64 + (b as u64 / 2)) / (b as u64)).max(16) as u32
}

#[cfg(unix)]
pub struct TtyPort {
    pub fd: std::os::unix::io::RawFd,
    pub path: String,
    pub coding: LineCoding,
}

#[cfg(unix)]
impl TtyPort {
    pub fn open_raw(path: &str, baud: u32) -> Result<Self, String> {
        let c_path = format!("{}\0", path);
        let fd = unsafe {
            libc::open(
                c_path.as_ptr() as *const libc::c_char,
                libc::O_RDWR | libc::O_NOCTTY | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(format!("open({}) failed: {}", path, std::io::Error::last_os_error()));
        }
        let mut port = Self {
            fd,
            path: path.to_string(),
            coding: LineCoding {
                baud,
                ..LineCoding::default()
            },
        };
        port.configure(port.coding)?;
        Ok(port)
    }

    pub fn configure(&mut self, coding: LineCoding) -> Result<(), String> {
        let speed = match coding.baud {
            9_600 => libc::B9600,
            19_200 => libc::B19200,
            38_400 => libc::B38400,
            57_600 => libc::B57600,
            115_200 => libc::B115200,
            230_400 => libc::B230400,
            460_800 => libc::B460800,
            921_600 => libc::B921600,
            1_000_000 => libc::B1000000,
            1_500_000 => libc::B1500000,
            2_000_000 => libc::B2000000,
            _ => return Err(format!("Unsupported TTY baud rate: {}", coding.baud)),
        };
        let mut tio: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(self.fd, &mut tio) } != 0 {
            return Err(format!("tcgetattr failed: {}", std::io::Error::last_os_error()));
        }
        unsafe { libc::cfmakeraw(&mut tio) };
        tio.c_cflag &= !(libc::CRTSCTS | libc::CSIZE | libc::PARENB | libc::PARODD | libc::CSTOPB);
        tio.c_cflag |= libc::CLOCAL | libc::CREAD;
        tio.c_cflag |= if coding.data_bits == 7 {
            libc::CS7
        } else {
            libc::CS8
        };
        if coding.stop_bits == 2 {
            tio.c_cflag |= libc::CSTOPB;
        }
        match coding.parity {
            1 => tio.c_cflag |= libc::PARENB | libc::PARODD,
            2 => tio.c_cflag |= libc::PARENB,
            _ => {}
        }
        unsafe {
            libc::cfsetispeed(&mut tio, speed);
            libc::cfsetospeed(&mut tio, speed);
        }
        if unsafe { libc::tcsetattr(self.fd, libc::TCSANOW, &tio) } != 0 {
            return Err(format!("tcsetattr failed: {}", std::io::Error::last_os_error()));
        }
        self.coding = coding;
        Ok(())
    }

    pub fn read_nonblock(&self, buf: &mut [u8]) -> Result<usize, String> {
        let n = unsafe { libc::read(self.fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
        if n >= 0 {
            return Ok(n as usize);
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EAGAIN) || err.raw_os_error() == Some(libc::EWOULDBLOCK)
        {
            Ok(0)
        } else {
            Err(format!("tty read error: {}", err))
        }
    }

    pub fn write_nonblock(&self, buf: &[u8]) -> Result<usize, String> {
        let n = unsafe { libc::write(self.fd, buf.as_ptr() as *const libc::c_void, buf.len()) };
        if n >= 0 {
            return Ok(n as usize);
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EAGAIN) || err.raw_os_error() == Some(libc::EWOULDBLOCK)
        {
            Ok(0)
        } else {
            Err(format!("tty write error: {}", err))
        }
    }

    pub fn icount(&self) -> Option<TtyCounts> {
        #[repr(C)]
        #[derive(Default)]
        struct SerialIcounter {
            cts: libc::c_int,
            dsr: libc::c_int,
            rng: libc::c_int,
            dcd: libc::c_int,
            rx: libc::c_int,
            tx: libc::c_int,
            frame: libc::c_int,
            overrun: libc::c_int,
            parity: libc::c_int,
            brk: libc::c_int,
            buf_overrun: libc::c_int,
            reserved: [libc::c_int; 9],
        }
        const TIOCGICOUNT: libc::c_ulong = 0x545D;
        let mut ic = SerialIcounter::default();
        let rc = unsafe { libc::ioctl(self.fd, TIOCGICOUNT as _, &mut ic) };
        if rc != 0 {
            return None;
        }
        Some(TtyCounts {
            rx: ic.rx as u64,
            tx: ic.tx as u64,
            framing_errors: ic.frame as u64,
            hardware_overruns: ic.overrun as u64,
            parity_errors: ic.parity as u64,
            breaks: ic.brk as u64,
            kernel_buffer_overruns: ic.buf_overrun as u64,
        })
    }
}

#[cfg(unix)]
impl Drop for TtyPort {
    fn drop(&mut self) {
        unsafe { libc::close(self.fd) };
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct TtyCounts {
    pub rx: u64,
    pub tx: u64,
    pub framing_errors: u64,
    pub hardware_overruns: u64,
    pub parity_errors: u64,
    pub breaks: u64,
    pub kernel_buffer_overruns: u64,
}
