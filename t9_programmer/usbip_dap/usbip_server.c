/*
 * Antminer T9+ Triple CMSIS-DAP v2 USB/IP Debug Server (ABI 3)
 * Exports 3 independent CMSIS-DAP v2 probes on port 3240:
 *   - 1-1: Plink SWD1 CMSIS-DAP + UART0/UART1 CDC (0x43C00000: P16/P15/T14)
 *   - 1-2: Plink SWD2 CMSIS-DAP                   (0x43C10000: T15/R18/T10)
 *   - 1-3: Plink SWD3 CMSIS-DAP                   (0x43C20000: M14/M15/T17)
 */

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>
#include <stdbool.h>
#include <unistd.h>
#include <errno.h>
#include <signal.h>

static volatile sig_atomic_t stop_requested;
static void request_stop(int signum) { (void)signum; stop_requested = 1; }
#include <fcntl.h>
#include <poll.h>
#include <time.h>
#include <sys/socket.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <arpa/inet.h>
#include <sys/mman.h>

#include "usbip_proto.h"
#include "DAP_config.h"
#include "DAP.h"
#include "../common/resource_lock.h"
#include "stream_ring.h"

#define TCP_SERV_PORT 3240
#define DAP_MAX_PACKET 512

typedef struct {
    int index;
    const char *bus_id;
    const char *usb_path;
    uint32_t devnum;
    uint16_t bcd_device;
    uint32_t hw_base;
    const char *lock_name;
    const char *stats_path;
    const char *stats_tmp_path;
    const char *product_str;
    const char *serial_str;
    const char *intf_str;
    bool has_cdc;
} plink_pod_desc;

static const plink_pod_desc pods[3] = {
    {
        .index = 0,
        .bus_id = "1-1",
        .usb_path = "/sys/devices/platform/plink/1-1",
        .devnum = 2,
        .bcd_device = 0x0201,
        .hw_base = SWD_HW_BASE_POD0,
        .lock_name = "pod1",
        .stats_path = "/run/plink/pod1.json",
        .stats_tmp_path = "/run/plink/pod1.json.tmp",
        .product_str = "Plink SWD1 CMSIS-DAP",
        .serial_str = "PLINK-SWD1-0001",
        .intf_str = "Plink SWD1 CMSIS-DAP v2",
        .has_cdc = true,
    },
    {
        .index = 1,
        .bus_id = "1-2",
        .usb_path = "/sys/devices/platform/plink/1-2",
        .devnum = 3,
        .bcd_device = 0x0202,
        .hw_base = SWD_HW_BASE_POD1,
        .lock_name = "pod2",
        .stats_path = "/run/plink/pod2.json",
        .stats_tmp_path = "/run/plink/pod2.json.tmp",
        .product_str = "Plink SWD2 CMSIS-DAP",
        .serial_str = "PLINK-SWD2-0002",
        .intf_str = "Plink SWD2 CMSIS-DAP v2",
        .has_cdc = false,
    },
    {
        .index = 2,
        .bus_id = "1-3",
        .usb_path = "/sys/devices/platform/plink/1-3",
        .devnum = 4,
        .bcd_device = 0x0203,
        .hw_base = SWD_HW_BASE_POD2,
        .lock_name = "pod3",
        .stats_path = "/run/plink/pod3.json",
        .stats_tmp_path = "/run/plink/pod3.json.tmp",
        .product_str = "Plink SWD3 CMSIS-DAP",
        .serial_str = "PLINK-SWD3-0003",
        .intf_str = "Plink SWD3 CMSIS-DAP v2",
        .has_cdc = false,
    }
};

static bool send_all(int fd, const void *buf, size_t len);
static bool recv_all(int fd, void *buf, size_t len);
static bool send_ret_submit(int fd, USBIP_CMD_SUBMIT *cmd, int status, const void *data, uint32_t len);

// Composite Device Descriptor (Pod 1: IAD Composite WinUSB + CDC0 + CDC1)
static const USB_DEVICE_DESCRIPTOR dev_dsc_composite_template = {
    .bLength            = sizeof(USB_DEVICE_DESCRIPTOR),
    .bDescriptorType    = USB_DESCRIPTOR_DEVICE,
    .bcdUSB             = 0x0210, // USB 2.10 (BOS supported)
    .bDeviceClass       = 0xEF,   // Miscellaneous Device Class (Composite IAD)
    .bDeviceSubClass    = 0x02,   // Common Class
    .bDeviceProtocol    = 0x01,   // Interface Association Descriptor
    .bMaxPacketSize0    = 64,
    .idVendor           = 0x0D28, // ARM Ltd.
    .idProduct          = 0x0204, // CMSIS-DAP
    .bcdDevice          = 0x0201,
    .iManufacturer      = 0x01,
    .iProduct           = 0x02,
    .iSerialNumber      = 0x03,
    .bNumConfigurations = 0x01
};

// Standalone Device Descriptor (Pod 2 & Pod 3: Pure WinUSB CMSIS-DAP v2)
static const USB_DEVICE_DESCRIPTOR dev_dsc_standalone_template = {
    .bLength            = sizeof(USB_DEVICE_DESCRIPTOR),
    .bDescriptorType    = USB_DESCRIPTOR_DEVICE,
    .bcdUSB             = 0x0210,
    .bDeviceClass       = 0x00,   // Interface-defined
    .bDeviceSubClass    = 0x00,
    .bDeviceProtocol    = 0x00,
    .bMaxPacketSize0    = 64,
    .idVendor           = 0x0D28,
    .idProduct          = 0x0204,
    .bcdDevice          = 0x0202,
    .iManufacturer      = 0x01,
    .iProduct           = 0x02,
    .iSerialNumber      = 0x03,
    .bNumConfigurations = 0x01
};

