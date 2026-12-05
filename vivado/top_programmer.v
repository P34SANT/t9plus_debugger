//
// top_programmer.v - Top-Level Wrapper for Antminer T9+ Triple SWD Programmer & Dual UART Pod (ABI 4)
// Target: Xilinx Zynq XC7Z010-1CLG400C (Antminer T9+ Control Board V1.2)
//
// Header J3:
//   Pin 3  (P16) : SWD1 SWCLK    | Pin 4  (P15) : SWD1 SWDIO   | Pin 5  (T14) : SWD1 nRST
//   Pin 15 (T15) : SWD2 SWCLK    | Pin 18 (R18) : SWD2 SWDIO   | Pin 6  (T10) : SWD2 nRST
//   Pin 21 (M14) : SWD3 SWCLK    | Pin 22 (M15) : SWD3 SWDIO   | Pin 17 (T17) : SWD3 nRST
//   Pin 7  (C20) : UART0 TX      | Pin 8  (B20) : UART0 RX
//   Pin 11 (P14) : UART1 TX      | Pin 12 (R14) : UART1 RX
//
// Header J4: Spare target GPIOs (V18, V17, Y16, T16, E17, D18)
// PL LEDs (Active-Low: 0=ON, 1=OFF): D5 (M19)=SWD1, D6 (M17)=SWD2, D7 (F16)=SWD3, D8 (L19)=Fault
//
`timescale 1ns / 1ps

module top_programmer (
    // Fixed DDR and PS I/O
    inout  wire [14:0] DDR_0_addr,
    inout  wire [2:0]  DDR_0_ba,
    inout  wire        DDR_0_cas_n,
    inout  wire        DDR_0_ck_n,
    inout  wire        DDR_0_ck_p,
    inout  wire        DDR_0_cke,
    inout  wire        DDR_0_cs_n,
    inout  wire [3:0]  DDR_0_dm,
    inout  wire [31:0] DDR_0_dq,
    inout  wire [3:0]  DDR_0_dqs_n,
    inout  wire [3:0]  DDR_0_dqs_p,
    inout  wire        DDR_0_odt,
    inout  wire        DDR_0_ras_n,
    inout  wire        DDR_0_reset_n,
    inout  wire        DDR_0_we_n,
    inout  wire        FIXED_IO_0_ddr_vrn,
    inout  wire        FIXED_IO_0_ddr_vrp,
    inout  wire [53:0] FIXED_IO_0_mio,
    inout  wire        FIXED_IO_0_ps_clk,
    inout  wire        FIXED_IO_0_ps_porb,
    inout  wire        FIXED_IO_0_ps_srstb,

    // J3 Header: SWD1 (Main)
    inout  wire        j3_swclk0,      // J3 Pin 3  (P16)
    inout  wire        j3_swdio0,      // J3 Pin 4  (P15)
    inout  wire        j3_nrst0,       // J3 Pin 5  (T14)

    // J3 Header: SWD2
    inout  wire        j3_swclk1,      // J3 Pin 15 (T15)
    inout  wire        j3_swdio1,      // J3 Pin 18 (R18)
    inout  wire        j3_nrst1,       // J3 Pin 6  (T10)

    // J3 Header: SWD3
    inout  wire        j3_swclk2,      // J3 Pin 21 (M14)
    inout  wire        j3_swdio2,      // J3 Pin 22 (M15)
    inout  wire        j3_nrst2,       // J3 Pin 17 (T17)

    // J3 Header: Dual UART
    output wire        j3_uart0_tx,    // J3 Pin 7  (C20)
    input  wire        j3_uart0_rx,    // J3 Pin 8  (B20)
    output wire        j3_uart1_tx,    // J3 Pin 11 (P14)
    input  wire        j3_uart1_rx,    // J3 Pin 12 (R14)

    // J4 Header: Auxiliary Target GPIOs
    inout  wire        j4_io0,         // J4 Pin 3  (V18)
    inout  wire        j4_io1,         // J4 Pin 4  (V17)
    inout  wire        j4_io2,         // J4 Pin 5  (Y16)
    inout  wire        j4_io3,         // J4 Pin 6  (T16)
    inout  wire        j4_io4,         // J4 Pin 7  (E17)
    inout  wire        j4_io5,         // J4 Pin 8  (D18)

    // PL User LEDs (3.3V Bank 35, Active-Low: 1'b0 = ON, 1'b1 = OFF)
    output wire        led_d7,         // D7 (F16) - SWD3
    output wire        led_d6,         // D6 (M17) - SWD2
    output wire        led_d5,         // D5 (M19) - SWD1
    output wire        led_d8          // D8 (L19) - SWD Fault
);

    wire        clk_100mhz;
    wire        periph_aresetn;
    wire [15:0] emio_gpio_o;
    wire [15:0] emio_gpio_i;
    wire [15:0] emio_gpio_t;
    wire        ps_uart0_tx_int;
    wire        ps_uart0_rx_int;
    wire        pl_uart1_tx_int;
    wire        pl_uart1_rx_int;
    wire [7:0]  status_gpio_i;

    // SWD Channel 0..2 wires
    wire        swd_hw_en_0, swd_released_0, hw_swclk_o_0, hw_swclk_i_0, hw_swdio_o_0, hw_swdio_t_0, hw_swdio_i_0, hw_nrst_t_0, hw_nrst_i_0;
    wire        swd_hw_en_1, swd_released_1, hw_swclk_o_1, hw_swclk_i_1, hw_swdio_o_1, hw_swdio_t_1, hw_swdio_i_1, hw_nrst_t_1, hw_nrst_i_1;
    wire        swd_hw_en_2, swd_released_2, hw_swclk_o_2, hw_swclk_i_2, hw_swdio_o_2, hw_swdio_t_2, hw_swdio_i_2, hw_nrst_t_2, hw_nrst_i_2;
    wire        swd_act_pulse_0, swd_act_prog_0, swd_act_fault_0;
    wire        swd_act_pulse_1, swd_act_prog_1, swd_act_fault_1;
    wire        swd_act_pulse_2, swd_act_prog_2, swd_act_fault_2;

    design_programmer design_inst (
        .DDR_0_addr(DDR_0_addr),
        .DDR_0_ba(DDR_0_ba),
        .DDR_0_cas_n(DDR_0_cas_n),
        .DDR_0_ck_n(DDR_0_ck_n),
        .DDR_0_ck_p(DDR_0_ck_p),
        .DDR_0_cke(DDR_0_cke),
        .DDR_0_cs_n(DDR_0_cs_n),
        .DDR_0_dm(DDR_0_dm),
        .DDR_0_dq(DDR_0_dq),
        .DDR_0_dqs_n(DDR_0_dqs_n),
        .DDR_0_dqs_p(DDR_0_dqs_p),
        .DDR_0_odt(DDR_0_odt),
        .DDR_0_ras_n(DDR_0_ras_n),
        .DDR_0_reset_n(DDR_0_reset_n),
        .DDR_0_we_n(DDR_0_we_n),
        .FIXED_IO_0_ddr_vrn(FIXED_IO_0_ddr_vrn),
        .FIXED_IO_0_ddr_vrp(FIXED_IO_0_ddr_vrp),
        .FIXED_IO_0_mio(FIXED_IO_0_mio),
        .FIXED_IO_0_ps_clk(FIXED_IO_0_ps_clk),
        .FIXED_IO_0_ps_porb(FIXED_IO_0_ps_porb),
        .FIXED_IO_0_ps_srstb(FIXED_IO_0_ps_srstb),

        .clk_100mhz(clk_100mhz),
        .periph_aresetn(periph_aresetn),
        .status_gpio_i(status_gpio_i),
        .emio_gpio_o(emio_gpio_o),
        .emio_gpio_i(emio_gpio_i),
        .emio_gpio_t(emio_gpio_t),

        .ps_uart0_tx(ps_uart0_tx_int),
        .ps_uart0_rx(ps_uart0_rx_int),
        .pl_uart1_tx(pl_uart1_tx_int),
        .pl_uart1_rx(pl_uart1_rx_int),

        .swd_hw_en_0(swd_hw_en_0),       .swd_released_0(swd_released_0),
        .hw_swclk_o_0(hw_swclk_o_0),     .hw_swclk_i_0(hw_swclk_i_0),
        .hw_swdio_o_0(hw_swdio_o_0),     .hw_swdio_t_0(hw_swdio_t_0), .hw_swdio_i_0(hw_swdio_i_0),
        .hw_nrst_t_0(hw_nrst_t_0),       .hw_nrst_i_0(hw_nrst_i_0),
        .swd_act_pulse_0(swd_act_pulse_0), .swd_act_prog_0(swd_act_prog_0), .swd_act_fault_0(swd_act_fault_0),

        .swd_hw_en_1(swd_hw_en_1),       .swd_released_1(swd_released_1),
        .hw_swclk_o_1(hw_swclk_o_1),     .hw_swclk_i_1(hw_swclk_i_1),
        .hw_swdio_o_1(hw_swdio_o_1),     .hw_swdio_t_1(hw_swdio_t_1), .hw_swdio_i_1(hw_swdio_i_1),
        .hw_nrst_t_1(hw_nrst_t_1),       .hw_nrst_i_1(hw_nrst_i_1),
        .swd_act_pulse_1(swd_act_pulse_1), .swd_act_prog_1(swd_act_prog_1), .swd_act_fault_1(swd_act_fault_1),

        .swd_hw_en_2(swd_hw_en_2),       .swd_released_2(swd_released_2),
        .hw_swclk_o_2(hw_swclk_o_2),     .hw_swclk_i_2(hw_swclk_i_2),
        .hw_swdio_o_2(hw_swdio_o_2),     .hw_swdio_t_2(hw_swdio_t_2), .hw_swdio_i_2(hw_swdio_i_2),
        .hw_nrst_t_2(hw_nrst_t_2),       .hw_nrst_i_2(hw_nrst_i_2),
        .swd_act_pulse_2(swd_act_pulse_2), .swd_act_prog_2(swd_act_prog_2), .swd_act_fault_2(swd_act_fault_2)
    );

    // =========================================================================
    // SWD Channel 0 (J3.3 P16, J3.4 P15, J3.5 T14) -> EMIO 0..2
    // =========================================================================
    IOBUF iobuf_swclk_0 (
        .IO(j3_swclk0), .O(hw_swclk_i_0),
        .I(swd_hw_en_0 ? hw_swclk_o_0 : emio_gpio_o[0]),
        .T(swd_hw_en_0 ? swd_released_0 : emio_gpio_t[0])
    );
    assign emio_gpio_i[0] = hw_swclk_i_0;

    IOBUF iobuf_swdio_0 (
        .IO(j3_swdio0), .O(hw_swdio_i_0),
        .I(swd_hw_en_0 ? hw_swdio_o_0 : emio_gpio_o[1]),
        .T(swd_hw_en_0 ? (swd_released_0 | hw_swdio_t_0) : emio_gpio_t[1])
    );
    assign emio_gpio_i[1] = hw_swdio_i_0;

    IOBUF iobuf_nrst_0 (
        .IO(j3_nrst0), .O(hw_nrst_i_0),
        .I(swd_hw_en_0 ? 1'b0 : emio_gpio_o[2]),
        .T(swd_hw_en_0 ? hw_nrst_t_0 : emio_gpio_t[2])
    );
    assign emio_gpio_i[2] = hw_nrst_i_0;

    // =========================================================================
    // SWD Channel 1 (J3.15 T15, J3.18 R18, J3.6 T10) -> EMIO 3..5
    // =========================================================================
    IOBUF iobuf_swclk_1 (
        .IO(j3_swclk1), .O(hw_swclk_i_1),
        .I(swd_hw_en_1 ? hw_swclk_o_1 : emio_gpio_o[3]),
        .T(swd_hw_en_1 ? swd_released_1 : emio_gpio_t[3])
    );
    assign emio_gpio_i[3] = hw_swclk_i_1;

    IOBUF iobuf_swdio_1 (
        .IO(j3_swdio1), .O(hw_swdio_i_1),
        .I(swd_hw_en_1 ? hw_swdio_o_1 : emio_gpio_o[4]),
        .T(swd_hw_en_1 ? (swd_released_1 | hw_swdio_t_1) : emio_gpio_t[4])
    );
    assign emio_gpio_i[4] = hw_swdio_i_1;

    IOBUF iobuf_nrst_1 (
        .IO(j3_nrst1), .O(hw_nrst_i_1),
        .I(swd_hw_en_1 ? 1'b0 : emio_gpio_o[5]),
        .T(swd_hw_en_1 ? hw_nrst_t_1 : emio_gpio_t[5])
    );
    assign emio_gpio_i[5] = hw_nrst_i_1;

    // =========================================================================
    // SWD Channel 2 (J3.21 M14, J3.22 M15, J3.17 T17) -> EMIO 6..8
    // =========================================================================
    IOBUF iobuf_swclk_2 (
        .IO(j3_swclk2), .O(hw_swclk_i_2),
        .I(swd_hw_en_2 ? hw_swclk_o_2 : emio_gpio_o[6]),
        .T(swd_hw_en_2 ? swd_released_2 : emio_gpio_t[6])
    );
    assign emio_gpio_i[6] = hw_swclk_i_2;

    IOBUF iobuf_swdio_2 (
        .IO(j3_swdio2), .O(hw_swdio_i_2),
        .I(swd_hw_en_2 ? hw_swdio_o_2 : emio_gpio_o[7]),
        .T(swd_hw_en_2 ? (swd_released_2 | hw_swdio_t_2) : emio_gpio_t[7])
    );
    assign emio_gpio_i[7] = hw_swdio_i_2;

    IOBUF iobuf_nrst_2 (
        .IO(j3_nrst2), .O(hw_nrst_i_2),
        .I(swd_hw_en_2 ? 1'b0 : emio_gpio_o[8]),
        .T(swd_hw_en_2 ? hw_nrst_t_2 : emio_gpio_t[8])
    );
    assign emio_gpio_i[8] = hw_nrst_i_2;

    // =========================================================================
    // J4 Header Spare Target I/Os (EMIO 9..14 -> Linux Lines 63..68)
    // =========================================================================
    IOBUF iobuf_j4_0 (.IO(j4_io0), .O(emio_gpio_i[9]),  .I(emio_gpio_o[9]),  .T(emio_gpio_t[9]));
    IOBUF iobuf_j4_1 (.IO(j4_io1), .O(emio_gpio_i[10]), .I(emio_gpio_o[10]), .T(emio_gpio_t[10]));
    IOBUF iobuf_j4_2 (.IO(j4_io2), .O(emio_gpio_i[11]), .I(emio_gpio_o[11]), .T(emio_gpio_t[11]));
    IOBUF iobuf_j4_3 (.IO(j4_io3), .O(emio_gpio_i[12]), .I(emio_gpio_o[12]), .T(emio_gpio_t[12]));
    IOBUF iobuf_j4_4 (.IO(j4_io4), .O(emio_gpio_i[13]), .I(emio_gpio_o[13]), .T(emio_gpio_t[13]));
    IOBUF iobuf_j4_5 (.IO(j4_io5), .O(emio_gpio_i[14]), .I(emio_gpio_o[14]), .T(emio_gpio_t[14]));
    assign emio_gpio_i[15] = 1'b0;

    // =========================================================================
    // UART Connections (J3 Pins 7/8 and 11/12)
    // =========================================================================
    assign j3_uart0_tx     = ps_uart0_tx_int;
    assign ps_uart0_rx_int = j3_uart0_rx;
    assign j3_uart1_tx     = pl_uart1_tx_int;
    assign pl_uart1_rx_int = j3_uart1_rx;

    // =========================================================================
    // Hardware PL Status LEDs & Dual-UART TX/RX Monitor (Exposed via axi_gpio_0)
    // =========================================================================
    wire [2:0] swd_active_out;
    wire       uart_tx_active;
    wire       uart_rx_active;
    wire       swd_fault_active;

    plink_status_leds #(
        .CLK_HZ(100000000)
    ) status_leds_inst (
        .clk(clk_100mhz),
        .resetn(periph_aresetn),
        .swd_pulse({swd_act_pulse_2, swd_act_pulse_1, swd_act_pulse_0}),
        .swd_prog({swd_act_prog_2,   swd_act_prog_1,  swd_act_prog_0}),
        .swd_fault({swd_act_fault_2, swd_act_fault_1, swd_act_fault_0}),
        .uart_tx_pins({pl_uart1_tx_int, ps_uart0_tx_int}),
        .uart_rx_pins({j3_uart1_rx, j3_uart0_rx}),
        .led_swd_n({led_d7, led_d6, led_d5}),
        .led_fault_n(led_d8),
        .swd_active_out(swd_active_out),
        .uart_tx_active(uart_tx_active),
        .uart_rx_active(uart_rx_active),
        .swd_fault_active(swd_fault_active)
    );

    // axi_gpio_0[1:0] drives PS D3 Red (TX) / Green (RX)
    assign status_gpio_i = {2'b00, swd_fault_active, swd_active_out, uart_rx_active, uart_tx_active};

endmodule
