//
// axi_uart_engine.v - Programmable-Baud BRAM-FIFO AXI4-Lite UART (ABI 4 - "UAR4")
// Target: Xilinx Zynq-7000 PL (XC7Z010-1CLG400C)
//
// Features:
//  - 1024-entry x 8-bit TX BRAM FIFO & 1024-entry x 10-bit RX BRAM FIFO
//  - Runtime-programmable 16-bit bit-period divider (100 MHz / baud, 300..3M+ baud)
//  - Configurable 7/8 data bits, none/odd/even parity, 1/2 stop bits, internal loopback
//  - 3-sample majority vote RX bit-center sampling for jumper-wire noise immunity
//  - Watermark + RX idle-timeout + TX empty level-high irq_out for uio_pdrv_genirq
//
`timescale 1ns / 1ps

module axi_uart_engine #(
    parameter integer C_S_AXI_DATA_WIDTH = 32,
    parameter integer C_S_AXI_ADDR_WIDTH = 6,
    parameter integer DEFAULT_BAUD_DIV   = 868 // 100,000,000 / 115,200 = 868
)(
    input  wire                              s_axi_aclk,
    input  wire                              s_axi_aresetn,

    input  wire [C_S_AXI_ADDR_WIDTH-1:0]     s_axi_awaddr,
    input  wire [2:0]                        s_axi_awprot,
    input  wire                              s_axi_awvalid,
    output wire                              s_axi_awready,

    input  wire [C_S_AXI_DATA_WIDTH-1:0]     s_axi_wdata,
    input  wire [(C_S_AXI_DATA_WIDTH/8)-1:0] s_axi_wstrb,
    input  wire                              s_axi_wvalid,
    output wire                              s_axi_wready,

    output wire [1:0]                        s_axi_bresp,
    output wire                              s_axi_bvalid,
    input  wire                              s_axi_bready,

    input  wire [C_S_AXI_ADDR_WIDTH-1:0]     s_axi_araddr,
    input  wire [2:0]                        s_axi_arprot,
    input  wire                              s_axi_arvalid,
    output wire                              s_axi_arready,

    output wire [C_S_AXI_DATA_WIDTH-1:0]     s_axi_rdata,
    output wire [1:0]                        s_axi_rresp,
    output wire                              s_axi_rvalid,
    input  wire                              s_axi_rready,

    output reg                               uart_tx,
    input  wire                              uart_rx,
    output wire                              irq_out
);

    localparam ADDR_RX_POP   = 6'h00; // [31]=valid [9]=perr [8]=ferr [7:0]=data
    localparam ADDR_TX_PUSH  = 6'h04; // Write [7:0] into TX FIFO
    localparam ADDR_STATUS   = 6'h08; // [30:20]=tx_cnt [18:8]=rx_cnt [6]=perr [5]=ferr [4]=ovr [3]=tx_busy [2]=tx_empty [1]=tx_full [0]=rx_not_empty
    localparam ADDR_CTRL     = 6'h0C; // [23:16]=rx_watermark [8]=loopback [7]=7bit [6]=2stop [5:4]=parity [3]=clr_err [2]=rx_rst [1]=tx_rst [0]=en
    localparam ADDR_BAUD_DIV = 6'h10; // [15:0]=clks_per_bit (>= 16)
    localparam ADDR_IRQ      = 6'h14; // [18]=en_err [17]=en_tx [16]=en_rx | [2]=err(W1C) [1]=tx_empty_evt(W1C) [0]=rx_rdy
    localparam ADDR_ID       = 6'h18; // 0x55415204 ("UAR4")
    localparam ADDR_COUNTERS = 6'h1C; // [31:16]=tx_bytes [15:0]=rx_bytes

    // AXI4-Lite Slave
    wire wr_en, rd_en;
    wire [C_S_AXI_ADDR_WIDTH-1:0] wr_addr, rd_addr;
    wire [31:0] wr_data;
    wire [3:0]  wr_strb;
    reg  [31:0] read_data;
    reg         read_valid;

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

    // Control Registers
    reg        cfg_en;
    reg [1:0]  cfg_parity;   // 0=none, 1=odd, 2=even
    reg        cfg_two_stop;
    reg        cfg_seven_bit;
    reg        cfg_loopback;
    reg [7:0]  cfg_rx_watermark;
    reg [15:0] reg_baud_div;
    reg        irq_en_rx, irq_en_tx, irq_en_err;
    reg        irq_tx_empty_evt;
    reg        err_overrun, err_framing, err_parity;
    reg [15:0] stat_rx_bytes, stat_tx_bytes;

    // 1024-entry BRAM FIFOs
    (* ram_style = "block" *) reg [7:0] tx_mem [0:1023];
    (* ram_style = "block" *) reg [9:0] rx_mem [0:1023];
    reg [10:0] tx_wr_ptr, tx_rd_ptr, tx_cnt;
    reg [10:0] rx_wr_ptr, rx_rd_ptr, rx_cnt;
    reg [7:0]  tx_pop_byte;
    reg [9:0]  rx_pop_word;

    wire tx_rst = wr_en && (wr_addr[5:0] == ADDR_CTRL) && wr_strb[0] && wr_data[1];
    wire rx_rst = wr_en && (wr_addr[5:0] == ADDR_CTRL) && wr_strb[0] && wr_data[2];
    wire clr_err= wr_en && (wr_addr[5:0] == ADDR_CTRL) && wr_strb[0] && wr_data[3];

    wire tx_push_en = wr_en && (wr_addr[5:0] == ADDR_TX_PUSH) && (tx_cnt < 11'd1024);
    wire rx_pop_en  = rd_en && (rd_addr[5:0] == ADDR_RX_POP)  && (rx_cnt != 11'd0);

    reg  tx_pop_req;
    reg  rx_push_en;
    reg  [9:0] rx_push_word;

    always @(posedge s_axi_aclk) begin
        if (tx_push_en) tx_mem[tx_wr_ptr[9:0]] <= wr_data[7:0];
        if (tx_pop_req) tx_pop_byte <= tx_mem[tx_rd_ptr[9:0]];

        if (rx_push_en && rx_cnt < 11'd1024) rx_mem[rx_wr_ptr[9:0]] <= rx_push_word;
        if (rx_pop_en) rx_pop_word <= rx_mem[rx_rd_ptr[9:0]];
    end

    // TX Engine
    localparam TX_IDLE  = 2'd0;
    localparam TX_LOAD  = 2'd1;
    localparam TX_SHIFT = 2'd2;
    reg [1:0]  tx_state;
    reg [15:0] tx_baud_cnt;
    reg [10:0] tx_frame;   // start + 8 data/parity + stop bits
    reg [3:0]  tx_bit_rem; // bits remaining
    reg        tx_was_busy;

    wire tx_busy = (tx_state != TX_IDLE) || (tx_cnt != 11'd0);

    always @(posedge s_axi_aclk) begin
        if (!s_axi_aresetn || tx_rst) begin
            tx_wr_ptr        <= 11'd0;
            tx_rd_ptr        <= 11'd0;
            tx_cnt           <= 11'd0;
            tx_pop_req       <= 1'b0;
            tx_state         <= TX_IDLE;
            tx_baud_cnt      <= 16'd0;
            tx_frame         <= 11'h7FF;
            tx_bit_rem       <= 4'd0;
            uart_tx          <= 1'b1;
            stat_tx_bytes    <= 16'd0;
            tx_was_busy      <= 1'b0;
            irq_tx_empty_evt <= 1'b0;
        end else begin
            tx_pop_req <= 1'b0;

            if (wr_en && wr_addr[5:0] == ADDR_IRQ && wr_strb[0] && wr_data[1])
                irq_tx_empty_evt <= 1'b0;

            if (tx_push_en)
                tx_wr_ptr <= tx_wr_ptr + 1'b1;
            if (tx_pop_req)
                tx_rd_ptr <= tx_rd_ptr + 1'b1;
            case ({tx_push_en, tx_pop_req})
                2'b10: tx_cnt <= tx_cnt + 1'b1;
                2'b01: tx_cnt <= tx_cnt - 1'b1;
                default: ;
            endcase

            case (tx_state)
                TX_IDLE: begin
                    uart_tx <= 1'b1;
                    if (cfg_en && tx_cnt != 11'd0 && !tx_pop_req) begin
                        tx_pop_req  <= 1'b1;
                        tx_state    <= TX_LOAD;
                        tx_was_busy <= 1'b1;
                    end else if (tx_was_busy && tx_cnt == 11'd0) begin
                        tx_was_busy      <= 1'b0;
                        irq_tx_empty_evt <= 1'b1;
                    end
                end

                TX_LOAD: begin
                    // tx_pop_byte becomes valid at end of TX_IDLE->TX_LOAD BRAM cycle? Wait: tx_pop_req pulsed on TX_IDLE->TX_LOAD so BRAM registers tx_pop_byte during TX_LOAD; load in next state OR 1 wait!
                    // Actually in TX_IDLE: tx_pop_req <= 1 makes tx_pop_req HIGH during TX_LOAD, so tx_pop_byte is ready at the end of TX_LOAD -> start bit right after!
                    tx_baud_cnt <= 16'd0;
                    tx_state    <= TX_SHIFT;
                    tx_bit_rem  <= 4'd0; // 0 = prep sentinel on entry
                end

                TX_SHIFT: begin : tx_shifter
                    reg       pbit;
                    reg [7:0] dmasked;
                    if (tx_bit_rem == 4'd0) begin
                        dmasked = cfg_seven_bit ? {1'b0, tx_pop_byte[6:0]} : tx_pop_byte;
                        pbit    = (cfg_parity == 2'd1) ? (~(^dmasked)) : (^dmasked);
                        if (cfg_seven_bit) begin
                            if (cfg_parity != 2'd0) begin
                                tx_frame   <= {3'b111, pbit, dmasked[6:0]};
                                tx_bit_rem <= cfg_two_stop ? 4'd11 : 4'd10;
                            end else begin
                                tx_frame   <= {4'b1111, dmasked[6:0]};
                                tx_bit_rem <= cfg_two_stop ? 4'd10 : 4'd9;
                            end
                        end else begin
                            if (cfg_parity != 2'd0) begin
                                tx_frame   <= {2'b11, pbit, dmasked};
                                tx_bit_rem <= cfg_two_stop ? 4'd12 : 4'd11;
                            end else begin
                                tx_frame   <= {3'b111, dmasked};
                                tx_bit_rem <= cfg_two_stop ? 4'd11 : 4'd10;
                            end
                        end
                        uart_tx       <= 1'b0;
                        tx_baud_cnt   <= 16'd0;
                        stat_tx_bytes <= stat_tx_bytes + 1'b1;
                    end else if (tx_baud_cnt + 1'b1 >= reg_baud_div) begin
                        tx_baud_cnt <= 16'd0;
                        uart_tx     <= tx_frame[0];
                        tx_frame    <= {1'b1, tx_frame[10:1]};
                        if (tx_bit_rem == 4'd1) begin
                            tx_state <= TX_IDLE;
                        end else begin
                            tx_bit_rem <= tx_bit_rem - 1'b1;
                        end
                    end else begin
                        tx_baud_cnt <= tx_baud_cnt + 1'b1;
                    end
                end

                default: tx_state <= TX_IDLE;
            endcase
        end
    end

    // RX Synchronizer + Majority Filter + Idle Timeout
    (* ASYNC_REG = "TRUE" *) reg [2:0] rx_sync;
    wire rx_raw_pin = cfg_loopback ? uart_tx : uart_rx;
    always @(posedge s_axi_aclk) begin
        if (!s_axi_aresetn) rx_sync <= 3'b111;
        else rx_sync <= {rx_sync[1:0], rx_raw_pin};
    end
    wire rx_in = rx_sync[2];

    localparam RX_IDLE  = 2'd0;
    localparam RX_START = 2'd1;
    localparam RX_BITS  = 2'd2;
    localparam RX_STOP  = 2'd3;
    reg [1:0]  rx_state;
    reg [15:0] rx_baud_cnt;
    reg [3:0]  rx_bit_idx;
    reg [3:0]  rx_target_bits;
    reg [8:0]  rx_shift;
    reg [2:0]  rx_maj;
    reg [19:0] rx_idle_cnt;
    reg        rx_idle_expired;

    wire       sample_voted = (rx_maj[0] & rx_maj[1]) | (rx_maj[1] & rx_maj[2]) | (rx_maj[0] & rx_maj[2]);
    wire [15:0] half_bit = {1'b0, reg_baud_div[15:1]};
    wire [19:0] idle_limit = {reg_baud_div, 4'd0} + {1'b0, reg_baud_div, 3'd0}; // ~24 bit times (~2 byte idle)

    always @(posedge s_axi_aclk) begin
        if (!s_axi_aresetn || rx_rst) begin
            rx_wr_ptr       <= 11'd0;
            rx_rd_ptr       <= 11'd0;
            rx_cnt          <= 11'd0;
            rx_push_en      <= 1'b0;
            rx_push_word    <= 10'd0;
            rx_state        <= RX_IDLE;
            rx_baud_cnt     <= 16'd0;
            rx_bit_idx      <= 4'd0;
            rx_target_bits  <= 4'd8;
            rx_shift        <= 9'd0;
            rx_maj          <= 3'b111;
            rx_idle_cnt     <= 20'd0;
            rx_idle_expired <= 1'b0;
            err_overrun     <= 1'b0;
            err_framing     <= 1'b0;
            err_parity      <= 1'b0;
            stat_rx_bytes   <= 16'd0;
        end else begin
            rx_push_en <= 1'b0;

            if (clr_err || (wr_en && wr_addr[5:0] == ADDR_IRQ && wr_strb[0] && wr_data[2])) begin
                err_overrun <= 1'b0;
                err_framing <= 1'b0;
                err_parity  <= 1'b0;
            end

            if (rx_push_en) begin
                if (rx_cnt < 11'd1024)
                    rx_wr_ptr <= rx_wr_ptr + 1'b1;
                else
                    err_overrun <= 1'b1;
            end
            if (rx_pop_en)
                rx_rd_ptr <= rx_rd_ptr + 1'b1;

            case ({rx_push_en && (rx_cnt < 11'd1024), rx_pop_en})
                2'b10: rx_cnt <= rx_cnt + 1'b1;
                2'b01: rx_cnt <= rx_cnt - 1'b1;
                default: ;
            endcase

            // Track idle time since last received byte for low-latency IRQ wakeup
            if (rx_cnt == 11'd0 || rx_push_en) begin
                rx_idle_cnt     <= 20'd0;
                rx_idle_expired <= 1'b0;
            end else if (!rx_idle_expired) begin
                if (rx_idle_cnt >= idle_limit) rx_idle_expired <= 1'b1;
                else rx_idle_cnt <= rx_idle_cnt + 1'b1;
            end

            case (rx_state)
                RX_IDLE: begin
                    if (cfg_en && !rx_in) begin
                        rx_state       <= RX_START;
                        rx_baud_cnt    <= 16'd0;
                        rx_bit_idx     <= 4'd0;
                        rx_target_bits <= (cfg_seven_bit ? 4'd7 : 4'd8) + ((cfg_parity != 2'd0) ? 4'd1 : 4'd0);
                        rx_shift       <= 9'd0;
                    end
                end

                RX_START: begin
                    if (rx_baud_cnt + 1'b1 >= half_bit) begin
                        if (!rx_in) begin
                            rx_baud_cnt <= 16'd0;
                            rx_state    <= RX_BITS;
                        end else begin
                            rx_state    <= RX_IDLE; // Glitch rejected
                        end
                    end else begin
                        rx_baud_cnt <= rx_baud_cnt + 1'b1;
                    end
                end

                RX_BITS: begin
                    rx_baud_cnt <= rx_baud_cnt + 1'b1;
                    if (rx_baud_cnt == reg_baud_div - 16'd4) rx_maj[0] <= rx_in;
                    if (rx_baud_cnt == reg_baud_div - 16'd3) rx_maj[1] <= rx_in;
                    if (rx_baud_cnt == reg_baud_div - 16'd2) rx_maj[2] <= rx_in;

                    if (rx_baud_cnt + 1'b1 >= reg_baud_div) begin
                        rx_baud_cnt <= 16'd0;
                        rx_shift[rx_bit_idx] <= sample_voted;
                        if (rx_bit_idx + 1'b1 >= rx_target_bits) begin
                            rx_state <= RX_STOP;
                        end else begin
                            rx_bit_idx <= rx_bit_idx + 1'b1;
                        end
                    end
                end

                RX_STOP: begin : rx_stop_blk
                    reg [15:0] stop_limit;
                    stop_limit = reg_baud_div - {3'd0, reg_baud_div[15:3]} - 16'd1; // ~0.875 bit time (t=10.375 inside stop bit)
                    rx_baud_cnt <= rx_baud_cnt + 1'b1;
                    if (rx_baud_cnt == stop_limit - 16'd3) rx_maj[0] <= rx_in;
                    if (rx_baud_cnt == stop_limit - 16'd2) rx_maj[1] <= rx_in;
                    if (rx_baud_cnt == stop_limit - 16'd1) rx_maj[2] <= rx_in;

                    if (rx_baud_cnt >= stop_limit) begin : finish_rx
                        reg       ferr, perr;
                        reg [7:0] dbyte;
                        ferr  = !sample_voted;
                        dbyte = cfg_seven_bit ? {1'b0, rx_shift[6:0]} : rx_shift[7:0];
                        if (cfg_parity == 2'd0) begin
                            perr = 1'b0;
                        end else begin
                            perr = ((cfg_parity == 2'd1) ? (~(^dbyte)) : (^dbyte)) != (cfg_seven_bit ? rx_shift[7] : rx_shift[8]);
                        end
                        if (ferr) err_framing <= 1'b1;
                        if (perr) err_parity  <= 1'b1;
                        rx_push_en    <= 1'b1;
                        rx_push_word  <= {perr, ferr, dbyte};
                        stat_rx_bytes <= stat_rx_bytes + 1'b1;
                        rx_state      <= RX_IDLE;
                    end
                end

                default: rx_state <= RX_IDLE;
            endcase
        end
    end

    // Register Configuration & Read Logic
    always @(posedge s_axi_aclk) begin
        if (!s_axi_aresetn) begin
            cfg_en           <= 1'b1;
            cfg_parity       <= 2'd0;
            cfg_two_stop     <= 1'b0;
            cfg_seven_bit    <= 1'b0;
            cfg_loopback     <= 1'b0;
            cfg_rx_watermark <= 8'd1;
            reg_baud_div     <= DEFAULT_BAUD_DIV[15:0];
            irq_en_rx        <= 1'b1;
            irq_en_tx        <= 1'b0;
            irq_en_err       <= 1'b0;
        end else if (wr_en) begin
            case (wr_addr[5:0])
                ADDR_CTRL: begin
                    if (wr_strb[0]) begin
                        cfg_en        <= wr_data[0];
                        cfg_parity    <= wr_data[5:4];
                        cfg_two_stop  <= wr_data[6];
                        cfg_seven_bit <= wr_data[7];
                    end
                    if (wr_strb[1]) cfg_loopback     <= wr_data[8];
                    if (wr_strb[2]) cfg_rx_watermark <= (wr_data[23:16] == 8'd0) ? 8'd1 : wr_data[23:16];
                end
                ADDR_BAUD_DIV: begin : upd_baud
                    reg [15:0] next_div;
                    next_div = reg_baud_div;
                    if (wr_strb[0]) next_div[7:0]  = wr_data[7:0];
                    if (wr_strb[1]) next_div[15:8] = wr_data[15:8];
                    reg_baud_div <= (next_div < 16'd16) ? 16'd16 : next_div;
                end
                ADDR_IRQ: begin
                    if (wr_strb[2]) begin
                        irq_en_rx  <= wr_data[16];
                        irq_en_tx  <= wr_data[17];
                        irq_en_err <= wr_data[18];
                    end
                end
                default: ;
            endcase
        end
    end

    wire irq_rx_rdy = (rx_cnt != 11'd0) && ((rx_cnt >= {3'd0, cfg_rx_watermark}) || rx_idle_expired);
    wire irq_err_any = err_overrun || err_framing || err_parity;
    assign irq_out = (irq_rx_rdy && irq_en_rx) || (irq_tx_empty_evt && irq_en_tx) || (irq_err_any && irq_en_err);

    reg rx_read_lat;
    always @(posedge s_axi_aclk) begin
        if (!s_axi_aresetn) begin
            read_valid  <= 1'b0;
            read_data   <= 32'd0;
            rx_read_lat <= 1'b0;
        end else begin
            rx_read_lat <= 1'b0;
            if (rx_read_lat) begin
                read_valid <= 1'b1;
                read_data  <= {1'b1, 21'd0, rx_pop_word};
            end else if (rd_en) begin
                if (rd_addr[5:0] == ADDR_RX_POP) begin
                    if (rx_cnt == 11'd0) begin
                        read_valid <= 1'b1;
                        read_data  <= 32'd0;
                    end else begin
                        read_valid  <= 1'b0;
                        rx_read_lat <= 1'b1;
                    end
                end else begin
                    read_valid <= 1'b1;
                    case (rd_addr[5:0])
                        ADDR_STATUS:   read_data <= {1'b0, tx_cnt, 1'b0, rx_cnt, 1'b0,
                                                     err_parity, err_framing, err_overrun,
                                                     tx_busy, (tx_cnt == 11'd0), (tx_cnt == 11'd1024), (rx_cnt != 11'd0)};
                        ADDR_CTRL:     read_data <= {8'd0, cfg_rx_watermark, 7'd0, cfg_loopback,
                                                     cfg_seven_bit, cfg_two_stop, cfg_parity, 3'd0, cfg_en};
                        ADDR_BAUD_DIV: read_data <= {16'd0, reg_baud_div};
                        ADDR_IRQ:      read_data <= {13'd0, irq_en_err, irq_en_tx, irq_en_rx,
                                                     13'd0, irq_err_any, irq_tx_empty_evt, irq_rx_rdy};
                        ADDR_ID:       read_data <= 32'h55415204;
                        ADDR_COUNTERS: read_data <= {stat_tx_bytes, stat_rx_bytes};
                        default:       read_data <= 32'd0;
                    endcase
                end
            end else begin
                read_valid <= 1'b0;
            end
        end
    end

endmodule