static const USB_DEVICE_QUALIFIER_DESCRIPTOR dev_qua_composite = {
    .bLength            = sizeof(USB_DEVICE_QUALIFIER_DESCRIPTOR),
    .bType              = USB_DESCRIPTOR_DEVICE_QUALIFIER,
    .bcdUSB             = 0x0210,
    .bDeviceClass       = 0xEF,
    .bDeviceSubClass    = 0x02,
    .bDeviceProtocol    = 0x01,
    .bMaxPacketSize0    = 64,
    .bNumConfigurations = 1,
    .bReserved          = 0
};

static const USB_DEVICE_QUALIFIER_DESCRIPTOR dev_qua_standalone = {
    .bLength            = sizeof(USB_DEVICE_QUALIFIER_DESCRIPTOR),
    .bType              = USB_DESCRIPTOR_DEVICE_QUALIFIER,
    .bcdUSB             = 0x0210,
    .bDeviceClass       = 0x00,
    .bDeviceSubClass    = 0x00,
    .bDeviceProtocol    = 0x00,
    .bMaxPacketSize0    = 64,
    .bNumConfigurations = 1,
    .bReserved          = 0
};

static const CONFIG_PLINK_COMPOSITE cfg_plink = {
    .config = {
        .bLength             = sizeof(USB_CONFIGURATION_DESCRIPTOR),
        .bDescriptorType     = USB_DESCRIPTOR_CONFIGURATION,
        .wTotalLength        = sizeof(CONFIG_PLINK_COMPOSITE),
        .bNumInterfaces      = 5,
        .bConfigurationValue = 1,
        .iConfiguration      = 0,
        .bmAttributes        = 0x80,
        .bMaxPower           = 250
    },
    .intf_dap = {
        .bLength             = sizeof(USB_INTERFACE_DESCRIPTOR),
        .bDescriptorType     = USB_DESCRIPTOR_INTERFACE,
        .bInterfaceNumber    = 0,
        .bAlternateSetting   = 0,
        .bNumEndpoints       = 2,
        .bInterfaceClass     = 0xFF,
        .bInterfaceSubClass  = 0x00,
        .bInterfaceProtocol  = 0x00,
        .iInterface          = 4
    },
    .ep_dap_out = {
        .bLength             = sizeof(USB_ENDPOINT_DESCRIPTOR),
        .bDescriptorType     = USB_DESCRIPTOR_ENDPOINT,
        .bEndpointAddress    = 0x01,
        .bmAttributes        = 0x02,
        .wMaxPacketSize      = 512,
        .bInterval           = 0
    },
    .ep_dap_in = {
        .bLength             = sizeof(USB_ENDPOINT_DESCRIPTOR),
        .bDescriptorType     = USB_DESCRIPTOR_ENDPOINT,
        .bEndpointAddress    = 0x81,
        .bmAttributes        = 0x02,
        .wMaxPacketSize      = 512,
        .bInterval           = 0
    },
    .iad_cdc0 = {
        .bLength             = sizeof(USB_IAD_DESCRIPTOR),
        .bDescriptorType     = 0x0B,
        .bFirstInterface     = 1,
        .bInterfaceCount     = 2,
        .bFunctionClass      = 0x02,
        .bFunctionSubClass   = 0x02,
        .bFunctionProtocol   = 0x01,
        .iFunction           = 5
    },
    .intf_cdc0_comm = {
        .bLength             = sizeof(USB_INTERFACE_DESCRIPTOR),
        .bDescriptorType     = USB_DESCRIPTOR_INTERFACE,
        .bInterfaceNumber    = 1,
        .bAlternateSetting   = 0,
        .bNumEndpoints       = 1,
        .bInterfaceClass     = 0x02,
        .bInterfaceSubClass  = 0x02,
        .bInterfaceProtocol  = 0x01,
        .iInterface          = 5
    },
    .cdc0_header = {
        .bLength             = sizeof(USB_CDC_HEADER_DESCRIPTOR),
        .bDescriptorType     = 0x24,
        .bDescriptorSubtype  = 0x00,
        .bcdCDC              = 0x0110
    },
    .cdc0_call_mgmt = {
        .bLength             = sizeof(USB_CDC_CALL_MGMT_DESCRIPTOR),
        .bDescriptorType     = 0x24,
        .bDescriptorSubtype  = 0x01,
        .bmCapabilities      = 0x00,
        .bDataInterface      = 2
    },
    .cdc0_acm = {
        .bLength             = sizeof(USB_CDC_ACM_DESCRIPTOR),
        .bDescriptorType     = 0x24,
        .bDescriptorSubtype  = 0x02,
        .bmCapabilities      = 0x02
    },
    .cdc0_union = {
        .bLength             = sizeof(USB_CDC_UNION_DESCRIPTOR),
        .bDescriptorType     = 0x24,
        .bDescriptorSubtype  = 0x06,
        .bControlInterface   = 1,
        .bSubordinateInterface0 = 2
    },
    .ep_cdc0_notify = {
        .bLength             = sizeof(USB_ENDPOINT_DESCRIPTOR),
        .bDescriptorType     = USB_DESCRIPTOR_ENDPOINT,
        .bEndpointAddress    = 0x82,
        .bmAttributes        = 0x03,
        .wMaxPacketSize      = 10,
        .bInterval           = 16
    },
    .intf_cdc0_data = {
        .bLength             = sizeof(USB_INTERFACE_DESCRIPTOR),
        .bDescriptorType     = USB_DESCRIPTOR_INTERFACE,
        .bInterfaceNumber    = 2,
        .bAlternateSetting   = 0,
        .bNumEndpoints       = 2,
        .bInterfaceClass     = 0x0A,
        .bInterfaceSubClass  = 0x00,
        .bInterfaceProtocol  = 0x00,
        .iInterface          = 0
    },
    .ep_cdc0_out = {
        .bLength             = sizeof(USB_ENDPOINT_DESCRIPTOR),
        .bDescriptorType     = USB_DESCRIPTOR_ENDPOINT,
        .bEndpointAddress    = 0x03,
        .bmAttributes        = 0x02,
        .wMaxPacketSize      = 512,
        .bInterval           = 0
    },
    .ep_cdc0_in = {
        .bLength             = sizeof(USB_ENDPOINT_DESCRIPTOR),
        .bDescriptorType     = USB_DESCRIPTOR_ENDPOINT,
        .bEndpointAddress    = 0x83,
        .bmAttributes        = 0x02,
        .wMaxPacketSize      = 512,
        .bInterval           = 0
    },
    .iad_cdc1 = {
        .bLength             = sizeof(USB_IAD_DESCRIPTOR),
        .bDescriptorType     = 0x0B,
        .bFirstInterface     = 3,
        .bInterfaceCount     = 2,
        .bFunctionClass      = 0x02,
        .bFunctionSubClass   = 0x02,
        .bFunctionProtocol   = 0x01,
        .iFunction           = 6
    },
    .intf_cdc1_comm = {
        .bLength             = sizeof(USB_INTERFACE_DESCRIPTOR),
        .bDescriptorType     = USB_DESCRIPTOR_INTERFACE,
        .bInterfaceNumber    = 3,
        .bAlternateSetting   = 0,
        .bNumEndpoints       = 1,
        .bInterfaceClass     = 0x02,
        .bInterfaceSubClass  = 0x02,
        .bInterfaceProtocol  = 0x01,
        .iInterface          = 6
    },
    .cdc1_header = {
        .bLength             = sizeof(USB_CDC_HEADER_DESCRIPTOR),
        .bDescriptorType     = 0x24,
        .bDescriptorSubtype  = 0x00,
        .bcdCDC              = 0x0110
    },
    .cdc1_call_mgmt = {
        .bLength             = sizeof(USB_CDC_CALL_MGMT_DESCRIPTOR),
        .bDescriptorType     = 0x24,
        .bDescriptorSubtype  = 0x01,
        .bmCapabilities      = 0x00,
        .bDataInterface      = 4
    },
    .cdc1_acm = {
        .bLength             = sizeof(USB_CDC_ACM_DESCRIPTOR),
        .bDescriptorType     = 0x24,
        .bDescriptorSubtype  = 0x02,
        .bmCapabilities      = 0x02
    },
    .cdc1_union = {
        .bLength             = sizeof(USB_CDC_UNION_DESCRIPTOR),
        .bDescriptorType     = 0x24,
        .bDescriptorSubtype  = 0x06,
        .bControlInterface   = 3,
        .bSubordinateInterface0 = 4
    },
    .ep_cdc1_notify = {
        .bLength             = sizeof(USB_ENDPOINT_DESCRIPTOR),
        .bDescriptorType     = USB_DESCRIPTOR_ENDPOINT,
        .bEndpointAddress    = 0x84,
        .bmAttributes        = 0x03,
        .wMaxPacketSize      = 10,
        .bInterval           = 16
    },
    .intf_cdc1_data = {
        .bLength             = sizeof(USB_INTERFACE_DESCRIPTOR),
        .bDescriptorType     = USB_DESCRIPTOR_INTERFACE,
        .bInterfaceNumber    = 4,
        .bAlternateSetting   = 0,
        .bNumEndpoints       = 2,
        .bInterfaceClass     = 0x0A,
        .bInterfaceSubClass  = 0x00,
        .bInterfaceProtocol  = 0x00,
        .iInterface          = 0
    },
    .ep_cdc1_out = {
        .bLength             = sizeof(USB_ENDPOINT_DESCRIPTOR),
        .bDescriptorType     = USB_DESCRIPTOR_ENDPOINT,
        .bEndpointAddress    = 0x05,
        .bmAttributes        = 0x02,
        .wMaxPacketSize      = 512,
        .bInterval           = 0
    },
    .ep_cdc1_in = {
        .bLength             = sizeof(USB_ENDPOINT_DESCRIPTOR),
        .bDescriptorType     = USB_DESCRIPTOR_ENDPOINT,
        .bEndpointAddress    = 0x85,
        .bmAttributes        = 0x02,
        .wMaxPacketSize      = 512,
        .bInterval           = 0
    }
};

