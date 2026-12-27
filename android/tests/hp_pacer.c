/*
 * Standalone NDK helper for a disposable emulator only. Before running,
 * enable airplane mode and turn Wi-Fi off as in tablet.py. Use with
 * hp_fixture.py --numbered --stripes 1 (1080p) and reverse TCP 15911.
 * The fixture selects the pixels; this helper only sees encrypted payloads.
 * After a 150 ms prefill, pace whole video frames at 60 Hz and audio at
 * 100 Hz. Forward RTCP unchanged without pacing. No APK integration.
 *
 * hp_pacer 0 | 1 | 2 | 3 | 4 | 5
 * steady | jitter | triples | video stall | A/V stall | mixed A/V stalls
 * hp_pacer 6 [--fractional] '60:110,420:95'
 * Each frame:gapMs starts AFTER that zero-based video frame. Release both
 * streams together gapMs real milliseconds from its nominal due time.
 * 1..32 ordered, non-overlapping gaps of 50..250 ms, ending by 120 s.
 * Optional --fractional stretches the schedule by 1001/1000. The video
 * phase then sweeps across a 60 Hz screen in about 16.7 seconds.
 * M <zero-based video frame> <CLOCK_BOOTTIME ns after last UDP send> 0
 * complete <exit code> <audio packets> <video packets> <audio RTCP> <video RTCP>
 */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <inttypes.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <signal.h>
#include <stdbool.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/system_properties.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>

enum { AUDIO, VIDEO, CHANNELS };
enum { RING = 64, MAX_PARTS = 128, MAX_FRAME = 192 * 1024, AUDIO_BYTES = 26,
       MAX_PACKET = 1500, MAX_FEEDBACK = 4096, MAX_SECONDS = 120 };
enum { SETUP = 2, HANDSHAKE, TRANSPORT, FRAMING, SEND, SEQUENCE, TIMEOUT, OUTPUT };
#define SECOND INT64_C(1000000000)

struct frame {
    uint8_t data[MAX_FRAME];
    uint16_t lengths[MAX_PARTS];
    unsigned expected, count;
    size_t bytes;
};

static struct frame video[RING];
static uint8_t audio[RING][AUDIO_BYTES];
static int64_t origin, marks[MAX_SECONDS * 60];
static int64_t media_second = SECOND;
static unsigned received[CHANNELS], next[CHANNELS], sent[CHANNELS], feedback[CHANNELS];
static uint16_t sequence[CHANNELS];
static struct pollfd sockets[3] = {{-1, POLLIN, 0}, {-1, POLLIN, 0}, {-1, POLLIN, 0}};
static struct sockaddr_in dest[CHANNELS];

static int64_t boot_ns(void) {
    struct timespec ts;
    if (clock_gettime(CLOCK_BOOTTIME, &ts) != 0) return -1;
    return ts.tv_sec * SECOND + ts.tv_nsec;
}

enum { MAX_GAPS = 32 };
static struct { int64_t start, release; } gaps[MAX_GAPS];
static unsigned gap_count;

static bool decimal(const char **cursor, unsigned limit, unsigned *value) {
    const char *p = *cursor;
    if (*p < '0' || *p > '9') return false;
    unsigned n = 0;
    do {
        unsigned digit = (unsigned)(*p++ - '0');
        if (n > limit / 10 || (n == limit / 10 && digit > limit % 10)) return false;
        n = n * 10 + digit;
    } while (*p >= '0' && *p <= '9');
    *cursor = p;
    *value = n;
    return true;
}

