#ifndef PLINK_SWD_BACKEND_H
#define PLINK_SWD_BACKEND_H
#include <stdint.h>
#include <stdatomic.h>
#include <time.h>

#define SWD_REG_CTRL      0x00
#define SWD_REG_CLK_DIV   0x04
#define SWD_REG_WDATA     0x08
#define SWD_REG_RDATA     0x0C
#define SWD_REG_STATUS    0x10
#define SWD_REG_RAW_LEN   0x14
#define SWD_REG_ID        0x18
#define SWD_REG_COMPLETED 0x1C
#define SWD_REG_PIN_CTRL  0x20

#define SWD_CORE_ABI3_ID  0x53574403u

static inline uint64_t swd_monotonic_ns(void)
{
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return (uint64_t)now.tv_sec * 1000000000u + now.tv_nsec;
}

static inline int swd_is_supported_id(uint32_t id)
{
    return (id & 0xFFFFFF00u) == 0x53574400u && (id & 0xFFu) >= 1u && (id & 0xFFu) <= 3u;
}

static inline int swd_wait(volatile uint32_t *hw, uint32_t previous, uint32_t *status)
{
    uint64_t deadline = swd_monotonic_ns() + 250000000u;
    unsigned spins = 0;
    uint32_t id = hw[SWD_REG_ID / 4];
    int has_completed = ((id & 0xFFFFFF00u) == 0x53574400u) && ((id & 0xFFu) >= 2u);
    do {
        *status = hw[SWD_REG_STATUS / 4];
        if (!(*status & 1u) && (!has_completed || hw[SWD_REG_COMPLETED / 4] != previous))
            return 0;
        if ((++spins & 63u) == 0 && swd_monotonic_ns() >= deadline)
            return -1;
    } while (1);
}

/* Request layout matches CMSIS-DAP APnDP/RnW/A2/A3 bits. No automatic write replay. */
static inline int swd_hw_transfer(volatile uint32_t *hw, unsigned request,
                                  uint32_t *data, unsigned idle, unsigned turnaround,
                                  int data_phase)
{
    if (idle > 31 || turnaround < 1 || turnaround > 4) return 8;
    if (!(request & 2) && !data) return 8;
    uint32_t previous = hw[SWD_REG_COMPLETED / 4];
    if (!(request & 2)) hw[SWD_REG_WDATA / 4] = *data;
    uint32_t control = (1u << 15) | (idle << 8) |
        (((request >> 2) & 3) << 3) | ((request & 2) << 1) |
        ((request & 1) << 1) | ((turnaround - 1) << 18) | (!!data_phase << 20) | 1u;
    atomic_thread_fence(memory_order_seq_cst);
    hw[SWD_REG_CTRL / 4] = control;
    uint32_t status;
    if (swd_wait(hw, previous, &status)) return 8;
    int ack = (status >> 1) & 7;
    if (ack != 1 && ack != 2 && ack != 4) return 8;
    if (ack == 1 && (request & 2)) {
        if (status & 16) return 8;
        if (data) *data = hw[SWD_REG_RDATA / 4];
    }
    return ack;
}

static inline int swd_hw_raw(volatile uint32_t *hw, uint32_t *data,
                             unsigned bits, int input)
{
    if (!data || bits < 1 || bits > 32) return -1;
    uint32_t previous = hw[SWD_REG_COMPLETED / 4];
    hw[SWD_REG_WDATA / 4] = *data;
    hw[SWD_REG_RAW_LEN / 4] = bits;
    atomic_thread_fence(memory_order_seq_cst);
    hw[SWD_REG_CTRL / 4] = (1u << 15) | (1u << 14) | (!!input << 16) | 1u;
    uint32_t status;
    if (swd_wait(hw, previous, &status)) return -1;
    if (input) *data = hw[SWD_REG_RDATA / 4];
    return 0;
}

static inline void swd_hw_set_nrst(volatile uint32_t *hw, int high_level)
{
    if (!hw) return;
    uint32_t reg = hw[SWD_REG_PIN_CTRL / 4];
    if (high_level)
        reg &= ~1u;
    else
        reg |= 1u;
    hw[SWD_REG_PIN_CTRL / 4] = reg;
}

static inline void swd_hw_set_prog_hint(volatile uint32_t *hw, int active)
{
    if (!hw) return;
    uint32_t reg = hw[SWD_REG_PIN_CTRL / 4];
    if (active)
        reg |= (1u << 5);
    else
        reg &= ~(1u << 5);
    hw[SWD_REG_PIN_CTRL / 4] = reg;
}

static inline void swd_hw_pin_override(volatile uint32_t *hw, int enable,
                                       int swclk, int swdio_o, int swdio_t)
{
    if (!hw) return;
    uint32_t reg = hw[SWD_REG_PIN_CTRL / 4];
    reg &= ~(0xFu << 1);
    if (enable) {
        reg |= (1u << 1);
        if (swclk)   reg |= (1u << 2);
        if (swdio_o) reg |= (1u << 3);
        if (swdio_t) reg |= (1u << 4);
    }
    hw[SWD_REG_PIN_CTRL / 4] = reg;
}

static inline void swd_hw_read_pins(volatile uint32_t *hw, int *swclk, int *swdio, int *nrst)
{
    if (!hw) return;
    uint32_t st = hw[SWD_REG_STATUS / 4];
    if (nrst)  *nrst  = (st >> 5) & 1;
    if (swclk) *swclk = (st >> 6) & 1;
    if (swdio) *swdio = (st >> 7) & 1;
}
#endif
