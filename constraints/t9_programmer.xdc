##
## t9_programmer.xdc - Master Constraints for Triple SWD Programmer & Dual UART Pod (ABI 4)
## Target Board: Antminer T9+ Control Board V1.2 (Zynq XC7Z010-1CLG400C)
## All IOs are 3.3V LVCMOS on Banks 34 & 35
##

##############################################################################
# J3 Header: SWD1 (Main Target)
##############################################################################
# Pin 3: SWCLK0
set_property PACKAGE_PIN P16 [get_ports {j3_swclk0}]
set_property IOSTANDARD LVCMOS33 [get_ports {j3_swclk0}]
set_property SLEW SLOW [get_ports {j3_swclk0}]
set_property DRIVE 4 [get_ports {j3_swclk0}]
set_property PULLDOWN true [get_ports {j3_swclk0}]

# Pin 4: SWDIO0 (Bidirectional with pullup)
set_property PACKAGE_PIN P15 [get_ports {j3_swdio0}]
set_property IOSTANDARD LVCMOS33 [get_ports {j3_swdio0}]
set_property PULLUP true [get_ports {j3_swdio0}]
set_property SLEW SLOW [get_ports {j3_swdio0}]
set_property DRIVE 4 [get_ports {j3_swdio0}]

# Pin 5: nRST0 (Open-Drain with pullup)
set_property PACKAGE_PIN T14 [get_ports {j3_nrst0}]
set_property IOSTANDARD LVCMOS33 [get_ports {j3_nrst0}]
set_property PULLUP true [get_ports {j3_nrst0}]
set_property SLEW SLOW [get_ports {j3_nrst0}]
set_property DRIVE 4 [get_ports {j3_nrst0}]

##############################################################################
# J3 Header: SWD2 (Second Target)
##############################################################################
# Pin 15: SWCLK1
set_property PACKAGE_PIN T15 [get_ports {j3_swclk1}]
set_property IOSTANDARD LVCMOS33 [get_ports {j3_swclk1}]
set_property SLEW SLOW [get_ports {j3_swclk1}]
set_property DRIVE 4 [get_ports {j3_swclk1}]
set_property PULLDOWN true [get_ports {j3_swclk1}]

# Pin 18: SWDIO1 (Bidirectional with pullup)
set_property PACKAGE_PIN R18 [get_ports {j3_swdio1}]
set_property IOSTANDARD LVCMOS33 [get_ports {j3_swdio1}]
set_property PULLUP true [get_ports {j3_swdio1}]
set_property SLEW SLOW [get_ports {j3_swdio1}]
set_property DRIVE 4 [get_ports {j3_swdio1}]

# Pin 6: nRST1 (Open-Drain with pullup; replaces SWO0)
set_property PACKAGE_PIN T10 [get_ports {j3_nrst1}]
set_property IOSTANDARD LVCMOS33 [get_ports {j3_nrst1}]
set_property PULLUP true [get_ports {j3_nrst1}]
set_property SLEW SLOW [get_ports {j3_nrst1}]
set_property DRIVE 4 [get_ports {j3_nrst1}]

##############################################################################
# J3 Header: SWD3 (Third Target)
##############################################################################
# Pin 21: SWCLK2
set_property PACKAGE_PIN M14 [get_ports {j3_swclk2}]
set_property IOSTANDARD LVCMOS33 [get_ports {j3_swclk2}]
set_property SLEW SLOW [get_ports {j3_swclk2}]
set_property DRIVE 4 [get_ports {j3_swclk2}]
set_property PULLDOWN true [get_ports {j3_swclk2}]

# Pin 22: SWDIO2 (Bidirectional with pullup)
set_property PACKAGE_PIN M15 [get_ports {j3_swdio2}]
set_property IOSTANDARD LVCMOS33 [get_ports {j3_swdio2}]
set_property PULLUP true [get_ports {j3_swdio2}]
set_property SLEW SLOW [get_ports {j3_swdio2}]
set_property DRIVE 4 [get_ports {j3_swdio2}]

