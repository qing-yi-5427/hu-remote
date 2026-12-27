/*
 * Standalone 64-bit Android lab receiver. Never built into Hu.
 * Receive only synthetic, test-tagged datagrams on dedicated UDP ports.
 * Port 15932: wired control PC. Port 15931: optional passive Mac test.
 * Optional --duplex <PC source port> is exclusive with the Mac lane.
 * A tagged PC marker arms the clock once. No per-packet echo.
 * No packet content, wall clock, interface or peer address leaves the device.
 * Times use CLOCK_MONOTONIC, the same base as System.nanoTime().
 */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <inttypes.h>
#include <limits.h>
#include <poll.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

#define BILLION INT64_C(1000000000)
#define MAX_AGE (2 * BILLION)
#define PERIOD (BILLION / 50)
enum { PC, MAC, CHANNELS, MAX_MARKS = 32000, MAX_DURATION = 360, HEADER = 24 };
_Static_assert(sizeof(time_t) == 8 && sizeof(struct timespec) == 16, "64-bit lab target");

struct point {
    uint32_t seq;
    int lane;
    int64_t read_ns, boot_delta, age_ns, wall_delta;
};
static struct point marks[MAX_MARKS];
static unsigned count, load_packets, bad, invalid;
static struct sockaddr_in pc;
static struct {
    int64_t started, sent;
    int error;
} up[MAX_DURATION * 50];
static unsigned attempts, skipped;

static int64_t ns(clockid_t clock) {
    struct timespec stamp;
    if (clock_gettime(clock, &stamp)) exit(3);
    return stamp.tv_sec * BILLION + stamp.tv_nsec;
}

static bool local_v4(const char *value, struct in_addr *ip) {
    if (inet_pton(AF_INET, value, ip) != 1) return false;
    uint32_t n = ntohl(ip->s_addr);
    return (n >> 24) == 10 || (n >> 20) == 0xac1 || (n >> 16) == 0xc0a8 ||
           n == INADDR_LOOPBACK;
}

