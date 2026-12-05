#[cfg(unix)]
use std::path::Path;
#[cfg(unix)]
use std::sync::atomic::{fence, Ordering};

pub const FPGA_READY_PATH: &str = "/run/plink/fpga-ready";
pub const REQUIRED_ABI_STR: &str = "plink-abi-4\n";
pub const REQUIRED_ABI_NUM: u32 = 4;

pub trait RegBus: Send {
    fn read32(&self, offset: usize) -> u32;
    fn write32(&self, offset: usize, val: u32);
    fn has_irq(&self) -> bool {
        false
    }
    fn unmask_irq(&self) {}
    fn drain_and_unmask_irq(&self) {}
    /// Waits up to `timeout_ms` for a hardware IRQ. Returns `Ok(true)` if an IRQ
    /// fired (and re-enables/unmasks or leaves ready for ACK depending on caller),
    /// `Ok(false)` on timeout.
    fn wait_irq(&self, timeout_ms: i32) -> Result<bool, String> {
        let _ = timeout_ms;
        Ok(false)
    }
}

pub fn is_fpga_operating() -> bool {
    let Ok(ready) = std::fs::read_to_string(FPGA_READY_PATH) else {
        return false;
    };
    if ready != REQUIRED_ABI_STR {
        return false;
    }
    let Ok(state) = std::fs::read_to_string("/sys/class/fpga_manager/fpga0/state") else {
        return false;
    };
    state.trim().starts_with("operating")
}

pub fn find_uio_by_addr(phys_base: u32) -> Option<String> {
    let target_hex = format!("{:08x}", phys_base);
    let entries = std::fs::read_dir("/sys/class/uio").ok()?;
    for entry in entries.flatten() {
        let uio_name = entry.file_name().to_string_lossy().into_owned();
        if !uio_name.starts_with("uio") {
            continue;
        }
        let addr_path = entry.path().join("maps/map0/addr");
        if let Ok(addr_str) = std::fs::read_to_string(&addr_path) {
            if addr_str.trim().to_ascii_lowercase().ends_with(&target_hex) {
                return Some(format!("/dev/{}", uio_name));
            }
        }
        if let Ok(dev_link) = std::fs::read_link(entry.path().join("device")) {
            if dev_link.to_string_lossy().to_ascii_lowercase().contains(&target_hex) {
                return Some(format!("/dev/{}", uio_name));
            }
        }
    }
    None
}

#[cfg(unix)]
fn uio_has_registered_irq(uio_name: &str) -> bool {
    if uio_name.is_empty() {
        return false;
    }
    let name_path = format!("/sys/class/uio/{}/name", uio_name);
    let Ok(dev_name) = std::fs::read_to_string(name_path) else {
        return false;
    };
    let trimmed = dev_name.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Ok(irqs) = std::fs::read_to_string("/proc/interrupts") else {
        return false;
    };
    irqs.lines()
        .any(|line| line.split_whitespace().last() == Some(trimmed))
}

#[cfg(unix)]
pub struct MmioRegion {
    ptr: *mut u32,
    size: usize,
    uio_fd: Option<std::os::unix::io::RawFd>,
    irq_active: bool,
}

#[cfg(unix)]
unsafe impl Send for MmioRegion {}

#[cfg(unix)]
impl MmioRegion {
    pub fn open_prefer_uio(phys_base: u32, size: usize) -> Result<Self, String> {
        if let Some(uio_dev) = find_uio_by_addr(phys_base) {
            if let Ok(region) = Self::open_uio(&uio_dev, size) {
                return Ok(region);
            }
        }
        Self::open_devmem(phys_base, size)
    }

