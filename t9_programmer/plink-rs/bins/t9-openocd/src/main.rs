#![cfg_attr(not(unix), allow(dead_code))]

use plink_dap::PodConfig;
use plink_hal::swd::{SWD_HW_BASE_POD0, SWD_HW_BASE_POD1, SWD_HW_BASE_POD2};
use std::path::Path;

pub const DEFAULT_CONF_PATH: &str = "/etc/plink/openocd.conf";
pub const DEFAULT_OPENOCD_BIN: &str = "openocd";
pub const DEFAULT_SHIM_PATH: &str = "/opt/plink/current/t9_programmer/bin/libplink_hid_shim.so";
pub const STATS_DIR: &str = "/run/plink";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetMode {
    SysReset,
    Srst,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelConfig {
    pub target: String,
    pub speed_khz: u32,
    pub reset_mode: ResetMode,
    pub idle_shutdown_ms: u64,
    pub rtt_enable: bool,
    pub extra_cmds: Vec<String>,
}

impl Default for ChannelConfig {
    fn default() -> Self {
        Self {
            target: "stm32f4x".into(),
            speed_khz: 12500,
            reset_mode: ResetMode::SysReset,
            idle_shutdown_ms: 1000,
            rtt_enable: true,
            extra_cmds: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenOcdConfig {
    pub channels: [ChannelConfig; 3],
}

impl Default for OpenOcdConfig {
    fn default() -> Self {
        Self {
            channels: [
                ChannelConfig::default(),
                ChannelConfig::default(),
                ChannelConfig::default(),
            ],
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ChannelDef {
    pub index: usize,
    pub lock_name: &'static str,
    pub pod: PodConfig,
    pub gdb_port: u16,
    pub telnet_port: u16,
    pub tcl_port: u16,
    pub rtt_port: u16,
}

impl ChannelDef {
    pub const fn internal_gdb(&self) -> u16 {
        10000 + self.gdb_port
    }
    pub const fn internal_telnet(&self) -> u16 {
        10000 + self.telnet_port
    }
    pub const fn internal_tcl(&self) -> u16 {
        10000 + self.tcl_port
    }
    pub const fn internal_rtt(&self) -> u16 {
        10000 + self.rtt_port
    }
}

pub const CHANNELS: [ChannelDef; 3] = [
    ChannelDef {
        index: 0,
        lock_name: "pod1",
        pod: PodConfig {
            index: 0,
            hw_base: SWD_HW_BASE_POD0,
            product: "Plink SWD1 CMSIS-DAP",
            serial: "PLINK-SWD1-0001",
        },
        gdb_port: 3331,
        telnet_port: 4441,
        tcl_port: 6661,
        rtt_port: 9091,
    },
    ChannelDef {
        index: 1,
        lock_name: "pod2",
        pod: PodConfig {
            index: 1,
            hw_base: SWD_HW_BASE_POD1,
            product: "Plink SWD2 CMSIS-DAP",
            serial: "PLINK-SWD2-0001",
        },
        gdb_port: 3332,
        telnet_port: 4442,
        tcl_port: 6662,
        rtt_port: 9092,
    },
    ChannelDef {
        index: 2,
        lock_name: "pod3",
        pod: PodConfig {
            index: 2,
            hw_base: SWD_HW_BASE_POD2,
            product: "Plink SWD3 CMSIS-DAP",
            serial: "PLINK-SWD3-0001",
        },
        gdb_port: 3333,
        telnet_port: 4443,
        tcl_port: 6663,
        rtt_port: 9093,
    },
];

pub fn parse_config_str(raw: &str) -> OpenOcdConfig {
    let mut cfg = OpenOcdConfig::default();
    let mut global_overrides: Vec<(String, String)> = Vec::new();
    let mut per_ch: [Vec<(String, String)>; 3] = [Vec::new(), Vec::new(), Vec::new()];

    for line in raw.lines() {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((k_raw, v_raw)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k_raw.trim().to_ascii_lowercase();
        let val = v_raw
            .trim()
            .trim_matches('"')
            .trim_matches('\'')
            .trim()
            .to_string();
        if val.is_empty() {
            continue;
        }
        if let Some(rest) = key.strip_prefix("ch1_") {
            per_ch[0].push((rest.to_string(), val));
        } else if let Some(rest) = key.strip_prefix("ch2_") {
            per_ch[1].push((rest.to_string(), val));
        } else if let Some(rest) = key.strip_prefix("ch3_") {
            per_ch[2].push((rest.to_string(), val));
        } else {
            global_overrides.push((key, val));
        }
    }

    for i in 0..3 {
        for (k, v) in &global_overrides {
            apply_kv(&mut cfg.channels[i], k, v);
        }
        for (k, v) in &per_ch[i] {
            apply_kv(&mut cfg.channels[i], k, v);
        }
    }
    cfg
}

fn apply_kv(ch: &mut ChannelConfig, key: &str, val: &str) {
    match key {
        "target" => ch.target = val.to_string(),
        "speed_khz" => {
            if let Ok(khz) = val.parse::<u32>() {
                ch.speed_khz = khz.clamp(1, 25000);
            }
        }
        "reset_mode" => match val.to_ascii_lowercase().as_str() {
            "srst" | "hw" | "hardware" => ch.reset_mode = ResetMode::Srst,
            "sysreset" | "sysresetreq" | "none" => ch.reset_mode = ResetMode::SysReset,
            _ => {}
        },
        "idle_shutdown_ms" => {
            if let Ok(ms) = val.parse::<u64>() {
                ch.idle_shutdown_ms = ms.clamp(100, 300_000);
            }
        }
        "rtt_enable" => {
            ch.rtt_enable = matches!(
                val.to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            );
        }
        "extra_cmd" => ch.extra_cmds.push(val.to_string()),
        _ => {}
    }
}

pub fn load_config() -> OpenOcdConfig {
    let path = std::env::var("PLINK_OPENOCD_CONF").unwrap_or_else(|_| DEFAULT_CONF_PATH.into());
    match std::fs::read_to_string(Path::new(&path)) {
        Ok(raw) => parse_config_str(&raw),
        Err(_) => OpenOcdConfig::default(),
    }
}

pub fn resolve_target_cfg(target: &str) -> String {
    let t = target.trim();
    if t.ends_with(".cfg") || t.contains('/') || t.contains('\\') {
        t.to_string()
    } else {
        format!("target/{}.cfg", t)
    }
}

pub fn build_openocd_args(def: &ChannelDef, cfg: &ChannelConfig) -> Vec<String> {
    let mut args = vec![
        "-c".into(),
        "adapter driver cmsis-dap".into(),
        "-c".into(),
        "cmsis_dap_backend hid".into(),
        "-c".into(),
        "cmsis_dap_vid_pid 0x0d28 0x0204".into(),
        "-c".into(),
        format!("cmsis_dap_serial {}", def.pod.serial),
        "-c".into(),
        "transport select swd".into(),
        "-c".into(),
        format!("adapter speed {}", cfg.speed_khz),
        "-f".into(),
        resolve_target_cfg(&cfg.target),
    ];

    match cfg.reset_mode {
        ResetMode::SysReset => {
            args.push("-c".into());
            args.push("reset_config none".into());
            args.push("-c".into());
            args.push("catch {cortex_m reset_config sysresetreq}".into());
        }
        ResetMode::Srst => {
            args.push("-c".into());
            args.push("reset_config srst_only srst_open_drain connect_deassert_srst".into());
        }
    }

    args.push("-c".into());
    args.push(format!(
        "catch {{if {{[info exists _TARGETNAME]}} {{ $_TARGETNAME configure -event reset-start {{}}; $_TARGETNAME configure -event reset-init {{adapter speed {}}} }}}}",
        cfg.speed_khz
    ));
    args.push("-c".into());
    args.push(format!("adapter speed {}", cfg.speed_khz));

    for cmd in &cfg.extra_cmds {
        args.push("-c".into());
        args.push(cmd.clone());
    }

    args.push("-c".into());
    args.push("bindto 127.0.0.1".into());
    args.push("-c".into());
    args.push(format!("gdb_port {}", def.internal_gdb()));
    args.push("-c".into());
    args.push(format!("telnet_port {}", def.internal_telnet()));
    args.push("-c".into());
    args.push(format!("tcl_port {}", def.internal_tcl()));
    args.push("-c".into());
    args.push("init".into());

    if cfg.rtt_enable {
        args.push("-c".into());
        args.push(format!("rtt server start {} 0", def.internal_rtt()));
    }
    args
}

#[cfg(unix)]
mod runtime {
    use super::*;
    use plink_dap::{DapProcessor, DAP_PACKET_SIZE};
    use plink_hal::json::Json;
    use plink_hal::lock::ResourceLease;
    use plink_hal::mmio::{is_fpga_operating, MmioRegion};
    use plink_hal::swd::AxiSwdEngine;
    use std::collections::BTreeMap;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
    use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};

    const TCP_QUICKACK_OPT: libc::c_int = 12;

    static RUNNING: AtomicBool = AtomicBool::new(true);

    extern "C" fn handle_sig(_: libc::c_int) {
        RUNNING.store(false, Ordering::SeqCst);
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum PortKind {
        Gdb,
        Telnet,
        Tcl,
        Rtt,
    }

    impl PortKind {
        fn internal_port(self, def: &ChannelDef) -> u16 {
            match self {
                PortKind::Gdb => def.internal_gdb(),
                PortKind::Telnet => def.internal_telnet(),
                PortKind::Tcl => def.internal_tcl(),
                PortKind::Rtt => def.internal_rtt(),
            }
        }
    }

    #[derive(Clone)]
    struct ChannelTelemetry {
        state: String,
        target: String,
        speed_khz: u32,
        clients: usize,
        gdb_port: u16,
        telnet_port: u16,
        tcl_port: u16,
        rtt_port: u16,
        last_error: String,
    }

    impl ChannelTelemetry {
        fn idle(def: &ChannelDef, cfg: &ChannelConfig) -> Self {
            Self {
                state: "idle".into(),
                target: cfg.target.clone(),
                speed_khz: cfg.speed_khz,
                clients: 0,
                gdb_port: def.gdb_port,
                telnet_port: def.telnet_port,
                tcl_port: def.tcl_port,
                rtt_port: def.rtt_port,
                last_error: String::new(),
            }
        }
    }

    fn set_tcp_quickack(fd: libc::c_int) {
        let one: libc::c_int = 1;
        unsafe {
            libc::setsockopt(
                fd,
                libc::IPPROTO_TCP,
                TCP_QUICKACK_OPT,
                &one as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
    }

    fn resolve_shim_path() -> String {
        if let Ok(p) = std::env::var("PLINK_HID_SHIM") {
            if !p.is_empty() && Path::new(&p).exists() {
                return p;
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let candidate = dir.join("libplink_hid_shim.so");
                if candidate.exists() {
                    return candidate.to_string_lossy().into_owned();
                }
            }
        }
        DEFAULT_SHIM_PATH.into()
    }

    fn resolve_openocd_bin() -> String {
        std::env::var("PLINK_OPENOCD_BIN").unwrap_or_else(|_| DEFAULT_OPENOCD_BIN.into())
    }

    fn write_openocd_stats(status: &[Mutex<ChannelTelemetry>; 3]) {
        let _ = std::fs::create_dir_all(STATS_DIR);
        let mut root = BTreeMap::new();
        root.insert("service".into(), Json::Str("t9-openocd".into()));
        root.insert("abi".into(), Json::Int(4));
        let mut ch_map = BTreeMap::new();
        for (idx, m) in status.iter().enumerate() {
            let guard = m.lock().unwrap().clone();
            let mut item = BTreeMap::new();
            item.insert("state".into(), Json::Str(guard.state));
            item.insert("target".into(), Json::Str(guard.target));
            item.insert("speed_khz".into(), Json::Int(guard.speed_khz as i64));
            item.insert("clients".into(), Json::Int(guard.clients as i64));
            item.insert("gdb_port".into(), Json::Int(guard.gdb_port as i64));
            item.insert("telnet_port".into(), Json::Int(guard.telnet_port as i64));
            item.insert("tcl_port".into(), Json::Int(guard.tcl_port as i64));
            item.insert("rtt_port".into(), Json::Int(guard.rtt_port as i64));
            if !guard.last_error.is_empty() {
                item.insert("last_error".into(), Json::Str(guard.last_error));
            }
            ch_map.insert(format!("swd{}", idx + 1), Json::Obj(item));
        }
        root.insert("channels".into(), Json::Obj(ch_map));
        let target = Path::new(STATS_DIR).join("openocd.json");
        let tmp = Path::new(STATS_DIR).join("openocd.json.tmp");
        if std::fs::write(&tmp, Json::Obj(root).to_json_string()).is_ok() {
            let _ = std::fs::rename(&tmp, &target);
        }
    }

    struct ActiveSession {
        child: Child,
        worker: Option<JoinHandle<()>>,
        log_threads: Vec<JoinHandle<()>>,
        last_error: Arc<Mutex<String>>,
        idle_since: Option<Instant>,
    }

    impl ActiveSession {
        fn stop(mut self, pod_idx: usize) {
            unsafe {
                libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM);
            }
            let deadline = Instant::now() + Duration::from_millis(700);
            loop {
                match self.child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
                    _ => {
                        let _ = self.child.kill();
                        let _ = self.child.wait();
                        break;
                    }
                }
            }
            if let Some(h) = self.worker.take() {
                let _ = h.join();
            }
            for h in self.log_threads.drain(..) {
                let _ = h.join();
            }
            eprintln!("t9-openocd: [SWD{}] session stopped and pod lock released", pod_idx + 1);
        }
    }

    struct ActiveClientGuard(Arc<AtomicUsize>);
    impl Drop for ActiveClientGuard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn run_dap_worker(
        parent_fd: OwnedFd,
        lease: ResourceLease,
        mut dap: DapProcessor<MmioRegion>,
        pod_num: usize,
    ) {
        let _lease = lease;
        let _ = dap.write_stats(Path::new(STATS_DIR), true);
        let mut buf = vec![0u8; DAP_PACKET_SIZE + 256];
        let mut last_stats = Instant::now();

        loop {
            let mut pfd = libc::pollfd {
                fd: parent_fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let prc = unsafe { libc::poll(&mut pfd, 1, 500) };
            if prc < 0 {
                if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                break;
            }
            if prc > 0 {
                if (pfd.revents & libc::POLLIN) != 0 {
                    let n = unsafe {
                        libc::recv(
                            parent_fd.as_raw_fd(),
                            buf.as_mut_ptr() as *mut libc::c_void,
                            buf.len(),
                            0,
                        )
                    };
                    if n <= 0 {
                        if n < 0
                            && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR)
                        {
                            continue;
                        }
                        break;
                    }
                    let reply = dap.process_packet(&buf[..n as usize]);
                    let sent = unsafe {
                        libc::send(
                            parent_fd.as_raw_fd(),
                            reply.as_ptr() as *const libc::c_void,
                            reply.len(),
                            libc::MSG_NOSIGNAL,
                        )
                    };
                    if sent < 0 {
                        break;
                    }
                } else if (pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
                    break;
                }
            }
            if last_stats.elapsed() >= Duration::from_millis(500) {
                let _ = dap.write_stats(Path::new(STATS_DIR), true);
                last_stats = Instant::now();
            }
        }

        dap.close_session();
        let _ = dap.write_stats(Path::new(STATS_DIR), false);
        drop(parent_fd);
        drop(_lease);
        let _ = pod_num;
    }

    fn spawn_pipe_logger(
        pipe_read: impl Read + Send + 'static,
        pod_num: usize,
        last_error: Arc<Mutex<String>>,
    ) -> JoinHandle<()> {
        thread::spawn(move || {
            let reader = BufReader::new(pipe_read);
            for line in reader.lines().map_while(Result::ok) {
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    if trimmed.starts_with("Error:") || trimmed.contains("unable to") {
                        *last_error.lock().unwrap() = trimmed.to_string();
                    }
                    eprintln!("[SWD{} openocd] {}", pod_num, trimmed);
                }
            }
        })
    }

    fn start_openocd_session(
        def: &ChannelDef,
        cfg: &ChannelConfig,
        shim_path: &str,
        openocd_bin: &str,
    ) -> Result<ActiveSession, String> {
        if !is_fpga_operating() {
            return Err("FPGA ABI 4 is not operating".into());
        }
        let lease = ResourceLease::acquire(&[def.lock_name])
            .map_err(|_| format!("SWD{} is busy (locked by USB/IP CMSIS-DAP or t9-io)", def.index + 1))?;
        let mmio = MmioRegion::open_prefer_uio(def.pod.hw_base, 0x10000)?;
        let engine = AxiSwdEngine::new(mmio)?;
        let dap = DapProcessor::new(def.pod, engine);

        let mut fds = [-1 as libc::c_int; 2];
        let rc = unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
                0,
                fds.as_mut_ptr(),
            )
        };
        if rc != 0 {
            return Err(format!("socketpair failed: {}", std::io::Error::last_os_error()));
        }
        let parent_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let child_raw_fd = fds[1];

        let worker = {
            let pod_num = def.index + 1;
            thread::spawn(move || run_dap_worker(parent_fd, lease, dap, pod_num))
        };

        let args = build_openocd_args(def, cfg);
        let mut cmd = Command::new(openocd_bin);
        cmd.args(&args)
            .env("LD_PRELOAD", shim_path)
            .env("PLINK_OCD_FD", "3")
            .env("PLINK_OCD_VID", "0x0D28")
            .env("PLINK_OCD_PID", "0x0204")
            .env("PLINK_OCD_SERIAL", def.pod.serial)
            .env("PLINK_OCD_PRODUCT", def.pod.product)
            .env("PLINK_OCD_PATH", format!("/dev/plink-dap{}", def.index))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        unsafe {
            cmd.pre_exec(move || {
                if child_raw_fd != 3 && libc::dup2(child_raw_fd, 3) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::fcntl(3, libc::F_SETFD, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }

        let spawn_res = cmd.spawn();
        unsafe {
            libc::close(child_raw_fd);
        }
        let mut child = match spawn_res {
            Ok(c) => c,
            Err(e) => {
                let _ = worker.join();
                return Err(format!("failed to spawn {}: {}", openocd_bin, e));
            }
        };

        let last_error = Arc::new(Mutex::new(String::new()));
        let mut log_threads = Vec::new();
        if let Some(out) = child.stdout.take() {
            log_threads.push(spawn_pipe_logger(out, def.index + 1, Arc::clone(&last_error)));
        }
        if let Some(err) = child.stderr.take() {
            log_threads.push(spawn_pipe_logger(err, def.index + 1, Arc::clone(&last_error)));
        }

        eprintln!(
            "t9-openocd: [SWD{}] spawned openocd pid={} target={} speed={}kHz",
            def.index + 1,
            child.id(),
            cfg.target,
            cfg.speed_khz
        );

        Ok(ActiveSession {
            child,
            worker: Some(worker),
            log_threads,
            last_error,
            idle_since: None,
        })
    }

    fn connect_internal_when_ready(
        session: &mut ActiveSession,
        port: u16,
        timeout: Duration,
    ) -> Result<TcpStream, String> {
        let deadline = Instant::now() + timeout;
        let addr = (Ipv4Addr::LOCALHOST, port);
        while Instant::now() < deadline && RUNNING.load(Ordering::SeqCst) {
            if let Ok(Some(status)) = session.child.try_wait() {
                let msg = session.last_error.lock().unwrap().clone();
                return Err(if msg.is_empty() {
                    format!("openocd exited ({})", status)
                } else {
                    msg
                });
            }
            if let Ok(stream) = TcpStream::connect_timeout(&addr.into(), Duration::from_millis(80)) {
                return Ok(stream);
            }
            thread::sleep(Duration::from_millis(15));
        }
        Err("timed out waiting for internal OpenOCD port".into())
    }

    fn write_all_nb(fd_stream: &mut TcpStream, mut data: &[u8]) -> std::io::Result<()> {
        while !data.is_empty() {
            match fd_stream.write(data) {
                Ok(0) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::WriteZero,
                        "write zero",
                    ))
                }
                Ok(n) => data = &data[n..],
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    let mut pfd = libc::pollfd {
                        fd: fd_stream.as_raw_fd(),
                        events: libc::POLLOUT,
                        revents: 0,
                    };
                    let rc = unsafe { libc::poll(&mut pfd, 1, 2000) };
                    if rc <= 0 {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "write timeout",
                        ));
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn splice_client(mut ext: TcpStream, mut int: TcpStream, active: Arc<AtomicUsize>) {
        let _guard = ActiveClientGuard(active);
        let _ = ext.set_nodelay(true);
        let _ = int.set_nodelay(true);
        set_tcp_quickack(ext.as_raw_fd());
        set_tcp_quickack(int.as_raw_fd());
        let _ = ext.set_nonblocking(true);
        let _ = int.set_nonblocking(true);

        let mut buf = [0u8; 8192];
        while RUNNING.load(Ordering::SeqCst) {
            let mut pfds = [
                libc::pollfd {
                    fd: ext.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: int.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, 250) };
            if rc < 0 {
                if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                break;
            }
            if rc == 0 {
                continue;
            }

            if (pfds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
                let mut eof_or_err = false;
                loop {
                    match ext.read(&mut buf) {
                        Ok(0) => {
                            eof_or_err = true;
                            break;
                        }
                        Ok(n) => {
                            if write_all_nb(&mut int, &buf[..n]).is_err() {
                                eof_or_err = true;
                                break;
                            }
                            set_tcp_quickack(ext.as_raw_fd());
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => {
                            eof_or_err = true;
                            break;
                        }
                    }
                }
                if eof_or_err {
                    break;
                }
            }

            if (pfds[1].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
                let mut eof_or_err = false;
                loop {
                    match int.read(&mut buf) {
                        Ok(0) => {
                            eof_or_err = true;
                            break;
                        }
                        Ok(n) => {
                            if write_all_nb(&mut ext, &buf[..n]).is_err() {
                                eof_or_err = true;
                                break;
                            }
                            set_tcp_quickack(int.as_raw_fd());
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => {
                            eof_or_err = true;
                            break;
                        }
                    }
                }
                if eof_or_err {
                    break;
                }
            }
        }
        let _ = ext.shutdown(Shutdown::Both);
        let _ = int.shutdown(Shutdown::Both);
    }

    fn bind_listener(port: u16) -> Result<TcpListener, String> {
        let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port))
            .map_err(|e| format!("bind 0.0.0.0:{} failed: {}", port, e))?;
        let _ = listener.set_nonblocking(true);
        Ok(listener)
    }

    fn run_channel_supervisor(
        def: ChannelDef,
        telemetry: Arc<[Mutex<ChannelTelemetry>; 3]>,
        shim_path: String,
        openocd_bin: String,
    ) {
        let listeners = match (
            bind_listener(def.gdb_port),
            bind_listener(def.telnet_port),
            bind_listener(def.tcl_port),
            bind_listener(def.rtt_port),
        ) {
            (Ok(g), Ok(t), Ok(c), Ok(r)) => [
                (PortKind::Gdb, g),
                (PortKind::Telnet, t),
                (PortKind::Tcl, c),
                (PortKind::Rtt, r),
            ],
            (Err(e), _, _, _) | (_, Err(e), _, _) | (_, _, Err(e), _) | (_, _, _, Err(e)) => {
                eprintln!("t9-openocd: [SWD{}] {}", def.index + 1, e);
                return;
            }
        };

        let active_clients = Arc::new(AtomicUsize::new(0));
        let mut session: Option<ActiveSession> = None;
        let mut last_telemetry = Instant::now();

        while RUNNING.load(Ordering::SeqCst) {
            // Reap early child exit (e.g. Telnet `shutdown` command)
            if let Some(ref mut s) = session {
                if let Ok(Some(status)) = s.child.try_wait() {
                    let msg = s.last_error.lock().unwrap().clone();
                    let finished = session.take().unwrap();
                    finished.stop(def.index);
                    let mut t = telemetry[def.index].lock().unwrap();
                    t.state = "idle".into();
                    t.clients = 0;
                    t.last_error = if msg.is_empty() && !status.success() {
                        format!("openocd exited ({})", status)
                    } else {
                        msg
                    };
                    drop(t);
                    write_openocd_stats(&telemetry);
                }
            }

            let timeout_ms = if session.is_some() { 100 } else { 500 };
            let mut pfds = [
                libc::pollfd {
                    fd: listeners[0].1.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: listeners[1].1.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: listeners[2].1.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: listeners[3].1.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 4, timeout_ms) };
            if rc > 0 {
                for (i, (kind, listener)) in listeners.iter().enumerate() {
                    if (pfds[i].revents & libc::POLLIN) == 0 {
                        continue;
                    }
                    while let Ok((mut client_stream, peer)) = listener.accept() {
                        let _ = client_stream.set_nodelay(true);
                        set_tcp_quickack(client_stream.as_raw_fd());
                        let ch_cfg = load_config().channels[def.index].clone();

                        if session.is_none() {
                            match start_openocd_session(&def, &ch_cfg, &shim_path, &openocd_bin) {
                                Ok(s) => {
                                    session = Some(s);
                                    let mut t = telemetry[def.index].lock().unwrap();
                                    t.state = "active".into();
                                    t.target = ch_cfg.target.clone();
                                    t.speed_khz = ch_cfg.speed_khz;
                                    t.last_error.clear();
                                    drop(t);
                                    write_openocd_stats(&telemetry);
                                }
                                Err(err) => {
                                    eprintln!(
                                        "t9-openocd: [SWD{}] rejected {}: {}",
                                        def.index + 1,
                                        peer,
                                        err
                                    );
                                    if *kind == PortKind::Telnet {
                                        let _ = client_stream.write_all(
                                            format!("Plink OpenOCD SWD{}: {}\r\n", def.index + 1, err)
                                                .as_bytes(),
                                        );
                                    }
                                    let mut t = telemetry[def.index].lock().unwrap();
                                    t.last_error = err;
                                    drop(t);
                                    write_openocd_stats(&telemetry);
                                    continue;
                                }
                            }
                        }

                        let int_port = kind.internal_port(&def);
                        let active_sess = session.as_mut().unwrap();
                        match connect_internal_when_ready(
                            active_sess,
                            int_port,
                            Duration::from_secs(5),
                        ) {
                            Ok(int_stream) => {
                                active_sess.idle_since = None;
                                let count = active_clients.fetch_add(1, Ordering::SeqCst) + 1;
                                telemetry[def.index].lock().unwrap().clients = count;
                                write_openocd_stats(&telemetry);
                                let clients_ref = Arc::clone(&active_clients);
                                thread::spawn(move || {
                                    splice_client(client_stream, int_stream, clients_ref);
                                });
                            }
                            Err(err) => {
                                eprintln!(
                                    "t9-openocd: [SWD{}] startup failed for {}: {}",
                                    def.index + 1,
                                    peer,
                                    err
                                );
                                if *kind == PortKind::Telnet {
                                    let _ = client_stream.write_all(
                                        format!("Plink OpenOCD SWD{}: {}\r\n", def.index + 1, err)
                                            .as_bytes(),
                                    );
                                }
                                if active_clients.load(Ordering::SeqCst) == 0 {
                                    if let Some(dead) = session.take() {
                                        dead.stop(def.index);
                                    }
                                    let mut t = telemetry[def.index].lock().unwrap();
                                    t.state = "idle".into();
                                    t.clients = 0;
                                    t.last_error = err;
                                    drop(t);
                                    write_openocd_stats(&telemetry);
                                }
                            }
                        }
                    }
                }
            }

            if let Some(ref mut s) = session {
                let n_clients = active_clients.load(Ordering::SeqCst);
                telemetry[def.index].lock().unwrap().clients = n_clients;
                if n_clients == 0 {
                    let idle_ms = load_config().channels[def.index].idle_shutdown_ms;
                    let since = s.idle_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= Duration::from_millis(idle_ms) {
                        let s = session.take().unwrap();
                        s.stop(def.index);
                        let mut t = telemetry[def.index].lock().unwrap();
                        t.state = "idle".into();
                        t.clients = 0;
                        drop(t);
                        write_openocd_stats(&telemetry);
                    }
                } else {
                    s.idle_since = None;
                }
            }

            if last_telemetry.elapsed() >= Duration::from_millis(1500) {
                if let Some(ref s) = session {
                    if let Ok(err) = s.last_error.try_lock() {
                        if !err.is_empty() {
                            telemetry[def.index].lock().unwrap().last_error = err.clone();
                        }
                    }
                }
                write_openocd_stats(&telemetry);
                last_telemetry = Instant::now();
            }
        }

        if let Some(s) = session.take() {
            s.stop(def.index);
        }
    }

    pub fn run() -> i32 {
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_IGN);
            libc::signal(libc::SIGTERM, handle_sig as *const () as usize);
            libc::signal(libc::SIGINT, handle_sig as *const () as usize);
        }

        let start = Instant::now();
        while !is_fpga_operating() {
            if !RUNNING.load(Ordering::SeqCst) || start.elapsed() >= Duration::from_secs(5) {
                eprintln!("t9-openocd: FPGA ABI 4 is not operating; refusing to start.");
                return 1;
            }
            thread::sleep(Duration::from_millis(100));
        }

        let shim_path = resolve_shim_path();
        if !Path::new(&shim_path).exists() {
            eprintln!("t9-openocd: missing HID shim at {}", shim_path);
            return 1;
        }
        let openocd_bin = resolve_openocd_bin();
        let initial_cfg = load_config();
        let telemetry = Arc::new([
            Mutex::new(ChannelTelemetry::idle(&CHANNELS[0], &initial_cfg.channels[0])),
            Mutex::new(ChannelTelemetry::idle(&CHANNELS[1], &initial_cfg.channels[1])),
            Mutex::new(ChannelTelemetry::idle(&CHANNELS[2], &initial_cfg.channels[2])),
        ]);
        write_openocd_stats(&telemetry);

        println!(
            "t9-openocd (ABI 4 HID-Shim): SWD1=3331/4441/6661/9091 SWD2=3332/4442/6662/9092 SWD3=3333/4443/6663/9093 (idle-zero-lock)"
        );

        let mut handles = Vec::new();
        for def in CHANNELS {
            let t = Arc::clone(&telemetry);
            let s = shim_path.clone();
            let b = openocd_bin.clone();
            handles.push(thread::spawn(move || {
                run_channel_supervisor(def, t, s, b);
            }));
        }

        for h in handles {
            let _ = h.join();
        }
        0
    }
}

#[cfg(not(unix))]
mod runtime {
    pub fn run() -> i32 {
        eprintln!("t9-openocd is only supported on Linux ARMv7");
        1
    }
}

fn main() {
    std::process::exit(runtime::run());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_openocd_conf_with_per_channel_overrides() {
        let raw = r#"
# Global defaults
target = stm32f1x
speed_khz = 12500
reset_mode = srst
idle_shutdown_ms = 2500
rtt_enable = true

# Per-channel overrides
ch1_target = stm32f4x
ch1_speed_khz = 25000
ch1_reset_mode = sysreset
ch2_target = target/custom_f4.cfg
ch2_extra_cmd = gdb_breakpoint_override hard
"#;
        let cfg = parse_config_str(raw);
        assert_eq!(cfg.channels[0].target, "stm32f4x");
        assert_eq!(cfg.channels[0].speed_khz, 25000);
        assert_eq!(cfg.channels[0].reset_mode, ResetMode::SysReset);
        assert_eq!(cfg.channels[0].idle_shutdown_ms, 2500);
        assert_eq!(cfg.channels[1].target, "target/custom_f4.cfg");
        assert_eq!(cfg.channels[1].speed_khz, 12500);
        assert_eq!(cfg.channels[1].reset_mode, ResetMode::Srst);
        assert_eq!(
            cfg.channels[1].extra_cmds,
            vec!["gdb_breakpoint_override hard".to_string()]
        );
        assert_eq!(cfg.channels[2].target, "stm32f1x");
    }

    #[test]
    fn builds_openocd_args_with_isolated_loopback_and_rtt() {
        let mut ch = ChannelConfig::default();
        ch.target = "stm32f4x".into();
        ch.speed_khz = 25000;
        let args = build_openocd_args(&CHANNELS[1], &ch);
        assert!(args.windows(2).any(|w| w == ["-f", "target/stm32f4x.cfg"]));
        assert!(args.contains(&"cmsis_dap_serial PLINK-SWD2-0001".to_string()));
        assert!(args.contains(&"gdb_port 13332".to_string()));
        assert!(args.contains(&"telnet_port 14442".to_string()));
        assert!(args.contains(&"tcl_port 16662".to_string()));
        assert!(args.contains(&"rtt server start 19092 0".to_string()));
    }
}
