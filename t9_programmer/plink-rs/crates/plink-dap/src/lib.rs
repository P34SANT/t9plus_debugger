use plink_hal::json::Json;
use plink_hal::mmio::RegBus;
use plink_hal::swd::{
    AxiSwdEngine, BatchItem, SWD_TRANSFER_ERROR, SWD_TRANSFER_FAULT, SWD_TRANSFER_OK,
    SWD_TRANSFER_WAIT,
};
use std::collections::BTreeMap;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

pub const DAP_PACKET_SIZE: usize = 1024;
pub const DAP_PACKET_COUNT: u8 = 8;

pub const ID_DAP_INFO: u8 = 0x00;
pub const ID_DAP_HOST_STATUS: u8 = 0x01;
pub const ID_DAP_CONNECT: u8 = 0x02;
pub const ID_DAP_DISCONNECT: u8 = 0x03;
pub const ID_DAP_TRANSFER_CONFIGURE: u8 = 0x04;
pub const ID_DAP_TRANSFER: u8 = 0x05;
pub const ID_DAP_TRANSFER_BLOCK: u8 = 0x06;
pub const ID_DAP_TRANSFER_ABORT: u8 = 0x07;
pub const ID_DAP_WRITE_ABORT: u8 = 0x08;
pub const ID_DAP_DELAY: u8 = 0x09;
pub const ID_DAP_RESET_TARGET: u8 = 0x0A;
pub const ID_DAP_SWJ_PINS: u8 = 0x10;
pub const ID_DAP_SWJ_CLOCK: u8 = 0x11;
pub const ID_DAP_SWJ_SEQUENCE: u8 = 0x12;
pub const ID_DAP_SWD_CONFIGURE: u8 = 0x13;
pub const ID_DAP_SWD_SEQUENCE: u8 = 0x1D;
pub const ID_DAP_QUEUE_COMMANDS: u8 = 0x7E;
pub const ID_DAP_EXECUTE_COMMANDS: u8 = 0x7F;
pub const ID_DAP_INVALID: u8 = 0xFF;

pub const DAP_OK: u8 = 0x00;
pub const DAP_ERROR: u8 = 0xFF;
pub const DAP_PORT_DISABLED: u8 = 0;
pub const DAP_PORT_SWD: u8 = 1;

const DAP_TRANSFER_AP_N_DP: u8 = 1 << 0;
const DAP_TRANSFER_R_N_W: u8 = 1 << 1;
const DAP_TRANSFER_MATCH_VALUE: u8 = 1 << 4;
const DAP_TRANSFER_MATCH_MASK: u8 = 1 << 5;
const DAP_TRANSFER_MISMATCH: u8 = 1 << 4;

const SWD_DP_W_ABORT: u8 = 0x00;
const SWD_DP_R_RDBUFF: u8 = 0x0E;

#[derive(Debug, Clone, Copy)]
pub struct PodConfig {
    pub index: usize,
    pub hw_base: u32,
    pub product: &'static str,
    pub serial: &'static str,
}

#[derive(Debug, Default, Clone)]
pub struct DapMetrics {
    pub swd_attempts: u64,
    pub swd_waits: u64,
    pub swd_faults: u64,
    pub swd_errors: u64,
    pub batches_run: u64,
    pub batch_items: u64,
    pub hw_wait_retries: u64,
    pub auto_derates: u64,
    pub usb_rx_packets: u64,
    pub usb_tx_packets: u64,
    pub buf_errors: u64,
}

#[derive(Debug, Clone, Copy)]
struct ParsedTransferOp {
    req: u8,
    word: u32,
}

pub fn validate_single_command(data: &[u8]) -> Option<usize> {
    if data.is_empty() || data.len() > DAP_PACKET_SIZE {
        return None;
    }
    let need = match data[0] {
        ID_DAP_INFO | ID_DAP_CONNECT | ID_DAP_SWD_CONFIGURE => 2,
        ID_DAP_HOST_STATUS | ID_DAP_DELAY => 3,
        ID_DAP_DISCONNECT | ID_DAP_TRANSFER_ABORT | ID_DAP_RESET_TARGET => 1,
        ID_DAP_TRANSFER_CONFIGURE | ID_DAP_WRITE_ABORT => 6,
        ID_DAP_SWJ_PINS => 7,
        ID_DAP_SWJ_CLOCK => 5,
        ID_DAP_SWJ_SEQUENCE => {
            if data.len() < 2 {
                return None;
            }
            let bits = if data[1] == 0 { 256 } else { data[1] as usize };
            let total = 2 + bits.div_ceil(8);
            return if data.len() >= total { Some(total) } else { None };
        }
        ID_DAP_TRANSFER => {
            if data.len() < 3 {
                return None;
            }
            let mut pos = 3usize;
            let mut resp_len = 3usize;
            for _ in 0..data[2] {
                if pos >= data.len() {
                    return None;
                }
                let r = data[pos];
                pos += 1;
                if (r & DAP_TRANSFER_R_N_W) == 0 || (r & DAP_TRANSFER_MATCH_VALUE) != 0 {
                    pos += 4;
                } else {
                    resp_len += 4;
                }
                if pos > data.len() || resp_len > DAP_PACKET_SIZE {
                    return None;
                }
            }
            return Some(pos);
        }
        ID_DAP_TRANSFER_BLOCK => {
            if data.len() < 5 {
                return None;
            }
            let count = u16::from_le_bytes([data[2], data[3]]) as usize;
            if (data[4] & DAP_TRANSFER_R_N_W) != 0 {
                let max_reads = (DAP_PACKET_SIZE - 4) / 4; // 255 reads at 1024 B packet size
                if count > max_reads {
                    return None;
                }
                return Some(5);
            } else {
                let max_writes = (DAP_PACKET_SIZE - 5) / 4; // 254 writes at 1024 B packet size
                let total = 5 + count * 4;
                if count > max_writes || data.len() < total {
                    return None;
                }
                return Some(total);
            }
        }
        ID_DAP_SWD_SEQUENCE => {
            if data.len() < 2 {
                return None;
            }
            let mut pos = 2usize;
            let mut resp_len = 2usize;
            for _ in 0..data[1] {
                if pos >= data.len() {
                    return None;
                }
                let info = data[pos];
                pos += 1;
                let bits = if (info & 0x3F) == 0 {
                    64usize
                } else {
                    (info & 0x3F) as usize
                };
                let bytes = bits.div_ceil(8);
                if (info & 0x80) != 0 {
                    resp_len += bytes;
                } else {
                    pos += bytes;
                }
                if pos > data.len() || resp_len > DAP_PACKET_SIZE {
                    return None;
                }
            }
            return Some(pos);
        }
        ID_DAP_QUEUE_COMMANDS | ID_DAP_EXECUTE_COMMANDS => 2,
        _ => return Some(1),
    };
    if data.len() >= need {
        Some(need)
    } else {
        None
    }
}