static const CONFIG_CMSIS_DAP_V2 cfg_cmsis_dap_v2 = {
    .dev_conf0 = {
        .bLength             = sizeof(USB_CONFIGURATION_DESCRIPTOR),
        .bDescriptorType     = USB_DESCRIPTOR_CONFIGURATION,
        .wTotalLength        = sizeof(CONFIG_CMSIS_DAP_V2),
        .bNumInterfaces      = 1,
        .bConfigurationValue = 1,
        .iConfiguration      = 0,
        .bmAttributes        = 0x80,
        .bMaxPower           = 250
    },
    .dev_int0 = {
        .bLength             = sizeof(USB_INTERFACE_DESCRIPTOR),
        .bDescriptorType     = USB_DESCRIPTOR_INTERFACE,
        .bInterfaceNumber    = 0,
        .bAlternateSetting   = 0,
        .bNumEndpoints       = 2,
        .bInterfaceClass     = 0xFF,
        .bInterfaceSubClass  = 0x00,
        .bInterfaceProtocol  = 0x00,
        .iInterface          = 4
    },
    .ep_out = {
        .bLength             = sizeof(USB_ENDPOINT_DESCRIPTOR),
        .bDescriptorType     = USB_DESCRIPTOR_ENDPOINT,
        .bEndpointAddress    = 0x01,
        .bmAttributes        = 0x02,
        .wMaxPacketSize      = 512,
        .bInterval           = 0
    },
    .ep_in = {
        .bLength             = sizeof(USB_ENDPOINT_DESCRIPTOR),
        .bDescriptorType     = USB_DESCRIPTOR_ENDPOINT,
        .bEndpointAddress    = 0x81,
        .bmAttributes        = 0x02,
        .wMaxPacketSize      = 512,
        .bInterval           = 0
    }
};

