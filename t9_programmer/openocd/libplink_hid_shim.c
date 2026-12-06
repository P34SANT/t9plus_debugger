#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/types.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>
#include <wchar.h>

/* Matches libhidapi-hidraw0 0.11.x ABI on arm-linux-gnueabihf */
struct hid_device_info {
    char *path;
    unsigned short vendor_id;
    unsigned short product_id;
    wchar_t *serial_number;
    unsigned short release_number;
    wchar_t *manufacturer_string;
    wchar_t *product_string;
    unsigned short usage_page;
    unsigned short usage;
    int interface_number;
    struct hid_device_info *next;
};

typedef struct hid_device_ hid_device;

struct hid_device_ {
    int fd;
    int nonblocking;
    wchar_t last_error[128];
};

static wchar_t g_last_error[128] = L"Success";

static void set_err_w(wchar_t *dst, size_t cap, const char *msg) {
    if (!dst || cap == 0) {
        return;
    }
    size_t i = 0;
    while (msg && msg[i] && i + 1 < cap) {
        dst[i] = (wchar_t)(unsigned char)msg[i];
        i++;
    }
    dst[i] = L'\0';
}

static wchar_t *dup_wstr_ascii(const char *s) {
    if (!s) {
        s = "";
    }
    size_t len = strlen(s);
    wchar_t *out = (wchar_t *)calloc(len + 1, sizeof(wchar_t));
    if (!out) {
        return NULL;
    }
    for (size_t i = 0; i < len; i++) {
        out[i] = (wchar_t)(unsigned char)s[i];
    }
    out[len] = L'\0';
    return out;
}

static int wstr_eq_ascii(const wchar_t *w, const char *a) {
    if (!w) {
        return 1;
    }
    if (!a) {
        a = "";
    }
    size_t i = 0;
    while (w[i] && a[i]) {
        if ((wchar_t)(unsigned char)a[i] != w[i]) {
            return 0;
        }
        i++;
    }
    return w[i] == L'\0' && a[i] == '\0';
}

static unsigned short env_u16(const char *name, unsigned short def_val) {
    const char *v = getenv(name);
    if (!v || !*v) {
        return def_val;
    }
    char *end = NULL;
    unsigned long parsed = strtoul(v, &end, 0);
    if (end == v || parsed > 0xFFFFul) {
        return def_val;
    }
    return (unsigned short)parsed;
}

static const char *env_str(const char *name, const char *def_val) {
    const char *v = getenv(name);
    return (v && *v) ? v : def_val;
}

static int open_dap_socket(void) {
    const char *sock_path = getenv("PLINK_OCD_SOCK");
    if (sock_path && *sock_path) {
        int fd = socket(AF_UNIX, SOCK_SEQPACKET | SOCK_CLOEXEC, 0);
        if (fd < 0) {
            set_err_w(g_last_error, 128, strerror(errno));
            return -1;
        }
        struct sockaddr_un addr;
        memset(&addr, 0, sizeof(addr));
        addr.sun_family = AF_UNIX;
        if (strlen(sock_path) >= sizeof(addr.sun_path)) {
            close(fd);
            set_err_w(g_last_error, 128, "PLINK_OCD_SOCK too long");
            return -1;
        }
        strncpy(addr.sun_path, sock_path, sizeof(addr.sun_path) - 1);
        if (connect(fd, (struct sockaddr *)&addr, sizeof(addr)) != 0) {
            int saved = errno;
            close(fd);
            set_err_w(g_last_error, 128, strerror(saved));
            return -1;
        }
        return fd;
    }

    const char *fd_env = getenv("PLINK_OCD_FD");
    if (fd_env && *fd_env) {
        char *end = NULL;
        long raw = strtol(fd_env, &end, 10);
        if (end != fd_env && raw >= 0 && raw <= 65535) {
            int dup_fd = fcntl((int)raw, F_DUPFD_CLOEXEC, 3);
            if (dup_fd < 0) {
                dup_fd = dup((int)raw);
            }
            if (dup_fd >= 0) {
                return dup_fd;
            }
            set_err_w(g_last_error, 128, strerror(errno));
            return -1;
        }
    }

    set_err_w(g_last_error, 128, "Neither PLINK_OCD_FD nor PLINK_OCD_SOCK is set");
    return -1;
}

int hid_init(void) {
    set_err_w(g_last_error, 128, "Success");
    return 0;
}

int hid_exit(void) {
    return 0;
}