pub struct DapProcessor<B: RegBus> {
    pub cfg: PodConfig,
    pub engine: AxiSwdEngine<B>,
    pub metrics: DapMetrics,
    connected_port: u8,
    idle_cycles: u8,
    wait_retry: u16,
    match_retry: u16,
    match_mask: u32,
    turnaround: u8,
    data_phase: bool,
    pin_override: bool,
    ov_swclk: bool,
    ov_swdio: bool,
    abort_pending: bool,
    host_connected: bool,
    host_running: bool,
    consecutive_proto_errors: u8,
}

impl<B: RegBus> DapProcessor<B> {
    pub fn new(cfg: PodConfig, engine: AxiSwdEngine<B>) -> Self {
        Self {
            cfg,
            engine,
            metrics: DapMetrics::default(),
            connected_port: DAP_PORT_DISABLED,
            idle_cycles: 0,
            wait_retry: 100,
            match_retry: 100,
            match_mask: 0xFFFF_FFFF,
            turnaround: 1,
            data_phase: false,
            pin_override: false,
            ov_swclk: true,
            ov_swdio: true,
            abort_pending: false,
            host_connected: false,
            host_running: false,
            consecutive_proto_errors: 0,
        }
    }

    pub fn apply_cached_config(
        &mut self,
        clock_hz: u32,
        idle_cycles: u8,
        wait_retry: u16,
        match_retry: u16,
        turnaround: u8,
        data_phase: bool,
    ) {
        if clock_hz > 0 {
            self.engine.set_clock(clock_hz);
        }
        self.idle_cycles = idle_cycles;
        self.wait_retry = wait_retry;
        self.match_retry = match_retry;
        self.turnaround = turnaround.clamp(1, 4);
        self.data_phase = data_phase;
    }

    pub fn is_connected(&self) -> bool {
        self.connected_port != DAP_PORT_DISABLED
    }

    pub fn close_session(&mut self) {
        self.engine.release_pins();
        self.pin_override = false;
        self.connected_port = DAP_PORT_DISABLED;
        self.host_connected = false;
        self.host_running = false;
    }

    pub fn notify_abort(&mut self) {
        self.abort_pending = true;
    }

    pub fn process_packet(&mut self, req: &[u8]) -> Vec<u8> {
        self.metrics.usb_rx_packets += 1;
        if req.is_empty() || req.len() > DAP_PACKET_SIZE {
            self.metrics.buf_errors += 1;
            self.metrics.usb_tx_packets += 1;
            return vec![ID_DAP_INVALID];
        }

        if matches!(req[0], ID_DAP_EXECUTE_COMMANDS | ID_DAP_QUEUE_COMMANDS) {
            let out = self.process_compound(req);
            self.metrics.usb_tx_packets += 1;
            return out;
        }

        let mut resp = Vec::with_capacity(64);
        let Some(_) = validate_single_command(req) else {
            self.metrics.buf_errors += 1;
            self.metrics.usb_tx_packets += 1;
            return vec![req[0], DAP_ERROR];
        };
        self.execute_one(req, &mut resp);
        self.metrics.usb_tx_packets += 1;
        resp
    }

    fn process_compound(&mut self, req: &[u8]) -> Vec<u8> {
        if req.len() < 2 {
            self.metrics.buf_errors += 1;
            return vec![req[0], 0];
        }
        let cmd_id = req[0];
        let count = req[1];
        let mut resp = Vec::with_capacity(DAP_PACKET_SIZE);
        resp.push(cmd_id);
        resp.push(0);

        let mut pos = 2usize;
        let mut completed = 0u8;
        for _ in 0..count {
            if pos >= req.len() {
                break;
            }
            let Some(consumed) = validate_single_command(&req[pos..]) else {
                self.metrics.buf_errors += 1;
                break;
            };
            let mut sub_resp = Vec::with_capacity(64);
            self.execute_one(&req[pos..pos + consumed], &mut sub_resp);
            if resp.len() + sub_resp.len() > DAP_PACKET_SIZE {
                self.metrics.buf_errors += 1;
                break;
            }
            resp.extend_from_slice(&sub_resp);
            pos += consumed;
            completed += 1;
        }
        resp[1] = completed;
        resp
    }

    fn effective_idle(&self) -> u8 {
        self.engine.recommended_idle(self.idle_cycles)
    }

    fn exit_override_if_active(&mut self) {
        if self.pin_override {
            self.engine.exit_override_to_hw();
            self.pin_override = false;
        }
    }

