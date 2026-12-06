#![cfg_attr(not(unix), allow(dead_code))]
mod http;

#[cfg(unix)]
mod runtime {
    use crate::http::*;
    use plink_hal::gpio::{
        ack_gpio_irq, apply_d3_raw, enable_gpio_irq, D3Mode, SysfsGpio, AXI_GPIO_STATUS_BASE,
        XGPIO_DATA_OFFSET,
    };
    use plink_hal::json::Json;
    use plink_hal::lock::ResourceLease;
    use plink_hal::mmio::{is_fpga_operating, MmioRegion, RegBus, REQUIRED_ABI_NUM};
    use plink_hal::pinmap::{PinRegistry, PIN_LABELS_PATH};
    use plink_hal::swd::AxiSwdEngine;
    use std::collections::{BTreeMap, VecDeque};
    use std::fs;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex, RwLock};
    use std::thread;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    const STATS_DIR: &str = "/run/plink";
    const UPLOAD_DIR: &str = "/run/plink/uploads";
    const UART_CTRL_SOCK: &str = "/run/plink/uart-ctrl.sock";

    static RUNNING: AtomicBool = AtomicBool::new(true);

    extern "C" fn handle_sig(_: libc::c_int) {
        RUNNING.store(false, Ordering::SeqCst);
    }

    struct LogHub {
        inner: Mutex<(u64, VecDeque<String>)>,
        cv: Condvar,
    }

    impl LogHub {
        fn new() -> Self {
            Self {
                inner: Mutex::new((0, VecDeque::with_capacity(256))),
                cv: Condvar::new(),
            }
        }

        fn emit(&self, msg: impl Into<String>) {
            let line = msg.into();
            if let Ok(mut g) = self.inner.lock() {
                g.0 += 1;
                if g.1.len() >= 250 {
                    g.1.pop_front();
                }
                g.1.push_back(line);
                self.cv.notify_all();
            }
        }
    }

    struct AssetPaths {
        pins_json: PathBuf,
        pinmap_json: PathBuf,
        web_dir: PathBuf,
    }

    fn resolve_asset_paths() -> AssetPaths {
        let mut candidates = Vec::new();
        if let Ok(env_root) = std::env::var("PLINK_ROOT") {
            candidates.push(PathBuf::from(env_root));
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(p) = exe.parent().and_then(|p| p.parent()) {
                candidates.push(p.to_path_buf());
                if let Some(pp) = p.parent() {
                    candidates.push(pp.to_path_buf());
                }
            }
        }
        candidates.push(PathBuf::from("/opt/t9_programmer"));
        candidates.push(PathBuf::from("/opt/plink/t9_programmer"));
        candidates.push(PathBuf::from("."));

        let pins_json = candidates
            .iter()
            .flat_map(|r| [r.join("io_daemon/pins.json"), r.join("t9_programmer/io_daemon/pins.json")])
            .find(|p| p.exists())
            .unwrap_or_else(|| PathBuf::from("/opt/t9_programmer/io_daemon/pins.json"));

        let web_dir = candidates
            .iter()
            .flat_map(|r| [r.join("io_daemon/web"), r.join("t9_programmer/io_daemon/web")])
            .find(|p| p.exists())
            .unwrap_or_else(|| PathBuf::from("/opt/t9_programmer/io_daemon/web"));

        let pinmap_json = candidates
            .iter()
            .flat_map(|r| [r.join("hardware/pinmap.json"), r.join("../hardware/pinmap.json")])
            .find(|p| p.exists())
            .unwrap_or_else(|| PathBuf::from("/opt/t9_programmer/hardware/pinmap.json"));

        AssetPaths {
            pins_json,
            pinmap_json,
            web_dir,
        }
    }

    struct AppState {
        assets: AssetPaths,
        registry: RwLock<PinRegistry>,
        d3_mode: RwLock<D3Mode>,
        logs: LogHub,
        flash_busy: Mutex<bool>,
    }

    pub fn run() -> i32 {
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_IGN);
            libc::signal(libc::SIGTERM, handle_sig as *const () as usize);
            libc::signal(libc::SIGINT, handle_sig as *const () as usize);
        }

        let assets = resolve_asset_paths();
        let registry = PinRegistry::load(&assets.pins_json, Path::new(PIN_LABELS_PATH))
            .unwrap_or_else(|e| {
                eprintln!("t9-io-daemon: warning loading pins: {}", e);
                PinRegistry::default()
            });
        registry.apply_initial_states();
        let _ = fs::create_dir_all(STATS_DIR);
        let _ = fs::create_dir_all(UPLOAD_DIR);

        let state = Arc::new(AppState {
            assets,
            registry: RwLock::new(registry),
            d3_mode: RwLock::new(D3Mode::Idle),
            logs: LogHub::new(),
            flash_busy: Mutex::new(false),
        });

        let st_led = Arc::clone(&state);
        thread::spawn(move || d3_led_worker(st_led));

        let bind_ip = std::env::var("PLINK_BIND_ADDRESS").unwrap_or_else(|_| "0.0.0.0".into());
        let bind_addr = format!("{}:8080", bind_ip);
        let listener = match TcpListener::bind(&bind_addr) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("t9-io-daemon: bind {} failed: {}", bind_addr, e);
                return 1;
            }
        };
        let _ = listener.set_nonblocking(true);
        println!("t9-io-daemon (ABI 4 Rust): listening on http://{}", bind_addr);

        while RUNNING.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let st = Arc::clone(&state);
                    thread::spawn(move || handle_connection(stream, st));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(25));
                }
                Err(_) => break,
            }
        }
        0
    }

    fn d3_led_worker(state: Arc<AppState>) {
        apply_d3_raw(false, false);
        let mut last = D3Mode::Idle;
        let mmio = MmioRegion::open_prefer_uio(AXI_GPIO_STATUS_BASE, 0x10000).ok();
        if let Some(ref bus) = mmio {
            enable_gpio_irq(bus);
        }

        while RUNNING.load(Ordering::SeqCst) {
            if let Some(ref bus) = mmio {
                let raw = bus.read32(XGPIO_DATA_OFFSET);
                let mode = D3Mode::from_bits((raw & 1) != 0, (raw & 2) != 0);
                if mode != last {
                    last = mode;
                    if let Ok(mut g) = state.d3_mode.write() {
                        *g = mode;
                    }
                    apply_d3_raw((raw & 1) != 0, (raw & 2) != 0);
                }
                if bus.has_irq() {
                    match bus.wait_irq(500) {
                        Ok(true) => {
                            ack_gpio_irq(bus);
                            bus.unmask_irq();
                        }
                        Ok(false) => {}
                        Err(_) => thread::sleep(Duration::from_millis(100)),
                    }
                } else {
                    thread::sleep(Duration::from_millis(15));
                }
            } else {
                thread::sleep(Duration::from_millis(500));
            }
        }
        apply_d3_raw(false, false);
    }

    fn handle_connection(mut stream: TcpStream, state: Arc<AppState>) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
        let req = match parse_http_request(&mut stream) {
            Ok(r) => r,
            Err(_) => return,
        };

        if req.method == "POST" && !check_origin(&req) {
            let _ = write_error(&mut stream, 403, "Origin mismatch");
            return;
        }

        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/") => serve_static(&mut stream, &state.assets.web_dir.join("index.html"), "text/html; charset=utf-8"),
            ("GET", "/app.css") => serve_static(&mut stream, &state.assets.web_dir.join("app.css"), "text/css; charset=utf-8"),
            ("GET", "/app.js") => serve_static(&mut stream, &state.assets.web_dir.join("app.js"), "text/javascript; charset=utf-8"),
            ("GET", "/api/pinmap") => handle_pinmap(&mut stream, &state),
            ("GET", "/api/status") => handle_status(&mut stream, &state),
            ("GET", "/api/metrics") => handle_metrics(&mut stream),
            ("GET", "/api/pins") => handle_pins_list(&mut stream, &state),
            ("GET", p) if p.starts_with("/api/pins/") && p.ends_with("/get") => {
                let q = &p["/api/pins/".len()..p.len() - "/get".len()];
                handle_pin_get(&mut stream, &state, q);
            }
            ("GET", "/api/log_stream") => handle_log_sse(&mut stream, &state),
            ("GET", "/api/serial/stream") => handle_serial_sse(&mut stream, &req),
            ("POST", "/api/pins/configure") => handle_pin_configure(&mut stream, &state, &req.body),
            ("POST", p) if p.starts_with("/api/pins/") && p.ends_with("/set") => {
                let q = &p["/api/pins/".len()..p.len() - "/set".len()];
                handle_pin_set(&mut stream, &state, q, &req.body);
            }
            ("POST", p) if p.starts_with("/api/pins/") && p.ends_with("/pulse") => {
                let q = &p["/api/pins/".len()..p.len() - "/pulse".len()];
                handle_pin_pulse(&mut stream, &state, q, &req.body);
            }
            ("POST", "/api/programmer/reset") => handle_prog_reset(&mut stream, &state, &req.body),
            ("POST", "/api/programmer/bootloader") => handle_prog_bootloader(&mut stream, &state),
            ("POST", "/api/esp32/reset") => handle_esp32_reset(&mut stream, &state, &req.body),
            ("POST", "/api/serial/send") => handle_serial_send(&mut stream, &req.body),
            ("POST", "/api/upload") => handle_upload(&mut stream, &req),
            ("POST", "/api/flash") => handle_flash(&mut stream, &state, &req.body),
            _ => {
                let _ = write_error(&mut stream, 404, "Not found");
            }
        }
    }

    fn serve_static(stream: &mut TcpStream, path: &Path, ctype: &str) {
        match fs::read(path) {
            Ok(bytes) => {
                let _ = write_response(stream, 200, ctype, &bytes);
            }
            Err(_) => {
                let _ = write_error(stream, 404, "Asset not found");
            }
        }
    }

    fn handle_pinmap(stream: &mut TcpStream, state: &AppState) {
        let Ok(raw) = fs::read_to_string(&state.assets.pinmap_json) else {
            let _ = write_error(stream, 500, "pinmap.json unreadable");
            return;
        };
        let Ok(parsed) = Json::parse(&raw) else {
            let _ = write_error(stream, 500, "pinmap.json malformed");
            return;
        };
        let wrapped = if parsed.as_arr().is_some() {
            let mut m = BTreeMap::new();
            m.insert("pins".into(), parsed);
            Json::Obj(m)
        } else {
            parsed
        };
        let _ = write_json(stream, 200, &wrapped);
    }

    fn handle_status(stream: &mut TcpStream, state: &AppState) {
        let fpga_state = fs::read_to_string("/sys/class/fpga_manager/fpga0/state")
            .unwrap_or_else(|_| "unknown".into())
            .trim()
            .to_string();
        let abi_ready = is_fpga_operating();
        let d3 = state
            .d3_mode
            .read()
            .map(|g| g.as_str())
            .unwrap_or("idle")
            .to_string();
        let mut m = BTreeMap::new();
        m.insert("service".into(), Json::Str("t9-io-daemon".into()));
        m.insert("backend".into(), Json::Str("rust".into()));
        m.insert("fpga_state".into(), Json::Str(fpga_state));
        m.insert("required_abi".into(), Json::Int(REQUIRED_ABI_NUM as i64));
        m.insert("abi_ready".into(), Json::Bool(abi_ready));
        m.insert("d3_led".into(), Json::Str(d3));
        let _ = write_json(stream, 200, &Json::Obj(m));
    }

    fn handle_metrics(stream: &mut TcpStream) {
        let now_sec = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64();
        let mut root = BTreeMap::new();
        for name in ["pod1", "pod2", "pod3", "uart", "openocd"] {
            let p = Path::new(STATS_DIR).join(format!("{}.json", name));
            let mut item = BTreeMap::new();
            if let (Ok(meta), Ok(raw)) = (fs::metadata(&p), fs::read_to_string(&p)) {
                let mtime = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs_f64())
                    .unwrap_or(now_sec);
                item.insert("age_seconds".into(), Json::Num((now_sec - mtime).max(0.0)));
                match Json::parse(&raw) {
                    Ok(v) => {
                        item.insert("metrics".into(), v);
                    }
                    Err(e) => {
                        item.insert("error".into(), Json::Str(e));
                    }
                }
            } else {
                item.insert("error".into(), Json::Str("unavailable".into()));
            }
            root.insert(name.into(), Json::Obj(item));
        }
        let _ = write_json(stream, 200, &Json::Obj(root));
    }

    fn handle_pins_list(stream: &mut TcpStream, state: &AppState) {
        let reg = state.registry.read().unwrap();
        let mut root = BTreeMap::new();
        for (k, pin) in &reg.pins {
            let live = if pin.shared_swd {
                None
            } else {
                SysfsGpio::read(pin.sysfs_gpio).map(|v| v as i64)
            };
            let st = live.map(|v| if v != 0 { "HIGH" } else { "LOW" });
            root.insert(k.clone(), pin.to_json(live, st));
        }
        let _ = write_json(stream, 200, &Json::Obj(root));
    }

    fn handle_pin_get(stream: &mut TcpStream, state: &AppState, query: &str) {
        let reg = state.registry.read().unwrap();
        let Some(real_key) = reg.resolve_key(query) else {
            let _ = write_error(stream, 404, "Pin not found");
            return;
        };
        let pin = &reg.pins[&real_key];
        let live = if pin.shared_swd {
            None
        } else {
            SysfsGpio::read(pin.sysfs_gpio).map(|v| v as i64)
        };
        let mut json = pin.to_json(live, None);
        if let Json::Obj(ref mut map) = json {
            map.insert("id".into(), Json::Str(real_key));
        }
        let _ = write_json(stream, 200, &json);
    }

    fn parse_json_obj(body: &[u8]) -> Result<BTreeMap<String, Json>, (u16, String)> {
        let s = std::str::from_utf8(body).map_err(|_| (400, "Invalid UTF-8".into()))?;
        match Json::parse(s).map_err(|e| (400, e))? {
            Json::Obj(m) => Ok(m),
            _ => Err((400, "JSON body must be an object".into())),
        }
    }

    fn handle_pin_configure(stream: &mut TcpStream, state: &AppState, body: &[u8]) {
        let obj = match parse_json_obj(body) {
            Ok(m) => m,
            Err((c, m)) => {
                let _ = write_error(stream, c, &m);
                return;
            }
        };
        let Some(q) = obj.get("pin").and_then(|v| v.as_str()) else {
            let _ = write_error(stream, 400, "Missing 'pin'");
            return;
        };
        let mut reg = state.registry.write().unwrap();
        let Some(real_key) = reg.resolve_key(q) else {
            let _ = write_error(stream, 404, "Pin not found");
            return;
        };
        if let Some(dir) = obj.get("direction").and_then(|v| v.as_str()) {
            if reg.pins[&real_key].shared_swd {
                let _ = write_error(stream, 409, "Cannot change SWD pin direction");
                return;
            }
            if !matches!(dir, "in" | "out") {
                let _ = write_error(stream, 400, "Invalid direction");
                return;
            }
            let gpio = reg.pins[&real_key].sysfs_gpio;
            if let Err(e) = SysfsGpio::set_direction(gpio, dir) {
                let _ = write_error(stream, 500, &e);
                return;
            }
            if let Some(pin) = reg.pins.get_mut(&real_key) {
                pin.direction = dir.to_string();
            }
        }
        if let Some(pin) = reg.pins.get_mut(&real_key) {
            if let Some(a) = obj.get("alias").and_then(|v| v.as_str()) {
                pin.alias = a.chars().take(64).collect();
            }
            if let Some(r) = obj.get("role").and_then(|v| v.as_str()) {
                pin.role = r.chars().take(64).collect();
            }
        }
        let _ = reg.save_labels(Path::new(PIN_LABELS_PATH));
        let mut out = BTreeMap::new();
        out.insert("status".into(), Json::Str("ok".into()));
        out.insert("pin".into(), Json::Str(real_key));
        let _ = write_json(stream, 200, &Json::Obj(out));
    }

    fn handle_pin_set(stream: &mut TcpStream, state: &AppState, q: &str, body: &[u8]) {
        let obj = match parse_json_obj(body) {
            Ok(m) => m,
            Err((c, m)) => {
                let _ = write_error(stream, c, &m);
                return;
            }
        };
        let Some(val) = obj.get("val").and_then(|v| v.as_i64()) else {
            let _ = write_error(stream, 400, "Missing 'val'");
            return;
        };
        let mut reg = state.registry.write().unwrap();
        let Some(real_key) = reg.resolve_key(q) else {
            let _ = write_error(stream, 404, "Pin not found");
            return;
        };
        let pin = &reg.pins[&real_key];
        if pin.shared_swd {
            let _ = write_error(stream, 409, "Use pulse for debug reset pin");
            return;
        }
        if pin.direction != "out" {
            let _ = write_error(stream, 409, "Refusing to drive input pin");
            return;
        }
        let bit = if val != 0 { 1u8 } else { 0u8 };
        if let Err(e) = SysfsGpio::write(pin.sysfs_gpio, bit) {
            let _ = write_error(stream, 500, &e);
            return;
        }
        if let Some(p) = reg.pins.get_mut(&real_key) {
            p.current_val = Some(bit as i64);
        }
        let mut out = BTreeMap::new();
        out.insert("status".into(), Json::Str("ok".into()));
        out.insert("pin".into(), Json::Str(real_key));
        out.insert("val".into(), Json::Int(bit as i64));
        let _ = write_json(stream, 200, &Json::Obj(out));
    }

    fn pulse_pin_entry(pin_key: &str, reg: &PinRegistry, ms: u64) -> Result<(), String> {
        let pin = reg.pins.get(pin_key).ok_or_else(|| "Pin not found".to_string())?;
        let clamped_ms = ms.clamp(1, 10_000);
        if let Some(base) = pin.hw_nrst_base() {
            if let Ok(mmio) = MmioRegion::open_devmem(base, 0x1000) {
                if let Ok(eng) = AxiSwdEngine::new(mmio) {
                    let _ = eng.set_nrst(true);
                    eng.trigger_nrst_pulse(clamped_ms as u16);
                    thread::sleep(Duration::from_millis(clamped_ms + 2));
                    return Ok(());
                }
            }
            SysfsGpio::set_direction(pin.sysfs_gpio, "low")?;
            thread::sleep(Duration::from_millis(clamped_ms));
            let _ = SysfsGpio::set_direction(pin.sysfs_gpio, "in");
            return Ok(());
        }
        if pin.shared_swd || pin.direction != "out" {
            return Err("Pin cannot be pulsed".into());
        }
        let assert_val = if pin.active_low { 0 } else { 1 };
        let release_val = if pin.active_low { 1 } else { 0 };
        SysfsGpio::write(pin.sysfs_gpio, assert_val)?;
        thread::sleep(Duration::from_millis(clamped_ms));
        SysfsGpio::write(pin.sysfs_gpio, release_val)?;
        Ok(())
    }

    fn handle_pin_pulse(stream: &mut TcpStream, state: &AppState, q: &str, body: &[u8]) {
        let obj = match parse_json_obj(body) {
            Ok(m) => m,
            Err((c, m)) => {
                let _ = write_error(stream, c, &m);
                return;
            }
        };
        let ms = obj.get("ms").and_then(|v| v.as_i64()).unwrap_or(50).clamp(1, 10000) as u64;
        let reg = state.registry.read().unwrap();
        let Some(real_key) = reg.resolve_key(q) else {
            let _ = write_error(stream, 404, "Pin not found");
            return;
        };
        let pod_lock = reg.pins[&real_key].pod.clone();
        let _lease = if let Some(ref pod) = pod_lock {
            match ResourceLease::acquire(&[pod.as_str()]) {
                Ok(l) => Some(l),
                Err(e) => {
                    let _ = write_error(stream, 409, &e);
                    return;
                }
            }
        } else {
            None
        };
        if let Err(e) = pulse_pin_entry(&real_key, &reg, ms) {
            let _ = write_error(stream, 409, &e);
            return;
        }
        let mut out = BTreeMap::new();
        out.insert("status".into(), Json::Str("ok".into()));
        out.insert("pin".into(), Json::Str(real_key));
        let _ = write_json(stream, 200, &Json::Obj(out));
    }

    fn handle_prog_reset(stream: &mut TcpStream, state: &AppState, body: &[u8]) {
        let ms = parse_json_obj(body)
            .ok()
            .and_then(|m| m.get("ms").and_then(|v| v.as_i64()))
            .unwrap_or(50)
            .clamp(1, 10000) as u64;
        let _lease = match ResourceLease::acquire(&["pod1"]) {
            Ok(l) => l,
            Err(e) => {
                let _ = write_error(stream, 409, &e);
                return;
            }
        };
        let reg = state.registry.read().unwrap();
        let key = reg.resolve_key("nrst").unwrap_or_else(|| "nrst0".into());
        match pulse_pin_entry(&key, &reg, ms) {
            Ok(()) => {
                let mut m = BTreeMap::new();
                m.insert("status".into(), Json::Str("ok".into()));
                let _ = write_json(stream, 200, &Json::Obj(m));
            }
            Err(e) => {
                let _ = write_error(stream, 500, &e);
            }
        }
    }

    fn handle_prog_bootloader(stream: &mut TcpStream, state: &AppState) {
        let _lease = match ResourceLease::acquire(&["pod1"]) {
            Ok(l) => l,
            Err(e) => {
                let _ = write_error(stream, 409, &e);
                return;
            }
        };
        let reg = state.registry.read().unwrap();
        let Some(boot_key) = reg.resolve_key("boot0") else {
            let _ = write_error(stream, 409, "Assign role 'boot0' to a J4 GPIO first");
            return;
        };
        let boot_gpio = reg.pins[&boot_key].sysfs_gpio;
        let _ = SysfsGpio::set_direction(boot_gpio, "high");
        thread::sleep(Duration::from_millis(10));
        let nrst_key = reg.resolve_key("nrst").unwrap_or_else(|| "nrst0".into());
        let res = pulse_pin_entry(&nrst_key, &reg, 50);
        let _ = SysfsGpio::write(boot_gpio, 0);
        match res {
            Ok(()) => {
                let mut m = BTreeMap::new();
                m.insert("status".into(), Json::Str("ok".into()));
                let _ = write_json(stream, 200, &Json::Obj(m));
            }
            Err(e) => {
                let _ = write_error(stream, 500, &e);
            }
        }
    }

    fn handle_esp32_reset(stream: &mut TcpStream, state: &AppState, body: &[u8]) {
        let bootloader = parse_json_obj(body)
            .ok()
            .and_then(|m| m.get("bootloader").and_then(|v| v.as_bool()))
            .unwrap_or(false);
        let _lease = match ResourceLease::acquire(&["pod1"]) {
            Ok(l) => l,
            Err(e) => {
                let _ = write_error(stream, 409, &e);
                return;
            }
        };
        let reg = state.registry.read().unwrap();
        let nrst_key = reg.resolve_key("nrst").unwrap_or_else(|| "nrst0".into());
        let boot_pin = reg.resolve_key("boot0").or_else(|| reg.resolve_key("io0"));
        if bootloader {
            if let Some(ref bk) = boot_pin {
                let _ = SysfsGpio::set_direction(reg.pins[bk].sysfs_gpio, "low");
                thread::sleep(Duration::from_millis(10));
            }
        }
        let res = pulse_pin_entry(&nrst_key, &reg, 50);
        if bootloader {
            if let Some(ref bk) = boot_pin {
                let _ = SysfsGpio::write(reg.pins[bk].sysfs_gpio, 1);
            }
        }
        match res {
            Ok(()) => {
                let mut m = BTreeMap::new();
                m.insert("status".into(), Json::Str("ok".into()));
                let _ = write_json(stream, 200, &Json::Obj(m));
            }
            Err(e) => {
                let _ = write_error(stream, 500, &e);
            }
        }
    }

    fn handle_serial_send(stream: &mut TcpStream, body: &[u8]) {
        let obj = match parse_json_obj(body) {
            Ok(m) => m,
            Err((c, m)) => {
                let _ = write_error(stream, c, &m);
                return;
            }
        };
        let ch = obj.get("channel").and_then(|v| v.as_i64()).unwrap_or(-1);
        if ch != 0 && ch != 1 {
            let _ = write_error(stream, 400, "Invalid channel (must be 0 or 1)");
            return;
        }
        let text = obj.get("text").and_then(|v| v.as_str()).unwrap_or("");
        let port = if ch == 0 { 2000 } else { 2001 };
        let res_name = if ch == 0 { "uart0" } else { "uart1" };
        let _lease = match ResourceLease::acquire(&[res_name]) {
            Ok(l) => l,
            Err(e) => {
                let _ = write_error(stream, 409, &e);
                return;
            }
        };
        let addr = format!("127.0.0.1:{}", port).parse().unwrap();
        let Ok(mut sock) = TcpStream::connect_timeout(&addr, Duration::from_millis(500)) else {
            let _ = write_error(stream, 503, "UART bridge unavailable");
            return;
        };
        if let Err(e) = sock.write_all(text.as_bytes()) {
            let _ = write_error(stream, 500, &format!("UART send failed: {}", e));
            return;
        }
        let mut out = BTreeMap::new();
        out.insert("status".into(), Json::Str("ok".into()));
        out.insert("bytes".into(), Json::Int(text.len() as i64));
        let _ = write_json(stream, 200, &Json::Obj(out));
    }

    fn handle_serial_sse(stream: &mut TcpStream, req: &HttpRequest) {
        let ch = req
            .query
            .get("channel")
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|&c| c == 0 || c == 1);
        let Some(ch) = ch else {
            let _ = write_error(stream, 400, "Invalid channel");
            return;
        };
        let port = if ch == 0 { 2000 } else { 2001 };
        let addr = format!("127.0.0.1:{}", port).parse().unwrap();
        let Ok(mut uart_sock) = TcpStream::connect_timeout(&addr, Duration::from_millis(500)) else {
            let _ = write_error(stream, 503, "UART bridge unavailable");
            return;
        };
        let _ = uart_sock.set_read_timeout(Some(Duration::from_secs(10)));
        if start_sse(stream).is_err() {
            return;
        }
        let mut buf = [0u8; 2048];
        while RUNNING.load(Ordering::SeqCst) {
            match uart_sock.read(&mut buf) {
                Ok(0) => {
                    let mut m = BTreeMap::new();
                    m.insert("error".into(), Json::Str("Serial connection closed".into()));
                    let _ = stream.write_all(&format_sse_data(&Json::Obj(m)));
                    break;
                }
                Ok(n) => {
                    let text = String::from_utf8_lossy(&buf[..n]).to_string();
                    let mut m = BTreeMap::new();
                    m.insert("text".into(), Json::Str(text));
                    if stream.write_all(&format_sse_data(&Json::Obj(m))).is_err()
                        || stream.flush().is_err()
                    {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => {
                    if stream.write_all(b": keepalive\n\n").is_err() || stream.flush().is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    }

    fn handle_log_sse(stream: &mut TcpStream, state: &AppState) {
        if start_sse(stream).is_err() {
            return;
        }
        let mut cursor = 0u64;
        loop {
            let batch = {
                let mut g = state.logs.inner.lock().unwrap();
                while g.0 == cursor && RUNNING.load(Ordering::SeqCst) {
                    let (ng, res) = state.logs.cv.wait_timeout(g, Duration::from_secs(15)).unwrap();
                    g = ng;
                    if res.timed_out() {
                        break;
                    }
                }
                if !RUNNING.load(Ordering::SeqCst) {
                    return;
                }
                let count = (g.0 - cursor).min(g.1.len() as u64) as usize;
                let lines: Vec<String> = g.1.iter().skip(g.1.len() - count).cloned().collect();
                cursor = g.0;
                lines
            };
            if batch.is_empty() {
                if stream.write_all(b": keepalive\n\n").is_err() || stream.flush().is_err() {
                    break;
                }
            } else {
                for line in batch {
                    let mut m = BTreeMap::new();
                    m.insert("text".into(), Json::Str(line));
                    if stream.write_all(&format_sse_data(&Json::Obj(m))).is_err() {
                        return;
                    }
                }
                if stream.flush().is_err() {
                    break;
                }
            }
        }
    }

    fn handle_upload(stream: &mut TcpStream, req: &HttpRequest) {
        let ctype = req
            .headers
            .get("content-type")
            .map(|s| s.as_str())
            .unwrap_or("");
        let (fname, data) = if ctype.starts_with("application/octet-stream") {
            let clean = req
                .headers
                .get("x-filename")
                .map(|s| s.rsplit(['/', '\\']).next().unwrap_or("firmware.bin").to_string())
                .unwrap_or_else(|| "firmware.bin".into());
            (clean, req.body.clone())
        } else {
            match extract_multipart_file(ctype, &req.body) {
                Ok(v) => v,
                Err(e) => {
                    let _ = write_error(stream, 400, &e);
                    return;
                }
            }
        };
        if data.is_empty() || data.len() > 16 * 1024 * 1024 {
            let _ = write_error(stream, 400, "Firmware must be 1 byte..16 MiB");
            return;
        }
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let dest = Path::new(UPLOAD_DIR).join(format!("{}_{}", ts, fname));
        if let Err(e) = fs::write(&dest, &data) {
            let _ = write_error(stream, 500, &format!("Write failed: {}", e));
            return;
        }
        let mut out = BTreeMap::new();
        out.insert("status".into(), Json::Str("ok".into()));
        out.insert("path".into(), Json::Str(dest.to_string_lossy().into_owned()));
        out.insert("size".into(), Json::Int(data.len() as i64));
        let _ = write_json(stream, 200, &Json::Obj(out));
    }

    fn send_uart_ctrl(cmd: &str, ch: u8) {
        if let Ok(mut sock) = UnixStream::connect(UART_CTRL_SOCK) {
            let msg = format!("{{\"ch\":{},\"cmd\":\"{}\"}}\n", ch, cmd);
            let _ = sock.write_all(msg.as_bytes());
        }
    }

    fn handle_flash(stream: &mut TcpStream, state: &Arc<AppState>, body: &[u8]) {
        let obj = match parse_json_obj(body) {
            Ok(m) => m,
            Err((c, m)) => {
                let _ = write_error(stream, c, &m);
                return;
            }
        };
        let engine = obj.get("engine").and_then(|v| v.as_str()).unwrap_or("stm32_uart").to_string();
        let filename = obj.get("filename").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let address = obj.get("address").and_then(|v| v.as_str()).unwrap_or("0x08000000").to_string();
        let baud = obj.get("baud").and_then(|v| v.as_i64()).unwrap_or(115200).clamp(9600, 921600);
        let verify = obj.get("verify").and_then(|v| v.as_bool()).unwrap_or(true);
        let reset_after = obj.get("reset_after").and_then(|v| v.as_bool()).unwrap_or(true);

        if !filename.starts_with(UPLOAD_DIR) || !Path::new(&filename).exists() {
            let _ = write_error(stream, 400, "Uploaded file not found");
            return;
        }
        {
            let mut busy = state.flash_busy.lock().unwrap();
            if *busy {
                let _ = write_error(stream, 409, "Flash already in progress");
                return;
            }
            *busy = true;
        }

        let st = Arc::clone(state);
        thread::spawn(move || {
            let _lease = ResourceLease::acquire(&["pod1", "uart0"]);
            send_uart_ctrl("pause", 0);
            thread::sleep(Duration::from_millis(50));
            st.logs.emit(format!("Starting {} flash at {} ({} baud)...", engine, address, baud));

            let mut cmd = if engine == "esp32_uart" {
                let mut c = Command::new("esptool.py");
                c.args(["--port", "/dev/ttyPS1", "--baud", &baud.to_string(), "write_flash", &address, &filename]);
                c
            } else {
                let mut c = Command::new("stm32flash");
                c.args(["-b", &baud.to_string(), "-w", &filename]);
                if verify {
                    c.arg("-v");
                }
                if reset_after {
                    c.arg("-g").arg(&address);
                }
                c.args(["-S", &address, "/dev/ttyPS1"]);
                c
            };
            cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

            match cmd.spawn() {
                Ok(mut child) => {
                    if let Some(stdout) = child.stdout.take() {
                        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                            st.logs.emit(line);
                        }
                    }
                    let rc = child.wait().map(|s| s.code().unwrap_or(-1)).unwrap_or(-1);
                    st.logs.emit(format!("Flash finished with exit code {}", rc));
                }
                Err(e) => {
                    st.logs.emit(format!("Failed to launch flasher: {}", e));
                }
            }
            send_uart_ctrl("resume", 0);
            *st.flash_busy.lock().unwrap() = false;
        });

        let mut out = BTreeMap::new();
        out.insert("status".into(), Json::Str("started".into()));
        let _ = write_json(stream, 202, &Json::Obj(out));
    }
}

#[cfg(not(unix))]
mod runtime {
    pub fn run() -> i32 {
        eprintln!("t9-io-daemon runs on Zynq Linux target only");
        1
    }
}

fn main() {
    std::process::exit(runtime::run());
}