struct hid_device_info *hid_enumerate(unsigned short vendor_id, unsigned short product_id) {
    unsigned short dev_vid = env_u16("PLINK_OCD_VID", 0x0D28);
    unsigned short dev_pid = env_u16("PLINK_OCD_PID", 0x0204);
    if ((vendor_id != 0 && vendor_id != dev_vid) || (product_id != 0 && product_id != dev_pid)) {
        return NULL;
    }

    /* Zero-allocate extra tail padding for forward safety across libhidapi builds. */
    struct hid_device_info *info =
        (struct hid_device_info *)calloc(1, sizeof(struct hid_device_info) + 16);
    if (!info) {
        set_err_w(g_last_error, 128, "Out of memory");
        return NULL;
    }

    info->path = strdup(env_str("PLINK_OCD_PATH", "/dev/plink-dap0"));
    info->vendor_id = dev_vid;
    info->product_id = dev_pid;
    info->serial_number = dup_wstr_ascii(env_str("PLINK_OCD_SERIAL", "PLINK-SWD1-0001"));
    info->release_number = 0x0200;
    info->manufacturer_string = dup_wstr_ascii("Plink");
    info->product_string = dup_wstr_ascii(env_str("PLINK_OCD_PRODUCT", "Plink SWD1 CMSIS-DAP"));
    info->usage_page = 0xFF00;
    info->usage = 0x0001;
    info->interface_number = 0;
    info->next = NULL;

    if (!info->path || !info->serial_number || !info->manufacturer_string || !info->product_string) {
        free(info->path);
        free(info->serial_number);
        free(info->manufacturer_string);
        free(info->product_string);
        free(info);
        set_err_w(g_last_error, 128, "Out of memory");
        return NULL;
    }
    return info;
}

void hid_free_enumeration(struct hid_device_info *devs) {
    struct hid_device_info *cur = devs;
    while (cur) {
        struct hid_device_info *next = cur->next;
        free(cur->path);
        free(cur->serial_number);
        free(cur->manufacturer_string);
        free(cur->product_string);
        free(cur);
        cur = next;
    }
}

hid_device *hid_open_path(const char *path) {
    const char *expected = env_str("PLINK_OCD_PATH", "/dev/plink-dap0");
    if (path && *path && strcmp(path, expected) != 0) {
        set_err_w(g_last_error, 128, "Unknown Plink DAP path");
        return NULL;
    }
    int fd = open_dap_socket();
    if (fd < 0) {
        return NULL;
    }
    hid_device *dev = (hid_device *)calloc(1, sizeof(hid_device));
    if (!dev) {
        close(fd);
        set_err_w(g_last_error, 128, "Out of memory");
        return NULL;
    }
    dev->fd = fd;
    dev->nonblocking = 0;
    set_err_w(dev->last_error, 128, "Success");
    return dev;
}

hid_device *hid_open(unsigned short vendor_id, unsigned short product_id, const wchar_t *serial_number) {
    unsigned short dev_vid = env_u16("PLINK_OCD_VID", 0x0D28);
    unsigned short dev_pid = env_u16("PLINK_OCD_PID", 0x0204);
    if ((vendor_id != 0 && vendor_id != dev_vid) || (product_id != 0 && product_id != dev_pid)) {
        set_err_w(g_last_error, 128, "VID/PID mismatch");
        return NULL;
    }
    const char *expected_serial = env_str("PLINK_OCD_SERIAL", "PLINK-SWD1-0001");
    if (serial_number && serial_number[0] != L'\0' && !wstr_eq_ascii(serial_number, expected_serial)) {
        set_err_w(g_last_error, 128, "Serial mismatch");
        return NULL;
    }
    return hid_open_path(env_str("PLINK_OCD_PATH", "/dev/plink-dap0"));
}

void hid_close(hid_device *dev) {
    if (!dev) {
        return;
    }
    if (dev->fd >= 0) {
        close(dev->fd);
        dev->fd = -1;
    }
    free(dev);
}

int hid_set_nonblocking(hid_device *dev, int nonblock) {
    if (!dev || dev->fd < 0) {
        return -1;
    }
    dev->nonblocking = nonblock ? 1 : 0;
    return 0;
}

int hid_write(hid_device *dev, const unsigned char *data, size_t length) {
    if (!dev || dev->fd < 0 || !data || length == 0) {
        if (dev) {
            set_err_w(dev->last_error, 128, "Invalid write arguments");
        }
        return -1;
    }
    /* HIDAPI prepends report ID 0x00; strip it before sending raw CMSIS-DAP payload. */
    const unsigned char *payload = data;
    size_t payload_len = length;
    if (length > 1 && data[0] == 0x00) {
        payload = data + 1;
        payload_len = length - 1;
    }
    for (;;) {
        ssize_t n = send(dev->fd, payload, payload_len, MSG_NOSIGNAL);
        if (n >= 0) {
            return (int)length;
        }
        if (errno == EINTR) {
            continue;
        }
        set_err_w(dev->last_error, 128, strerror(errno));
        return -1;
    }
}