    fn execute_one(&mut self, req: &[u8], resp: &mut Vec<u8>) {
        if self.connected_port != DAP_PORT_DISABLED {
            self.engine.kick_watchdog();
        }
        match req[0] {
            ID_DAP_INFO => self.cmd_info(req[1], resp),
            ID_DAP_HOST_STATUS => {
                match req[1] {
                    0 => self.host_connected = req[2] != 0,
                    1 => self.host_running = req[2] != 0,
                    _ => {}
                }
                self.engine.set_prog_hint(self.host_running);
                resp.extend_from_slice(&[ID_DAP_HOST_STATUS, DAP_OK]);
            }
            ID_DAP_CONNECT => {
                if req[1] == 0 || req[1] == DAP_PORT_SWD {
                    self.connected_port = DAP_PORT_SWD;
                    self.abort_pending = false;
                    self.engine.set_nrst(true);
                    self.engine.exit_override_to_hw();
                    self.engine.enable_watchdog(5_000);
                    self.pin_override = false;
                    resp.extend_from_slice(&[ID_DAP_CONNECT, DAP_PORT_SWD]);
                } else {
                    self.connected_port = DAP_PORT_DISABLED;
                    self.engine.release_pins();
                    resp.extend_from_slice(&[ID_DAP_CONNECT, DAP_PORT_DISABLED]);
                }
            }
            ID_DAP_DISCONNECT => {
                self.close_session();
                resp.extend_from_slice(&[ID_DAP_DISCONNECT, DAP_OK]);
            }
            ID_DAP_TRANSFER_CONFIGURE => {
                self.idle_cycles = req[1];
                self.wait_retry = u16::from_le_bytes([req[2], req[3]]);
                self.match_retry = u16::from_le_bytes([req[4], req[5]]);
                resp.extend_from_slice(&[ID_DAP_TRANSFER_CONFIGURE, DAP_OK]);
            }
            ID_DAP_TRANSFER => self.cmd_transfer(req, resp),
            ID_DAP_TRANSFER_BLOCK => self.cmd_transfer_block(req, resp),
            ID_DAP_TRANSFER_ABORT => {
                self.abort_pending = true;
                resp.extend_from_slice(&[ID_DAP_TRANSFER_ABORT, DAP_OK]);
            }
            ID_DAP_WRITE_ABORT => {
                if self.connected_port == DAP_PORT_SWD {
                    self.exit_override_if_active();
                    let mut abort_val = u32::from_le_bytes([req[2], req[3], req[4], req[5]]);
                    let idle = self.effective_idle();
                    let _ = self.engine.transfer(
                        SWD_DP_W_ABORT,
                        &mut abort_val,
                        idle,
                        self.turnaround,
                        self.data_phase,
                    );
                    resp.extend_from_slice(&[ID_DAP_WRITE_ABORT, DAP_OK]);
                } else {
                    resp.extend_from_slice(&[ID_DAP_WRITE_ABORT, DAP_ERROR]);
                }
            }
            ID_DAP_DELAY => {
                let us = u16::from_le_bytes([req[1], req[2]]) as u64;
                thread::sleep(Duration::from_micros(us));
                resp.extend_from_slice(&[ID_DAP_DELAY, DAP_OK]);
            }
            ID_DAP_RESET_TARGET => {
                // Hardware open-drain nRST sequencer pulse (10 ms low + release settle)
                self.engine.trigger_nrst_pulse(10);
                thread::sleep(Duration::from_millis(12));
                resp.extend_from_slice(&[ID_DAP_RESET_TARGET, DAP_OK, 1]);
            }
            ID_DAP_SWJ_PINS => self.cmd_swj_pins(req, resp),
            ID_DAP_SWJ_CLOCK => {
                let hz = u32::from_le_bytes([req[1], req[2], req[3], req[4]]);
                if hz == 0 {
                    resp.extend_from_slice(&[ID_DAP_SWJ_CLOCK, DAP_ERROR]);
                } else {
                    self.engine.set_clock(hz);
                    resp.extend_from_slice(&[ID_DAP_SWJ_CLOCK, DAP_OK]);
                }
            }
            ID_DAP_SWJ_SEQUENCE => self.cmd_swj_sequence(req, resp),
            ID_DAP_SWD_CONFIGURE => {
                let cfg = req[1];
                self.turnaround = (cfg & 0x03) + 1;
                self.data_phase = (cfg & 0x04) != 0;
                resp.extend_from_slice(&[ID_DAP_SWD_CONFIGURE, DAP_OK]);
            }
            ID_DAP_SWD_SEQUENCE => self.cmd_swd_sequence(req, resp),
            other => resp.extend_from_slice(&[other, DAP_ERROR]),
        }
    }

    fn cmd_info(&self, id: u8, resp: &mut Vec<u8>) {
        resp.push(ID_DAP_INFO);
        match id {
            0x01 => push_cstr_info(resp, "Plink"),
            0x02 => push_cstr_info(resp, self.cfg.product),
            0x03 => push_cstr_info(resp, self.cfg.serial),
            0x04 => push_cstr_info(resp, "2.1.0"),
            0x09 => push_cstr_info(resp, "0.4.0"),
            0xF0 => {
                // SWD (bit 0) + Atomic Commands (bit 4). No SWO, no JTAG.
                resp.push(1);
                resp.push(0x11);
            }
            0xFE => {
                resp.push(1);
                resp.push(DAP_PACKET_COUNT);
            }
            0xFF => {
                let bytes = (DAP_PACKET_SIZE as u16).to_le_bytes();
                resp.push(2);
                resp.extend_from_slice(&bytes);
            }
            _ => {
                resp.push(0);
            }
        }
    }

    fn cmd_swj_pins(&mut self, req: &[u8], resp: &mut Vec<u8>) {
        let out = req[1];
        let select = req[2];
        let wait_us = u32::from_le_bytes([req[3], req[4], req[5], req[6]]).min(3_000_000);

        if (select & 0x80) != 0 {
            self.engine.set_nrst((out & 0x80) != 0);
        }
        if (select & 0x03) != 0 {
            let (cur_clk, cur_dio, _) = self.engine.read_pins();
            let mut clk = if self.pin_override { self.ov_swclk } else { cur_clk };
            let mut dio = if self.pin_override { self.ov_swdio } else { cur_dio };
            if (select & 0x01) != 0 {
                clk = (out & 0x01) != 0;
            }
            if (select & 0x02) != 0 {
                dio = (out & 0x02) != 0;
            }
            self.ov_swclk = clk;
            self.ov_swdio = dio;
            self.pin_override = true;
            self.engine.set_pin_override(true, clk, dio, false);
        }

        let start = Instant::now();
        let deadline = Duration::from_micros(wait_us as u64);
        let mask_relevant = select & 0x83;
        let cur_byte = loop {
            let (clk, dio, nrst) = self.engine.read_pins();
            let val = (if clk { 0x01 } else { 0 })
                | (if dio { 0x02 } else { 0 })
                | (if nrst { 0x80 } else { 0 });
            if mask_relevant == 0 || (val & mask_relevant) == (out & mask_relevant) {
                break val;
            }
            if start.elapsed() >= deadline {
                break val;
            }
            thread::sleep(Duration::from_micros(50));
        };
        resp.extend_from_slice(&[ID_DAP_SWJ_PINS, cur_byte]);
    }

    fn cmd_swj_sequence(&mut self, req: &[u8], resp: &mut Vec<u8>) {
        self.exit_override_if_active();
        let total_bits = if req[1] == 0 { 256usize } else { req[1] as usize };
        let payload = &req[2..];

        let mut items = Vec::with_capacity(8);
        let mut bit_off = 0usize;
        while bit_off < total_bits {
            let chunk = (total_bits - bit_off).min(32);
            let mut word = 0u32;
            for b in 0..chunk {
                let g = bit_off + b;
                let byte_val = payload[g / 8];
                if ((byte_val >> (g & 7)) & 1) != 0 {
                    word |= 1u32 << b;
                }
            }
            items.push(BatchItem {
                req: 0,
                wdata: word,
                push_rx: false,
                raw_mode: true,
                raw_len: chunk as u8,
            });
            bit_off += chunk;
        }

        let idle = self.effective_idle();
        let mut rx_unused = Vec::new();
        match self
            .engine
            .run_batch(&items, idle, 0, self.turnaround, self.data_phase, &mut rx_unused)
        {
            Ok(_) => {
                self.metrics.batches_run += 1;
                self.metrics.batch_items += items.len() as u64;
                resp.extend_from_slice(&[ID_DAP_SWJ_SEQUENCE, DAP_OK]);
            }
            Err(_) => resp.extend_from_slice(&[ID_DAP_SWJ_SEQUENCE, DAP_ERROR]),
        }
    }

