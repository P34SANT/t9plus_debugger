#[cfg(unix)]
mod runtime {
    use plink_hal::json::Json;
    use plink_hal::mmio::{is_fpga_operating, MmioRegion, RegBus};
    use plink_hal::uart::{AxiUartEngine, LineCoding, TtyPort, AXI_UART1_BASE};
    use std::collections::{BTreeMap, VecDeque};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::os::unix::io::{AsRawFd, RawFd};
    use std::os::unix::net::UnixListener;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    const STATS_DIR: &str = "/run/plink";
    const STATS_PATH: &str = "/run/plink/uart.json";
    const CTRL_SOCK_PATH: &str = "/run/plink/uart-ctrl.sock";

    static RUNNING: AtomicBool = AtomicBool::new(true);

    extern "C" fn handle_sig(_: libc::c_int) {
        RUNNING.store(false, Ordering::SeqCst);
    }

    #[derive(Clone, Default)]
    struct ChannelStats {
        backend: String,
        device: String,
        port: u16,
        baud: u32,
        clients: usize,
        rx_bytes: u64,
        tx_bytes: u64,
        errors: u64,
        kernel_rx: u64,
        kernel_tx: u64,
        framing_errors: u64,
        hardware_overruns: u64,
        parity_errors: u64,
        breaks: u64,
        kernel_buffer_overruns: u64,
    }

    impl ChannelStats {
        fn to_json(&self) -> Json {
            let mut m = BTreeMap::new();
            m.insert("backend".into(), Json::Str(self.backend.clone()));
            m.insert("device".into(), Json::Str(self.device.clone()));
            m.insert("port".into(), Json::Int(self.port as i64));
            m.insert("baud".into(), Json::Int(self.baud as i64));
            m.insert("clients".into(), Json::Int(self.clients as i64));
            m.insert("rx_bytes".into(), Json::Int(self.rx_bytes as i64));
            m.insert("tx_bytes".into(), Json::Int(self.tx_bytes as i64));
            m.insert("errors".into(), Json::Int(self.errors as i64));
            m.insert("kernel_rx".into(), Json::Int(self.kernel_rx as i64));
            m.insert("kernel_tx".into(), Json::Int(self.kernel_tx as i64));
            m.insert("framing_errors".into(), Json::Int(self.framing_errors as i64));
            m.insert("hardware_overruns".into(), Json::Int(self.hardware_overruns as i64));
            m.insert("parity_errors".into(), Json::Int(self.parity_errors as i64));
            m.insert("breaks".into(), Json::Int(self.breaks as i64));
            m.insert(
                "kernel_buffer_overruns".into(),
                Json::Int(self.kernel_buffer_overruns as i64),
            );
            m.insert("counter_state".into(), Json::Str("measured".into()));
            Json::Obj(m)
        }
    }

    struct ChannelControl {
        paused: bool,
        pending_coding: Option<LineCoding>,
        wake_write_fd: RawFd,
    }

    struct SharedState {
        stats: [Mutex<ChannelStats>; 2],
        ctrl: [Mutex<ChannelControl>; 2],
    }

