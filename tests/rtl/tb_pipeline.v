`timescale 1ns/1ps
module tb_pipeline;
    reg clk = 0;
    always #5 clk = !clk;
    reg resetn = 0;

    // SWD AXI4-Lite Signals (7-bit address for ABI 4)
    reg [6:0] awaddr = 0, araddr = 0;
    reg [31:0] wdata = 0;
    reg [3:0] wstrb = 15;
    reg awvalid = 0, wvalid = 0, bready = 0, arvalid = 0, rready = 0;
    wire awready, wready, bvalid, arready, rvalid;
    wire [31:0] rdata;

    wire hw_enable, released, swclk, swdio_out, swdio_tri, nrst_tri;
    wire act_pulse, act_prog, act_fault, swd_irq;
    reg [2:0] ack_value = 1;
    reg [31:0] read_word = 32'h2BA01477;
    reg force_bad_parity = 0;
    reg [7:0] raw_in_byte = 8'hA5;

    // Optional wait-injection mode for testing hardware WAIT retry inside Batch FIFO
    reg inject_wait_twice = 0;
    reg [1:0] wait_rem = 0;
    wire [2:0] eff_ack = (wait_rem != 0) ? 3'b010 : ack_value;

    reg target_drv = 1'b1;
    wire parity_bit = (^read_word) ^ force_bad_parity;
    wire swclk_pin = (hw_enable && !released) ? swclk : 1'b1;
    wire nrst_pin  = nrst_tri ? 1'b1 : 1'b0;

    always @(posedge swclk_pin or negedge resetn) begin
        if (!resetn) begin
            target_drv <= 1'b1;
            wait_rem   <= 2'd0;
        end else if (swd.state == 3) begin
            target_drv <= #18 eff_ack[swd.bit_idx[1:0]];
            if (swd.bit_idx == 2 && wait_rem != 0)
                wait_rem <= wait_rem - 1'b1;
        end else if (swd.state == 4) begin
            target_drv <= #18 (swd.bit_idx < 32) ? read_word[swd.bit_idx[4:0]] : parity_bit;
        end else if (swd.state == 9 && swd.reg_ctrl[16]) begin
            target_drv <= #18 raw_in_byte[swd.bit_idx[2:0]];
        end else begin
            target_drv <= #18 1'b1;
        end
    end

    wire raw_bit0_drv = (swd.state == 9 && swd.reg_ctrl[16] && swd.bit_idx == 0) ? raw_in_byte[0] : target_drv;
    wire swdio_pin = (hw_enable && !released && !swdio_tri) ? swdio_out : raw_bit0_drv;

    // Fast CLK_HZ=10000 -> 10 cycles per simulated ms so nRST sequencer/watchdog run cleanly
    axi_swd_engine #(.CLK_HZ(10000)) swd (
        .s_axi_aclk(clk), .s_axi_aresetn(resetn),
        .s_axi_awaddr(awaddr), .s_axi_awprot(3'd0), .s_axi_awvalid(awvalid),
        .s_axi_awready(awready), .s_axi_wdata(wdata), .s_axi_wstrb(wstrb),
        .s_axi_wvalid(wvalid), .s_axi_wready(wready),
        .s_axi_bresp(), .s_axi_bvalid(bvalid), .s_axi_bready(bready),
        .s_axi_araddr(araddr), .s_axi_arprot(3'd0), .s_axi_arvalid(arvalid),
        .s_axi_arready(arready), .s_axi_rdata(rdata), .s_axi_rresp(),
        .s_axi_rvalid(rvalid), .s_axi_rready(rready),
        .swd_hw_en(hw_enable), .swd_released(released),
        .swclk_o(swclk), .swclk_i(swclk_pin),
        .swdio_o(swdio_out), .swdio_t(swdio_tri), .swdio_i(swdio_pin),
        .nrst_t(nrst_tri), .nrst_i(nrst_pin),
        .act_pulse(act_pulse), .act_prog(act_prog), .act_fault(act_fault),
        .irq_out(swd_irq)
    );

    // =========================================================================
    // AXI UART Engine Instance (Loopback / Programmable Baud + BRAM FIFO)
    // =========================================================================
    reg [5:0]  u_awaddr = 0, u_araddr = 0;
    reg [31:0] u_wdata = 0;
    reg        u_awvalid = 0, u_wvalid = 0, u_bready = 0, u_arvalid = 0, u_rready = 0;
    wire       u_awready, u_wready, u_bvalid, u_arready, u_rvalid;
    wire [31:0] u_rdata;
    wire       u_tx, u_irq;
    reg        u_rx_ext = 1'b1;

    axi_uart_engine #(.DEFAULT_BAUD_DIV(20)) uut_uart (
        .s_axi_aclk(clk), .s_axi_aresetn(resetn),
        .s_axi_awaddr(u_awaddr), .s_axi_awprot(3'd0), .s_axi_awvalid(u_awvalid),
        .s_axi_awready(u_awready), .s_axi_wdata(u_wdata), .s_axi_wstrb(4'hF),
        .s_axi_wvalid(u_wvalid), .s_axi_wready(u_wready),
        .s_axi_bresp(), .s_axi_bvalid(u_bvalid), .s_axi_bready(u_bready),
        .s_axi_araddr(u_araddr), .s_axi_arprot(3'd0), .s_axi_arvalid(u_arvalid),
        .s_axi_arready(u_arready), .s_axi_rdata(u_rdata), .s_axi_rresp(),
        .s_axi_rvalid(u_rvalid), .s_axi_rready(u_rready),
        .uart_tx(u_tx), .uart_rx(u_rx_ext), .irq_out(u_irq)
    );

    // =========================================================================
    // Status LED Controller Instance
    // =========================================================================
    reg [1:0] uart_tx = 2'b11;
    reg [1:0] uart_rx = 2'b11;
    wire [2:0] led_swd_n, swd_active_out;
    wire led_fault_n, uart_tx_active, uart_rx_active, swd_fault_active;

    plink_status_leds #(.CLK_HZ(10000)) leds (
        .clk(clk), .resetn(resetn),
        .swd_pulse({2'b00, act_pulse}),
        .swd_prog({2'b00, act_prog}),
        .swd_fault({2'b00, act_fault}),
        .uart_tx_pins(uart_tx),
        .uart_rx_pins(uart_rx),
        .led_swd_n(led_swd_n),
        .led_fault_n(led_fault_n),
        .swd_active_out(swd_active_out),
        .uart_tx_active(uart_tx_active),
        .uart_rx_active(uart_rx_active),
        .swd_fault_active(swd_fault_active)
    );

    task write_register;
        input [6:0] address;
        input [31:0] value;
        input integer gap;
        begin
            @(negedge clk); awaddr = address; awvalid = 1;
            while (!awready) @(negedge clk);
            @(negedge clk); awvalid = 0;
            repeat (gap) @(negedge clk);
            wdata = value; wvalid = 1;
            while (!wready) @(negedge clk);
            @(negedge clk); wvalid = 0;
            while (!bvalid) @(negedge clk);
            repeat (2) begin @(negedge clk); if (!bvalid) $fatal(1, "Lost write response"); end
            bready = 1; @(negedge clk); bready = 0;
        end
    endtask

    task read_register;
        input [6:0] address;
        input integer stall;
        output [31:0] value;
        reg [31:0] held;
        begin
            @(negedge clk); araddr = address; arvalid = 1;
            while (!arready) @(negedge clk);
            @(negedge clk); arvalid = 0;
            while (!rvalid) @(negedge clk);
            held = rdata;
            araddr = 8; arvalid = 1;
            repeat (stall) begin
                @(negedge clk);
                if (!rvalid || rdata !== held || arready) $fatal(1, "Read backpressure violation");
            end
            arvalid = 0; value = rdata; rready = 1;
            @(negedge clk); rready = 0;
        end
    endtask

    task write_data_first;
        input [6:0] address;
        input [31:0] value;
        begin
            @(negedge clk); wdata = value; wvalid = 1;
            while (!wready) @(negedge clk);
            @(negedge clk); wvalid = 0;
            repeat (4) @(negedge clk);
            awaddr = address; awvalid = 1;
            while (!awready) @(negedge clk);
            @(negedge clk); awvalid = 0;
            while (!bvalid) @(negedge clk);
            bready = 1; @(negedge clk); bready = 0;
        end
    endtask

    task uart_write;
        input [5:0] address;
        input [31:0] value;
        begin
            @(negedge clk); u_awaddr = address; u_awvalid = 1; u_wdata = value; u_wvalid = 1;
            while (!u_awready || !u_wready) @(negedge clk);
            @(negedge clk); u_awvalid = 0; u_wvalid = 0;
            while (!u_bvalid) @(negedge clk);
            u_bready = 1; @(negedge clk); u_bready = 0;
        end
    endtask

    task uart_read;
        input [5:0] address;
        output [31:0] value;
        begin
            @(negedge clk); u_araddr = address; u_arvalid = 1;
            while (!u_arready) @(negedge clk);
            @(negedge clk); u_arvalid = 0;
            while (!u_rvalid) @(negedge clk);
            value = u_rdata; u_rready = 1;
            @(negedge clk); u_rready = 0;
        end
    endtask

    reg [31:0] result;
    integer turn, data_phase, direction, ack_index;
    integer trn_first, trn_last, data_clocks, expected_data;

    always @(posedge swclk) begin
        if (swd.state == 2) trn_first = trn_first + 1;
        if (swd.state == 5 || swd.state == 6) trn_last = trn_last + 1;
        if (swd.state == 4 || swd.state == 7) data_clocks = data_clocks + 1;
    end

    initial begin
        #15000000; $fatal(1, "Simulation watchdog");
    end

    initial begin
        repeat (5) @(negedge clk);
        resetn = 1;
        repeat (4) @(negedge clk);

        // Idle PL LEDs must stay OFF
        if (led_swd_n !== 3'b111 || led_fault_n !== 1'b1)
            $fatal(1, "PL LEDs not off at idle: %b %b", led_swd_n, led_fault_n);
        if (uart_tx_active || uart_rx_active)
            $fatal(1, "UART activity must be 0 at idle");

        // W-before-AW and stalled AR backpressure
        write_data_first(7'h04, 24);
        read_register(7'h04, 5, result);
        if (result != 24) $fatal(1, "W-before-AW write failed");

        // Core ID ABI 4 ("SWD4") and safe reset defaults
        read_register(7'h18, 0, result);
        if (result != 32'h53574404 || !released || !nrst_tri)
            $fatal(1, "SWD ABI4 identity/safe reset failed: %h rel=%b nrst=%b", result, released, nrst_tri);

        // nRST Assert/Release & Hardware Sequencer Pulse (5 ms = 50 clks @ CLK_HZ=10000)
        write_register(7'h20, 32'h0000000D, 0);
        repeat (4) @(negedge clk);
        if (nrst_tri !== 1'b0) $fatal(1, "nRST did not assert LOW");
        write_register(7'h20, 32'h0000000C, 0);
        repeat (4) @(negedge clk);
        if (nrst_tri !== 1'b1) $fatal(1, "nRST did not release Hi-Z");

        write_register(7'h44, 32'h00010005, 0); // start 5-tick nRST pulse
        repeat (4) @(negedge clk);
        if (nrst_tri !== 1'b0) $fatal(1, "Hardware nRST sequencer did not assert LOW");
        repeat (80) @(negedge clk);
        if (nrst_tri !== 1'b1) $fatal(1, "Hardware nRST sequencer did not auto-release");

        // Raw write & read at 25 MHz (div=1)
        write_register(7'h04, 1, 2);
        write_register(7'h08, 32'hA5, 1);
        write_register(7'h14, 8, 0);
        write_register(7'h00, 32'hC001, 0);
        repeat (100) @(negedge clk);
        read_register(7'h1C, 2, result);
        if (result != 1) $fatal(1, "Raw write completion counter: %0d", result);

        raw_in_byte = 8'hD3;
        write_register(7'h14, 8, 0);
        write_register(7'h00, 32'h1C001, 0);
        repeat (100) @(negedge clk);
        read_register(7'h0C, 0, result);
        if (result[7:0] !== 8'hD3) $fatal(1, "Raw read mismatch: got %h", result[7:0]);

        // 25 MHz SWD Read DPIDR & Parity Fault + DIAG2 counter
        read_word = 32'h2BA01477;
        force_bad_parity = 0;
        write_register(7'h00, 32'h8005, 0);
        repeat (250) @(negedge clk);
        read_register(7'h0C, 0, result);
        if (result !== 32'h2BA01477) $fatal(1, "25MHz SWD rdata mismatch: %h", result);

        write_register(7'h28, 0, 0); // Clear DIAG2
        force_bad_parity = 1;
        write_register(7'h00, 32'h8005, 0);
        repeat (250) @(negedge clk);
        read_register(7'h10, 0, result);
        if (result[4] !== 1'b1 || !swd_fault_active) $fatal(1, "Bad parity/fault check failed");
        read_register(7'h28, 0, result);
        if (result[31:16] == 0) $fatal(1, "DIAG2 bus fault counter did not increment");
        force_bad_parity = 0;

        // =====================================================================
        // ABI 4 Hardware Batch FIFO Test:
        // Push write (wdata=0xCAFEBABE), read w/ injected WAIT x2 (0x2BA01477),
        // read (0x12345678), and verify IRQ_OUT + RX FIFO + batch stats!
        // =====================================================================
        write_register(7'h00, 32'h8800, 0); // HW_EN=1, released=0
        write_register(7'h34, 32'h00020000, 0); // FIFO clear
        // Config: wait_limit=10 (0x0A), idle=8, backoff=1, abort_err=1, irq_en=1
        write_register(7'h34, 32'h0000E80A, 0);

        // Item 0: AP write DRW (req=0x0D), wdata=0xCAFEBABE, push_rx=0
        write_register(7'h2C, 32'hCAFEBABE, 0);
        write_register(7'h30, 32'h0000000D, 0);

        // Item 1: DP read DPIDR (req=0x02), push_rx=1
        write_register(7'h30, 32'h00000012, 0);

        // Item 2: DP read RDBUFF (req=0x0E), push_rx=1
        write_register(7'h30, 32'h0000001E, 0);

        read_register(7'h40, 0, result);
        if (result[8:0] !== 9'd3) $fatal(1, "TX FIFO count expected 3, got %0d", result[8:0]);

        // Inject 2 WAIT responses on Item 1
        @(negedge clk); wait_rem = 2'd2;
        write_register(7'h34, 32'h0001E80A, 0); // start=1
        while (!swd_irq) @(negedge clk);

        read_register(7'h38, 0, result);
        if (result[0] || !result[1] || result[2] || result[15:8] != 3 || result[31:16] != 2)
            $fatal(1, "Batch stat mismatch: %h", result);

        // Verify RX FIFO count=2 and popped words
        read_register(7'h40, 0, result);
        if (result[24:16] !== 9'd2) $fatal(1, "RX FIFO count expected 2, got %0d", result[24:16]);
        read_register(7'h3C, 0, result);
        if (result !== 32'h2BA01477) $fatal(1, "Batch RX[0] mismatch: %h", result);
        read_register(7'h3C, 0, result);
        if (result !== 32'h2BA01477) $fatal(1, "Batch RX[1] mismatch: %h", result);

        // Clear batch IRQ (W1C)
        write_register(7'h38, 32'h00000002, 0);
        repeat (2) @(negedge clk);
        if (swd_irq) $fatal(1, "SWD IRQ did not clear");

        // Verify Watchdog Auto-Tristate Safety
        write_register(7'h00, 32'h08000, 0); // Clear released (drive active)
        if (released) $fatal(1, "Expected released=0");
        write_register(7'h48, 32'h00010004, 0); // enable=1, timeout=4 ticks (40 cycles @ CLK_HZ=10000)
        repeat (80) @(negedge clk);
        if (!released) $fatal(1, "Safety watchdog did not release SWD pins!");
        read_register(7'h48, 0, result);
        if (!result[17]) $fatal(1, "Watchdog tripped bit not set");
        write_register(7'h48, 32'h00020000, 0); // disable + clear tripped

        // Verify all 48 SWD phase combinations
        write_register(7'h00, 32'h08000, 0);
        for (turn = 1; turn <= 4; turn = turn + 1)
            for (data_phase = 0; data_phase <= 1; data_phase = data_phase + 1)
                for (direction = 0; direction <= 1; direction = direction + 1)
                    for (ack_index = 0; ack_index < 3; ack_index = ack_index + 1) begin
                        ack_value = 1 << ack_index;
                        trn_first = 0; trn_last = 0; data_clocks = 0;
                        write_register(7'h00, 32'h8001 | (direction << 2) |
                            ((turn - 1) << 18) | (data_phase << 20), 0);
                        repeat (400) @(negedge clk);
                        read_register(7'h10, 0, result);
                        if (result[0] || result[3:1] != ack_value)
                            $fatal(1, "SWD configured ACK mismatch");
                        expected_data = (ack_value == 1 || data_phase) ? 33 : 0;
                        if (trn_first != turn || trn_last != turn || data_clocks != expected_data)
                            $fatal(1, "SWD phases mismatch");
                    end

        // Release SWD pins
        write_register(7'h00, 32'h28000, 0);
        if (!released) $fatal(1, "SWD did not release pins");

        // =====================================================================
        // ABI 4 AXI UART Engine Test (Loopback + Even Parity + Programmable Div=20)
        // =====================================================================
        uart_read(6'h18, result);
        if (result !== 32'h55415204) $fatal(1, "UART ID mismatch: %h", result);
        // ctrl: watermark=2 (0x02<<16), loopback=1 (0x100), even parity (0x20), enable=1
        uart_write(6'h0C, 32'h00020121);
        uart_write(6'h04, 32'h41); // 'A'
        uart_write(6'h04, 32'h5A); // 'Z'
        uart_write(6'h04, 32'h33); // '3'
        repeat (1200) @(negedge clk);
        if (!u_irq) $fatal(1, "UART RX IRQ did not assert");
        uart_read(6'h08, result);
        if (result[18:8] != 3 || result[6:4] != 0)
            $fatal(1, "UART status mismatch before pop: %h", result);
        uart_read(6'h00, result);
        if (!result[31] || result[9:0] !== 10'h041) $fatal(1, "UART RX[0] mismatch: %h", result);
        uart_read(6'h00, result);
        if (!result[31] || result[9:0] !== 10'h05A) $fatal(1, "UART RX[1] mismatch: %h", result);
        uart_read(6'h00, result);
        if (!result[31] || result[9:0] !== 10'h033) $fatal(1, "UART RX[2] mismatch: %h", result);
        repeat (4) @(negedge clk);
        if (u_irq) $fatal(1, "UART IRQ did not clear after draining RX FIFO");

        // Verify UART TX / RX edge activity flags on LED module
        @(negedge clk); uart_tx[0] = 0;
        repeat (6) @(negedge clk);
        if (!uart_tx_active) $fatal(1, "UART TX activity not detected");
        @(negedge clk); uart_rx[1] = 0;
        repeat (6) @(negedge clk);
        if (!uart_rx_active) $fatal(1, "UART RX initial edge not detected");
        repeat (500) @(negedge clk);
        if (uart_rx_active) $fatal(1, "Static low RX stayed latched active!");

        $display("PASS: AXI stalls, ABI4 SWD batch FIFO + WAIT retry + IRQ + nRST seq + watchdog + DIAG2 + UART BRAM FIFO loopback + LEDs");
        $finish;
    end
endmodule