    fn cmd_swd_sequence(&mut self, req: &[u8], resp: &mut Vec<u8>) {
        self.exit_override_if_active();
        let count = req[1];
        resp.push(ID_DAP_SWD_SEQUENCE);
        resp.push(DAP_OK);

        let mut pos = 2usize;
        for _ in 0..count {
            let info = req[pos];
            pos += 1;
            let total_bits = if (info & 0x3F) == 0 {
                64usize
            } else {
                (info & 0x3F) as usize
            };
            let is_input = (info & 0x80) != 0;
            let n_bytes = total_bits.div_ceil(8);

            if is_input {
                let start_resp = resp.len();
                resp.resize(start_resp + n_bytes, 0);
                let mut done = 0usize;
                while done < total_bits {
                    let chunk = (total_bits - done).min(32);
                    let mut word = 0u32;
                    if self.engine.raw(&mut word, chunk as u8, true).is_err() {
                        resp[1] = DAP_ERROR;
                        return;
                    }
                    for b in 0..chunk {
                        let g = done + b;
                        if ((word >> b) & 1) != 0 {
                            resp[start_resp + (g / 8)] |= 1u8 << (g & 7);
                        }
                    }
                    done += chunk;
                }
            } else {
                let data = &req[pos..pos + n_bytes];
                pos += n_bytes;
                let mut done = 0usize;
                while done < total_bits {
                    let chunk = (total_bits - done).min(32);
                    let mut word = 0u32;
                    for b in 0..chunk {
                        let g = done + b;
                        if ((data[g / 8] >> (g & 7)) & 1) != 0 {
                            word |= 1u32 << b;
                        }
                    }
                    if self.engine.raw(&mut word, chunk as u8, false).is_err() {
                        resp[1] = DAP_ERROR;
                        return;
                    }
                    done += chunk;
                }
            }
        }
    }

    fn cmd_transfer(&mut self, req: &[u8], resp: &mut Vec<u8>) {
        if self.connected_port != DAP_PORT_SWD {
            resp.extend_from_slice(&[ID_DAP_TRANSFER, 0, DAP_ERROR]);
            return;
        }
        self.exit_override_if_active();
        let count = req[2] as usize;
        if count == 0 {
            resp.extend_from_slice(&[ID_DAP_TRANSFER, 0, 0]);
            return;
        }

        let mut ops = Vec::with_capacity(count);
        let mut pos = 3usize;
        let mut has_match = false;
        for _ in 0..count {
            let r = req[pos];
            pos += 1;
            if (r & (DAP_TRANSFER_MATCH_VALUE | DAP_TRANSFER_MATCH_MASK)) != 0 {
                has_match = true;
            }
            let w = if (r & DAP_TRANSFER_R_N_W) == 0 || (r & DAP_TRANSFER_MATCH_VALUE) != 0 {
                let v = u32::from_le_bytes([req[pos], req[pos + 1], req[pos + 2], req[pos + 3]]);
                pos += 4;
                v
            } else {
                0
            };
            ops.push(ParsedTransferOp { req: r, word: w });
        }

        if has_match {
            self.execute_transfer_with_match(&ops, resp);
            return;
        }

        let mut batch = Vec::with_capacity(count + 2);
        let mut op_done = Vec::with_capacity(count + 2);
        let mut posted = false;
        let mut completed_ops = 0usize;

        for op in &ops {
            let is_ap = (op.req & DAP_TRANSFER_AP_N_DP) != 0;
            let is_read = (op.req & DAP_TRANSFER_R_N_W) != 0;
            if is_ap && is_read {
                if posted {
                    completed_ops += 1;
                    batch.push(BatchItem {
                        req: op.req & 0x0F,
                        wdata: 0,
                        push_rx: true,
                        raw_mode: false,
                        raw_len: 32,
                    });
                    op_done.push(completed_ops);
                } else {
                    batch.push(BatchItem {
                        req: op.req & 0x0F,
                        wdata: 0,
                        push_rx: false,
                        raw_mode: false,
                        raw_len: 32,
                    });
                    op_done.push(completed_ops);
                    posted = true;
                }
            } else if is_read {
                if posted {
                    posted = false;
                    completed_ops += 1;
                    batch.push(BatchItem {
                        req: SWD_DP_R_RDBUFF,
                        wdata: 0,
                        push_rx: true,
                        raw_mode: false,
                        raw_len: 32,
                    });
                    op_done.push(completed_ops);
                }
                completed_ops += 1;
                batch.push(BatchItem {
                    req: op.req & 0x0F,
                    wdata: 0,
                    push_rx: true,
                    raw_mode: false,
                    raw_len: 32,
                });
                op_done.push(completed_ops);
            } else {
                if posted {
                    posted = false;
                    completed_ops += 1;
                    batch.push(BatchItem {
                        req: SWD_DP_R_RDBUFF,
                        wdata: 0,
                        push_rx: true,
                        raw_mode: false,
                        raw_len: 32,
                    });
                    op_done.push(completed_ops);
                }
                completed_ops += 1;
                batch.push(BatchItem {
                    req: op.req & 0x0F,
                    wdata: op.word,
                    push_rx: false,
                    raw_mode: false,
                    raw_len: 32,
                });
                op_done.push(completed_ops);
            }
        }
        if posted {
            completed_ops += 1;
            batch.push(BatchItem {
                req: SWD_DP_R_RDBUFF,
                wdata: 0,
                push_rx: true,
                raw_mode: false,
                raw_len: 32,
            });
            op_done.push(completed_ops);
        }

        let (exec_total, ack, rx_words) = self.run_batch_with_wait_budget(&batch);
        self.record_ack_stats(exec_total, ack);

        let reported_ops = if exec_total == 0 {
            0
        } else {
            op_done[(exec_total - 1).min(op_done.len() - 1)]
        };

        resp.push(ID_DAP_TRANSFER);
        resp.push(reported_ops as u8);
        resp.push(ack);
        for w in rx_words {
            resp.extend_from_slice(&w.to_le_bytes());
        }
    }