static bool schedule(int argc, char **argv) {
    if (argc < 2 || argv[1][0] < '0' || argv[1][0] > '6' || argv[1][1]) return false;
    bool fractional = argc > 2 && !strcmp(argv[2], "--fractional");
    int arg = fractional ? 3 : 2;
    media_second = fractional ? SECOND + 1000000 : SECOND;
    if (argv[1][0] != '6') return argc == arg;
    if (argc != arg + 1) return false;
    const char *p = argv[arg];
    gap_count = 0;
    for (;;) {
        unsigned frame, ms;
        if (gap_count >= MAX_GAPS || !decimal(&p, MAX_SECONDS * 60 - 1, &frame) ||
            *p++ != ':' || !decimal(&p, 250, &ms) || ms < 50) return false;
        int64_t start = frame * media_second / 60;
        int64_t release = start + ms * INT64_C(1000000);
        if ((gap_count && start < gaps[gap_count-1].release) ||
            release > MAX_SECONDS * SECOND) return false;
        gaps[gap_count].start = start;
        gaps[gap_count++].release = release;
        if (!*p) return true;
        if (*p++ != ',') return false;
    }
}

static int64_t due(unsigned mode, unsigned ch, unsigned i) {
    int64_t nominal = i * media_second / (ch == VIDEO ? 60 : 100);
    int64_t t = origin + nominal;
    if (mode == 6) {
        for (unsigned j = 0; j < gap_count && nominal > gaps[j].start; ++j)
            if (nominal < gaps[j].release) return origin + gaps[j].release;
        return t;
    }
    // On a shared downstream pause both already-sent streams arrive together.
    // Apply the same gate to both clocks, including fractional schedules.
    // Mode 4 matches mode 3's video cadence. Mode 5 cycles through 80, 100
    // and 120 ms holds every two seconds for a denser recovery stress test.
    if (mode == 4 || mode == 5) {
        int64_t first = (mode == 4 ? 4 : 3) * media_second;
        int64_t step = (mode == 4 ? 5 : 2) * media_second;
        int64_t delta = t - origin - first;
        if (delta >= 0) {
            int64_t width = mode == 4 ? 100 : 80 + 20 * ((delta / step) % 3);
            int64_t release = t - delta % step + width * media_second / 1000;
            if (t < release) return release;
        }
        return t;
    }
    if (ch == AUDIO) return t;
    if (mode == 1 && i % 3 == 1) t += 13500000;
    if (mode == 2) t += (2 - i % 3) * media_second / 60;
    if (mode == 3 && i >= 240) {
        unsigned phase = (i - 240) % 300;
        if (phase < 6) t += (6 - phase) * media_second / 60;
    }
    return t;
}

static unsigned be16(const uint8_t *p) {
    return (unsigned)p[0] << 8 | p[1];
}

static uint32_t be32(const uint8_t *p) {
    return be16(p) << 16 | be16(p + 2);
}

/* This TCP fixture sends one ordered stream per channel. Refuse a second
 * stripe, a restart, a missing packet or a marker before the declared end. */
static bool enqueue(unsigned ch, const uint8_t *p, size_t n) {
    if (n < 12 || n > MAX_PACKET || ch >= CHANNELS || be16(p + 2) != sequence[ch]) return false;
    const unsigned i = received[ch];
    if (i >= next[ch] + RING || i >= MAX_SECONDS * (ch == VIDEO ? 60u : 100u)) return false;
    if (ch == AUDIO) {
        if (n != AUDIO_BYTES || p[0] != 0x80 || p[1] != 96 ||
            be32(p + 4) != i * 480 || be32(p + 8) != 0x290109) return false;
        memcpy(audio[i % RING], p, n);
        received[ch]++;
    } else {
        if (n <= 30 || p[0] != 0x90 || (p[1] & 127) != 123 || be32(p + 4) != i * 1500 ||
            be32(p + 8) != 0x290101 || be32(p + 12) != 0x93110001 || be16(p + 18) != i) return false;
        struct frame *f = &video[i % RING];
        unsigned parts = be16(p + 16);
        bool last = (p[1] & 128) != 0;
        if (parts > MAX_PARTS || f->count >= parts || (f->count && f->expected != parts) ||
            n > MAX_FRAME - f->bytes || last != (f->count + 1 == parts)) return false;
        f->expected = parts;
        f->lengths[f->count++] = (uint16_t)n;
        memcpy(f->data + f->bytes, p, n);
        f->bytes += n;
        if (last) received[ch]++;
    }
    sequence[ch]++;
    return true;
}

