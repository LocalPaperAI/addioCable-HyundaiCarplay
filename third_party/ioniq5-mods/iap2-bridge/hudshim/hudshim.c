/* libhudshim.so - keeps the built-in navigation's own cluster/HUD frames off the micom UART while
 * CarPlay directions are on the cluster/HUD (iap2bt src/hud.rs).
 *
 * The built-in nav hands its cluster frames to micommanager (D-Bus NavigationTxMessageRequest),
 * which writes them to /dev/ttyS1 in the micom's framing; iap2bt writes CarPlay's frames to the same
 * UART itself. While the nav is idle it still sends "no guidance" (0x4CC 08 ..., 0x4E8 ff ff ff ..)
 * on every heading change, and whatever reached the cluster last is drawn: the CarPlay arrow blinks.
 *
 * micommanager_userspace imports write() and loads libdlt.so.2 before libpthread, so this library,
 * bind-mounted over libdlt.so.2.17.0 just while micommanager restarts, interposes write(). It
 * carries none of libdlt itself: it needs a copy of the genuine file by absolute path (the same
 * trick as libcpaac.so), which provides every dlt_* symbol. In micommanager only, a write to the
 * micom UART is split into frames (AA <cat> <op> <n> <n bytes> <xor>); while iap2bt keeps the flag
 * file fresh (touched every second while it guides), frames for the nav's own CAN ids are left
 * out. Anything that does not parse as whole frames is written untouched. In every other process
 * that loads it during that window it only passes write() on.
 * Log: /rw_data/om/hud-shim.log (the first UART writes in hex, then what was left out). */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/sysmacros.h>
#include <time.h>
#include <unistd.h>

#ifndef SHIM_FLAG
#define SHIM_FLAG "/run/om_hud_own"
#endif
#ifndef SHIM_OFF
#define SHIM_OFF "/run/iap2bt/hudshim.off"
#endif
#ifndef SHIM_LOG
#define SHIM_LOG "/run/iap2bt/hud-shim.log"
#endif
#ifndef SHIM_TZ
#define SHIM_TZ "/run/iap2bt/car_tz"
#endif
#ifndef SHIM_TTY
#define SHIM_TTY "/dev/ttyS1"
#endif
#ifndef PRECOND_FLAG
#define PRECOND_FLAG "/run/om_precond_own"
#endif
#define FRESH_S 3      /* the flag counts while touched within this many seconds */
#define FRESH_PRECOND_S 10 /* precond flag counts while touched within this many seconds */
#define SHOW_WRITES 40 /* UART writes logged in hex after loading */
#define LOG_MAX (256u * 1024u)
#define MAX_BUF 4096

#define EXPORT __attribute__((visibility("default")))

typedef ssize_t (*write_fn)(int, const void *, size_t);
static write_fn real_write;
static int active;
static dev_t tty_rdev;
static int logfd = -1;
static unsigned shown, unparsed, owned_now, precond_owned_now;
static unsigned long dropped, passed, precond_dropped;
static time_t last_summary;
static int last_tz_min = -99999;
static const char *precond_flag_path = PRECOND_FLAG;

/* Capture the head unit's displayed local clock from HU_TIME_01 (CAN 0x012F:
 * AA 04 00 0B 01 2F 08 <b0> <HH> <MM> <SS> <b4> <YY> <DD> <b7> <xor>) so iap2bt can compute local
 * arrival times when a phone reports only remaining travel seconds and no UTC offset. */
