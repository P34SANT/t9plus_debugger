#[cfg(unix)]
use std::collections::HashSet;

pub fn valid_resource_name(name: &str) -> bool {
    matches!(
        name,
        "pod1" | "pod2" | "pod3" | "usb-pod1" | "usb-pod2" | "usb-pod3" | "uart0" | "uart1" | "d3" | "deploy"
    )
}

#[derive(Debug)]
pub struct ResourceLease {
    #[cfg(unix)]
    fds: Vec<std::os::unix::io::RawFd>,
    #[cfg(not(unix))]
    _names: Vec<String>,
}

impl ResourceLease {
    #[cfg(unix)]
    pub fn acquire(resources: &[&str]) -> Result<Self, String> {
        let mut unique = Vec::new();
        let mut seen = HashSet::new();
        for &r in resources {
            if !valid_resource_name(r) {
                return Err(format!("Unsupported resource lock: {}", r));
            }
            if seen.insert(r) {
                unique.push(r);
            }
        }
        unique.sort_unstable();

        let mut fds = Vec::with_capacity(unique.len());
        for name in unique {
            let path = format!("/run/lock/plink-{}.lock\0", name);
            let fd = unsafe {
                libc::open(
                    path.as_ptr() as *const libc::c_char,
                    libc::O_CREAT | libc::O_RDWR | libc::O_CLOEXEC,
                    0o660,
                )
            };
            if fd < 0 {
                for &old in &fds {
                    unsafe { libc::close(old) };
                }
                return Err(format!("Cannot open lock {}: errno {}", name, std::io::Error::last_os_error()));
            }
            let rc = unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) };
            if rc != 0 {
                unsafe { libc::close(fd) };
                for &old in &fds {
                    unsafe { libc::close(old) };
                }
                return Err(format!("Resource '{}' is busy in another active session", name));
            }
            fds.push(fd);
        }
        Ok(Self { fds })
    }

    #[cfg(not(unix))]
    pub fn acquire(resources: &[&str]) -> Result<Self, String> {
        for &r in resources {
            if !valid_resource_name(r) {
                return Err(format!("Unsupported resource lock: {}", r));
            }
        }
        Ok(Self {
            _names: resources.iter().map(|s| s.to_string()).collect(),
        })
    }

    #[cfg(unix)]
    pub fn acquire_shared(resource: &str) -> Result<Self, String> {
        if !valid_resource_name(resource) {
            return Err(format!("Unsupported resource lock: {}", resource));
        }
        let path = format!("/run/lock/plink-{}.lock\0", resource);
        let fd = unsafe {
            libc::open(
                path.as_ptr() as *const libc::c_char,
                libc::O_CREAT | libc::O_RDWR | libc::O_CLOEXEC,
                0o660,
            )
        };
        if fd < 0 {
            return Err(format!("Cannot open shared lock {}", resource));
        }
        if unsafe { libc::flock(fd, libc::LOCK_SH | libc::LOCK_NB) } != 0 {
            unsafe { libc::close(fd) };
            return Err(format!("Resource '{}' is exclusively leased", resource));
        }
        Ok(Self { fds: vec![fd] })
    }

    #[cfg(not(unix))]
    pub fn acquire_shared(resource: &str) -> Result<Self, String> {
        Self::acquire(&[resource])
    }
}

impl Drop for ResourceLease {
    fn drop(&mut self) {
        #[cfg(unix)]
        for &fd in &self.fds {
            unsafe {
                libc::flock(fd, libc::LOCK_UN);
                libc::close(fd);
            }
        }
    }
}
