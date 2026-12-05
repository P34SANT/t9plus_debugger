//
// plink_status_leds.v - Non-blinding Active-Low PL Status LEDs & Hardware UART Edge Monitor
//
// PL LEDs (Antminer T9+ Bank 35, Active-Low: 0 = ON, 1 = OFF):
//   led_swd_n[0] (D5 / M19): SWD Channel 1 debug/program activity
//   led_swd_n[1] (D6 / M17): SWD Channel 2 debug/program activity
//   led_swd_n[2] (D7 / F16): SWD Channel 3 debug/program activity
//   led_fault_n  (D8 / L19): Brief SWD protocol/parity fault indicator
//
// All PL LEDs stay 100% OFF at idle and use 12.5% PWM dimming when flashing.
// UART TX/RX activity flags stretch hardware signal edges across UART0 & UART1
// so PS Linux can drive D3 (MIO37 Red = TX, MIO38 Green = RX) without polling loss.
//
`timescale 1ns / 1ps

module plink_status_leds #(
    parameter integer CLK_HZ = 100000000
)(
    input  wire       clk,
    input  wire       resetn,
    input  wire [2:0] swd_pulse,
    input  wire [2:0] swd_prog,
    input  wire [2:0] swd_fault,
    input  wire [1:0] uart_tx_pins,
    input  wire [1:0] uart_rx_pins,
    output wire [2:0] led_swd_n,
    output wire       led_fault_n,
    output wire [2:0] swd_active_out,
    output wire       uart_tx_active,
    output wire       uart_rx_active,
    output wire       swd_fault_active
);

    localparam integer CYCLES_PER_MS = (CLK_HZ >= 1000) ? (CLK_HZ / 1000) : 1;

    reg [16:0] ms_div;
    reg        tick_1ms;
    reg [14:0] pwm_cnt;

    always @(posedge clk) begin
        if (!resetn) begin
            ms_div   <= 17'd0;
            tick_1ms <= 1'b0;
            pwm_cnt  <= 15'd0;
        end else begin
            pwm_cnt <= pwm_cnt + 1'b1;
            if (ms_div >= CYCLES_PER_MS - 1) begin
                ms_div   <= 17'd0;
                tick_1ms <= 1'b1;
            end else begin
                ms_div   <= ms_div + 1'b1;
                tick_1ms <= 1'b0;
            end
        end
    end

    // 12.5% PWM duty cycle (~3.05 kHz at 100 MHz): crisp but never blinding.
    wire pwm_gate = (pwm_cnt[14:12] == 3'd0);

    // -------------------------------------------------------------------------
    // Per-Channel SWD Activity / Debug vs Programming Blink Stretchers
    // -------------------------------------------------------------------------
    reg [7:0] act_ms       [0:2];
    reg [7:0] prog_ms      [0:2];
    reg [7:0] blink_ms     [0:2];
    reg [5:0] burst_ops    [0:2];
    reg [5:0] burst_win_ms [0:2];
    reg [2:0] ch_led_on;

    integer ch;
    always @(posedge clk) begin
        if (!resetn) begin
            for (ch = 0; ch < 3; ch = ch + 1) begin
                act_ms[ch]       <= 8'd0;
                prog_ms[ch]      <= 8'd0;
                blink_ms[ch]     <= 8'd0;
                burst_ops[ch]    <= 6'd0;
                burst_win_ms[ch] <= 6'd0;
                ch_led_on[ch]    <= 1'b0;
            end
        end else begin
            for (ch = 0; ch < 3; ch = ch + 1) begin
                if (swd_pulse[ch]) begin
                    act_ms[ch] <= 8'd100;
                    if (burst_ops[ch] != 6'd63)
                        burst_ops[ch] <= burst_ops[ch] + 1'b1;
                end else if (tick_1ms && act_ms[ch] != 8'd0) begin
                    act_ms[ch] <= act_ms[ch] - 1'b1;
                end

                // Programming mode: either explicit software hint or >=24 ops within 40 ms
                if (swd_prog[ch] || (swd_pulse[ch] && burst_ops[ch] >= 6'd24)) begin
                    prog_ms[ch] <= 8'd160;
                end else if (tick_1ms && prog_ms[ch] != 8'd0) begin
                    prog_ms[ch] <= prog_ms[ch] - 1'b1;
                end

                if (tick_1ms) begin
                    if (burst_win_ms[ch] >= 6'd40) begin
                        burst_win_ms[ch] <= 6'd0;
                        burst_ops[ch]    <= 6'd0;
                    end else begin
                        burst_win_ms[ch] <= burst_win_ms[ch] + 1'b1;
                    end

                    if (act_ms[ch] == 8'd0) begin
                        blink_ms[ch] <= 8'd0;
                    end else if (prog_ms[ch] != 8'd0) begin
                        // Programming flutter: ~18 Hz (20 ms ON, 35 ms OFF)
                        blink_ms[ch] <= (blink_ms[ch] >= 8'd54) ? 8'd0 : (blink_ms[ch] + 1'b1);
                    end else begin
                        // Debug activity pulse: ~6.25 Hz (25 ms ON, 135 ms OFF)
                        blink_ms[ch] <= (blink_ms[ch] >= 8'd159) ? 8'd0 : (blink_ms[ch] + 1'b1);
                    end
                end

                if (act_ms[ch] == 8'd0) begin
                    ch_led_on[ch] <= 1'b0;
                end else if (prog_ms[ch] != 8'd0) begin
                    ch_led_on[ch] <= (blink_ms[ch] < 8'd20);
                end else begin
                    ch_led_on[ch] <= (blink_ms[ch] < 8'd25);
                end
            end
        end
    end

    assign swd_active_out = {act_ms[2] != 8'd0, act_ms[1] != 8'd0, act_ms[0] != 8'd0};
    assign led_swd_n[0]   = !(ch_led_on[0] && pwm_gate);
    assign led_swd_n[1]   = !(ch_led_on[1] && pwm_gate);
    assign led_swd_n[2]   = !(ch_led_on[2] && pwm_gate);

    // -------------------------------------------------------------------------
    // Combined SWD Fault Pulse (D8 / L19) - OFF unless protocol/parity fault
    // -------------------------------------------------------------------------
    reg [6:0] fault_ms;
    always @(posedge clk) begin
        if (!resetn) begin
            fault_ms <= 7'd0;
        end else if (|swd_fault) begin
            fault_ms <= 7'd60;
        end else if (tick_1ms && fault_ms != 7'd0) begin
            fault_ms <= fault_ms - 1'b1;
        end
    end
    assign swd_fault_active = (fault_ms != 7'd0);
    assign led_fault_n      = !(swd_fault_active && pwm_gate);

    // -------------------------------------------------------------------------
    // Dual-UART Edge-Triggered Activity Monitor (for PS D3 Red=TX, Green=RX)
    // Edge-triggered so an unplugged or powered-off target holding RX low never
    // leaves Green stuck ON.
    // -------------------------------------------------------------------------
    (* ASYNC_REG = "TRUE" *) reg [2:0] tx0_sync, tx1_sync;
    (* ASYNC_REG = "TRUE" *) reg [2:0] rx0_sync, rx1_sync;
    reg [5:0] tx_ms;
    reg [5:0] rx_ms;

    wire tx_edge = (tx0_sync[2] ^ tx0_sync[1]) || (tx1_sync[2] ^ tx1_sync[1]);
    wire rx_edge = (rx0_sync[2] ^ rx0_sync[1]) || (rx1_sync[2] ^ rx1_sync[1]);

    always @(posedge clk) begin
        if (!resetn) begin
            tx0_sync <= 3'b111;
            tx1_sync <= 3'b111;
            rx0_sync <= 3'b111;
            rx1_sync <= 3'b111;
            tx_ms    <= 6'd0;
            rx_ms    <= 6'd0;
        end else begin
            tx0_sync <= {tx0_sync[1:0], uart_tx_pins[0]};
            tx1_sync <= {tx1_sync[1:0], uart_tx_pins[1]};
            rx0_sync <= {rx0_sync[1:0], uart_rx_pins[0]};
            rx1_sync <= {rx1_sync[1:0], uart_rx_pins[1]};

            if (tx_edge)
                tx_ms <= 6'd40;
            else if (tick_1ms && tx_ms != 6'd0)
                tx_ms <= tx_ms - 1'b1;

            if (rx_edge)
                rx_ms <= 6'd40;
            else if (tick_1ms && rx_ms != 6'd0)
                rx_ms <= rx_ms - 1'b1;
        end
    end

    assign uart_tx_active = (tx_ms != 6'd0);
    assign uart_rx_active = (rx_ms != 6'd0);

endmodule