static void note_car_clock(const uint8_t *f, size_t len) {
    if (len != 16 || f[1] != 0x04 || f[2] != 0x00 || f[3] != 0x0B ||
        f[4] != 0x01 || f[5] != 0x2F || f[6] != 0x08)
        return;
    uint8_t hh = f[8], mm = f[9], ss = f[10], yy = f[12];
    if (yy < 20 || yy > 99 || hh >= 24 || mm >= 60 || ss >= 60)
        return;
    time_t now = time(NULL);
    if (now < 1577836800) /* system UTC clock not yet set (< 2020-01-01) */
        return;
    int car_sod = (int)hh * 3600 + (int)mm * 60 + (int)ss;
    int utc_sod = (int)(now % 86400);
    if (utc_sod < 0)
        utc_sod += 86400;
    int diff = car_sod - utc_sod;
    if (diff > 50400)
        diff -= 86400;
    else if (diff < -43200)
        diff += 86400;
    int tz_min = ((diff + (diff >= 0 ? 450 : -450)) / 900) * 15;
    if (tz_min < -720 || tz_min > 840)
        return;
    int prev = __atomic_load_n(&last_tz_min, __ATOMIC_RELAXED);
    if (tz_min == prev)
        return;
    if (!__atomic_compare_exchange_n(&last_tz_min, &prev, tz_min, 0, __ATOMIC_ACQ_REL, __ATOMIC_RELAXED))
        return;
    int tfd = open(SHIM_TZ, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0644);
    if (tfd >= 0) {
        char tb[24];
        int tn = snprintf(tb, sizeof tb, "%d\n", tz_min);
        if (tn > 0)
            syscall(SYS_write, tfd, tb, (size_t)tn);
        close(tfd);
    }
}

/* 3gen (IONIQ 5/6, EV6): 0x4CC/0x4E8/0x63E/0x640/0x641/0x642 + TP 0x6E7/0x680/0x681
 * 2D classic (Inster):   0x115/0x123/0x1E7/0x1E8/0x507/0x3CA + TP 0x49B/0x4E1/0x4CF
 * Note: 0x4E8 is NOT in NAV_TP because on 2D it carries radio text TP. */
static const uint16_t NAV_CAN[] = {
    0x4CC, 0x4E8, 0x63E, 0x640, 0x641, 0x642,
    0x115, 0x123, 0x1E7, 0x1E8, 0x507, 0x3CA,
};
static const uint16_t NAV_TP[] = {
    0x6E7, 0x680, 0x681,
    0x49B, 0x4E1, 0x4CF,
};

/* stat/fstat as system calls: the unit's glibc 2.25 exports only __xstat/__fxstat (its stat() is
 * an inline wrapper in libc_nonshared.a); on x86-64 the kernel's struct stat is glibc's */
static int st_path(const char *p, struct stat *st) { return (int)syscall(SYS_stat, p, st); }
static int st_fd(int fd, struct stat *st) { return (int)syscall(SYS_fstat, fd, st); }

static ssize_t raw_write(int fd, const void *b, size_t n) {
    write_fn fn = __atomic_load_n(&real_write, __ATOMIC_ACQUIRE);
    if (!fn) {
        fn = (write_fn)dlsym(RTLD_NEXT, "write");
        if (fn)
            __atomic_store_n(&real_write, fn, __ATOMIC_RELEASE);
    }
    if (fn)
        return fn(fd, b, n);
    return syscall(SYS_write, fd, b, n);
}

static void lg(const char *fmt, ...) {
    if (logfd < 0)
        return;
    off_t sz = lseek(logfd, 0, SEEK_END);
    if (sz >= (off_t)LOG_MAX)
        return;
    char b[600];
    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    struct tm tm;
    localtime_r(&ts.tv_sec, &tm);
    int n = snprintf(b, sizeof b, "[%02d:%02d:%02d] ", tm.tm_hour, tm.tm_min, tm.tm_sec);
    va_list ap;
    va_start(ap, fmt);
    n += vsnprintf(b + n, sizeof b - n - 1, fmt, ap);
    va_end(ap);
    if (n > (int)sizeof b - 2)
        n = sizeof b - 2;
    b[n++] = '\n';
    syscall(SYS_write, logfd, b, n);
}