# Pin 17: nRST2 (Open-Drain with pullup)
set_property PACKAGE_PIN T17 [get_ports {j3_nrst2}]
set_property IOSTANDARD LVCMOS33 [get_ports {j3_nrst2}]
set_property PULLUP true [get_ports {j3_nrst2}]
set_property SLEW SLOW [get_ports {j3_nrst2}]
set_property DRIVE 4 [get_ports {j3_nrst2}]

##############################################################################
# J3 Header: Dual UART Interface
##############################################################################
# Pin 7: Primary Target UART0 TX (Output to Target RX)
set_property PACKAGE_PIN C20 [get_ports {j3_uart0_tx}]
set_property IOSTANDARD LVCMOS33 [get_ports {j3_uart0_tx}]
set_property SLEW SLOW [get_ports {j3_uart0_tx}]
set_property DRIVE 4 [get_ports {j3_uart0_tx}]

# Pin 8: Primary Target UART0 RX (Input from Target TX)
set_property PACKAGE_PIN B20 [get_ports {j3_uart0_rx}]
set_property IOSTANDARD LVCMOS33 [get_ports {j3_uart0_rx}]
set_property PULLUP true [get_ports {j3_uart0_rx}]

# Pin 11: Secondary Target UART1 TX (Output to Target RX2)
set_property PACKAGE_PIN P14 [get_ports {j3_uart1_tx}]
set_property IOSTANDARD LVCMOS33 [get_ports {j3_uart1_tx}]
set_property SLEW SLOW [get_ports {j3_uart1_tx}]
set_property DRIVE 4 [get_ports {j3_uart1_tx}]

# Pin 12: Secondary Target UART1 RX (Input from Target TX2)
set_property PACKAGE_PIN R14 [get_ports {j3_uart1_rx}]
set_property IOSTANDARD LVCMOS33 [get_ports {j3_uart1_rx}]
set_property PULLUP true [get_ports {j3_uart1_rx}]

##############################################################################
# J4 Header: Auxiliary Target GPIOs (3.3V Bank 34/35)
##############################################################################
set_property PACKAGE_PIN V18 [get_ports {j4_io0}]
set_property IOSTANDARD LVCMOS33 [get_ports {j4_io0}]

set_property PACKAGE_PIN V17 [get_ports {j4_io1}]
set_property IOSTANDARD LVCMOS33 [get_ports {j4_io1}]

set_property PACKAGE_PIN Y16 [get_ports {j4_io2}]
set_property IOSTANDARD LVCMOS33 [get_ports {j4_io2}]

set_property PACKAGE_PIN T16 [get_ports {j4_io3}]
set_property IOSTANDARD LVCMOS33 [get_ports {j4_io3}]

set_property PACKAGE_PIN E17 [get_ports {j4_io4}]
set_property IOSTANDARD LVCMOS33 [get_ports {j4_io4}]

set_property PACKAGE_PIN D18 [get_ports {j4_io5}]
set_property IOSTANDARD LVCMOS33 [get_ports {j4_io5}]

##############################################################################
# PL LEDs (Bank 35, Active-Low: 0=ON, 1=OFF)
##############################################################################
set_property PACKAGE_PIN M19 [get_ports {led_d5}]
set_property IOSTANDARD LVCMOS33 [get_ports {led_d5}]

set_property PACKAGE_PIN M17 [get_ports {led_d6}]
set_property IOSTANDARD LVCMOS33 [get_ports {led_d6}]

set_property PACKAGE_PIN F16 [get_ports {led_d7}]
set_property IOSTANDARD LVCMOS33 [get_ports {led_d7}]

set_property PACKAGE_PIN L19 [get_ports {led_d8}]
set_property IOSTANDARD LVCMOS33 [get_ports {led_d8}]

##############################################################################
# Bitstream Generation Options
##############################################################################
set_property BITSTREAM.GENERAL.COMPRESS TRUE [current_design]
# Zynq PL is configured by PS PCAP, not standalone FPGA SPI configuration.
