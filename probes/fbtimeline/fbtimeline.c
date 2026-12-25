// fbtimeline — what the LED screen does over time, and how long a pan takes. Cross-compile with
// the NDK, push to the station and run as root (the daemon had better be in `Stock` for `a`).
//   fbtimeline w <seconds>       every change of /dev/graphics/fb4's memory: the interval since the
//                                previous change in ms, one per line
//   fbtimeline p <count> <ms>    the duration of each FBIOPAN_DISPLAY in ms, <ms> apart
//   fbtimeline b <burst> <count> <ms>
//                                as many back-to-back pans as the holders do in one watch window,
//                                then spaced ones: "B" marks the end of the burst
//   fbtimeline a <seconds> <flood_ms>
//                                a bar sweeping the screen at 50 frames a second; in the second
//                                half, <flood_ms> of back-to-back pans at the start of every
//                                second, from a second thread, like the holders in a watch window
#define _GNU_SOURCE
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>

#define FB 1200
#define FBIOGET_VSCREENINFO 0x4600
#define FBIOPAN_DISPLAY 0x4606

struct fb_var_screeninfo {
    uint32_t xres, yres, xres_virtual, yres_virtual, xoffset, yoffset, bits_per_pixel, grayscale;
    struct { uint32_t offset, length, msb_right; } red, green, blue, transp;
    uint32_t nonstd, activate, height, width, accel_flags, pixclock, left_margin, right_margin,
        upper_margin, lower_margin, hsync_len, vsync_len, sync, vmode, rotate, colorspace;
    uint32_t reserved[4];
};

static uint64_t now_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000000ull + (uint64_t)ts.tv_nsec;
}

static void sleep_ns(uint64_t ns) {
    struct timespec gap = {ns / 1000000000ull, ns % 1000000000ull};
    nanosleep(&gap, NULL);
}

static void ms_out(uint64_t ns) {
    printf("%llu.%03llu\n", (unsigned long long)(ns / 1000000),
           (unsigned long long)(ns % 1000000 / 1000));
}

struct flood {
    int fd;
    const struct fb_var_screeninfo *var;
    uint64_t from, len, until;
};

static void *flood_thread(void *p) {
    struct flood *a = p;
    while (now_ns() < a->until) {
        uint64_t now = now_ns();
        if (now < a->from) {
            sleep_ns(a->from - now);
            continue;
        }
        uint64_t second = a->from + (now - a->from) / 1000000000ull * 1000000000ull;
        if (now < second + a->len)
            ioctl(a->fd, FBIOPAN_DISPLAY, a->var);
        else
            sleep_ns(second + 1000000000ull - now);
    }
    return NULL;
}

int main(int argc, char **argv) {
    struct sched_param sp = {1};
    sched_setscheduler(0, SCHED_FIFO, &sp);
    int fd = open("/dev/graphics/fb4", O_RDWR);
    if (fd < 0) {
        perror("open");
        return 1;
    }
    volatile uint8_t *fb = mmap(NULL, FB, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (fb == MAP_FAILED) {
        perror("mmap");
        return 1;
    }
    struct fb_var_screeninfo var;
    memset(&var, 0, sizeof var);
    if (argc > 3 && argv[1][0] != 'w' && ioctl(fd, FBIOGET_VSCREENINFO, &var) != 0) {
        perror("getvar");
        return 1;
    }
    if (argc > 2 && (argv[1][0] == 'w' || argv[1][0] == 'W')) {
        /* W prints when each change happened (ms since boot) instead of the interval */
        int absolute = argv[1][0] == 'W';
        double secs = atof(argv[2]);
        uint8_t prev[FB], cur[FB];
        memcpy(prev, (const void *)fb, FB);
        uint64_t last = now_ns(), end = last + (uint64_t)(secs * 1e9), n = 0;
        while (now_ns() < end) {
            memcpy(cur, (const void *)fb, FB);
            if (memcmp(cur, prev, FB) != 0) {
                uint64_t t = now_ns();
                memcpy(prev, cur, FB);
                if (n++ > 0 || absolute)
                    ms_out(absolute ? t : t - last);
                last = t;
            }
            sleep_ns(100000); /* polled every 100 µs: cheap, finer than a frame */
        }
        fprintf(stderr, "changes %llu\n", (unsigned long long)n);
        return 0;
    }
    if (argc > 3 && (argv[1][0] == 'p' || argv[1][0] == 'b')) {
        int count = atoi(argv[2]), ms = atoi(argv[3]);
        int burst = argv[1][0] == 'b' ? count : 0;
        if (burst) {
            count = atoi(argv[3]);
            ms = atoi(argv[4]);
        }
        for (int i = 0; i < count + burst; i++) {
            uint64_t a = now_ns();
            int r = ioctl(fd, FBIOPAN_DISPLAY, &var);
            uint64_t b = now_ns();
            if (r)
                printf("E");
            if (burst && i + 1 == burst)
                printf("B "); /* the burst is over */
            ms_out(b - a);
            sleep_ns((uint64_t)(i >= burst ? ms : 0) * 1000000ull);
        }
        return 0;
    }
    if (argc > 2 && argv[1][0] == 'a') {
        double secs = atof(argv[2]);
        uint64_t start = now_ns(), end = start + (uint64_t)(secs * 1e9), next = start;
        struct flood a = {fd, &var, start + (uint64_t)(secs * 5e8),
                          (uint64_t)(argc > 3 ? atoi(argv[3]) : 0) * 1000000ull, end};
        pthread_t thread;
        if (pthread_create(&thread, NULL, flood_thread, &a) != 0) {
            perror("pthread_create");
            return 1;
        }
        uint8_t frame[FB];
        unsigned step = 0;
        while (now_ns() < end) {
            int x = step++ % 23;
            memset(frame, 0, FB);
            for (int y = 4; y < 12; y++)
                for (int dx = 0; dx < 3; dx++)
                    for (int c = 0; c < 3; c++)
                        frame[(y * 25 + x + dx) * 3 + c] = 200;
            memcpy((void *)fb, frame, FB);
            ioctl(fd, FBIOPAN_DISPLAY, &var);
            do {
                next += 20000000;
            } while (next < now_ns() && step++);
            if (next > now_ns())
                sleep_ns(next - now_ns());
        }
        pthread_join(thread, NULL);
        return 0;
    }
    fprintf(stderr, "usage: fbtimeline w <seconds> | p <count> <ms> | b <burst> <count> <ms> | "
                    "a <seconds> <flood_ms>\n");
    return 2;
}