static void hexlog(const char *what, const uint8_t *b, size_t n) {
    char h[3 * 64 + 8];
    size_t m = n < 64 ? n : 64, k = 0;
    for (size_t i = 0; i < m; i++)
        k += snprintf(h + k, sizeof h - k, "%02x ", b[i]);
    lg("%s %zu bytes: %s%s", what, n, h, n > m ? "..." : "");
}

__attribute__((constructor)) static void init(void) {
    /* Resolve libc write() eagerly in the constructor so raw_write() never triggers lazy dlsym
     * from arbitrary signal/thread contexts (AAW-17). */
    write_fn fn = (write_fn)dlsym(RTLD_NEXT, "write");
    if (fn)
        __atomic_store_n(&real_write, fn, __ATOMIC_RELEASE);

    char exe[256];
    ssize_t n = readlink("/proc/self/exe", exe, sizeof exe - 1);
    if (n <= 0)
        return;
    exe[n] = 0;
    const char *base = strrchr(exe, '/');
    if (!base || strcmp(base + 1, "micommanager_userspace") != 0)
        return;
    if (getenv("OM_HUDSHIM_TEST")) {
        const char *pf = getenv("OM_PRECOND_FLAG");
        if (pf && pf[0])
            precond_flag_path = pf;
    }
    struct stat st;
    logfd = open(SHIM_LOG, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0644);
    if (st_path(SHIM_TTY, &st) != 0 || !S_ISCHR(st.st_mode)) {
        lg("loaded into pid %d but %s is not there - passing everything on", getpid(), SHIM_TTY);
        return;
    }
    tty_rdev = st.st_rdev;
    active = 1;
    lg("loaded into micommanager_userspace pid %d: %s (%u:%u); nav frames are left out while %s is fresh",
       getpid(), SHIM_TTY, major(tty_rdev), minor(tty_rdev), SHIM_FLAG);
}

static int shim_off(void) {
    struct stat st;
    return st_path(SHIM_OFF, &st) == 0;
}

static uint64_t mono_ms_now(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000ull + (uint64_t)(ts.tv_nsec / 1000000l);
}

/* iap2bt guides right now */
static int owned(void) {
    struct stat st;
    if (shim_off())
        return 0;
    if (st_path(SHIM_FLAG, &st) != 0)
        return 0;
    time_t now = time(NULL);
    return now - st.st_mtime <= FRESH_S && st.st_mtime - now <= FRESH_S;
}

/* manual HV battery preconditioning is active (Issue #66): cached 100 ms */
static int precond_owned(void) {
    static uint64_t cache_ms;
    static int cache_val;
    uint64_t now_m = mono_ms_now();
    uint64_t prev_m = __atomic_load_n(&cache_ms, __ATOMIC_ACQUIRE);
    if (prev_m != 0 && now_m >= prev_m && (now_m - prev_m) < 100ull)
        return __atomic_load_n(&cache_val, __ATOMIC_ACQUIRE);
    int res = 0;
    if (!shim_off()) {
        struct stat st;
        if (st_path(precond_flag_path, &st) == 0) {
            time_t now = time(NULL);
            if (now - st.st_mtime <= FRESH_PRECOND_S && st.st_mtime - now <= FRESH_PRECOND_S)
                res = 1;
        }
    }
    __atomic_store_n(&cache_val, res, __ATOMIC_RELEASE);
    __atomic_store_n(&cache_ms, now_m ? now_m : 1ull, __ATOMIC_RELEASE);
    return res;
}

static int listed(uint16_t id, const uint16_t *ids, size_t n) {
    for (size_t i = 0; i < n; i++)
        if (ids[i] == id)
            return 1;
    return 0;
}

/* the nav's own cluster frame (CAN or the micom's ISO-TP text) */
static int nav_frame(const uint8_t *f, size_t len) {
    if (len < 7 || f[1] != 0x04)
        return 0;
    uint16_t id = (uint16_t)(f[4] << 8 | f[5]);
    if (f[2] == 0x00)
        return listed(id, NAV_CAN, sizeof NAV_CAN / sizeof *NAV_CAN);
    if (f[2] == 0x03)
        return listed(id, NAV_TP, sizeof NAV_TP / sizeof *NAV_TP);
    return 0;
}

