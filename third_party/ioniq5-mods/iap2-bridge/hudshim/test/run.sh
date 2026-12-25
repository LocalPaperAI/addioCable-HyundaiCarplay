#!/bin/bash
# desk test of libhudshim.so's write() interposer and frame filter (host build): a pty stands in for
# the micom UART, test/fake_mm.c (named micommanager_userspace) for micommanager.
set -eu
D=$(cd "$(dirname "$0")/.." && pwd)
W=${1:-$(mktemp -d)}; mkdir -p "$W"; rm -f "$W"/*
gcc -shared -fPIC -O2 -Wall -Wextra -fvisibility=hidden -Wl,-soname,libhudshim_host.so \
  -DSHIM_TTY="\"$W/tty\"" -DSHIM_FLAG="\"$W/flag\"" -DSHIM_LOG="\"$W/shim.log\"" \
  -o "$W/libhudshim_host.so" "$D/hudshim.c" -ldl
gcc -O2 -Wall -o "$W/micommanager_userspace" "$D/test/fake_mm.c" -L"$W" -Wl,--no-as-needed -lhudshim_host -Wl,-rpath,"$W"
readelf -dW "$W/micommanager_userspace" | grep NEEDED | head -1 | grep -q libhudshim_host || { echo "FAIL shim not first"; exit 1; }
python3 -I - "$W" <<'PY'
import os, sys, subprocess, tty, time, select
w = sys.argv[1]
m, s = os.openpty(); tty.setraw(s)
os.symlink(os.ttyname(s), w + "/tty")
p = subprocess.Popen([w + "/micommanager_userspace", w + "/tty", w + "/flag"])
got = b""
while True:
    r, _, _ = select.select([m], [], [], 1.0)
    if r:
        got += os.read(m, 4096)
    elif p.poll() is not None:
        break
def fr(op, id, d):
    b = bytes([0xAA, 4, op, 0x0B if op == 0 else 2 + 1 + len(d) + 1, id >> 8, id & 255, 8 if op == 0 else len(d)]) + d + (b"\0" if op == 3 else b"")
    x = 0
    for c in b: x ^= c
    return b + bytes([x])
nav1 = fr(0, 0x4CC, bytes([8, 0, 0, 0x1e, 0, 0, 0, 0])); oth = fr(0, 0x4D8, bytes.fromhex("ff13ffff7fffffff"))
nav2 = fr(0, 0x4E8, bytes.fromhex("ffffff1effff6000")); txt = fr(3, 0x6E7, b"\xF0\0\0")
free = nav1 + oth + nav2 + oth + txt + b"hello"
own = oth + oth + b"hello"
ok = got == free + own
print("PASS" if ok else "FAIL", "without the flag everything goes through, with it the nav frames are left out")
if not ok:
    print("expected", (free + own).hex()); print("got     ", got.hex())
log = open(w + "/shim.log").read()
print(log)
for want in ("loaded into micommanager_userspace", "CarPlay guides", "not whole micom frames"):
    print("PASS" if want in log else "FAIL", "log:", want)
if not (ok and all(x in log for x in ("loaded into micommanager_userspace", "CarPlay guides"))):
    sys.exit(1)
PY

# Issue #66: HV battery preconditioning cancel filter (0x04ED / 0x00C7)
mkdir -p "$W/pc"
cat > "$W/pc/precond_mm.c" <<'EOF'
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <termios.h>
#include <unistd.h>
#include <utime.h>
#include <time.h>

static void frame(uint8_t *f, size_t *n, uint16_t id, const uint8_t d[8]) {
    size_t k = 0;
    f[k++] = 0xAA; f[k++] = 0x04; f[k++] = 0x00; f[k++] = 0x0B;
    f[k++] = id >> 8; f[k++] = id & 0xFF; f[k++] = 8;
    memcpy(f + k, d, 8); k += 8;
    uint8_t x = 0;
    for (size_t i = 0; i < k; i++) x ^= f[i];
    f[k++] = x;
    *n = k;
}

static void burst(int fd) {
    uint8_t f_ed[32], f_c7[32], f_eb[32], f_645[32], f_cc[32], mix[64];
    size_t ned, nc7, neb, n645, ncc;
    const uint8_t d1[8] = {0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08};
    const uint8_t d2[8] = {0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80};
    const uint8_t d3[8] = {0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff, 0x00, 0x11};
    const uint8_t d4[8] = {0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99};
    const uint8_t d5[8] = {0x08, 0x00, 0x00, 0x1e, 0x00, 0x00, 0x00, 0x00};
    frame(f_ed, &ned, 0x04ED, d1);
    frame(f_c7, &nc7, 0x00C7, d2);
    frame(f_eb, &neb, 0x04EB, d3);
    frame(f_645, &n645, 0x0645, d4);
    frame(f_cc, &ncc, 0x04CC, d5);
    /* Write 0x04ED + 0x04EB in one write, then 0x00C7, 0x0645, 0x04CC individually */
    memcpy(mix, f_ed, ned);
    memcpy(mix + ned, f_eb, neb);
    (void)!write(fd, mix, ned + neb);
    (void)!write(fd, f_c7, nc7);
    (void)!write(fd, f_645, n645);
    (void)!write(fd, f_cc, ncc);
}