// BOS Descriptor for Composite Pod 1 (MS OS 2.0 total = 178 bytes)
static const uint8_t desc_bos_composite[33] = {
    0x05, USB_DESCRIPTOR_BOS, 0x21, 0x00, 0x01,
    0x1C, USB_DESCRIPTOR_DEVICE_CAPABILITY, 0x05, 0x00,
    0xDF, 0x60, 0xDD, 0xD8, 0x89, 0x45, 0xC7, 0x4C,
    0x9C, 0xD2, 0x65, 0x9D, 0x9E, 0x64, 0x8A, 0x9F,
    0x00, 0x00, 0x03, 0x06,
    0xB2, 0x00, 0x01, 0x00
};

// BOS Descriptor for Standalone Pods 2 & 3 (MS OS 2.0 total = 162 bytes)
static const uint8_t desc_bos_standalone[33] = {
    0x05, USB_DESCRIPTOR_BOS, 0x21, 0x00, 0x01,
    0x1C, USB_DESCRIPTOR_DEVICE_CAPABILITY, 0x05, 0x00,
    0xDF, 0x60, 0xDD, 0xD8, 0x89, 0x45, 0xC7, 0x4C,
    0x9C, 0xD2, 0x65, 0x9D, 0x9E, 0x64, 0x8A, 0x9F,
    0x00, 0x00, 0x03, 0x06,
    0xA2, 0x00, 0x01, 0x00
};

// MS OS 2.0 Descriptor Set (178 bytes) - Scoped to Interface 0 for Composite Pod 1
static const uint8_t ms_os_20_desc_composite[178] = {
    0x0A, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0x06, 0xB2, 0x00,
    0x08, 0x00, 0x01, 0x00, 0x00, 0x00, 0xA8, 0x00,
    0x08, 0x00, 0x02, 0x00, 0x00, 0x00, 0xA0, 0x00,
    0x14, 0x00, 0x03, 0x00,
    'W', 'I', 'N', 'U', 'S', 'B', 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x84, 0x00, 0x04, 0x00, 0x07, 0x00, 0x2A, 0x00,
    'D',0,'e',0,'v',0,'i',0,'c',0,'e',0,'I',0,'n',0,'t',0,'e',0,'r',0,'f',0,'a',0,'c',0,'e',0,'G',0,'U',0,'I',0,'D',0,'s',0,0,0,
    0x50, 0x00,
    '{',0,'C',0,'D',0,'B',0,'3',0,'B',0,'5',0,'A',0,'D',0,'-',0,
    '2',0,'9',0,'3',0,'B',0,'-',0,
    '4',0,'6',0,'6',0,'3',0,'-',0,
    'A',0,'A',0,'3',0,'6',0,'-',0,
    '1',0,'A',0,'A',0,'E',0,'4',0,'6',0,'4',0,'6',0,'3',0,'7',0,'7',0,'6',0,'}',0,
    0,0,0,0
};

// MS OS 2.0 Descriptor Set (162 bytes) - Non-composite WinUSB device-level for Pods 2 & 3
static const uint8_t ms_os_20_desc_standalone[162] = {
    0x0A, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0x06, 0xA2, 0x00,
    0x14, 0x00, 0x03, 0x00,
    'W', 'I', 'N', 'U', 'S', 'B', 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x84, 0x00, 0x04, 0x00, 0x07, 0x00, 0x2A, 0x00,
    'D',0,'e',0,'v',0,'i',0,'c',0,'e',0,'I',0,'n',0,'t',0,'e',0,'r',0,'f',0,'a',0,'c',0,'e',0,'G',0,'U',0,'I',0,'D',0,'s',0,0,0,
    0x50, 0x00,
    '{',0,'C',0,'D',0,'B',0,'3',0,'B',0,'5',0,'A',0,'D',0,'-',0,
    '2',0,'9',0,'3',0,'B',0,'-',0,
    '4',0,'6',0,'6',0,'3',0,'-',0,
    'A',0,'A',0,'3',0,'6',0,'-',0,
    '1',0,'A',0,'A',0,'E',0,'4',0,'6',0,'4',0,'6',0,'3',0,'7',0,'7',0,'6',0,'}',0,
    0,0,0,0
};

static bool send_all(int fd, const void *buf, size_t len) {
    const uint8_t *p = (const uint8_t *)buf;
    while (len > 0) {
        ssize_t n = send(fd, p, len, MSG_NOSIGNAL);
        if (n < 0 && errno == EINTR && !stop_requested) continue;
        if (n <= 0) return false;
        p += n;
        len -= n;
    }
    return true;
}