/* AppNavi's EV battery preconditioning CAN TX frames (0x04ED / 0x00C7) that cancel manual
 * preconditioning when built-in nav is not guiding to a charger (Issue #66). */
static int precond_frame(const uint8_t *f, size_t len) {
    if (len < 7 || f[1] != 0x04 || f[2] != 0x00)
        return 0;
    uint16_t id = (uint16_t)(f[4] << 8 | f[5]);
    return id == 0x04ED || id == 0x00C7;
}

/* whole frames AA <cat> <op> <n> <n bytes> <xor of all before>: their count, 0 if b is not that */
static size_t frames(const uint8_t *b, size_t n, size_t *ends, size_t max) {
    size_t i = 0, k = 0;
    while (i < n) {
        if (k == max || n - i < 5 || b[i] != 0xAA)
            return 0;
        size_t len = (size_t)b[i + 3] + 5;
        if (len > n - i)
            return 0;
        uint8_t x = 0;
        for (size_t j = i; j < i + len - 1; j++)
            x ^= b[j];
        if (x != b[i + len - 1])
            return 0;
        i += len;
        ends[k++] = i;
    }
    return k;
}

static ssize_t write_all(int fd, const uint8_t *b, size_t n) {
    size_t done = 0;
    while (done < n) {
        ssize_t w = raw_write(fd, b + done, n - done);
        if (w < 0 && errno == EINTR)
            continue;
        if (w <= 0)
            return done > 0 ? (ssize_t)done : -1;
        done += (size_t)w;
    }
    return (ssize_t)done;
}

static int hudshim_filter_ex(const uint8_t *b, size_t n, int own_nav, int own_precond,
                             uint8_t *out, size_t *out_n, int *nav_left_out, int *precond_left_out) {
    size_t ends[MAX_BUF / 5];
    size_t k = n <= MAX_BUF ? frames(b, n, ends, sizeof ends / sizeof *ends) : 0;
    if (!k)
        return -1;
    size_t start = 0, o = 0;
    int nav_left = 0, precond_left = 0;
    for (size_t i = 0; i < k; i++) {
        size_t len = ends[i] - start;
        const uint8_t *f = b + start;
        if (own_nav && nav_frame(f, len)) {
            nav_left++;
        } else if (own_precond && precond_frame(f, len)) {
            precond_left++;
        } else {
            memcpy(out + o, f, len);
            o += len;
        }
        start = ends[i];
    }
    *out_n = o;
    if (nav_left_out)
        *nav_left_out = nav_left;
    if (precond_left_out)
        *precond_left_out = precond_left;
    return nav_left + precond_left;
}

/* the filter itself, also used by the desk test: returns the bytes to write in out (*out_n) */
EXPORT int hudshim_filter(const uint8_t *b, size_t n, int own, uint8_t *out, size_t *out_n) {
    return hudshim_filter_ex(b, n, own, 0, out, out_n, NULL, NULL);
}