    pub fn open_uio(dev_path: &str, size: usize) -> Result<Self, String> {
        let c_path = format!("{}\0", dev_path);
        let fd = unsafe {
            libc::open(
                c_path.as_ptr() as *const libc::c_char,
                libc::O_RDWR | libc::O_SYNC | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(format!("open({}) failed: {}", dev_path, std::io::Error::last_os_error()));
        }
        let map = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if map == libc::MAP_FAILED {
            unsafe { libc::close(fd) };
            return Err(format!("mmap({}) failed: {}", dev_path, std::io::Error::last_os_error()));
        }
        let uio_name = Path::new(dev_path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let irq_active = uio_has_registered_irq(uio_name);
        Ok(Self {
            ptr: map as *mut u32,
            size,
            uio_fd: Some(fd),
            irq_active,
        })
    }

    pub fn open_devmem(phys_base: u32, size: usize) -> Result<Self, String> {
        let c_path = b"/dev/mem\0";
        let fd = unsafe {
            libc::open(
                c_path.as_ptr() as *const libc::c_char,
                libc::O_RDWR | libc::O_SYNC | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(format!("open(/dev/mem) failed: {}", std::io::Error::last_os_error()));
        }
        let map = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                phys_base as libc::off_t,
            )
        };
        unsafe { libc::close(fd) };
        if map == libc::MAP_FAILED {
            return Err(format!(
                "mmap(/dev/mem @ 0x{:08X}) failed: {}",
                phys_base,
                std::io::Error::last_os_error()
            ));
        }
        Ok(Self {
            ptr: map as *mut u32,
            size,
            uio_fd: None,
            irq_active: false,
        })
    }

    pub fn raw_uio_fd(&self) -> Option<std::os::unix::io::RawFd> {
        if self.irq_active {
            self.uio_fd
        } else {
            None
        }
    }

    pub fn read32_volatile(&self, offset: usize) -> u32 {
        debug_assert!(offset + 4 <= self.size && (offset & 3) == 0);
        unsafe { std::ptr::read_volatile(self.ptr.add(offset / 4)) }
    }

    pub fn write32_volatile(&self, offset: usize, val: u32) {
        debug_assert!(offset + 4 <= self.size && (offset & 3) == 0);
        fence(Ordering::SeqCst);
        unsafe { std::ptr::write_volatile(self.ptr.add(offset / 4), val) };
    }
}

#[cfg(unix)]
impl Drop for MmioRegion {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.ptr as *mut libc::c_void, self.size);
            if let Some(fd) = self.uio_fd {
                libc::close(fd);
            }
        }
    }
}

#[cfg(unix)]
impl RegBus for MmioRegion {
    fn read32(&self, offset: usize) -> u32 {
        self.read32_volatile(offset)
    }

    fn write32(&self, offset: usize, val: u32) {
        self.write32_volatile(offset, val);
    }

    fn has_irq(&self) -> bool {
        self.irq_active && self.uio_fd.is_some()
    }

    fn unmask_irq(&self) {
        if let Some(fd) = self.uio_fd {
            let one: u32 = 1;
            unsafe {
                let _ = libc::write(fd, &one as *const u32 as *const libc::c_void, 4);
            }
        }
    }

    fn drain_and_unmask_irq(&self) {
        if let Some(fd) = self.uio_fd {
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            if unsafe { libc::poll(&mut pfd, 1, 0) } > 0 {
                let mut count: u32 = 0;
                unsafe {
                    let _ = libc::read(fd, &mut count as *mut u32 as *mut libc::c_void, 4);
                }
            }
            self.unmask_irq();
        }
    }

    fn wait_irq(&self, timeout_ms: i32) -> Result<bool, String> {
        let Some(fd) = self.uio_fd else {
            return Ok(false);
        };
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = loop {
            let r = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
            if r < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break r;
        };
        if rc < 0 {
            return Err(format!("UIO poll error: {}", std::io::Error::last_os_error()));
        }
        if rc == 0 {
            return Ok(false);
        }
        let mut count: u32 = 0;
        let n = unsafe { libc::read(fd, &mut count as *mut u32 as *mut libc::c_void, 4) };
        if n < 0 {
            return Err(format!("UIO read error: {}", std::io::Error::last_os_error()));
        }
        Ok(true)
    }
}

#[cfg(not(unix))]
pub struct MmioRegion;

#[cfg(not(unix))]
impl MmioRegion {
    pub fn open_prefer_uio(_phys_base: u32, _size: usize) -> Result<Self, String> {
        Err("MMIO unavailable on non-Linux hosts".into())
    }
    pub fn open_devmem(_phys_base: u32, _size: usize) -> Result<Self, String> {
        Err("MMIO unavailable on non-Linux hosts".into())
    }
}

#[cfg(not(unix))]
impl RegBus for MmioRegion {
    fn read32(&self, _offset: usize) -> u32 {
        0
    }
    fn write32(&self, _offset: usize, _val: u32) {}
}
