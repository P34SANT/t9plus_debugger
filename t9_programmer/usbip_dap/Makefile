CC ?= gcc
CFLAGS ?= -O2 -Wall -Wextra -I. -pthread
LDFLAGS ?= -pthread

SRCS = usbip_server.c DAP.c
OBJS = $(SRCS:.c=.o)
TARGET = t9-cmsis-dap

all: $(TARGET)

$(TARGET): $(OBJS)
	$(CC) $(CFLAGS) -o $@ $(OBJS) $(LDFLAGS)

%.o: %.c DAP_config.h DAP.h dap_validate.h usbip_proto.h stream_ring.h usbip_session.inc ../common/resource_lock.h ../common/swd_backend.h
	$(CC) $(CFLAGS) -c $< -o $@

clean:
	rm -f $(OBJS) $(TARGET)

.PHONY: all clean