int main(int argc, char **argv) {
    const char *tty = argv[1], *hud_flag = argv[2], *pc_flag = argv[3];
    int fd = open(tty, O_WRONLY | O_NOCTTY);
    if (fd < 0) { perror("open tty"); return 1; }
    struct termios tio;
    tcgetattr(fd, &tio); cfmakeraw(&tio); tcsetattr(fd, TCSANOW, &tio);
    /* Phase 1: om_precond_own fresh, om_hud_own absent -> drop 0x04ED & 0x00C7, pass 0x04EB/0x0645/0x04CC */
    unlink(hud_flag);
    FILE *f = fopen(pc_flag, "w"); fputs("1", f); fclose(f);
    burst(fd);
    /* Wait > 100 ms so precond_owned() 100 ms cache expires */
    usleep(150000);
    /* Phase 2: om_precond_own absent, om_hud_own fresh -> pass 0x04ED/0x00C7/0x04EB/0x0645, drop 0x04CC */
    unlink(pc_flag);
    f = fopen(hud_flag, "w"); fputs("1", f); fclose(f);
    burst(fd);
    usleep(150000);
    /* Phase 3: om_precond_own stale (> 10 s), om_hud_own fresh -> pass 0x04ED/0x00C7/0x04EB/0x0645, drop 0x04CC */
    f = fopen(pc_flag, "w"); fputs("1", f); fclose(f);
    struct utimbuf ut;
    ut.actime = ut.modtime = time(NULL) - 20;
    utime(pc_flag, &ut);
    burst(fd);
    (void)argc;
    return 0;
}
EOF
gcc -O2 -Wall -o "$W/pc/micommanager_userspace" "$W/pc/precond_mm.c" -L"$W" -Wl,--no-as-needed -lhudshim_host -Wl,-rpath,"$W"
: > "$W/shim.log"
python3 -I - "$W" <<'PY'
import os, sys, subprocess, tty, select
w = sys.argv[1]
m, s = os.openpty(); tty.setraw(s)
os.unlink(w + "/tty")
os.symlink(os.ttyname(s), w + "/tty")
env = os.environ.copy()
env["OM_HUDSHIM_TEST"] = "1"
env["OM_PRECOND_FLAG"] = w + "/precond_flag"
p = subprocess.Popen([w + "/pc/micommanager_userspace", w + "/tty", w + "/flag", w + "/precond_flag"], env=env)
got = b""
while True:
    r, _, _ = select.select([m], [], [], 1.0)
    if r:
        got += os.read(m, 4096)
    elif p.poll() is not None:
        break
def fr(id, d):
    b = bytes([0xAA, 4, 0, 0x0B, id >> 8, id & 255, 8]) + d
    x = 0
    for c in b: x ^= c
    return b + bytes([x])
f_ed  = fr(0x04ED, bytes([0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08]))
f_c7  = fr(0x00C7, bytes([0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80]))
f_eb  = fr(0x04EB, bytes([0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff, 0x00, 0x11]))
f_645 = fr(0x0645, bytes([0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99]))
f_cc  = fr(0x04CC, bytes([0x08, 0x00, 0x00, 0x1e, 0x00, 0x00, 0x00, 0x00]))
# Phase 1: precond fresh, hud absent -> 0x04ED & 0x00C7 dropped; 0x04EB, 0x0645, 0x04CC pass
p1 = f_eb + f_645 + f_cc
# Phase 2: precond absent, hud fresh -> 0x04ED, 0x04EB, 0x00C7, 0x0645 pass; 0x04CC dropped
p2 = f_ed + f_eb + f_c7 + f_645
# Phase 3: precond stale (>10s), hud fresh -> 0x04ED, 0x04EB, 0x00C7, 0x0645 pass; 0x04CC dropped
p3 = f_ed + f_eb + f_c7 + f_645
exp = p1 + p2 + p3
ok = (got == exp)
print("PASS" if ok else "FAIL", "precond filter: fresh drops 0x04ED/0x00C7, absent/stale passes them even when hud_own is fresh")
if not ok:
    print("expected", exp.hex())
    print("got     ", got.hex())
log = open(w + "/shim.log").read()
has_ed_log = "precond: dropped AppNavi cancel frame 16 bytes: aa 04 00 0b 04 ed" in log
has_c7_log = "precond: dropped AppNavi cancel frame 16 bytes: aa 04 00 0b 00 c7" in log
print("PASS" if has_ed_log else "FAIL", "log: 0x04ED drop hex logged")
print("PASS" if has_c7_log else "FAIL", "log: 0x00C7 drop hex logged")
if not (ok and has_ed_log and has_c7_log):
    print(log)
    sys.exit(1)
PY
