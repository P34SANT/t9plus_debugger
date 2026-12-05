#ifndef _DAP_CONFIG_H_
#define _DAP_CONFIG_H_

#include <stdint.h>
#include <stdbool.h>
#include <unistd.h>
#include <fcntl.h>
#include <sys/mman.h>
#include <stdio.h>
#include <time.h>
#include <string.h>
#include "../common/swd_backend.h"

#define DAP_CONFIG_DEFAULT_PORT        1 // DAP_PORT_SWD
#define DAP_CONFIG_DEFAULT_CLOCK       1000000 // 1 MHz initial; uncapped up to 25 MHz via SWJ_CLOCK

#define DAP_CONFIG_PACKET_SIZE         512
#define DAP_CONFIG_PACKET_COUNT        8

#define DAP_CONFIG_VENDOR_STR          "Plink"
#define DAP_CONFIG_PRODUCT_STR         "Plink SWD1 CMSIS-DAP"
#define DAP_CONFIG_SER_NUM_STR         "PLINK-SWD1-0001"
#define DAP_CONFIG_CMSIS_DAP_VER_STR   "2.0.0"
#define DAP_CONFIG_FW_VER_STR          "3.0.0"

#define DAP_CONFIG_RESET_TARGET_FN     zynq_reset_target
#define DAP_CONFIG_PERFORMANCE_ATTR

#define DAP_CONFIG_DELAY_CONSTANT      500000
#define DAP_CONFIG_FAST_CLOCK          25000000

#define SWD_HW_BASE_POD0    0x43C00000u
#define SWD_HW_BASE_POD1    0x43C10000u
#define SWD_HW_BASE_POD2    0x43C20000u

extern volatile uint32_t *swd_hw_mem;
extern bool swd_hw_available;
extern uint32_t dap_hw_base;
extern const char *dap_product_str;
extern const char *dap_serial_str;

static inline bool is_fpga_operating(void) {
    FILE *ready = fopen("/run/plink/fpga-ready", "r");
    char abi[32] = {0};
    if (!ready) return false;
    bool verified = fgets(abi, sizeof(abi), ready) && !strcmp(abi, "plink-abi-3\n");
    fclose(ready);
    if (!verified) return false;
    FILE *f = fopen("/sys/class/fpga_manager/fpga0/state", "r");
    if (!f) return false;
    char state[32] = {0};
    if (!fgets(state, sizeof(state), f)) {
        fclose(f);
        return false;
    }
    fclose(f);
    return (strncmp(state, "operating", 9) == 0);
}

static inline int zynq_swd_hw_init(void) {
    if (swd_hw_mem != NULL) return 0;

    if (!is_fpga_operating()) {
        printf("[WARN] FPGA PL is not operating. Hardware acceleration disabled safely.\n");
        swd_hw_available = false;
        swd_hw_mem = NULL;
        return -1;
    }

    uint32_t base = dap_hw_base ? dap_hw_base : SWD_HW_BASE_POD0;
    int fd = open("/dev/mem", O_RDWR | O_SYNC);
    if (fd < 0) return -1;
    swd_hw_mem = (volatile uint32_t *)mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, base);
    close(fd);
    if (swd_hw_mem == MAP_FAILED) {
        swd_hw_mem = NULL;
        swd_hw_available = false;
        return -1;
    }

    if (swd_hw_mem[SWD_REG_ID / 4] == SWD_CORE_ABI3_ID) {
        swd_hw_available = true;
        swd_hw_mem[SWD_REG_CLK_DIV / 4] = 49; // 1.0 MHz default until IDE sets SWJ_CLOCK
        swd_hw_mem[SWD_REG_CTRL / 4] = (1u << 17) | (1u << 15) | (8u << 8);
        swd_hw_mem[SWD_REG_PIN_CTRL / 4] = 0x0Cu; // nRST released, override off
    } else {
        swd_hw_available = false;
        swd_hw_mem[SWD_REG_CTRL / 4] = 0;
        munmap((void *)swd_hw_mem, 4096);
        swd_hw_mem = NULL;
        return -1;
    }
    return 0;
}

static inline void DAP_CONFIG_SWCLK_TCK_write(int value) {
    if (!swd_hw_available || !swd_hw_mem) return;
    uint32_t reg = swd_hw_mem[SWD_REG_PIN_CTRL / 4];
    reg |= (1u << 1);
    if (value) reg |= (1u << 2);
    else       reg &= ~(1u << 2);
    swd_hw_mem[SWD_REG_PIN_CTRL / 4] = reg;
}

static inline void DAP_CONFIG_SWCLK_TCK_set(void) { DAP_CONFIG_SWCLK_TCK_write(1); }
static inline void DAP_CONFIG_SWCLK_TCK_clr(void) { DAP_CONFIG_SWCLK_TCK_write(0); }

static inline int DAP_CONFIG_SWCLK_TCK_read(void) {
    int swclk = 1;
    if (swd_hw_available && swd_hw_mem)
        swd_hw_read_pins(swd_hw_mem, &swclk, NULL, NULL);
    return swclk;
}

static inline void DAP_CONFIG_SWDIO_TMS_write(int value) {
    if (!swd_hw_available || !swd_hw_mem) return;
    uint32_t reg = swd_hw_mem[SWD_REG_PIN_CTRL / 4];
    reg = (reg | (1u << 1)) & ~(1u << 4);
    if (value) reg |= (1u << 3);
    else       reg &= ~(1u << 3);
    swd_hw_mem[SWD_REG_PIN_CTRL / 4] = reg;
}