EXPORT ssize_t write(int fd, const void *buf, size_t n) {
    const uint8_t *b = buf;
    if (!active || n < 5)
        return raw_write(fd, buf, n);
    struct stat st;
    if (st_fd(fd, &st) != 0 || !S_ISCHR(st.st_mode) || st.st_rdev != tty_rdev)
        return raw_write(fd, buf, n);
    if (__atomic_load_n(&shown, __ATOMIC_RELAXED) < SHOW_WRITES &&
        __atomic_fetch_add(&shown, 1u, __ATOMIC_RELAXED) < SHOW_WRITES)
        hexlog("uart write", b, n);
    size_t ends[MAX_BUF / 5];
    size_t k = n <= MAX_BUF ? frames(b, n, ends, sizeof ends / sizeof *ends) : 0;
    if (!k) {
        if (__atomic_load_n(&unparsed, __ATOMIC_RELAXED) < 10 &&
            __atomic_fetch_add(&unparsed, 1u, __ATOMIC_RELAXED) < 10)
            hexlog("not whole micom frames, written as is:", b, n);
        return raw_write(fd, buf, n);
    }
    /* scan frames for car clock, nav CAN/TP IDs, and precond cancel CAN IDs */
    size_t start = 0;
    const uint8_t *first_nav = NULL;
    int has_precond = 0;
    for (size_t i = 0; i < k; start = ends[i++]) {
        size_t len = ends[i] - start;
        note_car_clock(b + start, len);
        if (!first_nav && nav_frame(b + start, len))
            first_nav = b + start;
        if (!has_precond && precond_frame(b + start, len))
            has_precond = 1;
    }
    if (!first_nav && !has_precond)
        return raw_write(fd, buf, n);

    int own = 0;
    if (first_nav) {
        own = owned();
        unsigned prev_own = __atomic_exchange_n(&owned_now, (unsigned)own, __ATOMIC_ACQ_REL);
        if (own != (int)prev_own) {
            lg(own ? "CarPlay guides: the built-in nav's cluster frames are left out"
                   : "CarPlay stopped guiding: the built-in nav's cluster frames go through again");
        }
    }

    int p_own = 0;
    if (has_precond) {
        p_own = precond_owned();
        unsigned prev_pown = __atomic_exchange_n(&precond_owned_now, (unsigned)p_own, __ATOMIC_ACQ_REL);
        if (p_own != (int)prev_pown) {
            lg(p_own ? "precond active: AppNavi 0x04ED/0x00C7 frames are left out"
                     : "precond inactive: AppNavi 0x04ED/0x00C7 frames go through again");
        }
    }

    if (!(first_nav && own) && !(has_precond && p_own)) {
        if (first_nav && !own)
            __atomic_add_fetch(&passed, 1ul, __ATOMIC_RELAXED);
        return raw_write(fd, buf, n);
    }

    if (has_precond && p_own) {
        start = 0;
        for (size_t i = 0; i < k; start = ends[i++]) {
            size_t len = ends[i] - start;
            if (precond_frame(b + start, len)) {
                unsigned long pd = __atomic_fetch_add(&precond_dropped, 1ul, __ATOMIC_RELAXED);
                if (pd < 100)
                    hexlog("precond: dropped AppNavi cancel frame", b + start, len);
            }
        }
    }

    uint8_t out[MAX_BUF];
    size_t out_n = 0;
    int nav_left = 0, precond_left = 0;
    (void)hudshim_filter_ex(b, n, own, p_own, out, &out_n, &nav_left, &precond_left);
    if (nav_left > 0) {
        if (__atomic_fetch_add(&dropped, 1ul, __ATOMIC_RELAXED) < 20)
            lg("left out %d nav frame(s) of 0x%02x%02x (%zu bytes written of %zu)",
               nav_left, first_nav[4], first_nav[5], out_n, n);
        time_t now = time(NULL);
        time_t prev_sum = __atomic_load_n(&last_summary, __ATOMIC_RELAXED);
        if (now - prev_sum >= 60 &&
            __atomic_compare_exchange_n(&last_summary, &prev_sum, now, 0, __ATOMIC_ACQ_REL, __ATOMIC_RELAXED)) {
            unsigned long d_total = __atomic_load_n(&dropped, __ATOMIC_RELAXED);
            unsigned long p_total = __atomic_load_n(&passed, __ATOMIC_RELAXED);
            lg("%lu nav write(s) left out so far, %lu passed while CarPlay was not guiding", d_total, p_total);
        }
    }
    if (out_n) {
        ssize_t w = write_all(fd, out, out_n);
        if (w < 0)
            return -1;
        if ((size_t)w < out_n)
            return w;
    }
    return (ssize_t)n;
}