static bool recv_all(int fd, void *buf, size_t len) {
    uint8_t *p = (uint8_t *)buf;
    while (len > 0) {
        ssize_t n = recv(fd, p, len, MSG_WAITALL);
        if (n < 0 && errno == EINTR && !stop_requested) continue;
        if (n <= 0) return false;
        p += n;
        len -= n;
    }
    return true;
}

static bool send_ret_submit(int fd, USBIP_CMD_SUBMIT *cmd, int status, const void *data, uint32_t len) {
    if (cmd->transfer_buffer_length < 0) return false;
    if (len > (uint32_t)cmd->transfer_buffer_length)
        len = (uint32_t)cmd->transfer_buffer_length;
    if (cmd->ep == 0 && cmd->direction == 1) {
        setup_pkt_t setup;
        memcpy(&setup, cmd->setup, sizeof(setup));
        if (len > setup.wLength) len = setup.wLength;
    }
    if (cmd->direction == 1 && len && !data) return false;
    USBIP_RET_SUBMIT ret;
    memset(&ret, 0, sizeof(ret));
    ret.command       = htonl(0x0003);
    ret.seqnum        = htonl(cmd->seqnum);
    ret.status        = htonl(status);
    ret.actual_length = htonl(len);

    if (!send_all(fd, &ret, sizeof(ret))) return false;
    if (cmd->direction == 1 && len > 0 && data != NULL) {
        if (!send_all(fd, data, len)) return false;
    }
    return true;
}

static bool handle_get_descriptor(int fd, const plink_pod_desc *pod,
                                  USBIP_CMD_SUBMIT *cmd, setup_pkt_t *setup) {
    uint8_t desc_type = setup->wValue.hiByte;
    uint8_t desc_idx  = setup->wValue.lowByte;
    uint16_t req_len  = setup->wLength;

    switch (desc_type) {
    case USB_DESCRIPTOR_DEVICE: {
        USB_DEVICE_DESCRIPTOR dsc = pod->has_cdc ? dev_dsc_composite_template : dev_dsc_standalone_template;
        dsc.bcdDevice = pod->bcd_device;
        uint32_t len = sizeof(dsc);
        if (req_len < len) len = req_len;
        return send_ret_submit(fd, cmd, 0, &dsc, len);
    }
    case USB_DESCRIPTOR_CONFIGURATION: {
        const void *cfg = pod->has_cdc ? (const void *)&cfg_plink : (const void *)&cfg_cmsis_dap_v2;
        uint32_t len = pod->has_cdc ? sizeof(cfg_plink) : sizeof(cfg_cmsis_dap_v2);
        if (req_len < len) len = req_len;
        return send_ret_submit(fd, cmd, 0, cfg, len);
    }
    case USB_DESCRIPTOR_DEVICE_QUALIFIER: {
        const USB_DEVICE_QUALIFIER_DESCRIPTOR *qua = pod->has_cdc ? &dev_qua_composite : &dev_qua_standalone;
        uint32_t len = sizeof(*qua);
        if (req_len < len) len = req_len;
        return send_ret_submit(fd, cmd, 0, qua, len);
    }
    case USB_DESCRIPTOR_BOS: {
        const uint8_t *bos = pod->has_cdc ? desc_bos_composite : desc_bos_standalone;
        uint32_t len = sizeof(desc_bos_composite);
        if (req_len < len) len = req_len;
        return send_ret_submit(fd, cmd, 0, bos, len);
    }
    case USB_DESCRIPTOR_STRING: {
        if (desc_idx == 0) {
            uint8_t lang[4] = { 0x04, USB_DESCRIPTOR_STRING, 0x09, 0x04 };
            uint32_t len = (req_len < 4) ? req_len : 4;
            return send_ret_submit(fd, cmd, 0, lang, len);
        }
        if (desc_idx == 0xEE) {
            static const uint8_t msft100[18] = {
                0x12, USB_DESCRIPTOR_STRING,
                'M', 0, 'S', 0, 'F', 0, 'T', 0, '1', 0, '0', 0, '0', 0,
                0x02, 0x00
            };
            uint32_t len = (req_len < sizeof(msft100)) ? req_len : sizeof(msft100);
            return send_ret_submit(fd, cmd, 0, msft100, len);
        }
        const char *str = NULL;
        if (desc_idx == 1) str = "Plink";
        else if (desc_idx == 2) str = pod->product_str;
        else if (desc_idx == 3) str = pod->serial_str;
        else if (desc_idx == 4) str = pod->intf_str;
        else if (pod->has_cdc && desc_idx == 5) str = "Plink UART0 (Primary COM)";
        else if (pod->has_cdc && desc_idx == 6) str = "Plink UART1 (Secondary COM)";

        if (str) {
            size_t slen = strlen(str);
            uint8_t buf[256];
            if (slen > 126) slen = 126;
            buf[0] = (uint8_t)(slen * 2 + 2);
            buf[1] = USB_DESCRIPTOR_STRING;
            for (size_t i = 0; i < slen; i++) {
                buf[2 + i * 2]     = (uint8_t)str[i];
                buf[2 + i * 2 + 1] = 0;
            }
            uint32_t total = (uint32_t)(slen * 2 + 2);
            if (req_len < total) total = req_len;
            return send_ret_submit(fd, cmd, 0, buf, total);
        }
        return send_ret_submit(fd, cmd, -1, NULL, 0);
    }
    default:
        return send_ret_submit(fd, cmd, -1, NULL, 0);
    }
}

#define MAX_PENDING_IN 64
static USBIP_CMD_SUBMIT pending_in_queue[MAX_PENDING_IN];
static int pending_in_head = 0;
static int pending_in_tail = 0;
static int pending_in_count = 0;

static void pending_in_init(void) {
    pending_in_head = 0;
    pending_in_tail = 0;
    pending_in_count = 0;
}