    fn cmd_transfer_block(&mut self, req: &[u8], resp: &mut Vec<u8>) {
        if self.connected_port != DAP_PORT_SWD {
            resp.extend_from_slice(&[ID_DAP_TRANSFER_BLOCK, 0, 0, DAP_ERROR]);
            return;
        }
        self.exit_override_if_active();
        let count = u16::from_le_bytes([req[2], req[3]]) as usize;
        let xfer_req = req[4] & 0x0F;
        if count == 0 {
            resp.extend_from_slice(&[ID_DAP_TRANSFER_BLOCK, 0, 0, 0]);
            return;
        }

        let is_read = (xfer_req & DAP_TRANSFER_R_N_W) != 0;
        let is_ap = (xfer_req & DAP_TRANSFER_AP_N_DP) != 0;
        let mut batch = Vec::with_capacity(count + 1);
        let mut op_done = Vec::with_capacity(count + 1);

        if is_read {
            if is_ap {
                batch.push(BatchItem {
                    req: xfer_req,
                    wdata: 0,
                    push_rx: false,
                    raw_mode: false,
                    raw_len: 32,
                });
                op_done.push(0usize);
                for i in 1..count {
                    batch.push(BatchItem {
                        req: xfer_req,
                        wdata: 0,
                        push_rx: true,
                        raw_mode: false,
                        raw_len: 32,
                    });
                    op_done.push(i);
                }
                batch.push(BatchItem {
                    req: SWD_DP_R_RDBUFF,
                    wdata: 0,
                    push_rx: true,
                    raw_mode: false,
                    raw_len: 32,
                });
                op_done.push(count);
            } else {
                for i in 0..count {
                    batch.push(BatchItem {
                        req: xfer_req,
                        wdata: 0,
                        push_rx: true,
                        raw_mode: false,
                        raw_len: 32,
                    });
                    op_done.push(i + 1);
                }
            }
        } else {
            for i in 0..count {
                let off = 5 + i * 4;
                let word = u32::from_le_bytes([req[off], req[off + 1], req[off + 2], req[off + 3]]);
                batch.push(BatchItem {
                    req: xfer_req,
                    wdata: word,
                    push_rx: false,
                    raw_mode: false,
                    raw_len: 32,
                });
                op_done.push(i + 1);
            }
        }

        let (exec_total, ack, rx_words) = self.run_batch_with_wait_budget(&batch);
        self.record_ack_stats(exec_total, ack);

        let reported = if exec_total == 0 {
            0
        } else {
            op_done[(exec_total - 1).min(op_done.len() - 1)] as u16
        };

        resp.push(ID_DAP_TRANSFER_BLOCK);
        resp.extend_from_slice(&reported.to_le_bytes());
        resp.push(ack);
        if is_read {
            for w in rx_words {
                resp.extend_from_slice(&w.to_le_bytes());
            }
        }
    }

    fn run_batch_with_wait_budget(&mut self, batch: &[BatchItem]) -> (usize, u8, Vec<u32>) {
        let mut cursor = 0usize;
        let mut remaining_waits = self.wait_retry as u32;
        let mut rx_all = Vec::with_capacity(batch.len());
        let mut final_ack = SWD_TRANSFER_OK;

        while cursor < batch.len() {
            if self.abort_pending {
                self.abort_pending = false;
                final_ack = SWD_TRANSFER_ERROR;
                break;
            }
            let hw_limit = remaining_waits.min(255) as u8;
            let idle = self.effective_idle();
            let chunk = (batch.len() - cursor).min(255);
            match self.engine.run_batch(
                &batch[cursor..cursor + chunk],
                idle,
                hw_limit,
                self.turnaround,
                self.data_phase,
                &mut rx_all,
            ) {
                Ok(res) => {
                    self.metrics.batches_run += 1;
                    self.metrics.batch_items += res.exec_count as u64;
                    self.metrics.hw_wait_retries += res.waits_total as u64;
                    cursor += res.exec_count as usize;
                    if !res.err {
                        if cursor >= batch.len() {
                            final_ack = SWD_TRANSFER_OK;
                            break;
                        }
                        continue;
                    }
                    if res.err_parity || !matches!(res.err_ack, 1 | 2 | 4) {
                        final_ack = SWD_TRANSFER_ERROR;
                        break;
                    }
                    if res.err_ack == SWD_TRANSFER_WAIT {
                        if remaining_waits > hw_limit as u32 {
                            remaining_waits -= hw_limit as u32;
                            continue;
                        }
                        final_ack = SWD_TRANSFER_WAIT;
                        break;
                    }
                    final_ack = res.err_ack;
                    break;
                }
                Err(_) => {
                    final_ack = SWD_TRANSFER_ERROR;
                    break;
                }
            }
        }
        (cursor, final_ack, rx_all)
    }

    fn swd_transfer_with_wait(&mut self, req: u8, data: &mut u32) -> u8 {
        let idle = self.effective_idle();
        let mut tries = 0u16;
        loop {
            if self.abort_pending {
                self.abort_pending = false;
                return SWD_TRANSFER_ERROR;
            }
            let ack = self
                .engine
                .transfer(req, data, idle, self.turnaround, self.data_phase);
            self.metrics.swd_attempts += 1;
            if ack != SWD_TRANSFER_WAIT {
                if ack == SWD_TRANSFER_OK {
                    self.consecutive_proto_errors = 0;
                } else if ack == SWD_TRANSFER_FAULT {
                    self.metrics.swd_faults += 1;
                } else if ack == SWD_TRANSFER_ERROR {
                    self.metrics.swd_errors += 1;
                    self.maybe_auto_derate();
                }
                return ack;
            }
            self.metrics.swd_waits += 1;
            if tries >= self.wait_retry {
                return SWD_TRANSFER_WAIT;
            }
            tries += 1;
        }
    }