static int configure(int lane, struct in_addr local, int *mode) {
    int fd = socket(AF_INET, SOCK_DGRAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
    if (fd < 0) exit(4);
    int enabled = 1, bytes = 1024 * 1024;
    (void)setsockopt(fd, SOL_SOCKET, SO_RCVBUF, &bytes, sizeof(bytes));
    *mode = SO_TIMESTAMPNS;
#ifdef SO_TIMESTAMPNS_NEW
    if (!setsockopt(fd, SOL_SOCKET, SO_TIMESTAMPNS_NEW, &enabled, sizeof(enabled)))
        *mode = SO_TIMESTAMPNS_NEW;
    else
#endif
    if (setsockopt(fd, SOL_SOCKET, SO_TIMESTAMPNS, &enabled, sizeof(enabled))) exit(5);
    struct sockaddr_in target = {.sin_family = AF_INET, .sin_addr = local,
                                 .sin_port = htons(lane == PC ? 15932 : 15931)};
    if (bind(fd, (const struct sockaddr *)&target, sizeof(target))) exit(6);
    return fd;
}

static bool stamp(struct msghdr *msg, int mode, int64_t *result) {
    if (msg->msg_flags & MSG_CTRUNC) return false;
    for (struct cmsghdr *p = CMSG_FIRSTHDR(msg); p; p = CMSG_NXTHDR(msg, p)) {
        if (p->cmsg_level != SOL_SOCKET || p->cmsg_type != mode ||
            p->cmsg_len != CMSG_LEN(sizeof(struct timespec))) continue;
        struct timespec ts;
        memcpy(&ts, CMSG_DATA(p), sizeof(ts));
        if (ts.tv_sec < 1 || ts.tv_sec >= INT64_MAX / BILLION ||
            ts.tv_nsec < 0 || ts.tv_nsec >= BILLION) return false;
        *result = ts.tv_sec * BILLION + ts.tv_nsec;
        return true;
    }
    return false;
}

static void send_probe(int fd, const uint8_t *tag) {
    uint8_t packet[HEADER] = "HUU1";
    uint32_t seq = htonl(attempts);
    memcpy(packet + 4, tag, 16);
    memcpy(packet + 20, &seq, sizeof(seq));
    up[attempts].started = ns(CLOCK_MONOTONIC);
    ssize_t n = sendto(fd, packet, sizeof(packet), MSG_DONTWAIT,
                       (const struct sockaddr *)&pc, sizeof(pc));
    up[attempts].error = n < 0 ? errno : n == HEADER ? 0 : EIO;
    up[attempts++].sent = ns(CLOCK_MONOTONIC);
}

static bool receive(int fd, int lane, int mode, struct in_addr from, const uint8_t *tag) {
    struct sockaddr_in src = {0};
    unsigned char data[1200];
    union {
        struct cmsghdr alignment;
        unsigned char bytes[CMSG_SPACE(sizeof(struct timespec))];
    } control;
    struct iovec iov = {data, sizeof(data)};
    struct msghdr msg = {.msg_name = &src, .msg_namelen = sizeof(src),
                          .msg_iov = &iov, .msg_iovlen = 1,
                          .msg_control = control.bytes, .msg_controllen = sizeof(control.bytes)};
    ssize_t n = recvmsg(fd, &msg, MSG_DONTWAIT);
    if (n < 0) {
        if (errno == EINTR || errno == EAGAIN || errno == EWOULDBLOCK) return false;
        exit(7);
    }
    if (n < HEADER || (msg.msg_flags & MSG_TRUNC) || src.sin_family != AF_INET ||
        src.sin_addr.s_addr != from.s_addr || (pc.sin_port && src.sin_port != pc.sin_port) ||
        memcmp(data + 4, tag, 16)) {
        ++bad;
        return false;
    }
    if (lane == PC && n == 1152 && !memcmp(data, "HUB1", 4)) {
        ++load_packets;
        return false;
    }
    if (lane == PC && n == HEADER && !memcmp(data, "HUE1", 4)) return true;
    if (n != HEADER || memcmp(data, "HUT1", 4)) { ++bad; return false; }
    int64_t read_ns = ns(CLOCK_MONOTONIC), wall = ns(CLOCK_REALTIME);
    int64_t boot = ns(CLOCK_BOOTTIME), end = ns(CLOCK_MONOTONIC), arrival;
    int64_t age = -1;
    if (stamp(&msg, mode, &arrival) && wall >= arrival && wall - arrival < MAX_AGE &&
        end >= read_ns && end - read_ns <= 1000000) age = wall - arrival;
    else ++invalid;
    uint32_t seq;
    memcpy(&seq, data + 20, sizeof(seq));
    if (count >= MAX_MARKS) exit(8);
    marks[count++] = (struct point){ntohl(seq), lane, read_ns, boot-read_ns, age, wall-read_ns};
    return false;
}

int main(int argc, char **argv) {
    if (argc != 5 && argc != 6 && argc != 7) return 2;
    char *tail;
    long duration = strtol(argv[1], &tail, 10);
    struct in_addr local, peers[CHANNELS];
    const int lanes = argc == 6 ? 2 : 1;
    if (*tail || duration < 1 || duration > MAX_DURATION || strlen(argv[2]) != 32 ||
        strspn(argv[2], "0123456789abcdef") != 32 || !local_v4(argv[3], &local)) return 2;
    if (argc == 7) {
        long port = strtol(argv[6], &tail, 10);
        if (strcmp(argv[5], "--duplex") || *tail || port < 1024 || port > 65535 ||
            !local_v4(argv[4], &pc.sin_addr)) return 2;
        pc.sin_family = AF_INET;
        pc.sin_port = htons((uint16_t)port);
    }
    uint8_t tag[16];
    for (size_t i = 0; i < sizeof(tag); ++i) {
        unsigned int value;
        if (sscanf(argv[2]+i*2, "%2x", &value) != 1) return 2;
        tag[i] = (uint8_t)value;
    }
    struct pollfd fds[CHANNELS];
    int modes[CHANNELS] = {0, 0};
    for (int i = 0; i < lanes; ++i) {
        if (!local_v4(argv[i+4], &peers[i])) return 2;
        fds[i] = (struct pollfd){configure(i, local, &modes[i]), POLLIN, 0};
    }
    const int64_t origin = ns(CLOCK_MONOTONIC), stop = ns(CLOCK_BOOTTIME) + duration*BILLION;
    printf("READY %" PRId64 " %d %d\n", origin, modes[0], modes[1]);
    fflush(stdout);
    bool done = false;
    int64_t next = 0;
    const unsigned budget = (unsigned)duration * 50;
    while (!done && ns(CLOCK_BOOTTIME) < stop && bad < 4096) {
        int wait_ms = 250;
        if (pc.sin_port && count && attempts + skipped < budget) {
            if (!next) next = marks[0].read_ns + PERIOD;
            int64_t now = ns(CLOCK_MONOTONIC);
            if (now >= next) {
                // Keep the original phase after descheduling, never replay a backlog.
                unsigned missed = (unsigned)((now - next) / PERIOD);
                if (missed >= budget - attempts - skipped) break;
                skipped += missed;
                next += (missed + 1) * PERIOD;
                send_probe(fds[PC].fd, tag);
                continue;
            }
            wait_ms = (int)((next - now + 999999) / 1000000);
        }
        if (poll(fds, lanes, wait_ms) < 0) {
            if (errno == EINTR) continue;
            return 9;
        }
        for (int i = 0; i < lanes; ++i) {
            if (fds[i].revents & (POLLHUP | POLLNVAL | POLLERR)) return 10;
            if ((fds[i].revents & POLLIN) && receive(fds[i].fd, i, modes[i], peers[i], tag))
                done = true;
        }
    }
    for (int i = 0; i < lanes; ++i) close(fds[i].fd);
    for (unsigned i = 0; i < count; ++i) {
        const struct point *p = &marks[i];
        printf("R %d %" PRIu32 " %" PRId64 " %" PRId64 " %" PRId64 " %" PRId64 "\n",
               p->lane, p->seq, p->read_ns-origin, p->age_ns, p->wall_delta-marks[0].wall_delta,
               p->boot_delta-marks[0].boot_delta);
    }
    if (pc.sin_port) {
        for (unsigned i = 0; i < attempts; ++i)
            printf("U %u %" PRId64 " %d %" PRId64 "\n", i, up[i].sent - origin,
                   up[i].error, up[i].started - origin);
        printf("UP %u %u\n", attempts, skipped);
    }
    printf("END %u %u %u %u %d\n", count, load_packets, bad, invalid, done);
    return count && bad < 4096 ? 0 : 11;
}