static bool pending_in_push(const USBIP_CMD_SUBMIT *cmd) {
    if (pending_in_count >= MAX_PENDING_IN) return false;
    pending_in_queue[pending_in_tail] = *cmd;
    pending_in_tail = (pending_in_tail + 1) % MAX_PENDING_IN;
    pending_in_count++;
    return true;
}

static bool pending_in_unlink(uint32_t seqnum, USBIP_CMD_SUBMIT *out_cmd) {
    for (int i = 0; i < pending_in_count; i++) {
        int idx = (pending_in_head + i) % MAX_PENDING_IN;
        if ((uint32_t)pending_in_queue[idx].seqnum == seqnum) {
            if (out_cmd) *out_cmd = pending_in_queue[idx];
            for (int j = i; j < pending_in_count - 1; j++) {
                int cur = (pending_in_head + j) % MAX_PENDING_IN;
                int nxt = (pending_in_head + j + 1) % MAX_PENDING_IN;
                pending_in_queue[cur] = pending_in_queue[nxt];
            }
            pending_in_tail = (pending_in_tail - 1 + MAX_PENDING_IN) % MAX_PENDING_IN;
            pending_in_count--;
            return true;
        }
    }
    return false;
}

static bool pending_in_pop_ep(int ep, USBIP_CMD_SUBMIT *out)
{
    for (int i = 0; i < pending_in_count; ++i) {
        int idx = (pending_in_head + i) % MAX_PENDING_IN;
        if (pending_in_queue[idx].ep == ep)
            return pending_in_unlink(pending_in_queue[idx].seqnum, out);
    }
    return false;
}

typedef struct __attribute__ ((__packed__)) {
    uint32_t dwDTERate;
    uint8_t  bCharFormat;
    uint8_t  bParityType;
    uint8_t  bDataBits;
} CDC_LINE_CODING;

static CDC_LINE_CODING cdc_line_coding[2] = {
    {115200, 0, 0, 8}, {115200, 0, 0, 8}
};

static bool handle_control_transfer(int fd, const plink_pod_desc *pod, USBIP_CMD_SUBMIT *cmd,
                                    const uint8_t *payload, size_t payload_length) {
    setup_pkt_t *setup = (setup_pkt_t *)cmd->setup;
    if (((setup->bmRequestType >> 7) & 1) != cmd->direction ||
        (cmd->direction == 0 && setup->wLength != payload_length))
        return send_ret_submit(fd, cmd, -EPIPE, NULL, 0);

    if (setup->bmRequestType == 0x80) {
        if (setup->bRequest == 0x06) {
            return handle_get_descriptor(fd, pod, cmd, setup);
        } else if (setup->bRequest == 0x00) {
            uint16_t status = 0;
            return send_ret_submit(fd, cmd, 0, &status, 2);
        }
    } else if (setup->bmRequestType == 0x81) {
        if (setup->bRequest == 0x00) {
            uint16_t status = 0;
            return send_ret_submit(fd, cmd, 0, &status, 2);
        } else if (setup->bRequest == 0x0A) {
            uint8_t alt = 0;
            return send_ret_submit(fd, cmd, 0, &alt, 1);
        }
    } else if (setup->bmRequestType == 0x82) {
        if (setup->bRequest == 0x00) {
            uint16_t status = 0;
            return send_ret_submit(fd, cmd, 0, &status, 2);
        }
    } else if (setup->bmRequestType == 0x00) {
        if (setup->bRequest == 0x09) {
            return send_ret_submit(fd, cmd, 0, NULL, 0);
        }
    } else if (setup->bmRequestType == 0x01) {
        if (setup->bRequest == 0x0B) {
            return send_ret_submit(fd, cmd, 0, NULL, 0);
        }
    } else if (setup->bmRequestType == 0x02) {
        if (setup->bRequest == 0x01) {
            return send_ret_submit(fd, cmd, 0, NULL, 0);
        }
    } else if (pod->has_cdc && setup->bmRequestType == 0x21) {
        if (setup->bRequest == 0x20) {
            int port = setup->wIndex.W == 3;
            if ((setup->wIndex.W != 1 && setup->wIndex.W != 3) ||
                payload_length != sizeof(CDC_LINE_CODING))
                return send_ret_submit(fd, cmd, -EPIPE, NULL, 0);
            CDC_LINE_CODING coding;
            memcpy(&coding, payload, sizeof(coding));
            if (coding.dwDTERate != 115200 || coding.bCharFormat ||
                coding.bParityType || coding.bDataBits != 8)
                return send_ret_submit(fd, cmd, -EPIPE, NULL, 0);
            cdc_line_coding[port] = coding;
            return send_ret_submit(fd, cmd, 0, NULL, payload_length);
        } else if (setup->bRequest == 0x22) {
            return send_ret_submit(fd, cmd, 0, NULL, 0);
        }
    } else if (pod->has_cdc && setup->bmRequestType == 0xA1) {
        if (setup->bRequest == 0x21) {
            if (setup->wIndex.W != 1 && setup->wIndex.W != 3)
                return send_ret_submit(fd, cmd, -EPIPE, NULL, 0);
            uint32_t len = setup->wLength;
            if (len > sizeof(CDC_LINE_CODING)) len = sizeof(CDC_LINE_CODING);
            return send_ret_submit(fd, cmd, 0, &cdc_line_coding[setup->wIndex.W == 3], len);
        }
    } else if (setup->bmRequestType == 0xC0 || setup->bmRequestType == 0xC1) {
        if (setup->bRequest == 0x01) {
            const uint8_t *desc = pod->has_cdc ? ms_os_20_desc_composite : ms_os_20_desc_standalone;
            uint32_t len = pod->has_cdc ? sizeof(ms_os_20_desc_composite) : sizeof(ms_os_20_desc_standalone);
            if (setup->wLength < len) len = setup->wLength;
            return send_ret_submit(fd, cmd, 0, desc, len);
        } else if (setup->bRequest == 0x02) {
            if (setup->wIndex.W == 0x0004) {
                static const uint8_t ms_os_10_compat_id[40] = {
                    0x28, 0x00, 0x00, 0x00, 0x00, 0x01, 0x04, 0x00, 0x01, 0,0,0,0,0,0,0,
                    0x00, 0x01, 'W', 'I', 'N', 'U', 'S', 'B', 0x00, 0x00,
                    0,0,0,0,0,0,0,0, 0,0,0,0,0,0
                };
                uint32_t len = sizeof(ms_os_10_compat_id);
                if (setup->wLength < len) len = setup->wLength;
                return send_ret_submit(fd, cmd, 0, ms_os_10_compat_id, len);
            } else if (setup->wIndex.W == 0x0005) {
                static const uint8_t ms_os_10_ext_prop[142] = {
                    0x8E, 0x00, 0x00, 0x00, 0x00, 0x01, 0x05, 0x00, 0x01, 0x00,
                    0x84, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x28, 0x00,
                    'D',0,'e',0,'v',0,'i',0,'c',0,'e',0,'I',0,'n',0,'t',0,'e',0,'r',0,'f',0,'a',0,'c',0,'e',0,'G',0,'U',0,'I',0,'D',0,0,0,
                    0x4E, 0x00, 0x00, 0x00,
                    '{',0,'C',0,'D',0,'B',0,'3',0,'B',0,'5',0,'A',0,'D',0,'-',0,
                    '2',0,'9',0,'3',0,'B',0,'-',0,
                    '4',0,'6',0,'6',0,'3',0,'-',0,
                    'A',0,'A',0,'3',0,'6',0,'-',0,
                    '1',0,'A',0,'A',0,'E',0,'4',0,'6',0,'4',0,'6',0,'3',0,'7',0,'7',0,'6',0,'}',0,
                    0,0
                };
                uint32_t len = sizeof(ms_os_10_ext_prop);
                if (setup->wLength < len) len = setup->wLength;
                return send_ret_submit(fd, cmd, 0, ms_os_10_ext_prop, len);
            }
        }
    }

    return send_ret_submit(fd, cmd, -EPIPE, NULL, 0);
}

