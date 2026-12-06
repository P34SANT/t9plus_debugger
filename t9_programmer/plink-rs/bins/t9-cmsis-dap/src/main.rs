#![cfg_attr(not(unix), allow(dead_code))]
mod usbip;

#[cfg(unix)]
mod runtime {
    use crate::usbip::*;
    use plink_dap::{
        handle_info_static, DapProcessor, DAP_ERROR, DAP_OK, DAP_PACKET_SIZE, ID_DAP_CONNECT,
        ID_DAP_DELAY, ID_DAP_DISCONNECT, ID_DAP_EXECUTE_COMMANDS, ID_DAP_HOST_STATUS,
        ID_DAP_INFO, ID_DAP_INVALID, ID_DAP_QUEUE_COMMANDS, ID_DAP_RESET_TARGET,
        ID_DAP_SWD_CONFIGURE, ID_DAP_SWJ_CLOCK, ID_DAP_SWJ_PINS, ID_DAP_TRANSFER,
        ID_DAP_TRANSFER_ABORT, ID_DAP_TRANSFER_BLOCK, ID_DAP_TRANSFER_CONFIGURE,
    };
    use plink_hal::lock::ResourceLease;
    use plink_hal::mmio::{is_fpga_operating, MmioRegion};
    use plink_hal::swd::AxiSwdEngine;
    use plink_hal::uart::LineCoding;
    use std::collections::VecDeque;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::os::unix::io::AsRawFd;
    use std::os::unix::net::UnixStream;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    const STATS_DIR: &str = "/run/plink";
    const UART_CTRL_SOCK: &str = "/run/plink/uart-ctrl.sock";
    const RING_CAP: usize = 65536;
    const EP_TIMEOUT_STALL: i32 = -32;
    const TCP_QUICKACK_OPT: libc::c_int = 12;

    static RUNNING: AtomicBool = AtomicBool::new(true);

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

    extern "C" fn handle_sig(_: libc::c_int) {
        RUNNING.store(false, Ordering::SeqCst);
    }