static bool write_all(const uint8_t *p, size_t n) {
    while (n) {
        ssize_t k = send(sockets[0].fd, p, n, MSG_NOSIGNAL);
        if (k < 0 && errno == EINTR) continue;
        if (k <= 0) return false;
        p += k;
        n -= (size_t)k;
    }
    return true;
}

static int open_bridge(void) {
    struct sockaddr_in local = {.sin_family = AF_INET, .sin_port = htons(15911),
                                .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    const int tcp = sockets[0].fd = socket(AF_INET, SOCK_STREAM, 0);
    const struct timeval timeout = {.tv_sec = 5};
    const int on = 1;
    if (tcp < 0 || setsockopt(tcp, SOL_SOCKET, SO_SNDTIMEO, &timeout, sizeof(timeout)) ||
        setsockopt(tcp, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof(timeout)) ||
        setsockopt(tcp, IPPROTO_TCP, TCP_NODELAY, &on, sizeof(on)) ||
        connect(tcp, (struct sockaddr *)&local, sizeof(local))) return SETUP;
    uint8_t hello[10] = "HUHP/1";
    for (unsigned ch = 0; ch < CHANNELS; ch++) {
        int fd = sockets[1 + ch].fd = socket(AF_INET, SOCK_DGRAM, 0);
        struct sockaddr_in src = local;
        socklen_t len = sizeof(src);
        src.sin_port = 0;
        if (fd < 0 || bind(fd, (struct sockaddr *)&src, len) ||
            getsockname(fd, (struct sockaddr *)&src, &len)) return SETUP;
        memcpy(hello + 6 + ch * 2, &src.sin_port, 2);
        dest[ch] = local;
        dest[ch].sin_port = htons((uint16_t)(5900 + ch));
    }
    uint8_t ack[6];
    if (!write_all(hello, sizeof(hello)) || recv(tcp, ack, sizeof(ack), MSG_WAITALL) != 6 ||
        memcmp(ack, "READY\n", 6)) return HANDSHAKE;
    return 0;
}

static int send_group(unsigned ch) {
    const unsigned slot = next[ch] % RING;
    struct frame *f = &video[slot];
    size_t off = 0;
    for (unsigned k = 0; k < (ch == VIDEO ? f->count : 1u); k++) {
        const uint8_t *p = ch == VIDEO ? f->data + off : audio[slot];
        size_t n = ch == VIDEO ? f->lengths[k] : AUDIO_BYTES;
        if (sendto(sockets[1 + ch].fd, p, n, MSG_DONTWAIT,
                   (struct sockaddr *)&dest[ch], sizeof(dest[ch])) != (ssize_t)n) return SEND;
        sent[ch]++;
        off += n;
    }
    if (ch == VIDEO) {
        int64_t stamp = boot_ns();
        if (stamp < 0) return TIMEOUT;
        marks[next[ch]] = stamp;
        f->bytes = f->count = 0;
    }
    next[ch]++;
    return 0;
}

static int forward_feedback(unsigned ch) {
    struct sockaddr_in src;
    socklen_t len = sizeof(src);
    uint8_t buf[3 + MAX_FEEDBACK];
    ssize_t n = recvfrom(sockets[1 + ch].fd, buf + 3, MAX_FEEDBACK, MSG_DONTWAIT | MSG_TRUNC,
                         (struct sockaddr *)&src, &len);
    if (n < 0) return errno == EAGAIN || errno == EINTR ? 0 : TRANSPORT;
    if (!n || src.sin_addr.s_addr != htonl(INADDR_LOOPBACK) || src.sin_port != dest[ch].sin_port) return 0;
    if (n > MAX_FEEDBACK) return FRAMING;
    buf[0] = (uint8_t)ch;
    buf[1] = (uint8_t)(n >> 8);
    buf[2] = (uint8_t)n;
    if (!write_all(buf, 3 + (size_t)n)) return SEND;
    feedback[ch]++;
    return 0;
}

static int run(unsigned mode) {
    static uint8_t wire[131072];
    size_t used = 0;
    int64_t start = boot_ns();
    if (start < 0) return TIMEOUT;
    if (puts("ready") < 0 || fflush(stdout)) return OUTPUT;
    for (;;) {
        int64_t now = boot_ns();
        if (now < 0 || now - start >= (MAX_SECONDS + 5) * SECOND) return TIMEOUT;
        int64_t wait = 800000000;
        for (unsigned ch = 0; ch < CHANNELS; ch++) {
            while (next[ch] < received[ch]) {
                now = boot_ns();
                if (now < 0) return TIMEOUT;
                int64_t left = due(mode, ch, next[ch]) - now;
                if (left > 0) {
                    if (left < wait) wait = left;
                    break;
                }
                int rc = send_group(ch);
                if (rc) return rc;
            }
        }
        const struct timespec delay = {.tv_nsec = (long)wait};
        if (ppoll(sockets, 3, &delay, NULL) < 0) {
            if (errno == EINTR) continue;
            return TRANSPORT;
        }
        if (sockets[0].revents) {
            ssize_t n = read(sockets[0].fd, wire + used, sizeof(wire) - used);
            if (n < 0 && errno == EINTR) continue;
            if (n < 0) return TRANSPORT;
            // The viewer has disconnected. Never replay the prefill into a
            // later session, or give an unsent frame a measurement timestamp.
            if (!n) {
                bool partial = received[VIDEO] - next[VIDEO] < RING && video[received[VIDEO] % RING].count;
                return used || partial || !next[VIDEO] ? FRAMING : 0;
            }
            used += (size_t)n;
            size_t off = 0;
            while (used - off >= 3) {
                const uint8_t *p = wire + off;
                size_t size = be16(p + 1);
                if (p[0] >= CHANNELS || size < 12 || size > MAX_PACKET) return FRAMING;
                if (used - off < size + 3) break;
                if (!origin) {
                    now = boot_ns();
                    if (now < 0) return TIMEOUT;
                    origin = now + 150000000;
                }
                if (!enqueue(p[0], p + 3, size)) return SEQUENCE;
                off += size + 3;
            }
            used -= off;
            if (used && off) memmove(wire, wire + off, used);
        }
        for (unsigned ch = 0; ch < CHANNELS; ch++) {
            short events = sockets[ch + 1].revents;
            if (events & (POLLERR | POLLHUP | POLLNVAL)) return TRANSPORT;
            if (events & POLLIN) {
                int rc = forward_feedback(ch);
                if (rc) return rc;
            }
        }
    }
}

int main(int argc, char **argv) {
    char emulator[PROP_VALUE_MAX];
    if (!schedule(argc, argv) ||
        __system_property_get("ro.kernel.qemu", emulator) != 1 || emulator[0] != '1') return SETUP;
    signal(SIGPIPE, SIG_IGN);
    int rc = open_bridge();
    if (!rc) rc = run((unsigned)(argv[1][0] - '0'));
    for (unsigned i = 0; i < 3; i++) if (sockets[i].fd >= 0) close(sockets[i].fd);
    for (unsigned i = 0; i < next[VIDEO]; i++)
        if (printf("M %u %" PRId64 " 0\n", i, marks[i]) < 0) return OUTPUT;
    if (printf("complete %d %u %u %u %u\n", rc, sent[AUDIO], sent[VIDEO],
               feedback[AUDIO], feedback[VIDEO]) < 0 || fflush(stdout)) return OUTPUT;
    return rc;
}