#include "usbip_session.inc"

static const plink_pod_desc *find_pod_by_busid(const char *busid) {
    if (!memchr(busid, 0, 32)) return NULL;
    for (size_t i = 0; i < sizeof(pods) / sizeof(pods[0]); ++i) {
        if (!strcmp(busid, pods[i].bus_id))
            return &pods[i];
    }
    return NULL;
}

static void fill_devlist_device(OP_REP_DEVLIST_DEVICE *dev, const plink_pod_desc *pod) {
    memset(dev, 0, sizeof(*dev));
    snprintf(dev->usbPath, sizeof(dev->usbPath), "%s", pod->usb_path);
    snprintf(dev->busID, sizeof(dev->busID), "%s", pod->bus_id);
    dev->busnum = htonl(1);
    dev->devnum = htonl(pod->devnum);
    dev->speed  = htonl(3); // USB_SPEED_HIGH (480 Mbps)
    dev->idVendor  = htons(0x0D28);
    dev->idProduct = htons(0x0204);
    dev->bcdDevice = htons(pod->bcd_device);
    dev->bDeviceClass    = pod->has_cdc ? 0xEF : 0x00;
    dev->bDeviceSubClass = pod->has_cdc ? 0x02 : 0x00;
    dev->bDeviceProtocol = pod->has_cdc ? 0x01 : 0x00;
    dev->bConfigurationValue = 1;
    dev->bNumConfigurations  = 1;
    dev->bNumInterfaces      = pod->has_cdc ? 5 : 1;
}