    pub fn run() -> i32 {
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_IGN);
            libc::signal(libc::SIGTERM, handle_sig as *const () as usize);
            libc::signal(libc::SIGINT, handle_sig as *const () as usize);
        }

        // Wait briefly for FPGA bring-up if systemd started tightly with t9-fpga
        let start = Instant::now();
        while !is_fpga_operating() {
            if !RUNNING.load(Ordering::SeqCst) || start.elapsed() >= Duration::from_secs(5) {
                eprintln!("t9-cmsis-dap: FPGA ABI 4 is not operating; refusing to start.");
                return 1;
            }
            thread::sleep(Duration::from_millis(100));
        }

        refresh_idle_pod_stats();

        let listener = match TcpListener::bind("0.0.0.0:3240") {
            Ok(l) => l,
            Err(e) => {
                eprintln!("t9-cmsis-dap: bind 0.0.0.0:3240 failed: {}", e);
                return 1;
            }
        };
        let _ = listener.set_nonblocking(true);
        println!("t9-cmsis-dap (ABI 4 Rust): listening on 0.0.0.0:3240 for 3 SWD pods + 2 UARTs");

        let mut last_stats = Instant::now();
        while RUNNING.load(Ordering::SeqCst) {
            reap_children();

            let mut pfd = libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let rc = unsafe { libc::poll(&mut pfd, 1, 1000) };
            if rc > 0 && (pfd.revents & libc::POLLIN) != 0 {
                while let Ok((stream, _addr)) = listener.accept() {
                    let pid = unsafe { libc::fork() };
                    if pid == 0 {
                        drop(listener);
                        let code = handle_client(stream);
                        std::process::exit(code);
                    } else if pid < 0 {
                        eprintln!("t9-cmsis-dap: fork failed: {}", std::io::Error::last_os_error());
                    }
                    drop(stream);
                }
            }

            if last_stats.elapsed() >= Duration::from_millis(1500) {
                refresh_idle_pod_stats();
                last_stats = Instant::now();
            }
        }
        0
    }

    fn reap_children() {
        let mut status: libc::c_int = 0;
        while unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) } > 0 {}
    }

    fn refresh_idle_pod_stats() {
        let stats_dir = Path::new(STATS_DIR);
        for pod in &PODS {
            if let Ok(_lease) = ResourceLease::acquire(&[pod.lock_name]) {
                // Only touch pod JSON when no session child holds the exclusive lock.
                let path = stats_dir.join(format!("pod{}.json", pod.cfg.index + 1));
                if !path.exists() {
                    if let Ok(mmio) = MmioRegion::open_prefer_uio(pod.cfg.hw_base, 0x10000) {
                        if let Ok(eng) = AxiSwdEngine::new(mmio) {
                            let dap = DapProcessor::new(pod.cfg.clone(), eng);
                            let _ = dap.write_stats(stats_dir, false);
                            continue;
                        }
                    }
                } else if let Ok(raw) = std::fs::read_to_string(&path) {
                    // Preserve counters while refreshing active=false & file mtime cleanly
                    if let Ok(mut parsed) = plink_hal::json::Json::parse(&raw) {
                        if let plink_hal::json::Json::Obj(ref mut map) = parsed {
                            map.insert("active".into(), plink_hal::json::Json::Bool(false));
                            let tmp = stats_dir.join(format!("pod{}.json.tmp", pod.cfg.index + 1));
                            if std::fs::write(&tmp, parsed.to_json_string()).is_ok() {
                                let _ = std::fs::rename(&tmp, &path);
                            }
                        }
                    }
                }
            }
        }
    }

    fn read_exact_blocking(stream: &mut TcpStream, buf: &mut [u8]) -> std::io::Result<()> {
        let mut off = 0;
        while off < buf.len() {
            match stream.read(&mut buf[off..]) {
                Ok(0) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "eof",
                    ))
                }
                Ok(n) => off += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn write_all_blocking(stream: &mut TcpStream, mut data: &[u8]) -> std::io::Result<()> {
        while !data.is_empty() {
            match stream.write(data) {
                Ok(0) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::WriteZero,
                        "write zero",
                    ))
                }
                Ok(n) => data = &data[n..],
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock =>
                {
                    let mut pfd = libc::pollfd {
                        fd: stream.as_raw_fd(),
                        events: libc::POLLOUT,
                        revents: 0,
                    };
                    unsafe { libc::poll(&mut pfd, 1, 1000) };
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    struct HwSession {
        dap: DapProcessor<MmioRegion>,
        _lease: ResourceLease,
    }

    struct LazyDapSession<'a> {
        pod: &'a PodSpec,
        hw: Option<HwSession>,
        clock_hz: u32,
        idle_cycles: u8,
        wait_retry: u16,
        match_retry: u16,
        turnaround: u8,
        data_phase: bool,
    }

    impl<'a> LazyDapSession<'a> {
        fn new(pod: &'a PodSpec) -> Self {
            Self {
                pod,
                hw: None,
                clock_hz: 0,
                idle_cycles: 0,
                wait_retry: 100,
                match_retry: 100,
                turnaround: 1,
                data_phase: false,
            }
        }

        fn cache_config_packet(&mut self, req: &[u8]) {
            if req.is_empty() {
                return;
            }
            match req[0] {
                ID_DAP_SWJ_CLOCK if req.len() >= 5 => {
                    let hz = u32::from_le_bytes([req[1], req[2], req[3], req[4]]);
                    if hz > 0 {
                        self.clock_hz = hz;
                    }
                }
                ID_DAP_TRANSFER_CONFIGURE if req.len() >= 6 => {
                    self.idle_cycles = req[1];
                    self.wait_retry = u16::from_le_bytes([req[2], req[3]]);
                    self.match_retry = u16::from_le_bytes([req[4], req[5]]);
                }
                ID_DAP_SWD_CONFIGURE if req.len() >= 2 => {
                    self.turnaround = (req[1] & 0x03) + 1;
                    self.data_phase = (req[1] & 0x04) != 0;
                }
                _ => {}
            }
        }

        fn ensure_hw(&mut self) -> Result<&mut DapProcessor<MmioRegion>, ()> {
            if self.hw.is_none() {
                let lease = ResourceLease::acquire(&[self.pod.lock_name]).map_err(|_| ())?;
                let mmio =
                    MmioRegion::open_prefer_uio(self.pod.cfg.hw_base, 0x10000).map_err(|_| ())?;
                let engine = AxiSwdEngine::new(mmio).map_err(|_| ())?;
                let mut dap = DapProcessor::new(self.pod.cfg.clone(), engine);
                dap.apply_cached_config(
                    self.clock_hz,
                    self.idle_cycles,
                    self.wait_retry,
                    self.match_retry,
                    self.turnaround,
                    self.data_phase,
                );
                let _ = dap.write_stats(Path::new(STATS_DIR), true);
                self.hw = Some(HwSession { dap, _lease: lease });
            }
            Ok(&mut self.hw.as_mut().unwrap().dap)
        }

        fn release_hw(&mut self) {
            if let Some(mut hw) = self.hw.take() {
                hw.dap.close_session();
                let _ = hw.dap.write_stats(Path::new(STATS_DIR), false);
                drop(hw);
            }
        }

        fn refresh_stats_if_active(&self) {
            if let Some(ref hw) = self.hw {
                let _ = hw.dap.write_stats(Path::new(STATS_DIR), true);
            }
        }

        fn process_packet(&mut self, req: &[u8]) -> Vec<u8> {
            if req.is_empty() || req.len() > DAP_PACKET_SIZE {
                return vec![ID_DAP_INVALID];
            }
            self.cache_config_packet(req);

            if self.hw.is_none() {
                match req[0] {
                    ID_DAP_INFO if req.len() >= 2 => {
                        return handle_info_static(&self.pod.cfg, req[1]);
                    }
                    ID_DAP_HOST_STATUS if req.len() >= 3 => {
                        return vec![ID_DAP_HOST_STATUS, DAP_OK];
                    }
                    ID_DAP_DISCONNECT => return vec![ID_DAP_DISCONNECT, DAP_OK],
                    ID_DAP_TRANSFER_ABORT => return vec![ID_DAP_TRANSFER_ABORT, DAP_OK],
                    ID_DAP_TRANSFER_CONFIGURE if req.len() >= 6 => {
                        return vec![ID_DAP_TRANSFER_CONFIGURE, DAP_OK];
                    }
                    ID_DAP_SWD_CONFIGURE if req.len() >= 2 => {
                        return vec![ID_DAP_SWD_CONFIGURE, DAP_OK];
                    }
                    ID_DAP_SWJ_CLOCK if req.len() >= 5 => {
                        let hz = u32::from_le_bytes([req[1], req[2], req[3], req[4]]);
                        return if hz == 0 {
                            vec![ID_DAP_SWJ_CLOCK, DAP_ERROR]
                        } else {
                            vec![ID_DAP_SWJ_CLOCK, DAP_OK]
                        };
                    }
                    ID_DAP_DELAY if req.len() >= 3 => {
                        let us = u16::from_le_bytes([req[1], req[2]]) as u64;
                        thread::sleep(Duration::from_micros(us));
                        return vec![ID_DAP_DELAY, DAP_OK];
                    }
                    ID_DAP_CONNECT if req.len() >= 2 && req[1] != 0 && req[1] != 1 => {
                        return vec![ID_DAP_CONNECT, 0];
                    }
                    _ => {}
                }
            }

            if self.hw.is_some() && req[0] == ID_DAP_DISCONNECT {
                let resp = self.hw.as_mut().unwrap().dap.process_packet(req);
                self.release_hw();
                return resp;
            }

            let Ok(dap) = self.ensure_hw() else {
                return busy_error_response(req);
            };
            let was_connected = dap.is_connected();
            let resp = dap.process_packet(req);
            if matches!(req[0], ID_DAP_EXECUTE_COMMANDS | ID_DAP_QUEUE_COMMANDS)
                && was_connected
                && !self.hw.as_ref().unwrap().dap.is_connected()
            {
                self.release_hw();
            }
            resp
        }
    }

    fn busy_error_response(req: &[u8]) -> Vec<u8> {
        match req[0] {
            ID_DAP_CONNECT => vec![ID_DAP_CONNECT, 0],
            ID_DAP_RESET_TARGET => vec![ID_DAP_RESET_TARGET, DAP_ERROR, 0],
            ID_DAP_SWJ_PINS => vec![ID_DAP_SWJ_PINS, 0],
            ID_DAP_TRANSFER | ID_DAP_TRANSFER_BLOCK => vec![req[0], 0, DAP_ERROR],
            ID_DAP_EXECUTE_COMMANDS | ID_DAP_QUEUE_COMMANDS => vec![req[0], 0],
            other => vec![other, DAP_ERROR],
        }
    }

    fn handle_client(mut stream: TcpStream) -> i32 {
        let _ = stream.set_nodelay(true);
        set_tcp_quickack(stream.as_raw_fd());
        let _ = stream.set_nonblocking(false);

        let mut op_hdr = [0u8; 8];
        if read_exact_blocking(&mut stream, &mut op_hdr).is_err() {
            return 0;
        }
        let cmd = u16::from_be_bytes([op_hdr[2], op_hdr[3]]);
        match cmd {
            OP_REQ_DEVLIST => {
                let rep = build_op_rep_devlist();
                let _ = write_all_blocking(&mut stream, &rep);
                0
            }
            OP_REQ_IMPORT => {
                let mut bus_buf = [0u8; 32];
                if read_exact_blocking(&mut stream, &mut bus_buf).is_err() {
                    return 0;
                }
                let nul_pos = bus_buf.iter().position(|&b| b == 0).unwrap_or(32);
                let bus_id = std::str::from_utf8(&bus_buf[..nul_pos]).unwrap_or("");
                let Some(pod) = PODS.iter().find(|p| p.bus_id == bus_id) else {
                    let _ = write_all_blocking(&mut stream, &build_op_rep_import(None, 1));
                    return 0;
                };
                // Hold only the USB/IP attach lease so the tray remains connected 24/7 while
                // physical FPGA SWD access (`pod1..3`) is acquired lazily on DAP_Connect.
                let Ok(_usb_lease) = ResourceLease::acquire(&[pod.usb_lock_name]) else {
                    let _ = write_all_blocking(&mut stream, &build_op_rep_import(None, 1));
                    return 0;
                };
                if write_all_blocking(&mut stream, &build_op_rep_import(Some(pod), 0)).is_err() {
                    return 0;
                }

                let mut dap = LazyDapSession::new(pod);
                run_usbip_session(stream, pod, &mut dap);
                dap.release_hw();
                0
            }
            _ => 0,
        }
    }

    struct CdcTcpChannel {
        port: u16,
        channel_idx: u8,
        stream: Option<TcpStream>,
        tx_ring: VecDeque<u8>,
        rx_ring: VecDeque<u8>,
        pending_in: VecDeque<CmdSubmit>,
        last_connect_try: Instant,
        coding: LineCoding,
    }

    impl CdcTcpChannel {
        fn new(port: u16, channel_idx: u8) -> Self {
            Self {
                port,
                channel_idx,
                stream: None,
                tx_ring: VecDeque::with_capacity(4096),
                rx_ring: VecDeque::with_capacity(4096),
                pending_in: VecDeque::new(),
                last_connect_try: Instant::now() - Duration::from_secs(10),
                coding: LineCoding::default(),
            }
        }

        fn ensure_connected(&mut self) {
            if self.stream.is_some() {
                return;
            }
            if self.last_connect_try.elapsed() < Duration::from_millis(250) {
                return;
            }
            self.last_connect_try = Instant::now();
            let addr = format!("127.0.0.1:{}", self.port);
            if let Ok(s) = TcpStream::connect_timeout(
                &addr.parse().unwrap(),
                Duration::from_millis(50),
            ) {
                let _ = s.set_nonblocking(true);
                let _ = s.set_nodelay(true);
                self.stream = Some(s);
            }
        }

        fn flush_io(&mut self) {
            let Some(ref mut s) = self.stream else {
                return;
            };
            // Write TX ring -> TCP
            while !self.tx_ring.is_empty() {
                let (slice, _) = self.tx_ring.as_slices();
                if slice.is_empty() {
                    break;
                }
                match s.write(slice) {
                    Ok(0) => {
                        self.stream = None;
                        return;
                    }
                    Ok(n) => {
                        self.tx_ring.drain(..n);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        self.stream = None;
                        return;
                    }
                }
            }
            // Read TCP -> RX ring
            let mut tmp = [0u8; 4096];
            while self.rx_ring.len() < RING_CAP {
                let avail = (RING_CAP - self.rx_ring.len()).min(tmp.len());
                match s.read(&mut tmp[..avail]) {
                    Ok(0) => {
                        self.stream = None;
                        return;
                    }
                    Ok(n) => self.rx_ring.extend(&tmp[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        self.stream = None;
                        return;
                    }
                }
            }
        }

        fn apply_line_coding(&mut self, bytes: &[u8]) {
            if bytes.len() < 7 {
                return;
            }
            let baud = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            let stop_bits = bytes[4];
            let parity = bytes[5];
            let data_bits = bytes[6];
            self.coding = LineCoding {
                baud,
                stop_bits,
                parity,
                data_bits,
            };
            if let Ok(mut sock) = UnixStream::connect(UART_CTRL_SOCK) {
                let _ = sock.set_write_timeout(Some(Duration::from_millis(50)));
                let msg = format!(
                    "{{\"ch\":{},\"baud\":{},\"stop\":{},\"parity\":{},\"bits\":{}}}\n",
                    self.channel_idx, baud, stop_bits, parity, data_bits
                );
                let _ = sock.write_all(msg.as_bytes());
            }
        }

        fn line_coding_bytes(&self) -> [u8; 7] {
            let b = self.coding.baud.to_le_bytes();
            [
                b[0],
                b[1],
                b[2],
                b[3],
                self.coding.stop_bits,
                self.coding.parity,
                self.coding.data_bits,
            ]
        }
    }

    fn run_usbip_session(
        mut stream: TcpStream,
        pod: &PodSpec,
        dap: &mut LazyDapSession<'_>,
    ) {
        let _ = stream.set_nonblocking(true);
        let mut rx_buf: Vec<u8> = Vec::with_capacity(8192);
        let mut pending_dap_in: VecDeque<CmdSubmit> = VecDeque::new();
        let mut dap_replies: VecDeque<Vec<u8>> = VecDeque::new();
        let mut pending_notify_in: VecDeque<CmdSubmit> = VecDeque::new();
        let mut cdc = [
            CdcTcpChannel::new(2000, 0),
            CdcTcpChannel::new(2001, 1),
        ];
        if pod.has_cdc {
            cdc[0].ensure_connected();
            cdc[1].ensure_connected();
        }

        let mut last_stats = Instant::now();
        let mut read_tmp = [0u8; 4096];

        while RUNNING.load(Ordering::SeqCst) {
            if pod.has_cdc {
                cdc[0].ensure_connected();
                cdc[1].ensure_connected();
                cdc[0].flush_io();
                cdc[1].flush_io();
            }

            // Satisfy pending DAP IN URBs
            while !dap_replies.is_empty() && !pending_dap_in.is_empty() {
                let urb = pending_dap_in.pop_front().unwrap();
                let rep = dap_replies.pop_front().unwrap();
                let n = rep.len().min(urb.transfer_buffer_length as usize);
                let ret = build_ret_submit(urb.seqnum, urb.devid, urb.direction, urb.ep, 0, n as u32);
                if write_all_blocking(&mut stream, &ret).is_err()
                    || write_all_blocking(&mut stream, &rep[..n]).is_err()
                {
                    return;
                }
            }

            if !satisfy_cdc_in(&mut stream, pod.has_cdc, &mut cdc) {
                return;
            }

            // Poll USB socket + optional CDC TCP sockets
            let mut pfds = Vec::with_capacity(3);
            pfds.push(libc::pollfd {
                fd: stream.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
            if pod.has_cdc {
                for ch in &cdc {
                    if let Some(ref s) = ch.stream {
                        let ev = libc::POLLIN
                            | if !ch.tx_ring.is_empty() { libc::POLLOUT } else { 0 };
                        pfds.push(libc::pollfd {
                            fd: s.as_raw_fd(),
                            events: ev,
                            revents: 0,
                        });
                    }
                }
            }

            let timeout_ms = if pod.has_cdc && (cdc[0].stream.is_none() || cdc[1].stream.is_none())
            {
                200
            } else {
                500
            };
            let prc = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, timeout_ms) };
            if prc < 0 {
                if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return;
            }

            if (pfds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0
                && (pfds[0].revents & libc::POLLIN) == 0
            {
                return;
            }

            // Read nonblocking from USB/IP socket
            let mut got_usb_bytes = false;
            loop {
                match stream.read(&mut read_tmp) {
                    Ok(0) => return,
                    Ok(n) => {
                        rx_buf.extend_from_slice(&read_tmp[..n]);
                        got_usb_bytes = true;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => return,
                }
            }
            if got_usb_bytes {
                set_tcp_quickack(stream.as_raw_fd());
            }

            // Parse complete USB/IP frames in rx_buf
            while rx_buf.len() >= 48 {
                let hdr: [u8; 48] = rx_buf[..48].try_into().unwrap();
                let command = u32::from_be_bytes(hdr[0..4].try_into().unwrap());
                match command {
                    USBIP_CMD_SUBMIT => {
                        let urb = parse_cmd_submit(&hdr);
                        let is_out = urb.direction == 0;
                        let payload_len = if is_out {
                            urb.transfer_buffer_length as usize
                        } else {
                            0usize
                        };
                        if rx_buf.len() < 48 + payload_len {
                            break;
                        }
                        let payload: Vec<u8> = rx_buf.drain(..48 + payload_len).skip(48).collect();
                        if !handle_submit(
                            &mut stream,
                            pod,
                            dap,
                            &urb,
                            &payload,
                            &mut pending_dap_in,
                            &mut dap_replies,
                            &mut pending_notify_in,
                            &mut cdc,
                        ) {
                            return;
                        }
                    }
                    USBIP_CMD_UNLINK => {
                        let unlink = parse_cmd_unlink(&hdr);
                        rx_buf.drain(..48);
                        remove_urb(&mut pending_dap_in, unlink.seqnum_urb);
                        remove_urb(&mut pending_notify_in, unlink.seqnum_urb);
                        for ch in &mut cdc {
                            remove_urb(&mut ch.pending_in, unlink.seqnum_urb);
                        }
                        let ret = build_ret_unlink(
                            unlink.seqnum,
                            unlink.devid,
                            unlink.direction,
                            unlink.ep,
                            0,
                        );
                        if write_all_blocking(&mut stream, &ret).is_err() {
                            return;
                        }
                    }
                    _ => return,
                }
            }

            if !satisfy_cdc_in(&mut stream, pod.has_cdc, &mut cdc) {
                return;
            }

            if last_stats.elapsed() >= Duration::from_millis(500) {
                dap.refresh_stats_if_active();
                last_stats = Instant::now();
            }
        }
    }

    fn satisfy_cdc_in(
        stream: &mut TcpStream,
        has_cdc: bool,
        cdc: &mut [CdcTcpChannel; 2],
    ) -> bool {
        if !has_cdc {
            return true;
        }
        for ch in cdc.iter_mut() {
            while !ch.rx_ring.is_empty() && !ch.pending_in.is_empty() {
                let urb = ch.pending_in.pop_front().unwrap();
                let take = ch.rx_ring.len().min(urb.transfer_buffer_length as usize);
                let data: Vec<u8> = ch.rx_ring.drain(..take).collect();
                let ret = build_ret_submit(
                    urb.seqnum,
                    urb.devid,
                    urb.direction,
                    urb.ep,
                    0,
                    data.len() as u32,
                );
                if write_all_blocking(stream, &ret).is_err()
                    || write_all_blocking(stream, &data).is_err()
                {
                    return false;
                }
            }
        }
        true
    }

    fn remove_urb(q: &mut VecDeque<CmdSubmit>, seqnum: u32) {
        if let Some(pos) = q.iter().position(|u| u.seqnum == seqnum) {
            q.remove(pos);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_submit(
        stream: &mut TcpStream,
        pod: &PodSpec,
        dap: &mut LazyDapSession<'_>,
        urb: &CmdSubmit,
        payload: &[u8],
        pending_dap_in: &mut VecDeque<CmdSubmit>,
        dap_replies: &mut VecDeque<Vec<u8>>,
        pending_notify_in: &mut VecDeque<CmdSubmit>,
        cdc: &mut [CdcTcpChannel; 2],
    ) -> bool {
        if urb.ep == 0 {
            return handle_ep0(stream, pod, urb, payload, cdc);
        }
        if urb.ep == 1 {
            if urb.direction == 0 {
                let reply = dap.process_packet(payload);
                if !pending_dap_in.is_empty() {
                    let in_urb = pending_dap_in.pop_front().unwrap();
                    let n = reply.len().min(in_urb.transfer_buffer_length as usize);
                    let ret_in = build_ret_submit(
                        in_urb.seqnum,
                        in_urb.devid,
                        in_urb.direction,
                        in_urb.ep,
                        0,
                        n as u32,
                    );
                    if write_all_blocking(stream, &ret_in).is_err()
                        || write_all_blocking(stream, &reply[..n]).is_err()
                    {
                        return false;
                    }
                } else {
                    if dap_replies.len() >= 16 {
                        dap_replies.pop_front();
                    }
                    dap_replies.push_back(reply);
                }
                let ret_out = build_ret_submit(
                    urb.seqnum,
                    urb.devid,
                    urb.direction,
                    urb.ep,
                    0,
                    payload.len() as u32,
                );
                return write_all_blocking(stream, &ret_out).is_ok();
            } else {
                pending_dap_in.push_back(*urb);
                return true;
            }
        }
        if pod.has_cdc && (urb.ep == 2 || urb.ep == 4) && urb.direction != 0 {
            pending_notify_in.push_back(*urb);
            return true;
        }
        if pod.has_cdc && (urb.ep == 3 || urb.ep == 5) {
            let idx = if urb.ep == 3 { 0 } else { 1 };
            if urb.direction == 0 {
                let avail = RING_CAP.saturating_sub(cdc[idx].tx_ring.len());
                let take = payload.len().min(avail);
                cdc[idx].tx_ring.extend(&payload[..take]);
                cdc[idx].flush_io();
                let ret = build_ret_submit(
                    urb.seqnum,
                    urb.devid,
                    urb.direction,
                    urb.ep,
                    0,
                    payload.len() as u32,
                );
                return write_all_blocking(stream, &ret).is_ok();
            } else {
                cdc[idx].pending_in.push_back(*urb);
                return true;
            }
        }
        let ret = build_ret_submit(urb.seqnum, urb.devid, urb.direction, urb.ep, EP_TIMEOUT_STALL, 0);
        write_all_blocking(stream, &ret).is_ok()
    }

    fn handle_ep0(
        stream: &mut TcpStream,
        pod: &PodSpec,
        urb: &CmdSubmit,
        payload: &[u8],
        cdc: &mut [CdcTcpChannel; 2],
    ) -> bool {
        let bm_req = urb.setup[0];
        let b_req = urb.setup[1];
        let w_val = u16::from_le_bytes([urb.setup[2], urb.setup[3]]);
        let w_idx = u16::from_le_bytes([urb.setup[4], urb.setup[5]]);
        let w_len = u16::from_le_bytes([urb.setup[6], urb.setup[7]]) as usize;
        let is_in = (bm_req & 0x80) != 0;
        let req_type = bm_req & 0x60;

        let mut resp_data: Option<Vec<u8>> = None;
        let mut status = 0i32;

        if req_type == 0x00 {
            // Standard requests
            match b_req {
                0x06 => {
                    // GET_DESCRIPTOR
                    let dtype = (w_val >> 8) as u8;
                    let dindex = (w_val & 0xFF) as u8;
                    resp_data = match dtype {
                        0x01 => Some(device_descriptor(pod)),
                        0x02 => Some(config_descriptor(pod)),
                        0x03 => string_descriptor(pod, dindex),
                        0x06 => Some(device_qualifier_descriptor(pod)),
                        0x0F => Some(bos_descriptor(pod)),
                        _ => None,
                    };
                    if resp_data.is_none() {
                        status = EP_TIMEOUT_STALL;
                    }
                }
                0x00 => {
                    // GET_STATUS
                    resp_data = Some(vec![0, 0]);
                }
                0x01 | 0x03 | 0x05 | 0x09 | 0x0B => {
                    // CLEAR_FEATURE / SET_FEATURE / SET_ADDRESS / SET_CONFIG / SET_INTERFACE
                }
                _ => status = EP_TIMEOUT_STALL,
            }
        } else if req_type == 0x40 {
            // Vendor MS OS 2.0 / 1.0
            if b_req == 0x21 && w_idx == 7 {
                resp_data = Some(ms_os_20_descriptor_set(pod));
            } else if b_req == 0x20 && w_idx == 4 {
                resp_data = Some(ms_os_10_compat_id());
            } else if b_req == 0x20 && w_idx == 5 {
                resp_data = Some(ms_os_10_ext_props());
            } else {
                status = EP_TIMEOUT_STALL;
            }
        } else if req_type == 0x20 && pod.has_cdc {
            // CDC Class Requests
            let ch_idx = match w_idx {
                1 | 2 => Some(0usize),
                3 | 4 => Some(1usize),
                _ => None,
            };
            match (b_req, ch_idx) {
                (0x20, Some(i)) => {
                    // SET_LINE_CODING
                    cdc[i].apply_line_coding(payload);
                }
                (0x21, Some(i)) => {
                    // GET_LINE_CODING
                    resp_data = Some(cdc[i].line_coding_bytes().to_vec());
                }
                (0x22, Some(_)) | (0x23, Some(_)) => {}
                _ => status = EP_TIMEOUT_STALL,
            }
        } else {
            status = EP_TIMEOUT_STALL;
        }

        if status != 0 {
            let ret = build_ret_submit(urb.seqnum, urb.devid, urb.direction, urb.ep, status, 0);
            return write_all_blocking(stream, &ret).is_ok();
        }
        if is_in {
            let data = resp_data.unwrap_or_default();
            let send_len = data.len().min(w_len).min(urb.transfer_buffer_length as usize);
            let ret = build_ret_submit(
                urb.seqnum,
                urb.devid,
                urb.direction,
                urb.ep,
                0,
                send_len as u32,
            );
            write_all_blocking(stream, &ret).is_ok()
                && write_all_blocking(stream, &data[..send_len]).is_ok()
        } else {
            let ret = build_ret_submit(
                urb.seqnum,
                urb.devid,
                urb.direction,
                urb.ep,
                0,
                payload.len() as u32,
            );
            write_all_blocking(stream, &ret).is_ok()
        }
    }
}

#[cfg(not(unix))]
mod runtime {
    pub fn run() -> i32 {
        eprintln!("t9-cmsis-dap runs on Zynq Linux target only");
        1
    }
}

fn main() {
    std::process::exit(runtime::run());
}