    fn execute_transfer_with_match(&mut self, ops: &[ParsedTransferOp], resp: &mut Vec<u8>) {
        let header_idx = resp.len();
        resp.extend_from_slice(&[ID_DAP_TRANSFER, 0, 0]);
        let mut posted = false;
        let mut check_write = false;
        let mut completed = 0u8;
        let mut last_ack = 0u8;
        let mut dummy = 0u32;

        for op in ops {
            if self.abort_pending {
                self.abort_pending = false;
                last_ack = SWD_TRANSFER_ERROR;
                break;
            }
            if (op.req & DAP_TRANSFER_MATCH_MASK) != 0 {
                self.match_mask = op.word;
                completed += 1;
                last_ack = SWD_TRANSFER_OK;
                continue;
            }
            let is_ap = (op.req & DAP_TRANSFER_AP_N_DP) != 0;
            let is_read = (op.req & DAP_TRANSFER_R_N_W) != 0;
            if is_read {
                if (op.req & DAP_TRANSFER_MATCH_VALUE) != 0 {
                    let mut val = 0u32;
                    if is_ap {
                        if posted {
                            last_ack = self.swd_transfer_with_wait(op.req & 0x0F, &mut dummy);
                            if last_ack != SWD_TRANSFER_OK {
                                break;
                            }
                        } else {
                            last_ack = self.swd_transfer_with_wait(op.req & 0x0F, &mut dummy);
                            if last_ack != SWD_TRANSFER_OK {
                                break;
                            }
                            posted = true;
                        }
                    } else if posted {
                        last_ack = self.swd_transfer_with_wait(SWD_DP_R_RDBUFF, &mut val);
                        if last_ack != SWD_TRANSFER_OK {
                            break;
                        }
                        resp.extend_from_slice(&val.to_le_bytes());
                        posted = false;
                    }

                    let mut match_tries = 0u16;
                    loop {
                        let read_req = if is_ap { SWD_DP_R_RDBUFF } else { op.req & 0x0F };
                        last_ack = self.swd_transfer_with_wait(read_req, &mut val);
                        if last_ack != SWD_TRANSFER_OK {
                            break;
                        }
                        if (val & self.match_mask) == op.word {
                            if is_ap {
                                posted = false;
                            }
                            break;
                        }
                        if match_tries >= self.match_retry {
                            last_ack |= DAP_TRANSFER_MISMATCH;
                            break;
                        }
                        match_tries += 1;
                        if is_ap {
                            let a = self.swd_transfer_with_wait(op.req & 0x0F, &mut dummy);
                            if a != SWD_TRANSFER_OK {
                                last_ack = a;
                                break;
                            }
                        }
                    }
                    if last_ack != SWD_TRANSFER_OK {
                        break;
                    }
                    check_write = false;
                } else if is_ap {
                    let mut val = 0u32;
                    if posted {
                        last_ack = self.swd_transfer_with_wait(op.req & 0x0F, &mut val);
                        if last_ack != SWD_TRANSFER_OK {
                            break;
                        }
                        resp.extend_from_slice(&val.to_le_bytes());
                    } else {
                        last_ack = self.swd_transfer_with_wait(op.req & 0x0F, &mut dummy);
                        if last_ack != SWD_TRANSFER_OK {
                            break;
                        }
                        posted = true;
                    }
                    check_write = false;
                } else {
                    let mut val = 0u32;
                    if posted {
                        last_ack = self.swd_transfer_with_wait(SWD_DP_R_RDBUFF, &mut val);
                        if last_ack != SWD_TRANSFER_OK {
                            break;
                        }
                        resp.extend_from_slice(&val.to_le_bytes());
                        posted = false;
                    }
                    last_ack = self.swd_transfer_with_wait(op.req & 0x0F, &mut val);
                    if last_ack != SWD_TRANSFER_OK {
                        break;
                    }
                    resp.extend_from_slice(&val.to_le_bytes());
                    check_write = false;
                }
            } else {
                if posted {
                    let mut val = 0u32;
                    last_ack = self.swd_transfer_with_wait(SWD_DP_R_RDBUFF, &mut val);
                    if last_ack != SWD_TRANSFER_OK {
                        break;
                    }
                    resp.extend_from_slice(&val.to_le_bytes());
                    posted = false;
                }
                let mut w = op.word;
                last_ack = self.swd_transfer_with_wait(op.req & 0x0F, &mut w);
                if last_ack != SWD_TRANSFER_OK {
                    break;
                }
                check_write = true;
            }
            completed += 1;
        }

        if last_ack == SWD_TRANSFER_OK && (posted || check_write) {
            let mut val = 0u32;
            last_ack = self.swd_transfer_with_wait(SWD_DP_R_RDBUFF, &mut val);
            if last_ack == SWD_TRANSFER_OK && posted {
                resp.extend_from_slice(&val.to_le_bytes());
            }
        }
        resp[header_idx + 1] = completed;
        resp[header_idx + 2] = last_ack;
    }

    fn maybe_auto_derate(&mut self) {
        if self.connected_port == DAP_PORT_SWD && self.metrics.swd_attempts > 0 {
            self.consecutive_proto_errors = self.consecutive_proto_errors.saturating_add(1);
            if self.consecutive_proto_errors >= 3 && self.engine.clock_hz > 1_000_000 {
                let next_hz = (self.engine.clock_hz / 2).max(1_000_000);
                self.engine.set_clock(next_hz);
                self.metrics.auto_derates += 1;
                self.consecutive_proto_errors = 0;
            }
        }
    }

    fn record_ack_stats(&mut self, exec_total: usize, ack: u8) {
        self.metrics.swd_attempts += exec_total as u64;
        if ack == SWD_TRANSFER_OK {
            self.consecutive_proto_errors = 0;
        } else if ack == SWD_TRANSFER_WAIT {
            self.metrics.swd_waits += 1;
        } else if ack == SWD_TRANSFER_FAULT {
            self.metrics.swd_faults += 1;
        } else if ack == SWD_TRANSFER_ERROR {
            self.metrics.swd_errors += 1;
            self.maybe_auto_derate();
        }
    }

    pub fn metrics_snapshot(&self, active: bool) -> Json {
        let (hi_dips, lo_spikes, dio_glitches, bus_faults) = self.engine.diag_snapshot();
        let (_, _, nrst_high) = self.engine.read_pins();
        let mut obj = BTreeMap::new();
        obj.insert("pod".into(), Json::Int(self.cfg.index as i64));
        obj.insert("product".into(), Json::Str(self.cfg.product.into()));
        obj.insert("serial".into(), Json::Str(self.cfg.serial.into()));
        obj.insert("active".into(), Json::Bool(active));
        obj.insert(
            "hw_base".into(),
            Json::Str(format!("0x{:08X}", self.cfg.hw_base)),
        );
        obj.insert("clock_hz".into(), Json::Int(self.engine.clock_hz as i64));
        obj.insert(
            "max_packet_size".into(),
            Json::Int(DAP_PACKET_SIZE as i64),
        );
        obj.insert("nrst_high".into(), Json::Bool(nrst_high));
        obj.insert(
            "auto_derates".into(),
            Json::Int(self.metrics.auto_derates as i64),
        );
        obj.insert(
            "swd_attempts".into(),
            Json::Int(self.metrics.swd_attempts as i64),
        );
        obj.insert("swd_waits".into(), Json::Int(self.metrics.swd_waits as i64));
        obj.insert("swd_faults".into(), Json::Int(self.metrics.swd_faults as i64));
        obj.insert("swd_errors".into(), Json::Int(self.metrics.swd_errors as i64));
        obj.insert(
            "batches_run".into(),
            Json::Int(self.metrics.batches_run as i64),
        );
        obj.insert(
            "batch_items".into(),
            Json::Int(self.metrics.batch_items as i64),
        );
        obj.insert(
            "hw_wait_retries".into(),
            Json::Int(self.metrics.hw_wait_retries as i64),
        );
        obj.insert(
            "usb_rx_packets".into(),
            Json::Int(self.metrics.usb_rx_packets as i64),
        );
        obj.insert(
            "usb_tx_packets".into(),
            Json::Int(self.metrics.usb_tx_packets as i64),
        );
        obj.insert("buf_errors".into(), Json::Int(self.metrics.buf_errors as i64));
        obj.insert("swclk_hi_dips".into(), Json::Int(hi_dips as i64));
        obj.insert("swclk_lo_spikes".into(), Json::Int(lo_spikes as i64));
        obj.insert("swdio_glitches".into(), Json::Int(dio_glitches as i64));
        obj.insert("swd_bus_faults".into(), Json::Int(bus_faults as i64));
        obj.insert("abi".into(), Json::Int(4));
        Json::Obj(obj)
    }