int hid_read_timeout(hid_device *dev, unsigned char *data, size_t length, int milliseconds) {
    if (!dev || dev->fd < 0 || !data || length == 0) {
        if (dev) {
            set_err_w(dev->last_error, 128, "Invalid read arguments");
        }
        return -1;
    }
    struct timespec deadline;
    int has_deadline = 0;
    if (milliseconds > 0) {
        clock_gettime(CLOCK_MONOTONIC, &deadline);
        deadline.tv_sec += milliseconds / 1000;
        deadline.tv_nsec += (long)(milliseconds % 1000) * 1000000L;
        if (deadline.tv_nsec >= 1000000000L) {
            deadline.tv_sec += 1;
            deadline.tv_nsec -= 1000000000L;
        }
        has_deadline = 1;
    }

    for (;;) {
        int poll_ms = milliseconds;
        if (has_deadline) {
            struct timespec now;
            clock_gettime(CLOCK_MONOTONIC, &now);
            long diff_ms = (long)(deadline.tv_sec - now.tv_sec) * 1000L
                         + (deadline.tv_nsec - now.tv_nsec) / 1000000L;
            poll_ms = (diff_ms > 0) ? (int)diff_ms : 0;
        }
        struct pollfd pfd;
        pfd.fd = dev->fd;
        pfd.events = POLLIN;
        pfd.revents = 0;
        int rc = poll(&pfd, 1, poll_ms);
        if (rc < 0) {
            if (errno == EINTR) {
                continue;
            }
            set_err_w(dev->last_error, 128, strerror(errno));
            return -1;
        }
        if (rc == 0) {
            return 0;
        }
        ssize_t n = recv(dev->fd, data, length, 0);
        if (n > 0) {
            return (int)n;
        }
        if (n == 0) {
            set_err_w(dev->last_error, 128, "Plink DAP backend closed");
            return -1;
        }
        if (errno == EINTR) {
            continue;
        }
        if (errno == EAGAIN || errno == EWOULDBLOCK) {
            if (milliseconds == 0) {
                return 0;
            }
            continue;
        }
        set_err_w(dev->last_error, 128, strerror(errno));
        return -1;
    }
}

int hid_read(hid_device *dev, unsigned char *data, size_t length) {
    if (!dev) {
        return -1;
    }
    return hid_read_timeout(dev, data, length, dev->nonblocking ? 0 : -1);
}

const wchar_t *hid_error(hid_device *dev) {
    return dev ? dev->last_error : g_last_error;
}

int hid_send_feature_report(hid_device *dev, const unsigned char *data, size_t length) {
    (void)dev;
    (void)data;
    (void)length;
    return -1;
}

int hid_get_feature_report(hid_device *dev, unsigned char *data, size_t length) {
    (void)dev;
    (void)data;
    (void)length;
    return -1;
}

int hid_get_manufacturer_string(hid_device *dev, wchar_t *string, size_t maxlen) {
    (void)dev;
    if (!string || maxlen == 0) {
        return -1;
    }
    wcsncpy(string, L"Plink", maxlen - 1);
    string[maxlen - 1] = L'\0';
    return 0;
}

int hid_get_product_string(hid_device *dev, wchar_t *string, size_t maxlen) {
    (void)dev;
    if (!string || maxlen == 0) {
        return -1;
    }
    wchar_t *w = dup_wstr_ascii(env_str("PLINK_OCD_PRODUCT", "Plink SWD1 CMSIS-DAP"));
    if (!w) {
        return -1;
    }
    wcsncpy(string, w, maxlen - 1);
    string[maxlen - 1] = L'\0';
    free(w);
    return 0;
}

int hid_get_serial_number_string(hid_device *dev, wchar_t *string, size_t maxlen) {
    (void)dev;
    if (!string || maxlen == 0) {
        return -1;
    }
    wchar_t *w = dup_wstr_ascii(env_str("PLINK_OCD_SERIAL", "PLINK-SWD1-0001"));
    if (!w) {
        return -1;
    }
    wcsncpy(string, w, maxlen - 1);
    string[maxlen - 1] = L'\0';
    free(w);
    return 0;
}