static void handle_client(int client_fd) {
    int flag = 1;
    setsockopt(client_fd, IPPROTO_TCP, TCP_NODELAY, (char *)&flag, sizeof(int));

    int pod_lock = -1;
    struct timeval io_timeout = {.tv_sec = 5};
    setsockopt(client_fd, SOL_SOCKET, SO_RCVTIMEO, &io_timeout, sizeof(io_timeout));
    setsockopt(client_fd, SOL_SOCKET, SO_SNDTIMEO, &io_timeout, sizeof(io_timeout));
    while (!stop_requested) {
        uint16_t version, command;
        uint32_t status;
        if (!recv_all(client_fd, &version, 2)) break;
        if (!recv_all(client_fd, &command, 2)) break;
        if (!recv_all(client_fd, &status, 4)) break;

        command = ntohs(command);
        if (ntohs(version) != 0x0111 || status != 0) break;

        if (command == 0x8005) { // OP_REQ_DEVLIST
            OP_REP_DEVLIST_HEADER rep_hdr;
            rep_hdr.version = htons(0x0111);
            rep_hdr.command = htons(0x0005);
            rep_hdr.status  = htonl(0);
            rep_hdr.nExportedDevice = htonl(3);
            if (!send_all(client_fd, &rep_hdr, sizeof(rep_hdr))) break;

            static const OP_REP_DEVLIST_INTERFACE composite_intfs[5] = {
                { 0xFF, 0x00, 0x00, 0 }, // Interface 0: WinUSB CMSIS-DAP
                { 0x02, 0x02, 0x01, 0 }, // Interface 1: CDC0 Comm
                { 0x0A, 0x00, 0x00, 0 }, // Interface 2: CDC0 Data
                { 0x02, 0x02, 0x01, 0 }, // Interface 3: CDC1 Comm
                { 0x0A, 0x00, 0x00, 0 }, // Interface 4: CDC1 Data
            };
            static const OP_REP_DEVLIST_INTERFACE dap_only_intf = { 0xFF, 0x00, 0x00, 0 };

            for (size_t i = 0; i < 3; ++i) {
                OP_REP_DEVLIST_DEVICE dev;
                fill_devlist_device(&dev, &pods[i]);
                if (!send_all(client_fd, &dev, sizeof(dev))) break;
                if (pods[i].has_cdc) {
                    if (!send_all(client_fd, composite_intfs, sizeof(composite_intfs))) break;
                } else {
                    if (!send_all(client_fd, &dap_only_intf, sizeof(dap_only_intf))) break;
                }
            }
            break;
        } else if (command == 0x8003) { // OP_REQ_IMPORT
            char busid[32];
            if (!recv_all(client_fd, busid, 32)) break;

            const plink_pod_desc *pod = find_pod_by_busid(busid);
            if (pod)
                pod_lock = plink_resource_lock(pod->lock_name);
            if (!pod || pod_lock < 0 || !is_fpga_operating()) {
                OP_REQ_DEVLIST rejected = {htons(0x0111), htons(3), htonl(1)};
                send_all(client_fd, &rejected, sizeof(rejected));
                break;
            }

            OP_REP_IMPORT rep;
            memset(&rep, 0, sizeof(rep));
            rep.version = htons(0x0111);
            rep.command = htons(0x0003);
            rep.status  = htonl(0);
            snprintf(rep.usbPath, sizeof(rep.usbPath), "%s", pod->usb_path);
            snprintf(rep.busID, sizeof(rep.busID), "%s", pod->bus_id);
            rep.busnum = htonl(1);
            rep.devnum = htonl(pod->devnum);
            rep.speed  = htonl(3);
            rep.idVendor  = htons(0x0D28);
            rep.idProduct = htons(0x0204);
            rep.bcdDevice = htons(pod->bcd_device);
            rep.bDeviceClass    = pod->has_cdc ? 0xEF : 0x00;
            rep.bDeviceSubClass = pod->has_cdc ? 0x02 : 0x00;
            rep.bDeviceProtocol = pod->has_cdc ? 0x01 : 0x00;
            rep.bConfigurationValue = 1;
            rep.bNumConfigurations  = 1;
            rep.bNumInterfaces      = pod->has_cdc ? 5 : 1;

            if (!send_all(client_fd, &rep, sizeof(rep))) break;
            run_plink_session(client_fd, pod);
            break;
        } else {
            break;
        }
    }

    close(client_fd);
    if (pod_lock >= 0) close(pod_lock);
    printf("[USBIP] Client disconnected.\n");
}

int main(void) {
    setlinebuf(stdout);
    setlinebuf(stderr);
    signal(SIGPIPE, SIG_IGN);
    signal(SIGCHLD, SIG_IGN);
    struct sigaction stop_action = {0};
    stop_action.sa_handler = request_stop;
    sigemptyset(&stop_action.sa_mask);
    sigaction(SIGTERM, &stop_action, NULL);
    sigaction(SIGINT, &stop_action, NULL);

    printf("====================================================\n");
    printf(" Antminer T9+ Plink Triple SWD & Dual Serial Server\n");
    printf(" 1-1: SWD1 (P16/P15/T14) + UART0 + UART1\n");
    printf(" 1-2: SWD2 (T15/R18/T10)\n");
    printf(" 1-3: SWD3 (M14/M15/T17)\n");
    printf("====================================================\n");

    int server_fd = socket(AF_INET, SOCK_STREAM, 0);
    if (server_fd < 0) {
        perror("socket");
        return 1;
    }

    int opt = 1;
    setsockopt(server_fd, SOL_SOCKET, SO_REUSEADDR, &opt, sizeof(opt));

    struct sockaddr_in serv_addr;
    memset(&serv_addr, 0, sizeof(serv_addr));
    serv_addr.sin_family      = AF_INET;
    serv_addr.sin_addr.s_addr = htonl(INADDR_ANY);
    serv_addr.sin_port        = htons(TCP_SERV_PORT);

    if (bind(server_fd, (struct sockaddr *)&serv_addr, sizeof(serv_addr)) < 0) {
        perror("bind");
        close(server_fd);
        return 1;
    }

    if (listen(server_fd, 16) < 0) {
        perror("listen");
        close(server_fd);
        return 1;
    }

    printf("[USBIP] Server listening on port %d...\n", TCP_SERV_PORT);

    while (!stop_requested) {
        struct sockaddr_in cli_addr;
        socklen_t cli_len = sizeof(cli_addr);
        int client_fd = accept(server_fd, (struct sockaddr *)&cli_addr, &cli_len);
        if (client_fd < 0) {
            if (errno == EINTR && !stop_requested) continue;
            perror("accept");
            break;
        }

        char ip_str[INET_ADDRSTRLEN];
        inet_ntop(AF_INET, &cli_addr.sin_addr, ip_str, sizeof(ip_str));
        printf("[USBIP] Connection accepted from %s:%d\n", ip_str, ntohs(cli_addr.sin_port));

        pid_t pid = fork();
        if (pid == 0) {
            close(server_fd);
            handle_client(client_fd);
            exit(0);
        }
        close(client_fd);
    }

    close(server_fd);
    return 0;
}
