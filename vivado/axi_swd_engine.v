//
// axi_swd_engine.v - Hardware Accelerated SWD Engine (ABI 4 - "SWD\x04")
// Target: Xilinx Zynq-7000 PL (XC7Z010-1CLG400C)
//
// Features:
//  - Backwards-compatible single-transfer & raw-bit registers (0x00..0x24)
//  - Dynamic Frequency: up to 25 MHz via 16-bit prescaler (100 MHz / (2 * (div + 1)))
//  - 256-entry BRAM Batch Command/Write FIFO + 256-entry Read FIFO (0x2C..0x40)
//  - Deterministic hardware WAIT retry loop + adaptive idle backoff + level-high irq_out
//  - Dedicated hardware open-drain nRST pulse sequencer (0x44)
//  - Session safety watchdog auto-tristating pins if host stalls/crashes (0x48)
//  - SWCLK & SWDIO line integrity + bus fault diagnostic counters (0x24, 0x28)
//
`timescale 1ns / 1ps

module axi_swd_engine #(
    parameter integer C_S_AXI_DATA_WIDTH = 32,
    parameter integer C_S_AXI_ADDR_WIDTH = 7,
    parameter integer CLK_HZ             = 100000000
)(
    // AXI4-Lite Clock & Reset
    input  wire                              s_axi_aclk,
    input  wire                              s_axi_aresetn,

    // AXI4-Lite Write Address Channel
    input  wire [C_S_AXI_ADDR_WIDTH-1:0]     s_axi_awaddr,
    input  wire [2:0]                        s_axi_awprot,
    input  wire                              s_axi_awvalid,
    output wire                              s_axi_awready,

    // AXI4-Lite Write Data Channel
    input  wire [C_S_AXI_DATA_WIDTH-1:0]     s_axi_wdata,
    input  wire [(C_S_AXI_DATA_WIDTH/8)-1:0] s_axi_wstrb,
    input  wire                              s_axi_wvalid,
    output wire                              s_axi_wready,

    // AXI4-Lite Write Response Channel
    output wire [1:0]                        s_axi_bresp,
    output wire                              s_axi_bvalid,
    input  wire                              s_axi_bready,

    // AXI4-Lite Read Address Channel
    input  wire [C_S_AXI_ADDR_WIDTH-1:0]     s_axi_araddr,
    input  wire [2:0]                        s_axi_arprot,
    input  wire                              s_axi_arvalid,
    output wire                              s_axi_arready,

    // AXI4-Lite Read Data Channel
    output wire [C_S_AXI_DATA_WIDTH-1:0]     s_axi_rdata,
    output wire [1:0]                        s_axi_rresp,
    output wire                              s_axi_rvalid,
    input  wire                              s_axi_rready,

    // Physical SWD & nRST Interface to Top-Level IOBUFs
    output wire                              swd_hw_en,
    output wire                              swd_released,
    output reg                               swclk_o,
    input  wire                              swclk_i,
    output reg                               swdio_o,
    output reg                               swdio_t, // 1 = Input (tristate), 0 = Output
    input  wire                              swdio_i,
    output wire                              nrst_t,  // Open-drain: 1 = Hi-Z, 0 = Drive Low
    input  wire                              nrst_i,

    // Hardware Activity Telemetry & Interrupt
    output wire                              act_pulse,
    output wire                              act_prog,
    output reg                               act_fault,
    output wire                              irq_out
);

    localparam integer CYCLES_PER_MS = (CLK_HZ >= 1000) ? (CLK_HZ / 1000) : 1;

    // =========================================================================
    // Register Address Map (7-bit local byte address)
    // =========================================================================
    localparam ADDR_CTRL        = 7'h00; // Single Control / Command
    localparam ADDR_CLK_DIV     = 7'h04; // 16-bit Clock Prescaler
    localparam ADDR_WDATA       = 7'h08; // 32-bit Write Payload (single mode)
    localparam ADDR_RDATA       = 7'h0C; // 32-bit Read Payload (single mode)
    localparam ADDR_STATUS      = 7'h10; // Status / ACK / Parity / Live Pins / Flags
    localparam ADDR_RAW_LEN     = 7'h14; // Raw Mode Bit Length (1-32)
    localparam ADDR_ID          = 7'h18; // Core ID: 0x53574404 ("SWD4")
    localparam ADDR_COMPLETED   = 7'h1C; // Monotonic completed transfer counter
    localparam ADDR_PIN_CTRL    = 7'h20; // Dedicated nRST / Pin Override / Prog Hint
    localparam ADDR_DIAG        = 7'h24; // SWCLK glitch counter [31:16]=lo_spikes [15:0]=hi_dips (W1C)
    localparam ADDR_DIAG2       = 7'h28; // [31:16]=bus_faults [15:0]=swdio_glitches (W1C)
    localparam ADDR_BATCH_WDATA = 7'h2C; // Batch TX 32-bit write payload / raw pattern
    localparam ADDR_BATCH_PUSH  = 7'h30; // Batch TX push: [3:0]=req [4]=push_rx [5]=raw [11:6]=raw_len
    localparam ADDR_BATCH_CTRL  = 7'h34; // [7:0]=max_wait [12:8]=idle [13]=backoff [14]=abort_err [15]=irq_en [16]=start(W1P) [17]=clr(W1P) [18]=ack(W1P)
    localparam ADDR_BATCH_STAT  = 7'h38; // Batch status (RO, bit[1] W1C irq)
    localparam ADDR_BATCH_RX    = 7'h3C; // Pop next 32-bit word from Batch RX FIFO (RO)
    localparam ADDR_FIFO_COUNTS = 7'h40; // [8:0]=tx_count [24:16]=rx_count (RO)
    localparam ADDR_SEQ_CTRL    = 7'h44; // Hardware nRST pulse sequencer [15:0]=ms [16]=start(W1P)
    localparam ADDR_WDOG_CTRL   = 7'h48; // Session watchdog [15:0]=timeout_ms [16]=enable [17]=tripped(W1C)

    // Core Registers
    reg [31:0] reg_ctrl;
    reg [15:0] reg_clk_div;
    reg [31:0] reg_wdata;
    reg [31:0] reg_rdata;
    reg [5:0]  reg_raw_len;
    reg [31:0] reg_pin_ctrl;
    reg [15:0] diag_hi_dips;
    reg [15:0] diag_lo_spikes;
    reg [15:0] diag_swdio_glitches;
    reg [15:0] diag_bus_faults;

    // Batch Configuration & Status
    reg [31:0] batch_wdata_latch;
    reg [7:0]  batch_wait_limit;
    reg [4:0]  batch_cfg_idle;
    reg        batch_auto_backoff;
    reg        batch_abort_err;
    reg        batch_irq_en;
    reg        batch_busy;
    reg        batch_done_irq;
    reg        batch_err;
    reg [2:0]  batch_err_ack;
    reg        batch_err_parity;
    reg        fifo_overflow;
    reg [7:0]  batch_exec_cnt;
    reg [15:0] batch_waits_total;
    reg [4:0]  adaptive_idle;

    // Hardware nRST Sequencer & Session Watchdog
    reg [15:0] seq_pulse_ms;
    reg [15:0] seq_rem_ms;
    reg        seq_busy;
    reg [15:0] wdog_timeout_ms;
    reg        wdog_enable;
    reg        wdog_tripped;
    reg [15:0] wdog_elapsed_ms;

    reg [16:0] ms_div;
    reg        tick_1ms;
    always @(posedge s_axi_aclk) begin
        if (!s_axi_aresetn) begin
            ms_div   <= 17'd0;
            tick_1ms <= 1'b0;
        end else if (ms_div >= CYCLES_PER_MS - 1) begin
            ms_div   <= 17'd0;
            tick_1ms <= 1'b1;
        end else begin
            ms_div   <= ms_div + 1'b1;
            tick_1ms <= 1'b0;
        end
    end

    // Synchronizers
    (* ASYNC_REG = "TRUE" *) reg [1:0] swclk_sync_r;
    (* ASYNC_REG = "TRUE" *) reg [1:0] swdio_sync_r;
    (* ASYNC_REG = "TRUE" *) reg [1:0] nrst_sync_r;

    always @(posedge s_axi_aclk) begin
        if (!s_axi_aresetn) begin
            swclk_sync_r <= 2'b11;
            swdio_sync_r <= 2'b11;
            nrst_sync_r  <= 2'b11;
        end else begin
            swclk_sync_r <= {swclk_sync_r[0], swclk_i};
            swdio_sync_r <= {swdio_sync_r[0], swdio_i};
            nrst_sync_r  <= {nrst_sync_r[0],  nrst_i};
        end
    end

    wire swdio_sample = swdio_sync_r[0];

    // Core Status
    reg        fsm_busy;
    reg [2:0]  target_ack;
    reg        parity_err;
    reg        sticky_done;
    reg [31:0] completed;

    assign swd_hw_en    = reg_ctrl[15];
    assign swd_released = reg_ctrl[17];
    assign nrst_t       = !(reg_pin_ctrl[0] || seq_busy); // 1 = Hi-Z released, 0 = drive LOW
    assign act_prog     = reg_pin_ctrl[5];
    assign irq_out      = batch_done_irq && batch_irq_en;

    wire pin_override = reg_pin_ctrl[1];
    wire ov_swclk     = reg_pin_ctrl[2];
    wire ov_swdio_o   = reg_pin_ctrl[3];
    wire ov_swdio_t   = reg_pin_ctrl[4];

    // =========================================================================
    // AXI4-Lite Slave
    // =========================================================================
    reg fsm_start_pulse;
    reg batch_fsm_start;
    wire wr_en, rd_en;
    wire [C_S_AXI_ADDR_WIDTH-1:0] wr_addr, rd_addr;
    wire [31:0] wr_data;
    wire [3:0] wr_strb;
    reg [31:0] read_data;
    reg read_valid;

    assign act_pulse = fsm_start_pulse || batch_fsm_start;

    axil_register_slave #(.ADDR_WIDTH(C_S_AXI_ADDR_WIDTH)) bus (
        .clk(s_axi_aclk), .resetn(s_axi_aresetn),
        .awaddr(s_axi_awaddr), .awvalid(s_axi_awvalid), .awready(s_axi_awready),
        .wdata(s_axi_wdata), .wstrb(s_axi_wstrb), .wvalid(s_axi_wvalid), .wready(s_axi_wready),
        .bresp(s_axi_bresp), .bvalid(s_axi_bvalid), .bready(s_axi_bready),
        .araddr(s_axi_araddr), .arvalid(s_axi_arvalid), .arready(s_axi_arready),
        .rdata(s_axi_rdata), .rresp(s_axi_rresp), .rvalid(s_axi_rvalid), .rready(s_axi_rready),
        .wr_en(wr_en), .wr_addr(wr_addr), .wr_data(wr_data), .wr_strb(wr_strb),
        .rd_en(rd_en), .rd_addr(rd_addr), .rd_data(read_data), .rd_valid(read_valid)
    );

    function [31:0] merge_bytes;
        input [31:0] old_value, new_value;
        input [3:0] strobe;
        integer i;
        begin
            merge_bytes = old_value;
            for (i = 0; i < 4; i = i + 1)
                if (strobe[i]) merge_bytes[i*8 +: 8] = new_value[i*8 +: 8];
        end
    endfunction

    // =========================================================================
    // BRAM Batch FIFOs (256 x 44-bit TX Cmd/Data, 256 x 32-bit RX Data)
    // =========================================================================
    (* ram_style = "block" *) reg [43:0] tx_fifo_mem [0:255];
    (* ram_style = "block" *) reg [31:0] rx_fifo_mem [0:255];

    reg [8:0] tx_wr_ptr, tx_rd_ptr, tx_count;
    reg [8:0] rx_wr_ptr, rx_rd_ptr, rx_count;
    reg [43:0] tx_rd_data;
    reg [31:0] rx_rd_data;

    wire fifo_clear_pulse = wr_en && (wr_addr[6:0] == ADDR_BATCH_CTRL) && wr_strb[2] && wr_data[17];
    wire batch_start_cmd  = wr_en && (wr_addr[6:0] == ADDR_BATCH_CTRL) && wr_strb[2] && wr_data[16];
    wire tx_push_cmd      = wr_en && (wr_addr[6:0] == ADDR_BATCH_PUSH) && !batch_busy;

    localparam B_IDLE     = 3'd0;
    localparam B_FETCH    = 3'd1;
    localparam B_LATCH    = 3'd2;
    localparam B_WAIT_FSM = 3'd3;
    reg [2:0] batch_state;

    reg [3:0]  cur_req;
    reg        cur_push_rx;
    reg        cur_raw_mode;
    reg [5:0]  cur_raw_len;
    reg [31:0] cur_wdata;
    reg [4:0]  cur_idle;
    reg [7:0]  wait_retries;

    wire tx_rd_en = (batch_state == B_FETCH) && (tx_count != 9'd0) && !fifo_clear_pulse;
    wire rx_rd_en = rd_en && (rd_addr[6:0] == ADDR_BATCH_RX) && (rx_count != 9'd0);
    reg  rx_read_lat;

    // RX Push from batch sequence
    reg        rx_push_en;
    reg [31:0] rx_push_data;

    always @(posedge s_axi_aclk) begin
        if (tx_push_cmd && tx_count < 9'd256)
            tx_fifo_mem[tx_wr_ptr[7:0]] <= {wr_data[11:6], wr_data[5], wr_data[4], wr_data[3:0], batch_wdata_latch};
        if (tx_rd_en)
            tx_rd_data <= tx_fifo_mem[tx_rd_ptr[7:0]];

        if (rx_push_en && rx_count < 9'd256)
            rx_fifo_mem[rx_wr_ptr[7:0]] <= rx_push_data;
        if (rx_rd_en)
            rx_rd_data <= rx_fifo_mem[rx_rd_ptr[7:0]];
    end

    // FIFO Pointers & Batch Sequencer
    reg        watchdog_abort_pulse;
    reg        batch_done_set;

    always @(posedge s_axi_aclk) begin
        if (!s_axi_aresetn || fifo_clear_pulse) begin
            tx_wr_ptr         <= 9'd0;
            tx_rd_ptr         <= 9'd0;
            tx_count          <= 9'd0;
            rx_wr_ptr         <= 9'd0;
            rx_rd_ptr         <= 9'd0;
            rx_count          <= 9'd0;
            fifo_overflow     <= 1'b0;
            batch_state       <= B_IDLE;
            batch_busy        <= 1'b0;
            batch_done_irq    <= 1'b0;
            batch_err         <= 1'b0;
            batch_err_ack     <= 3'd0;
            batch_err_parity  <= 1'b0;
            batch_exec_cnt    <= 8'd0;
            batch_waits_total <= 16'd0;
            batch_fsm_start   <= 1'b0;
            rx_push_en        <= 1'b0;
            rx_push_data      <= 32'd0;
            cur_req           <= 4'd0;
            cur_push_rx       <= 1'b0;
            cur_raw_mode      <= 1'b0;
            cur_raw_len       <= 6'd32;
            cur_wdata         <= 32'd0;
            cur_idle          <= 5'd8;
            wait_retries      <= 8'd0;
            adaptive_idle     <= 5'd0;
        end else begin
            batch_fsm_start <= 1'b0;
            rx_push_en      <= 1'b0;

            if ((wr_en && wr_addr[6:0] == ADDR_BATCH_CTRL && wr_strb[2] && wr_data[18]) ||
                (wr_en && wr_addr[6:0] == ADDR_BATCH_STAT && wr_strb[0] && wr_data[1])) begin
                batch_done_irq <= 1'b0;
            end

            // TX FIFO pointer accounting
            if (tx_push_cmd) begin
                if (tx_count < 9'd256) begin
                    tx_wr_ptr <= tx_wr_ptr + 1'b1;
                end else begin
                    fifo_overflow <= 1'b1;
                end
            end
            if (tx_rd_en) begin
                tx_rd_ptr <= tx_rd_ptr + 1'b1;
            end
            case ({tx_push_cmd && (tx_count < 9'd256), tx_rd_en})
                2'b10: tx_count <= tx_count + 1'b1;
                2'b01: tx_count <= tx_count - 1'b1;
                default: ;
            endcase

            // RX FIFO pointer accounting
            if (rx_push_en && rx_count < 9'd256)
                rx_wr_ptr <= rx_wr_ptr + 1'b1;
            if (rx_rd_en)
                rx_rd_ptr <= rx_rd_ptr + 1'b1;
            case ({rx_push_en && (rx_count < 9'd256), rx_rd_en})
                2'b10: rx_count <= rx_count + 1'b1;
                2'b01: rx_count <= rx_count - 1'b1;
                default: ;
            endcase

            if (wr_en && wr_addr[6:0] == ADDR_CLK_DIV && !fsm_busy && !batch_busy)
                adaptive_idle <= 5'd0;

            if (watchdog_abort_pulse) begin
                batch_busy     <= 1'b0;
                batch_state    <= B_IDLE;
                batch_err      <= 1'b1;
                batch_err_ack  <= 3'd7;
                batch_done_irq <= 1'b1;
            end else begin
                case (batch_state)
                    B_IDLE: begin
                        batch_busy <= 1'b0;
                        if (batch_start_cmd && !fsm_busy && tx_count != 9'd0) begin
                            batch_busy        <= 1'b1;
                            batch_done_irq    <= 1'b0;
                            batch_err         <= 1'b0;
                            batch_err_ack     <= 3'd0;
                            batch_err_parity  <= 1'b0;
                            batch_exec_cnt    <= 8'd0;
                            batch_waits_total <= 16'd0;
                            batch_state       <= B_FETCH;
                        end
                    end

                    B_FETCH: begin
                        if (tx_count == 9'd0) begin
                            batch_busy     <= 1'b0;
                            batch_done_irq <= 1'b1;
                            batch_state    <= B_IDLE;
                        end else begin
                            batch_state <= B_LATCH;
                        end
                    end

                    B_LATCH: begin
                        cur_wdata    <= tx_rd_data[31:0];
                        cur_req      <= tx_rd_data[35:32];
                        cur_push_rx  <= tx_rd_data[36];
                        cur_raw_mode <= tx_rd_data[37];
                        cur_raw_len  <= (tx_rd_data[43:38] >= 6'd1 && tx_rd_data[43:38] <= 6'd32) ? tx_rd_data[43:38] : 6'd32;
                        cur_idle     <= (adaptive_idle > batch_cfg_idle) ? adaptive_idle : batch_cfg_idle;
                        wait_retries <= 8'd0;
                        batch_fsm_start <= 1'b1;
                        batch_state  <= B_WAIT_FSM;
                    end

                    B_WAIT_FSM: begin
                        if (!batch_fsm_start && !fsm_busy) begin
                            if (cur_raw_mode) begin
                                if (cur_push_rx) begin
                                    rx_push_en   <= 1'b1;
                                    rx_push_data <= reg_rdata;
                                end
                                batch_exec_cnt <= batch_exec_cnt + 1'b1;
                                batch_state    <= B_FETCH;
                            end else if (target_ack == 3'b001 && !parity_err) begin
                                if (cur_push_rx) begin
                                    rx_push_en   <= 1'b1;
                                    rx_push_data <= reg_rdata;
                                end
                                batch_exec_cnt <= batch_exec_cnt + 1'b1;
                                batch_state    <= B_FETCH;
                            end else if (target_ack == 3'b010) begin
                                if (batch_waits_total != 16'hFFFF)
                                    batch_waits_total <= batch_waits_total + 1'b1;
                                if (batch_auto_backoff && adaptive_idle < 5'd31)
                                    adaptive_idle <= (adaptive_idle < 5'd24) ? 5'd24 : 5'd31;
                                if (wait_retries < batch_wait_limit) begin
                                    wait_retries    <= wait_retries + 1'b1;
                                    cur_idle        <= (adaptive_idle > batch_cfg_idle) ? adaptive_idle : batch_cfg_idle;
                                    batch_fsm_start <= 1'b1;
                                end else begin
                                    batch_err        <= 1'b1;
                                    batch_err_ack    <= 3'b010;
                                    batch_err_parity <= 1'b0;
                                    batch_busy       <= 1'b0;
                                    batch_done_irq   <= 1'b1;
                                    batch_state      <= B_IDLE;
                                end
                            end else begin
                                batch_err        <= 1'b1;
                                batch_err_ack    <= target_ack;
                                batch_err_parity <= parity_err;
                                if (batch_abort_err) begin
                                    batch_busy     <= 1'b0;
                                    batch_done_irq <= 1'b1;
                                    batch_state    <= B_IDLE;
                                end else begin
                                    batch_exec_cnt <= batch_exec_cnt + 1'b1;
                                    batch_state    <= B_FETCH;
                                end
                            end
                        end
                    end

                    default: batch_state <= B_IDLE;
                endcase
            end
        end
    end

    // AXI Register Writes & nRST Sequencer + Session Watchdog
    always @(posedge s_axi_aclk) begin
        if (!s_axi_aresetn) begin
            reg_ctrl           <= 32'h00020800; // Released, idle=8, HW_EN=0
            reg_clk_div        <= 16'd49;       // 1.0 MHz default
            reg_wdata          <= 32'd0;
            reg_raw_len        <= 6'd32;
            reg_pin_ctrl       <= 32'h0000000C; // nRST released, ov off, ov_swclk=1, ov_swdio=1
            fsm_start_pulse    <= 1'b0;
            batch_wdata_latch  <= 32'd0;
            batch_wait_limit   <= 8'd100;
            batch_cfg_idle     <= 5'd8;
            batch_auto_backoff <= 1'b1;
            batch_abort_err    <= 1'b1;
            batch_irq_en       <= 1'b1;
            seq_pulse_ms       <= 16'd50;
            seq_rem_ms         <= 16'd0;
            seq_busy           <= 1'b0;
            wdog_timeout_ms    <= 16'd0;
            wdog_enable        <= 1'b0;
            wdog_tripped       <= 1'b0;
            wdog_elapsed_ms    <= 16'd0;
            watchdog_abort_pulse <= 1'b0;
        end else begin
            fsm_start_pulse      <= 1'b0;
            watchdog_abort_pulse <= 1'b0;

            // Hardware deterministic open-drain nRST pulse timer
            if (seq_busy && tick_1ms) begin
                if (seq_rem_ms <= 16'd1) begin
                    seq_busy   <= 1'b0;
                    seq_rem_ms <= 16'd0;
                end else begin
                    seq_rem_ms <= seq_rem_ms - 1'b1;
                end
            end

            // Session safety watchdog timer
            if (wr_en) begin
                wdog_elapsed_ms <= 16'd0;
            end else if (wdog_enable && (wdog_timeout_ms != 16'd0) && tick_1ms) begin
                if (wdog_elapsed_ms + 1'b1 >= wdog_timeout_ms) begin
                    wdog_tripped         <= 1'b1;
                    wdog_elapsed_ms      <= 16'd0;
                    reg_ctrl[17]         <= 1'b1; // Safety release (tri-state SWCLK/SWDIO)
                    reg_pin_ctrl[1:0]    <= 2'b00; // Release nRST and exit override
                    seq_busy             <= 1'b0;
                    watchdog_abort_pulse <= 1'b1;
                end else begin
                    wdog_elapsed_ms <= wdog_elapsed_ms + 1'b1;
                end
            end else if (!wdog_enable) begin
                wdog_elapsed_ms <= 16'd0;
            end

            if (wr_en) begin
                case (wr_addr[6:0])
                    ADDR_CTRL: begin
                        if ((!fsm_busy && !batch_busy) || (wr_strb[2] && wr_data[17]))
                            reg_ctrl <= merge_bytes(reg_ctrl, wr_data, wr_strb);
                        if (wr_strb[0] && wr_data[0] && !fsm_busy && !batch_busy) begin
                            fsm_start_pulse <= 1'b1;
                            reg_pin_ctrl[1] <= 1'b0;
                        end
                    end
                    ADDR_CLK_DIV: if (!fsm_busy && !batch_busy) reg_clk_div <= merge_bytes({16'd0, reg_clk_div}, wr_data, wr_strb);
                    ADDR_WDATA:   if (!fsm_busy && !batch_busy) reg_wdata   <= merge_bytes(reg_wdata, wr_data, wr_strb);
                    ADDR_RAW_LEN: if (!fsm_busy && !batch_busy && wr_strb[0] && wr_data[5:0] >= 1 && wr_data[5:0] <= 32)
                                      reg_raw_len <= wr_data[5:0];
                    ADDR_PIN_CTRL: reg_pin_ctrl <= merge_bytes(reg_pin_ctrl, wr_data, wr_strb);
                    ADDR_BATCH_WDATA: batch_wdata_latch <= merge_bytes(batch_wdata_latch, wr_data, wr_strb);
                    ADDR_BATCH_CTRL: begin
                        if (wr_strb[0]) batch_wait_limit <= wr_data[7:0];
                        if (wr_strb[1]) begin
                            batch_cfg_idle     <= wr_data[12:8];
                            batch_auto_backoff <= wr_data[13];
                            batch_abort_err    <= wr_data[14];
                            batch_irq_en       <= wr_data[15];
                        end
                        if (wr_strb[2] && wr_data[16])
                            reg_pin_ctrl[1] <= 1'b0;
                    end
                    ADDR_SEQ_CTRL: begin
                        if (wr_strb[0]) seq_pulse_ms[7:0]  <= wr_data[7:0];
                        if (wr_strb[1]) seq_pulse_ms[15:8] <= wr_data[15:8];
                        if (wr_strb[2] && wr_data[16]) begin
                            seq_busy   <= 1'b1;
                            seq_rem_ms <= (wr_strb[1:0] == 2'b11 && wr_data[15:0] != 16'd0)
                                          ? wr_data[15:0]
                                          : ((seq_pulse_ms != 16'd0) ? seq_pulse_ms : 16'd1);
                        end
                    end
                    ADDR_WDOG_CTRL: begin
                        if (wr_strb[0]) wdog_timeout_ms[7:0]  <= wr_data[7:0];
                        if (wr_strb[1]) wdog_timeout_ms[15:8] <= wr_data[15:8];
                        if (wr_strb[2]) begin
                            wdog_enable <= wr_data[16];
                            if (wr_data[17]) wdog_tripped <= 1'b0; // W1C
                        end
                    end
                    default: ;
                endcase
            end

            if (batch_fsm_start)
                reg_pin_ctrl[1] <= 1'b0;

            if (!fsm_busy)
                reg_ctrl[0] <= 1'b0;
        end
    end

    // AXI Read Channel (supports 1-cycle BRAM read for ADDR_BATCH_RX)
    always @(posedge s_axi_aclk) begin
        if (!s_axi_aresetn) begin
            read_valid  <= 1'b0;
            read_data   <= 32'd0;
            rx_read_lat <= 1'b0;
        end else begin
            rx_read_lat <= 1'b0;
            if (rx_read_lat) begin
                read_valid <= 1'b1;
                read_data  <= rx_rd_data;
            end else if (rd_en) begin
                if (rd_addr[6:0] == ADDR_BATCH_RX) begin
                    if (rx_count == 9'd0) begin
                        read_valid <= 1'b1;
                        read_data  <= 32'd0;
                    end else begin
                        read_valid  <= 1'b0;
                        rx_read_lat <= 1'b1;
                    end
                end else begin
                    read_valid <= 1'b1;
                    case (rd_addr[6:0])
                        ADDR_CTRL:      read_data <= reg_ctrl;
                        ADDR_CLK_DIV:   read_data <= {16'd0, reg_clk_div};
                        ADDR_WDATA:     read_data <= reg_wdata;
                        ADDR_RDATA:     read_data <= reg_rdata;
                        ADDR_STATUS:    read_data <= {16'h5357, 2'd0, wdog_tripped, seq_busy,
                                                      (rx_count == 9'd0), (tx_count == 9'd256), batch_busy, sticky_done,
                                                      swdio_sync_r[1], swclk_sync_r[1], nrst_sync_r[1],
                                                      parity_err, target_ack, fsm_busy};
                        ADDR_RAW_LEN:   read_data <= {26'd0, reg_raw_len};
                        ADDR_ID:        read_data <= 32'h53574404;
                        ADDR_COMPLETED: read_data <= completed;
                        ADDR_PIN_CTRL:  read_data <= reg_pin_ctrl;
                        ADDR_DIAG:      read_data <= {diag_lo_spikes, diag_hi_dips};
                        ADDR_DIAG2:     read_data <= {diag_bus_faults, diag_swdio_glitches};
                        ADDR_BATCH_WDATA: read_data <= batch_wdata_latch;
                        ADDR_BATCH_CTRL:  read_data <= {16'd0, batch_irq_en, batch_abort_err, batch_auto_backoff,
                                                        batch_cfg_idle, batch_wait_limit};
                        ADDR_BATCH_STAT:  read_data <= {batch_waits_total, batch_exec_cnt, fifo_overflow,
                                                        batch_err_parity, batch_err_ack, batch_err, batch_done_irq, batch_busy};
                        ADDR_FIFO_COUNTS: read_data <= {7'd0, rx_count, 7'd0, tx_count};
                        ADDR_SEQ_CTRL:    read_data <= {15'd0, seq_busy, seq_pulse_ms};
                        ADDR_WDOG_CTRL:   read_data <= {14'd0, wdog_tripped, wdog_enable, wdog_timeout_ms};
                        default:          read_data <= 32'd0;
                    endcase
                end
            end else begin
                read_valid <= 1'b0;
            end
        end
    end

    // =========================================================================
    // SWD Clock Prescaler
    // =========================================================================
    reg [15:0] clk_cnt;
    wire tick = (clk_cnt >= reg_clk_div);

    always @(posedge s_axi_aclk) begin
        if (!s_axi_aresetn || !fsm_busy) begin
            clk_cnt <= 16'd0;
        end else if (tick) begin
            clk_cnt <= 16'd0;
        end else begin
            clk_cnt <= clk_cnt + 1'b1;
        end
    end

    // Monitor external SWCLK / SWDIO pad anomalies >= 30 ns after driven edges
    always @(posedge s_axi_aclk) begin
        if (!s_axi_aresetn) begin
            diag_hi_dips        <= 16'd0;
            diag_lo_spikes      <= 16'd0;
            diag_swdio_glitches <= 16'd0;
            diag_bus_faults     <= 16'd0;
        end else begin
            if (wr_en && wr_addr[6:0] == ADDR_DIAG) begin
                diag_hi_dips   <= 16'd0;
                diag_lo_spikes <= 16'd0;
            end else if (fsm_busy && !swd_released && clk_cnt >= 16'd3) begin
                if (swclk_o && !swclk_sync_r[0] && diag_hi_dips != 16'hFFFF)
                    diag_hi_dips <= diag_hi_dips + 1'b1;
                if (!swclk_o && swclk_sync_r[0] && diag_lo_spikes != 16'hFFFF)
                    diag_lo_spikes <= diag_lo_spikes + 1'b1;
            end

            if (wr_en && wr_addr[6:0] == ADDR_DIAG2) begin
                diag_swdio_glitches <= 16'd0;
                diag_bus_faults     <= 16'd0;
            end else begin
                if (fsm_busy && !swd_released && !swdio_t && clk_cnt >= 16'd3 &&
                    (swdio_o != swdio_sample) && diag_swdio_glitches != 16'hFFFF)
                    diag_swdio_glitches <= diag_swdio_glitches + 1'b1;
                if (act_fault && diag_bus_faults != 16'hFFFF)
                    diag_bus_faults <= diag_bus_faults + 1'b1;
            end
        end
    end

    // =========================================================================
    // SWD Hardware State Machine (FSM)
    // =========================================================================
    localparam ST_IDLE          = 4'd0;
    localparam ST_HEADER        = 4'd1;
    localparam ST_TRN1          = 4'd2;
    localparam ST_ACK           = 4'd3;
    localparam ST_RDATA         = 4'd4;
    localparam ST_TRN_READ_END  = 4'd5;
    localparam ST_TRN2          = 4'd6;
    localparam ST_WDATA         = 4'd7;
    localparam ST_IDLE_CYCLES   = 4'd8;
    localparam ST_RAW           = 4'd9;

    reg [3:0]  state;
    reg [7:0]  header_byte;
    reg [5:0]  bit_idx;
    reg [31:0] shift_reg;
    reg [4:0]  idle_cnt;
    reg [4:0]  active_idle;
    reg [5:0]  active_raw_len;
    reg [31:0] active_wdata;
    reg        phase;
    reg        sample_parity;
    reg [2:0]  turn_count;
    reg        active_rnw;

    wire apndp          = batch_busy ? cur_req[0]   : reg_ctrl[1];
    wire rnw            = batch_busy ? cur_req[1]   : reg_ctrl[2];
    wire [1:0] a23      = batch_busy ? cur_req[3:2] : reg_ctrl[4:3];
    wire hdr_par        = apndp ^ rnw ^ a23[0] ^ a23[1];
    wire [4:0] cfg_idle = batch_busy ? cur_idle     : reg_ctrl[12:8];
    wire cfg_raw_mode   = batch_busy ? cur_raw_mode : reg_ctrl[14];
    wire [5:0] cfg_rlen = batch_busy ? cur_raw_len  : reg_raw_len;
    wire [31:0] cfg_wdat= batch_busy ? cur_wdata    : reg_wdata;
    wire [2:0] cfg_turnaround = {1'b0, reg_ctrl[19:18]} + 3'd1;
    wire cfg_data_phase = reg_ctrl[20];

    reg [2:0]  ack_now;
    reg [31:0] raw_next_shift;

    always @(posedge s_axi_aclk) begin
        if (!s_axi_aresetn || watchdog_abort_pulse) begin
            state          <= ST_IDLE;
            fsm_busy       <= 1'b0;
            sticky_done    <= 1'b0;
            target_ack     <= 3'b000;
            parity_err     <= 1'b0;
            swclk_o        <= 1'b1;
            swdio_o        <= 1'b0;
            swdio_t        <= 1'b0;
            phase          <= 1'b0;
            bit_idx        <= 6'd0;
            idle_cnt       <= 5'd0;
            active_idle    <= 5'd8;
            active_raw_len <= 6'd32;
            active_wdata   <= 32'd0;
            active_rnw     <= 1'b0;
            header_byte    <= 8'd0;
            shift_reg      <= 32'd0;
            if (!s_axi_aresetn) begin
                reg_rdata  <= 32'd0;
                completed  <= 32'd0;
            end
            sample_parity  <= 1'b0;
            turn_count     <= 3'd0;
            act_fault      <= 1'b0;
        end else begin
            act_fault <= 1'b0;

            case (state)
                ST_IDLE: begin
                    if (pin_override) begin
                        swclk_o <= ov_swclk;
                        swdio_o <= ov_swdio_o;
                        swdio_t <= ov_swdio_t;
                    end else begin
                        swclk_o <= 1'b1;
                        swdio_o <= 1'b0;
                        swdio_t <= 1'b0;
                    end
                    phase    <= 1'b0;
                    fsm_busy <= 1'b0;

                    if (fsm_start_pulse || batch_fsm_start) begin
                        fsm_busy       <= 1'b1;
                        sticky_done    <= 1'b0;
                        parity_err     <= 1'b0;
                        target_ack     <= 3'b111;
                        turn_count     <= 3'd0;
                        swclk_o        <= 1'b1;
                        active_idle    <= cfg_idle;
                        active_raw_len <= cfg_rlen;
                        active_wdata   <= cfg_wdat;
                        active_rnw     <= rnw;

                        if (cfg_raw_mode) begin
                            state     <= ST_RAW;
                            bit_idx   <= 6'd0;
                            shift_reg <= cfg_wdat;
                        end else begin
                            header_byte <= {1'b1, 1'b0, hdr_par, a23[1], a23[0], rnw, apndp, 1'b1};
                            bit_idx     <= 6'd0;
                            state       <= ST_HEADER;
                        end
                    end
                end

                ST_HEADER: begin
                    if (tick) begin
                        if (!phase) begin
                            swclk_o <= 1'b0;
                            swdio_t <= 1'b0;
                            swdio_o <= header_byte[bit_idx[2:0]];
                            phase   <= 1'b1;
                        end else begin
                            swclk_o <= 1'b1;
                            phase   <= 1'b0;
                            if (bit_idx == 6'd7) begin
                                state   <= ST_TRN1;
                                bit_idx <= 6'd0;
                            end else begin
                                bit_idx <= bit_idx + 1'b1;
                            end
                        end
                    end
                end

                ST_TRN1: begin
                    if (tick) begin
                        if (!phase) begin
                            swclk_o <= 1'b0;
                            swdio_t <= 1'b1;
                            phase   <= 1'b1;
                        end else begin
                            swclk_o <= 1'b1;
                            phase   <= 1'b0;
                            if (turn_count + 1'b1 >= cfg_turnaround) begin
                                state      <= ST_ACK;
                                bit_idx    <= 6'd0;
                                turn_count <= 3'd0;
                            end else begin
                                turn_count <= turn_count + 1'b1;
                            end
                        end
                    end
                end

                ST_ACK: begin
                    if (tick) begin
                        if (!phase) begin
                            swclk_o <= 1'b0;
                            swdio_t <= 1'b1;
                            phase   <= 1'b1;
                        end else begin
                            swclk_o <= 1'b1;
                            phase   <= 1'b0;
                            target_ack[bit_idx[1:0]] <= swdio_sample;

                            if (bit_idx == 6'd2) begin
                                bit_idx <= 6'd0;
                                ack_now = {swdio_sample, target_ack[1:0]};
                                if (ack_now == 3'b001) begin
                                    if (active_rnw) begin
                                        state <= ST_RDATA;
                                    end else begin
                                        state     <= ST_TRN2;
                                        shift_reg <= active_wdata;
                                    end
                                end else begin
                                    if (ack_now != 3'b010)
                                        act_fault <= 1'b1;
                                    if (cfg_data_phase && (ack_now == 3'b010 || ack_now == 3'b100)) begin
                                        if (active_rnw) begin
                                            state <= ST_RDATA;
                                        end else begin
                                            state     <= ST_TRN2;
                                            shift_reg <= 32'd0;
                                        end
                                    end else begin
                                        state <= ST_TRN_READ_END;
                                    end
                                    idle_cnt <= 5'd0;
                                end
                            end else begin
                                bit_idx <= bit_idx + 1'b1;
                            end
                        end
                    end
                end

                ST_RDATA: begin
                    if (tick) begin
                        if (!phase) begin
                            swclk_o <= 1'b0;
                            swdio_t <= 1'b1;
                            phase   <= 1'b1;
                        end else begin
                            swclk_o <= 1'b1;
                            phase   <= 1'b0;
                            if (bit_idx < 6'd32) begin
                                shift_reg[bit_idx[4:0]] <= swdio_sample;
                                bit_idx <= bit_idx + 1'b1;
                            end else begin
                                sample_parity <= swdio_sample;
                                reg_rdata     <= shift_reg;
                                parity_err    <= (swdio_sample != (^shift_reg));
                                if (swdio_sample != (^shift_reg)) act_fault <= 1'b1;
                                state         <= ST_TRN_READ_END;
                                bit_idx       <= 6'd0;
                                idle_cnt      <= 5'd0;
                            end
                        end
                    end
                end

                ST_TRN_READ_END: begin
                    if (tick) begin
                        if (!phase) begin
                            swclk_o <= 1'b0;
                            swdio_t <= 1'b1;
                            phase   <= 1'b1;
                        end else begin
                            swclk_o <= 1'b1;
                            phase   <= 1'b0;
                            if (turn_count + 1'b1 >= cfg_turnaround) begin
                                state      <= ST_IDLE_CYCLES;
                                idle_cnt   <= 5'd0;
                                turn_count <= 3'd0;
                            end else begin
                                turn_count <= turn_count + 1'b1;
                            end
                        end
                    end
                end

                ST_TRN2: begin
                    if (tick) begin
                        if (!phase) begin
                            swclk_o <= 1'b0;
                            swdio_t <= 1'b1;
                            phase   <= 1'b1;
                        end else begin
                            swclk_o <= 1'b1;
                            phase   <= 1'b0;
                            if (turn_count + 1'b1 >= cfg_turnaround) begin
                                state      <= ST_WDATA;
                                bit_idx    <= 6'd0;
                                turn_count <= 3'd0;
                            end else begin
                                turn_count <= turn_count + 1'b1;
                            end
                        end
                    end
                end

                ST_WDATA: begin
                    if (tick) begin
                        if (!phase) begin
                            swclk_o <= 1'b0;
                            swdio_t <= 1'b0;
                            if (bit_idx < 6'd32)
                                swdio_o <= shift_reg[bit_idx[4:0]];
                            else
                                swdio_o <= ^shift_reg;
                            phase <= 1'b1;
                        end else begin
                            swclk_o <= 1'b1;
                            phase   <= 1'b0;
                            if (bit_idx == 6'd32) begin
                                state    <= ST_IDLE_CYCLES;
                                idle_cnt <= 5'd0;
                                bit_idx  <= 6'd0;
                            end else begin
                                bit_idx <= bit_idx + 1'b1;
                            end
                        end
                    end
                end

                ST_IDLE_CYCLES: begin
                    if (active_idle == 5'd0) begin
                        swdio_o     <= 1'b0;
                        swdio_t     <= 1'b0;
                        state       <= ST_IDLE;
                        fsm_busy    <= 1'b0;
                        sticky_done <= 1'b1;
                        completed   <= completed + 1'b1;
                    end else if (tick) begin
                        if (!phase) begin
                            swclk_o <= 1'b0;
                            swdio_t <= 1'b0;
                            swdio_o <= 1'b0;
                            phase   <= 1'b1;
                        end else begin
                            swclk_o <= 1'b1;
                            phase   <= 1'b0;
                            if (idle_cnt >= (active_idle - 1'b1)) begin
                                swdio_o     <= 1'b0;
                                state       <= ST_IDLE;
                                fsm_busy    <= 1'b0;
                                sticky_done <= 1'b1;
                                completed   <= completed + 1'b1;
                            end else begin
                                idle_cnt <= idle_cnt + 1'b1;
                            end
                        end
                    end
                end

                ST_RAW: begin
                    if (tick) begin
                        if (!phase) begin
                            swclk_o <= 1'b0;
                            if (reg_ctrl[16]) begin
                                swdio_t <= 1'b1;
                            end else begin
                                swdio_t <= 1'b0;
                                swdio_o <= shift_reg[bit_idx[4:0]];
                            end
                            phase <= 1'b1;
                        end else begin
                            swclk_o <= 1'b1;
                            phase   <= 1'b0;

                            if (reg_ctrl[16]) begin
                                raw_next_shift = shift_reg;
                                raw_next_shift[bit_idx[4:0]] = swdio_sample;
                                shift_reg <= raw_next_shift;
                                if (active_raw_len == 6'd0 || bit_idx >= (active_raw_len - 1'b1))
                                    reg_rdata <= raw_next_shift;
                            end

                            if (active_raw_len == 6'd0 || bit_idx >= (active_raw_len - 1'b1)) begin
                                state       <= ST_IDLE;
                                fsm_busy    <= 1'b0;
                                sticky_done <= 1'b1;
                                completed   <= completed + 1'b1;
                            end else begin
                                bit_idx <= bit_idx + 1'b1;
                            end
                        end
                    end
                end

                default: state <= ST_IDLE;
            endcase
        end
    end

endmodule