    fn make_wake_pipe() -> (RawFd, RawFd) {
        let mut fds = [0 as libc::c_int; 2];
        unsafe {
            libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC);
        }
        (fds[0], fds[1])
    }

    fn wake_channel(fd: RawFd) {
        let b = [1u8; 1];
        unsafe {
            let _ = libc::write(fd, b.as_ptr() as *const libc::c_void, 1);
        }
    }

    fn drain_wake_pipe(fd: RawFd) {
        let mut buf = [0u8; 32];
        while unsafe { libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) } > 0 {}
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
                eprintln!("t9-uart-bridge: FPGA ABI 4 is not operating; refusing to start.");
                return 1;
            }
            thread::sleep(Duration::from_millis(100));
        }

        let _ = std::fs::create_dir_all(STATS_DIR);
        let _ = std::fs::remove_file(CTRL_SOCK_PATH);

        let (r0, w0) = make_wake_pipe();
        let (r1, w1) = make_wake_pipe();

        let shared = Arc::new(SharedState {
            stats: [
                Mutex::new(ChannelStats {
                    backend: "kernel_tty".into(),
                    device: "/dev/ttyPS1".into(),
                    port: 2000,
                    baud: 115200,
                    ..Default::default()
                }),
                Mutex::new(ChannelStats {
                    backend: "fpga_uart_irq".into(),
                    device: format!("0x{:08X}", AXI_UART1_BASE),
                    port: 2001,
                    baud: 115200,
                    ..Default::default()
                }),
            ],
            ctrl: [
                Mutex::new(ChannelControl {
                    paused: false,
                    pending_coding: None,
                    wake_write_fd: w0,
                }),
                Mutex::new(ChannelControl {
                    paused: false,
                    pending_coding: None,
                    wake_write_fd: w1,
                }),
            ],
        });

        let sh0 = Arc::clone(&shared);
        let t0 = thread::spawn(move || run_uart0_tty(sh0, r0));
        let sh1 = Arc::clone(&shared);
        let t1 = thread::spawn(move || run_uart1_axi(sh1, r1));
        let sh_ctrl = Arc::clone(&shared);
        let t_ctrl = thread::spawn(move || run_control_socket(sh_ctrl));

        println!("t9-uart-bridge (ABI 4 Rust): serving 127.0.0.1:2000 (/dev/ttyPS1) & 127.0.0.1:2001 (0x42C00000 UIO IRQ)");

        while RUNNING.load(Ordering::SeqCst) {
            write_stats_file(&shared);
            thread::sleep(Duration::from_millis(400));
        }

        wake_channel(w0);
        wake_channel(w1);
        let _ = t0.join();
        let _ = t1.join();
        let _ = t_ctrl.join();
        write_stats_file(&shared);
        let _ = std::fs::remove_file(CTRL_SOCK_PATH);
        0
    }

    fn write_stats_file(shared: &SharedState) {
        let mut root = BTreeMap::new();
        if let Ok(s0) = shared.stats[0].lock() {
            root.insert("uart0".into(), s0.to_json());
        }
        if let Ok(s1) = shared.stats[1].lock() {
            root.insert("uart1".into(), s1.to_json());
        }
        let body = Json::Obj(root).to_json_string();
        let tmp = Path::new("/run/plink/uart.json.tmp");
        if std::fs::write(tmp, body).is_ok() {
            let _ = std::fs::rename(tmp, STATS_PATH);
        }
    }

    fn run_control_socket(shared: Arc<SharedState>) {
        let Ok(listener) = UnixListener::bind(CTRL_SOCK_PATH) else {
            eprintln!("t9-uart-bridge: could not bind {}", CTRL_SOCK_PATH);
            return;
        };
        let _ = listener.set_nonblocking(true);
        // Ensure non-root services / group members can talk if needed
        let c_sock = format!("{}\0", CTRL_SOCK_PATH);
        unsafe {
            libc::chmod(c_sock.as_ptr() as *const libc::c_char, 0o660);
        }

        while RUNNING.load(Ordering::SeqCst) {
            let mut pfd = libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let rc = unsafe { libc::poll(&mut pfd, 1, 300) };
            if rc <= 0 {
                continue;
            }
            if let Ok((stream, _)) = listener.accept() {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 0 {
                    if let Ok(Json::Obj(obj)) = Json::parse(line.trim()) {
                        let ch = obj.get("ch").and_then(|v| v.as_i64()).unwrap_or(-1);
                        if ch == 0 || ch == 1 {
                            let idx = ch as usize;
                            let mut wake = None;
                            if let Ok(mut ctrl) = shared.ctrl[idx].lock() {
                                if let Some(cmd) = obj.get("cmd").and_then(|v| v.as_str()) {
                                    if cmd == "pause" {
                                        ctrl.paused = true;
                                        wake = Some(ctrl.wake_write_fd);
                                    } else if cmd == "resume" {
                                        ctrl.paused = false;
                                        wake = Some(ctrl.wake_write_fd);
                                    }
                                }
                                if let Some(baud) = obj.get("baud").and_then(|v| v.as_i64()) {
                                    let stop = obj.get("stop").and_then(|v| v.as_i64()).unwrap_or(0) as u8;
                                    let parity = obj.get("parity").and_then(|v| v.as_i64()).unwrap_or(0) as u8;
                                    let bits = obj.get("bits").and_then(|v| v.as_i64()).unwrap_or(8) as u8;
                                    ctrl.pending_coding = Some(LineCoding {
                                        baud: baud.clamp(300, 3_000_000) as u32,
                                        stop_bits: stop,
                                        parity,
                                        data_bits: bits,
                                    });
                                    wake = Some(ctrl.wake_write_fd);
                                }
                            }
                            if let Some(fd) = wake {
                                wake_channel(fd);
                            }
                        }
                    }
                    line.clear();
                }
            }
        }
    }

    fn accept_new_clients(listener: &TcpListener, clients: &mut Vec<TcpStream>) {
        while let Ok((c, _)) = listener.accept() {
            let _ = c.set_nonblocking(true);
            let _ = c.set_nodelay(true);
            clients.push(c);
        }
    }

    fn broadcast_clients(clients: &mut Vec<TcpStream>, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let mut idx = 0usize;
        while idx < clients.len() {
            let mut written = 0usize;
            let mut drop_client = false;
            while written < data.len() {
                match clients[idx].write(&data[written..]) {
                    Ok(0) => {
                        drop_client = true;
                        break;
                    }
                    Ok(n) => written += n,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        drop_client = true;
                        break;
                    }
                }
            }
            if drop_client {
                clients.swap_remove(idx);
            } else {
                idx += 1;
            }
        }
    }

    fn read_clients(clients: &mut Vec<TcpStream>, out_buf: &mut Vec<u8>) {
        let mut tmp = [0u8; 2048];
        let mut idx = 0usize;
        while idx < clients.len() {
            let mut drop_client = false;
            loop {
                match clients[idx].read(&mut tmp) {
                    Ok(0) => {
                        drop_client = true;
                        break;
                    }
                    Ok(n) => out_buf.extend_from_slice(&tmp[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        drop_client = true;
                        break;
                    }
                }
            }
            if drop_client {
                clients.swap_remove(idx);
            } else {
                idx += 1;
            }
        }
    }

    fn run_uart0_tty(shared: Arc<SharedState>, wake_fd: RawFd) {
        let listener = match TcpListener::bind("127.0.0.1:2000") {
            Ok(l) => l,
            Err(e) => {
                eprintln!("t9-uart-bridge: bind 127.0.0.1:2000 failed: {}", e);
                return;
            }
        };
        let _ = listener.set_nonblocking(true);

        let mut tty: Option<TtyPort> = TtyPort::open_raw("/dev/ttyPS1", 115200).ok();
        let mut coding = LineCoding::default();
        let mut clients: Vec<TcpStream> = Vec::new();
        let mut tx_pending: Vec<u8> = Vec::with_capacity(4096);
        let mut rx_buf = [0u8; 4096];

        while RUNNING.load(Ordering::SeqCst) {
            let (paused, new_coding) = {
                let mut c = shared.ctrl[0].lock().unwrap();
                (c.paused, c.pending_coding.take())
            };
            if paused {
                tty = None;
            } else if tty.is_none() {
                if let Ok(mut opened) = TtyPort::open_raw("/dev/ttyPS1", coding.baud) {
                    let _ = opened.configure(coding);
                    tty = Some(opened);
                }
            }
            if let Some(nc) = new_coding {
                if let Some(ref mut port) = tty {
                    if port.configure(nc).is_ok() {
                        coding = nc;
                    }
                } else {
                    coding = nc;
                }
            }

            let mut pfds = Vec::with_capacity(clients.len() + 3);
            pfds.push(libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
            pfds.push(libc::pollfd {
                fd: wake_fd,
                events: libc::POLLIN,
                revents: 0,
            });
            if let Some(ref port) = tty {
                pfds.push(libc::pollfd {
                    fd: port.fd,
                    events: libc::POLLIN | if !tx_pending.is_empty() { libc::POLLOUT } else { 0 },
                    revents: 0,
                });
            }
            for c in &clients {
                pfds.push(libc::pollfd {
                    fd: c.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
            }

            let rc = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, 500) };
            if rc < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            drain_wake_pipe(wake_fd);
            accept_new_clients(&listener, &mut clients);

            let mut client_tx = Vec::new();
            read_clients(&mut clients, &mut client_tx);
            if !client_tx.is_empty() && !paused {
                tx_pending.extend_from_slice(&client_tx);
            }

            if let Some(ref port) = tty {
                if !tx_pending.is_empty() {
                    if let Ok(n) = port.write_nonblock(&tx_pending) {
                        if n > 0 {
                            tx_pending.drain(..n);
                            if let Ok(mut s) = shared.stats[0].lock() {
                                s.tx_bytes += n as u64;
                            }
                        }
                    }
                }
                loop {
                    match port.read_nonblock(&mut rx_buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            broadcast_clients(&mut clients, &rx_buf[..n]);
                            if let Ok(mut s) = shared.stats[0].lock() {
                                s.rx_bytes += n as u64;
                            }
                        }
                        Err(_) => {
                            if let Ok(mut s) = shared.stats[0].lock() {
                                s.errors += 1;
                            }
                            break;
                        }
                    }
                }
                if let Some(ic) = port.icount() {
                    if let Ok(mut s) = shared.stats[0].lock() {
                        s.baud = coding.baud;
                        s.clients = clients.len();
                        s.kernel_rx = ic.rx;
                        s.kernel_tx = ic.tx;
                        s.framing_errors = ic.framing_errors;
                        s.hardware_overruns = ic.hardware_overruns;
                        s.parity_errors = ic.parity_errors;
                        s.breaks = ic.breaks;
                        s.kernel_buffer_overruns = ic.kernel_buffer_overruns;
                    }
                }
            } else if let Ok(mut s) = shared.stats[0].lock() {
                s.baud = coding.baud;
                s.clients = clients.len();
            }
        }
    }

    fn run_uart1_axi(shared: Arc<SharedState>, wake_fd: RawFd) {
        let listener = match TcpListener::bind("127.0.0.1:2001") {
            Ok(l) => l,
            Err(e) => {
                eprintln!("t9-uart-bridge: bind 127.0.0.1:2001 failed: {}", e);
                return;
            }
        };
        let _ = listener.set_nonblocking(true);

        let mmio = match MmioRegion::open_prefer_uio(AXI_UART1_BASE, 0x10000) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("t9-uart-bridge: open UART1 MMIO failed: {}", e);
                return;
            }
        };
        let mut engine = match AxiUartEngine::new(mmio) {
            Ok(e) => e,
            Err(e) => {
                eprintln!("t9-uart-bridge: AxiUartEngine init failed: {}", e);
                return;
            }
        };
        let uio_fd = engine.bus.raw_uio_fd();
        if engine.bus.has_irq() {
            engine.bus.drain_and_unmask_irq();
        } else if let Ok(mut s) = shared.stats[1].lock() {
            s.backend = "mmio_polling".into();
        }

        let mut clients: Vec<TcpStream> = Vec::new();
        let mut tx_queue: VecDeque<u8> = VecDeque::new();
        let mut rx_buf: Vec<u8> = Vec::with_capacity(1024);

        while RUNNING.load(Ordering::SeqCst) {
            if let Some(nc) = shared.ctrl[1].lock().unwrap().pending_coding.take() {
                let _ = engine.set_line_coding(nc);
            }

            // Drain FPGA RX FIFO first and ACK+unmask UIO IRQ when RX FIFO becomes empty
            rx_buf.clear();
            let (ferr, perr) = engine.drain_rx(&mut rx_buf, 1024);
            if !rx_buf.is_empty() {
                broadcast_clients(&mut clients, &rx_buf);
            }
            let (_, _, ovr, _, _) = engine.status();
            if ovr {
                // W1C error flags in ADDR_IRQ
                engine.bus.write32(plink_hal::uart::UART_REG_IRQ, (1 << 16) | 0x07);
            }

            if let Ok(mut s) = shared.stats[1].lock() {
                s.baud = engine.coding.baud;
                s.clients = clients.len();
                s.rx_bytes += rx_buf.len() as u64;
                s.framing_errors += ferr as u64;
                s.parity_errors += perr as u64;
                if ovr {
                    s.hardware_overruns += 1;
                }
                let (hw_rx, hw_tx) = engine.hw_counters();
                s.kernel_rx = hw_rx as u64;
                s.kernel_tx = hw_tx as u64;
            }

            if !tx_queue.is_empty() {
                let (slice, _) = tx_queue.as_slices();
                let pushed = engine.push_tx(slice);
                if pushed > 0 {
                    tx_queue.drain(..pushed);
                    if let Ok(mut s) = shared.stats[1].lock() {
                        s.tx_bytes += pushed as u64;
                    }
                }
            }

            // Unmask UIO interrupt cleanly after draining FIFO so irq_out is low
            if let Some(ufd) = uio_fd {
                let (rem_rx, _, _, _, _) = engine.status();
                if rem_rx == 0 {
                    engine.bus.drain_and_unmask_irq();
                } else {
                    continue;
                }
                let mut pfds = Vec::with_capacity(clients.len() + 3);
                pfds.push(libc::pollfd {
                    fd: listener.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
                pfds.push(libc::pollfd {
                    fd: wake_fd,
                    events: libc::POLLIN,
                    revents: 0,
                });
                pfds.push(libc::pollfd {
                    fd: ufd,
                    events: libc::POLLIN,
                    revents: 0,
                });
                for c in &clients {
                    pfds.push(libc::pollfd {
                        fd: c.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    });
                }
                let timeout = if !tx_queue.is_empty() { 2 } else { 500 };
                let rc = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, timeout) };
                if rc > 0 && (pfds[2].revents & libc::POLLIN) != 0 {
                    let mut cnt = 0u32;
                    unsafe {
                        let _ = libc::read(ufd, &mut cnt as *mut u32 as *mut libc::c_void, 4);
                    }
                }
            } else {
                let mut pfds = Vec::with_capacity(clients.len() + 2);
                pfds.push(libc::pollfd {
                    fd: listener.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
                pfds.push(libc::pollfd {
                    fd: wake_fd,
                    events: libc::POLLIN,
                    revents: 0,
                });
                for c in &clients {
                    pfds.push(libc::pollfd {
                        fd: c.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    });
                }
                unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, 5) };
            }

            drain_wake_pipe(wake_fd);
            accept_new_clients(&listener, &mut clients);

            let mut client_tx = Vec::new();
            read_clients(&mut clients, &mut client_tx);
            if !client_tx.is_empty() {
                let pushed = engine.push_tx(&client_tx);
                if pushed > 0 {
                    if let Ok(mut s) = shared.stats[1].lock() {
                        s.tx_bytes += pushed as u64;
                    }
                }
                if pushed < client_tx.len() {
                    tx_queue.extend(&client_tx[pushed..]);
                }
            }
        }
    }
}

#[cfg(not(unix))]
mod runtime {
    pub fn run() -> i32 {
        eprintln!("t9-uart-bridge runs on Zynq Linux target only");
        1
    }
}

fn main() {
    std::process::exit(runtime::run());
}
