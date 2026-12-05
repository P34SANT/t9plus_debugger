/* Real DAP handlers, explicitly compiled without MMIO setup/ARM bit-bang delay. */
#define PLINK_OFFLINE_TEST
#include "../t9_programmer/usbip_dap/DAP.c"
#undef NDEBUG
#include <assert.h>

volatile uint32_t *gpio_mem;

static int command(const uint8_t *request, int size, uint8_t *reply)
{
    return dap_process_request((uint8_t *)request, size, reply, 512);
}

int main(void)
{
    dap_pod_config pod2 = {
        .index = 1,
        .hw_base = 0x43C10000u,
        .product_str = "Plink SWD2 CMSIS-DAP",
        .serial_str = "PLINK-SWD2-0002",
    };
    dap_configure_pod(&pod2);
    dap_init();
    uint8_t reply[512];
    uint8_t info[] = {0, 0xFE};
    assert(command(info, 2, reply) == 3 && reply[2] == 8);
    info[1] = 0xF0; /* Capabilities: SWD only (no SWO_UART/SWO_STREAM) */
    assert(command(info, 2, reply) == 3 && reply[1] == 1 && (reply[2] & 0x01) && !(reply[2] & 0x44));
    info[1] = 0x02; /* Product string */
    int n = command(info, 2, reply);
    assert(n > 2 && strcmp((const char *)&reply[2], "Plink SWD2 CMSIS-DAP") == 0);
    info[1] = 0x03; /* Serial string */
    n = command(info, 2, reply);
    assert(n > 2 && strcmp((const char *)&reply[2], "PLINK-SWD2-0002") == 0);

    uint8_t clk_zero[] = {0x11, 0, 0, 0, 0};
    assert(command(clk_zero, sizeof(clk_zero), reply) == 2 && reply[1] == 0x00);
    assert(metrics.clock_hz == 1000000u);
    assert(dap_hw_idle_cycles() == 8);
    uint8_t clk_25m[] = {0x11, 0x40, 0x78, 0x7D, 0x01}; /* 25,000,000 Hz */
    assert(command(clk_25m, sizeof(clk_25m), reply) == 2 && reply[1] == 0x00);
    assert(metrics.clock_hz == 25000000u);
    assert(dap_hw_idle_cycles() == 31);
    uint8_t clk_12_5m[] = {0x11, 0x20, 0xBC, 0xBE, 0x00}; /* 12,500,000 Hz */
    assert(command(clk_12_5m, sizeof(clk_12_5m), reply) == 2 && reply[1] == 0x00);
    assert(metrics.clock_hz == 12500000u);
    assert(dap_hw_idle_cycles() == 16);
    uint8_t clk_50m[] = {0x11, 0x80, 0xF0, 0xFA, 0x02}; /* 50,000,000 Hz -> 25 MHz fabric limit */
    assert(command(clk_50m, sizeof(clk_50m), reply) == 2 && reply[1] == 0x00);
    assert(metrics.clock_hz == 25000000u);

    uint8_t bad_write[] = {5, 0, 2, 1, 0, 0, 0, 0, 1};
    assert(command(bad_write, sizeof(bad_write), reply) == 2 && reply[1] == 0xFF);
    uint8_t bad_info[] = {0x00, 0xFD}; /* Removed SWO capability query */
    for (int capacity = 0; capacity < 16; ++capacity) {
        uint8_t guarded[32];
        memset(guarded, 0xA5, sizeof(guarded));
        int bytes = dap_process_request(bad_info, 2, guarded + 1, capacity);
        assert(bytes <= capacity);
        assert(guarded[0] == 0xA5 && guarded[capacity + 1] == 0xA5);
    }
    assert(dap_process_request(NULL, 0, reply, sizeof(reply)) == 2);
    puts("PASS: multi-pod DAP info, uncapped 25 MHz clock, SWO removed, malformed writes and bounds");
    return 0;
}