static inline void DAP_CONFIG_SWDIO_TMS_set(void) { DAP_CONFIG_SWDIO_TMS_write(1); }
static inline void DAP_CONFIG_SWDIO_TMS_clr(void) { DAP_CONFIG_SWDIO_TMS_write(0); }

static inline int DAP_CONFIG_SWDIO_TMS_read(void) {
    int swdio = 1;
    if (swd_hw_available && swd_hw_mem)
        swd_hw_read_pins(swd_hw_mem, NULL, &swdio, NULL);
    return swdio;
}

static inline void DAP_CONFIG_SWDIO_TMS_in(void) {
    if (!swd_hw_available || !swd_hw_mem) return;
    uint32_t reg = swd_hw_mem[SWD_REG_PIN_CTRL / 4];
    reg |= (1u << 1) | (1u << 4);
    swd_hw_mem[SWD_REG_PIN_CTRL / 4] = reg;
}

static inline void DAP_CONFIG_SWDIO_TMS_out(void) {
    if (!swd_hw_available || !swd_hw_mem) return;
    uint32_t reg = swd_hw_mem[SWD_REG_PIN_CTRL / 4];
    reg = (reg | (1u << 1)) & ~(1u << 4);
    swd_hw_mem[SWD_REG_PIN_CTRL / 4] = reg;
}

// nRESET (Dedicated Hardware Open-Drain inside axi_swd_engine)
static inline void DAP_CONFIG_nRESET_write(int value) {
    if (swd_hw_available && swd_hw_mem)
        swd_hw_set_nrst(swd_hw_mem, value);
}

static inline int DAP_CONFIG_nRESET_read(void) {
    int nrst = 1;
    if (swd_hw_available && swd_hw_mem)
        swd_hw_read_pins(swd_hw_mem, NULL, NULL, &nrst);
    return nrst;
}

static inline void zynq_reset_target(void) {
    DAP_CONFIG_nRESET_write(0);
    usleep(25000);
    DAP_CONFIG_nRESET_write(1);
    usleep(25000);
}

// Unused JTAG stubs
static inline void DAP_CONFIG_TDI_write(int value) { (void)value; }
static inline void DAP_CONFIG_TDO_write(int value) { (void)value; }
static inline void DAP_CONFIG_nTRST_write(int value) { (void)value; }
static inline int DAP_CONFIG_TDO_read(void) { return 0; }
static inline int DAP_CONFIG_TDI_read(void) { return 0; }
static inline int DAP_CONFIG_nTRST_read(void) { return 0; }

// Port Control
static inline void DAP_CONFIG_SETUP(void) {
#ifdef PLINK_OFFLINE_TEST
    return;
#else
    zynq_swd_hw_init();
#endif
}

extern struct timespec dap_last_prog_ts;

static inline void dap_mark_programming(void) {
    clock_gettime(CLOCK_MONOTONIC, &dap_last_prog_ts);
    if (swd_hw_available && swd_hw_mem)
        swd_hw_set_prog_hint(swd_hw_mem, 1);
}

static inline void dap_activity_idle(void) {
    if (swd_hw_available && swd_hw_mem)
        swd_hw_set_prog_hint(swd_hw_mem, 0);
}

static inline void dap_activity_blink(void) {
    if (!swd_hw_available || !swd_hw_mem) return;
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    uint64_t now_ms = (uint64_t)now.tv_sec * 1000u + now.tv_nsec / 1000000u;
    uint64_t prog_ms = (uint64_t)dap_last_prog_ts.tv_sec * 1000u +
                       dap_last_prog_ts.tv_nsec / 1000000u;
    bool programming = prog_ms && now_ms >= prog_ms && now_ms - prog_ms < 500u;
    swd_hw_set_prog_hint(swd_hw_mem, programming ? 1 : 0);
}

static inline void DAP_CONFIG_DISCONNECT(void) {
    if (swd_hw_available && swd_hw_mem) {
        swd_hw_set_prog_hint(swd_hw_mem, 0);
        swd_hw_pin_override(swd_hw_mem, 0, 1, 1, 0);
        swd_hw_mem[SWD_REG_CTRL / 4] = (1u << 17) | (1u << 15);
    }
}

static inline void DAP_CONFIG_CONNECT_SWD(void) {
    if (swd_hw_available && swd_hw_mem) {
        swd_hw_pin_override(swd_hw_mem, 0, 1, 1, 0);
        swd_hw_mem[SWD_REG_CTRL / 4] = (1u << 15) | (8u << 8);
    }
}

static inline void DAP_CONFIG_CONNECT_JTAG(void) {
    DAP_CONFIG_CONNECT_SWD();
}

static inline void DAP_CONFIG_LED(int index, int state) {
    (void)index;
    if (state)
        dap_activity_blink();
    else
        dap_activity_idle();
}

static inline void DAP_CONFIG_DELAY(uint32_t cycles) {
#if defined(PLINK_OFFLINE_TEST)
    (void)cycles;
#elif defined(__arm__)
    if (cycles < 10) cycles = 10;
    __asm__ volatile (
        "1: subs %0, %0, #1 \n\t"
        "   bne 1b          \n\t"
        : "+r" (cycles)
        :
        : "cc"
    );
#else
    for (volatile uint32_t i = 0; i < cycles; ++i) {}
#endif
}

#endif // _DAP_CONFIG_H_