    pub fn write_stats(&self, dir: &Path, active: bool) -> Result<(), String> {
        let _ = std::fs::create_dir_all(dir);
        let target = dir.join(format!("pod{}.json", self.cfg.index + 1));
        let tmp = dir.join(format!("pod{}.json.tmp", self.cfg.index + 1));
        let body = self.metrics_snapshot(active).to_json_string();
        std::fs::write(&tmp, body).map_err(|e| format!("write stats tmp: {}", e))?;
        std::fs::rename(&tmp, &target).map_err(|e| format!("rename stats: {}", e))?;
        Ok(())
    }
}

pub fn handle_info_static(cfg: &PodConfig, id: u8) -> Vec<u8> {
    let mut resp = Vec::with_capacity(64);
    resp.push(ID_DAP_INFO);
    match id {
        0x01 => push_cstr_info(&mut resp, "Plink"),
        0x02 => push_cstr_info(&mut resp, cfg.product),
        0x03 => push_cstr_info(&mut resp, cfg.serial),
        0x04 => push_cstr_info(&mut resp, "2.1.0"),
        0x09 => push_cstr_info(&mut resp, "0.4.0"),
        0xF0 => {
            resp.push(1);
            resp.push(0x11);
        }
        0xFE => {
            resp.push(1);
            resp.push(DAP_PACKET_COUNT);
        }
        0xFF => {
            let bytes = (DAP_PACKET_SIZE as u16).to_le_bytes();
            resp.push(2);
            resp.extend_from_slice(&bytes);
        }
        _ => resp.push(0),
    }
    resp
}

fn push_cstr_info(resp: &mut Vec<u8>, s: &str) {
    let bytes = s.as_bytes();
    resp.push((bytes.len() + 1) as u8);
    resp.extend_from_slice(bytes);
    resp.push(0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use plink_hal::swd::*;
    use std::cell::RefCell;
    use std::collections::VecDeque;

    struct MockSwdBus {
        regs: RefCell<[u32; 32]>,
        tx_fifo: RefCell<Vec<u32>>,
        rx_fifo: RefCell<VecDeque<u32>>,
        completed_script: RefCell<VecDeque<(u32, u8)>>, // (rdata, ack)
        pin_ctrl_log: RefCell<Vec<u32>>,
        seq_ctrl_log: RefCell<Vec<u32>>,
    }

    impl MockSwdBus {
        fn new() -> Self {
            let mut regs = [0u32; 32];
            regs[SWD_REG_ID / 4] = SWD_CORE_ABI4_ID;
            regs[SWD_REG_STATUS / 4] = 0x5357_00E2; // pins high, last ack OK
            Self {
                regs: RefCell::new(regs),
                tx_fifo: RefCell::new(Vec::new()),
                rx_fifo: RefCell::new(VecDeque::new()),
                completed_script: RefCell::new(VecDeque::new()),
                pin_ctrl_log: RefCell::new(Vec::new()),
                seq_ctrl_log: RefCell::new(Vec::new()),
            }
        }
    }

    impl RegBus for MockSwdBus {
        fn read32(&self, offset: usize) -> u32 {
            if offset == SWD_REG_BATCH_RX {
                return self.rx_fifo.borrow_mut().pop_front().unwrap_or(0);
            }
            if offset == SWD_REG_FIFO_COUNTS {
                let tx = self.tx_fifo.borrow().len() as u32;
                let rx = self.rx_fifo.borrow().len() as u32;
                return (rx << 16) | tx;
            }
            self.regs.borrow()[offset / 4]
        }

        fn write32(&self, offset: usize, val: u32) {
            let mut regs = self.regs.borrow_mut();
            regs[offset / 4] = val;
            match offset {
                SWD_REG_PIN_CTRL => self.pin_ctrl_log.borrow_mut().push(val),
                SWD_REG_SEQ_CTRL => self.seq_ctrl_log.borrow_mut().push(val),
                SWD_REG_BATCH_PUSH => {
                    let wdata = regs[SWD_REG_BATCH_WDATA / 4];
                    drop(regs);
                    // Encode (desc << 32) not needed; store desc and wdata
                    self.tx_fifo.borrow_mut().push(val);
                    self.tx_fifo.borrow_mut().push(wdata);
                }
                SWD_REG_BATCH_CTRL => {
                    if (val & (1 << 17)) != 0 {
                        self.tx_fifo.borrow_mut().clear();
                        self.rx_fifo.borrow_mut().clear();
                    }
                    if (val & (1 << 16)) != 0 {
                        drop(regs);
                        let tx = self.tx_fifo.borrow();
                        let count = tx.len() / 2;
                        let mut exec = 0usize;
                        let mut err = false;
                        let mut err_ack = 1u8;
                        for idx in 0..count {
                            let desc = tx[idx * 2];
                            let push_rx = (desc & (1 << 4)) != 0;
                            let (word, ack) = self
                                .completed_script
                                .borrow_mut()
                                .pop_front()
                                .unwrap_or((0x1000_0000 + idx as u32, 1));
                            if ack != 1 {
                                err = true;
                                err_ack = ack;
                                break;
                            }
                            exec += 1;
                            if push_rx {
                                self.rx_fifo.borrow_mut().push_back(word);
                            }
                        }
                        let mut regs = self.regs.borrow_mut();
                        let stat = (1u32 << 1)
                            | (if err { 1u32 << 2 } else { 0 })
                            | (((err_ack as u32) & 7) << 3)
                            | (((exec as u32) & 0xFF) << 8);
                        regs[SWD_REG_BATCH_STAT / 4] = stat;
                    }
                }
                SWD_REG_CTRL => {
                    if (val & 1) != 0 {
                        let (word, ack) = self
                            .completed_script
                            .borrow_mut()
                            .pop_front()
                            .unwrap_or((0x2BA0_1477, 1));
                        regs[SWD_REG_RDATA / 4] = word;
                        regs[SWD_REG_STATUS / 4] =
                            (regs[SWD_REG_STATUS / 4] & !0x0F) | (((ack as u32) & 7) << 1);
                        regs[SWD_REG_COMPLETED / 4] = regs[SWD_REG_COMPLETED / 4].wrapping_add(1);
                    }
                }
                _ => {}
            }
        }
    }

    fn make_proc() -> DapProcessor<MockSwdBus> {
        let bus = MockSwdBus::new();
        let engine = AxiSwdEngine::new(bus).expect("init engine");
        DapProcessor::new(
            PodConfig {
                index: 0,
                hw_base: SWD_HW_BASE_POD0,
                product: "Plink SWD1 CMSIS-DAP",
                serial: "PLINK-SWD1-0001",
            },
            engine,
        )
    }

    #[test]
    fn info_reports_no_v2_and_no_swo() {
        let mut proc = make_proc();
        let r_prod = proc.process_packet(&[ID_DAP_INFO, 0x02]);
        assert_eq!(r_prod[0], ID_DAP_INFO);
        assert_eq!(&r_prod[2..r_prod.len() - 1], b"Plink SWD1 CMSIS-DAP");
        assert_eq!(*r_prod.last().unwrap(), 0);

        let r_cap = proc.process_packet(&[ID_DAP_INFO, 0xF0]);
        assert_eq!(r_cap, vec![ID_DAP_INFO, 1, 0x11]); // SWD + Atomic only

        let r_swo = proc.process_packet(&[ID_DAP_INFO, 0xFD]);
        assert_eq!(r_swo, vec![ID_DAP_INFO, 0]);
    }

    #[test]
    fn transfer_ap_read_pipeline_and_partial_fault_work() {
        let mut proc = make_proc();
        assert_eq!(proc.process_packet(&[ID_DAP_CONNECT, 1]), vec![ID_DAP_CONNECT, 1]);

        // Script: [AP_READ(A) dummy, AP_READ(B) returns 0xAAAA_AAAA, RDBUFF returns 0xBBBB_BBBB]
        {
            let mut s = proc.engine.bus.completed_script.borrow_mut();
            s.push_back((0xDEAD_0000, 1));
            s.push_back((0xAAAA_AAAA, 1));
            s.push_back((0xBBBB_BBBB, 1));
        }
        let resp = proc.process_packet(&[ID_DAP_TRANSFER, 0, 2, 0x0F, 0x0F]);
        assert_eq!(resp[0], ID_DAP_TRANSFER);
        assert_eq!(resp[1], 2);
        assert_eq!(resp[2], SWD_TRANSFER_OK);
        assert_eq!(u32::from_le_bytes(resp[3..7].try_into().unwrap()), 0xAAAA_AAAA);
        assert_eq!(u32::from_le_bytes(resp[7..11].try_into().unwrap()), 0xBBBB_BBBB);

        // Now test fault on RDBUFF flushing 2nd AP read -> only 1 completed op & 1 word!
        {
            let mut s = proc.engine.bus.completed_script.borrow_mut();
            s.push_back((0xDEAD_0000, 1));
            s.push_back((0x1111_2222, 1));
            s.push_back((0, 4)); // FAULT on RDBUFF!
        }
        let resp2 = proc.process_packet(&[ID_DAP_TRANSFER, 0, 2, 0x0F, 0x0F]);
        assert_eq!(resp2[1], 1);
        assert_eq!(resp2[2], SWD_TRANSFER_FAULT);
        assert_eq!(resp2.len(), 7);
        assert_eq!(u32::from_le_bytes(resp2[3..7].try_into().unwrap()), 0x1111_2222);
    }

    #[test]
    fn block_read_and_write_and_reset_target() {
        let mut proc = make_proc();
        proc.process_packet(&[ID_DAP_CONNECT, 1]);
        {
            let mut s = proc.engine.bus.completed_script.borrow_mut();
            s.push_back((0, 1)); // prime
            s.push_back((0x1234_5678, 1));
            s.push_back((0x9ABC_DEF0, 1));
            s.push_back((0x0F0F_F0F0, 1)); // RDBUFF
        }
        let resp = proc.process_packet(&[ID_DAP_TRANSFER_BLOCK, 0, 3, 0, 0x0F]);
        assert_eq!(resp[0], ID_DAP_TRANSFER_BLOCK);
        assert_eq!(u16::from_le_bytes([resp[1], resp[2]]), 3);
        assert_eq!(resp[3], SWD_TRANSFER_OK);
        assert_eq!(resp.len(), 4 + 12);

        let rst = proc.process_packet(&[ID_DAP_RESET_TARGET]);
        assert_eq!(rst, vec![ID_DAP_RESET_TARGET, DAP_OK, 1]);
        assert_eq!(*proc.engine.bus.seq_ctrl_log.borrow().last().unwrap(), (1 << 16) | 10);
    }

    #[test]
    fn clock_zero_rejected_and_compound_commands_execute() {
        let mut proc = make_proc();
        assert_eq!(
            proc.process_packet(&[ID_DAP_SWJ_CLOCK, 0, 0, 0, 0]),
            vec![ID_DAP_SWJ_CLOCK, DAP_ERROR]
        );
        let comp = proc.process_packet(&[
            ID_DAP_EXECUTE_COMMANDS,
            2,
            ID_DAP_SWJ_CLOCK, 0x00, 0x12, 0x7A, 0x00, // 8 MHz
            ID_DAP_CONNECT, 1,
        ]);
        assert_eq!(comp[0], ID_DAP_EXECUTE_COMMANDS);
        assert_eq!(comp[1], 2);
        assert_eq!(&comp[2..4], &[ID_DAP_SWJ_CLOCK, DAP_OK]);
        assert_eq!(&comp[4..6], &[ID_DAP_CONNECT, DAP_PORT_SWD]);
    }

    #[test]
    fn packet_1024_block_read_splits_batches_and_auto_derates() {
        let mut proc = make_proc();
        assert_eq!(
            proc.process_packet(&[ID_DAP_INFO, 0xFF]),
            vec![ID_DAP_INFO, 2, 0x00, 0x04] // 1024 B
        );
        proc.process_packet(&[ID_DAP_CONNECT, 1]);
        proc.process_packet(&[ID_DAP_SWJ_CLOCK, 0x80, 0x96, 0x98, 0x00]); // 10 MHz
        assert_eq!(proc.engine.clock_hz, 10_000_000);

        // 255-word AP_READ block => 256 HW items => cleanly chunked across 255 + 1 batches
        {
            let mut s = proc.engine.bus.completed_script.borrow_mut();
            for i in 0..256u32 {
                s.push_back((0xA000_0000 + i, 1));
            }
        }
        let resp = proc.process_packet(&[ID_DAP_TRANSFER_BLOCK, 0, 255, 0, 0x0F]);
        assert_eq!(resp[0], ID_DAP_TRANSFER_BLOCK);
        assert_eq!(u16::from_le_bytes([resp[1], resp[2]]), 255);
        assert_eq!(resp[3], SWD_TRANSFER_OK);
        assert_eq!(resp.len(), 4 + 255 * 4);
        assert_eq!(proc.metrics.batches_run, 2);

        // 3 consecutive protocol errors trigger automatic clock step-down
        for _ in 0..3 {
            proc.engine.bus.completed_script.borrow_mut().push_back((0, 7));
            let r = proc.process_packet(&[ID_DAP_TRANSFER, 0, 1, 0x02]);
            assert_eq!(r[2], SWD_TRANSFER_ERROR);
        }
        assert_eq!(proc.metrics.auto_derates, 1);
        assert_eq!(proc.engine.clock_hz, 5_000_000);
    }
}
