#!/bin/sh
# tests/glitch-log.sh - (1) the shim logs every rise of libAirPlay's glitch count at the read where it
# happens, with the margin, the age of the newest packet and the read gap; (2) flight_watch.sh copies
# those lines to its flash log once each; (3) the /info dump is made before the 68 kB vehicle
# description is added, so the phone does not wait for the log.
# Runs the shipped code of vendor/cpaac.c and scripts/flight_watch.sh with stand-ins around it.
# Usage: tests/glitch-log.sh [cpaac.c]
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
SRC=${1:-$ROOT/vendor/cpaac.c}
CC=${CC:-cc}
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
fail() { echo "FAIL: $*"; exit 1; }

awk '/^#ifndef CPAAC_RA_OFFSET/ { on = 1 } on { print } on && /^EXPORT int32_t AirPlayReceiverSessionReadAudio/ { last = 1 } last && /^}/ { exit }' "$SRC" > "$TMP/play.inc"
awk '/^EXPORT void \*AirPlayCopyServerInfo\(/ { on = 1 } on { print } on && /^}/ { exit }' "$SRC" > "$TMP/info.inc"
grep -q 'AirPlayReceiverSessionReadAudio' "$TMP/play.inc" && [ -s "$TMP/info.inc" ] || fail "could not take the code out of $SRC"

cat > "$TMP/play.c" <<'EOF2'
#define _GNU_SOURCE
#include <dlfcn.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/syscall.h>
#include <unistd.h>
#define EXPORT
#define ERR_PARAM (-1)
#define FRAMES_PER_PACKET 1024
#define FRAMES_DEFAULT 1
#define MARGIN_CONF "none"
#define CPAAC_RA_OFFSET off_ra /* the stand-in below counts as the known libAirPlay */
static double clock_ms = 1000;
static double mono_ms(void) { return clock_ms; }
static void L(const char *f, ...) { va_list a; va_start(a, f); vprintf(f, a); va_end(a); putchar('\n'); }
static int g_playout_reset;
static struct { pthread_mutex_t mu; long min, max, last; uint32_t n, mod48; } AL = {PTHREAD_MUTEX_INITIALIZER, 0, 0, 0, 0, 0},
	AV = {PTHREAD_MUTEX_INITIALIZER, 0, 0, 0, 0, 0};
static struct { pthread_mutex_t mu; long returned; uint32_t n; double last_ema; } DLY = {PTHREAD_MUTEX_INITIALIZER, 0, 0, 0};
static int conf_get(const char *f, const char *k, long *v) { (void)f, (void)k, (void)v; return 0; }
static void hot_cfg_get(int *off, void *a, void *b, long *fm, long *sm, void *c) { (void)off, (void)a, (void)b, (void)fm, (void)sm, (void)c; }
static int32_t real_read(void *s, uint32_t t, uint32_t st, uint64_t h, void *b, size_t n) { (void)s, (void)t, (void)st, (void)h, (void)b, (void)n; return 0; }
static void *next(const char *n) { (void)n; return (void *)real_read; }
#include "play.inc"

static _Alignas(16) char sess[0x2000];
static void put(int off, uint32_t v) { memcpy(sess + off, &v, 4); }
static uint32_t st;
static void rd(double gap) { clock_ms += gap; AirPlayReceiverSessionReadAudio(sess, 102, st, 0, NULL, 480 * 4); st += 480; }
int main(void)
{
	decode_time(0.4);
	put(0x61c, 48000), put(0x624, 4), put(0x1a10, 48000), put(0x1a68, 3);	/* 3 glitches before the first read */
	put(0x1a24, 0);
	for (int i = 0; i < 50; i++) put(0x1a24, st), rd(10);
	puts("-- radio");					/* 1.5 s without a packet (past 1.0 s stock + 300 ms default margin), then two glitches at once */
	for (int i = 0; i < 149; i++) rd(10);
	put(0x1a68, 5), rd(10);
	puts("-- thread");					/* packets keep coming, one read is 80 ms late */
	for (int i = 0; i < 20; i++) put(0x1a24, st), rd(10);
	put(0x1a24, st), put(0x1a68, 6), rd(80);
	puts("-- restart");					/* libAirPlay starts its count again: not a glitch */
	put(0x1a68, 0), rd(10);
	puts("-- flood");
	for (uint32_t i = 1; i <= 150; i++) put(0x1a24, st), put(0x1a68, i), rd(10);
	/* other sessions end while this one plays on; then the same without and with a latency told by the phone */
	uint32_t want = 48000 + 14400, v;
	for (int told = 0; told < 2; told++) {
		if (told) put(0x18f4, 38400), put(0x1a10, 38400), want = 38400 + 14400, g_playout_reset = 1, rd(10);
		for (int k = 0; k < 3; k++) {
			g_playout_reset = 1, rd(10), rd(10);
			memcpy(&v, sess + 0x1a10, 4);
			printf("%s: latency %u after the end of another session\n", v == want ? "margin kept" : "MARGIN WRONG", v);
		}
	}
	/* the read of another stream (a prompt) leaves the reset to the music's */
	g_playout_reset = 1, AirPlayReceiverSessionReadAudio(sess, 100, st, 0, NULL, 480 * 4);
	puts(g_playout_reset ? "reset left alone" : "RESET TAKEN");
	/* set up again: libAirPlay put the latency back */
	put(0x1a10, 38400), g_playout_reset = 1, rd(10);
	memcpy(&v, sess + 0x1a10, 4);
	printf("%s: latency %u after the stream was set up again\n", v == want ? "margin kept" : "MARGIN WRONG", v);
	return 0;
}
EOF2
"$CC" -std=gnu11 -Wall -Wno-deprecated-declarations -Wno-unused-function -I "$TMP" -o "$TMP/play" "$TMP/play.c" -ldl -lpthread 2>"$TMP/cc.err" || { cat "$TMP/cc.err"; fail "compile"; }
"$TMP/play" > "$TMP/play.out"
part() { awk -v a="-- $1" '$0 == a { on = 1; next } /^-- / { on = 0 } on && /^audio glitch: /' "$TMP/play.out"; }
awk '/^-- /{ exit } /^audio glitch: /{ f = 1 } END { exit f }' "$TMP/play.out" || fail "glitches from before the stream were reported"
grep -q '^playout (102): margin override +300 ms ' "$TMP/play.out" || { cat "$TMP/play.out"; fail "default +300 ms margin not applied"; }
grep -q '^reset left alone$' "$TMP/play.out" || fail "a prompt's read takes the music stream's reset"
[ "$(grep -c '^margin kept: ' "$TMP/play.out")" = 7 ] || { grep -i margin "$TMP/play.out"; fail "margin added twice, or not at all"; }
part radio | grep -q '^audio glitch: count 3 -> 5, margin -[0-9]* ms, newest packet 1500 ms ago, read gap 10.0 ms ' || { cat "$TMP/play.out"; fail "radio gap line"; }
part thread | grep -q '^audio glitch: count 5 -> 6, margin [0-9]* ms, newest packet 80 ms ago, read gap 80.0 ms ' || { cat "$TMP/play.out"; fail "late read line"; }
[ -z "$(part restart)" ] || fail "a restarted count was reported as a glitch"
[ "$(grep -c '^audio glitch: ' "$TMP/play.out")" = 100 ] && part flood | tail -n 1 | grep -q 'further ones not logged' || fail "limit per stream"

cat > "$TMP/info.c" <<'EOF2'
#include <stdio.h>
#include <stddef.h>
#include <stdint.h>
#define EXPORT
#define INFO_DUMPS 10
#define VS_INFO "cpaac.vspi"
#define L(...) ((void)0)
struct cfl { const void *const *yes, *const *no; };
typedef void *(*CopyInfoFn)(void *, void *, void *, void *, void *, void *);
static int info_obj, vs_flag, apps_flag, classic_vs_flag;
static void *real_info(void *a, void *b, void *c, void *d, void *e, void *f) { (void)a, (void)b, (void)c, (void)d, (void)e, (void)f; return &info_obj; }
static void *next(const char *n) { (void)n; return (void *)real_info; }
static int disabled(void) { return 0; }
static int cfl_load(struct cfl *c) { (void)c; return 0; }
static const void *cfl_get(const struct cfl *c, const void *d, const char *k) { (void)c, (void)d, (void)k; return NULL; }
static void cfl_set(const struct cfl *c, void *d, const char *k, const void *v) { (void)c, (void)d, (void)k, (void)v; }
static void sync_rhd_flag(int r) { (void)r; }
static int g_last_served_info_rhd = -1;
static int resolve_effective_rhd(int r) { return r; }
static int g_cp_raw_night, g_cp_raw_night_seen, g_cp_applied_night = -1;
static int cpaac_resolve_night_mode(int v) { return v; }
static int vs_effective(void) { return vs_flag || apps_flag || classic_vs_flag; }
static int ultra_effective(void) { return vs_flag; }
static int apps_effective(void) { return apps_flag; }
static void fix_ids(void *i) { (void)i; }
static int dock_edge(void) { return -1; }
static void dock_info(void *i, int e, int v) { (void)i, (void)v; if (apps_flag || classic_vs_flag) printf("dock(%d) ", e); }
static void ultra_info(void *i) { (void)i; printf("ultra "); }
static void vs_info(void *i, int u, int r) { (void)i, (void)u, (void)r; printf("description "); }
static void vs_panels(void *i, int u) { (void)i, (void)u; printf("panels "); }
static void dump_plist(const char *w, int n, const void *p) { (void)w, (void)n, (void)p; printf("dump "); }
static int wired_info_enter(void *s) { (void)s; return 0; }
static void wired_info_leave(int w) { (void)w; }
#include "info.inc"
int main(void)
{
	AirPlayCopyServerInfo(0, 0, 0, 0, 0, 0), puts("");
	vs_flag = 1;
	AirPlayCopyServerInfo(0, 0, 0, 0, 0, 0), puts("");
	return 0;
}
EOF2
"$CC" -std=gnu11 -w -I "$TMP" -o "$TMP/info" "$TMP/info.c" && "$TMP/info" > "$TMP/info.out"
[ "$(sed -n 1p "$TMP/info.out")" = "dump " ] || fail "/info without vehicle state: $(cat "$TMP/info.out")"
awk '/^int main/ { m = 1 } m && /AirPlayCopyServerInfo/ && !d { d = 1; next } { print }' "$TMP/info.c" > "$TMP/info2.c"
"$CC" -std=gnu11 -w -I "$TMP" -o "$TMP/info2" "$TMP/info2.c"
[ "$("$TMP/info2")" = "ultra panels dump description " ] || fail "/info with vehicle state: $("$TMP/info2")"
sed 's/vs_flag = 1;/apps_flag = 1;/' "$TMP/info2.c" > "$TMP/info3.c"
"$CC" -std=gnu11 -w -I "$TMP" -o "$TMP/info3" "$TMP/info3.c"
[ "$("$TMP/info3")" = "dock(0) panels dump description " ] || fail "/info in Apps mode: $("$TMP/info3")"
sed 's/vs_flag = 1;/classic_vs_flag = 1;/' "$TMP/info2.c" > "$TMP/info4.c"
"$CC" -std=gnu11 -w -I "$TMP" -o "$TMP/info4" "$TMP/info4.c"
[ "$("$TMP/info4")" = "dock(0) panels dump description " ] || fail "/info in Classic+VS mode: $("$TMP/info4")"

# --- flight_watch.sh (it runs without set -e) ---
set +e
R=$TMP/run; OM=$TMP/om; FLOG=$TMP/flight.log; mkdir -p "$R" "$OM"
awk '/^note_glitches\(\) \{/ { on = 1 } on { print } on && /^}/ { exit }' "$ROOT/scripts/flight_watch.sh" > "$TMP/note.sh"
grep -q note_glitches "$TMP/note.sh" || fail "note_glitches not found"
chsmack() { :; }
trim_flog() { :; }
W=$TMP; CPU_LOG=$TMP/cpu-top.log
cpu_sample() { echo "[up 1] CPU line" >> "$CPU_LOG"; }
note_radio() { radio="radio: phone at -61 dBm"; }
. "$TMP/note.sh"
copied() { grep -c 'audio glitch: ' "$FLOG" 2>/dev/null || true; }
note_glitches; [ ! -e "$FLOG" ] || fail "wrote without a log"
echo "[    1.000] playout (102, 10.0 s): 0 below zero, glitches +1 (1 session)" > "$R/cpaac.log"
note_glitches; [ ! -e "$FLOG" ] || fail "wrote without a glitch line"
echo "[    2.000] audio glitch: count 0 -> 1" >> "$R/cpaac.log"
note_glitches; note_glitches; [ "$(copied)" = 1 ] || fail "one glitch copied $(copied) times"
grep -q '^  \[up 1\] CPU line' "$FLOG" || fail "no CPU line with the glitch"
grep -q '^  radio: phone at -61 dBm' "$FLOG" || fail "no radio line with the glitch"
i=0; while [ $i -lt 30 ]; do echo "[    3.000] audio glitch: count $i" >> "$R/cpaac.log"; i=$((i+1)); done
note_glitches; [ "$(copied)" = 11 ] && grep -q 'last 10 shown' "$FLOG" || fail "limit per look"
echo "[    4.000] audio glitch: count 0 -> 1" > "$R/cpaac.log"
note_glitches; [ "$(copied)" = 12 ] || fail "after cpaac.log was started again"

echo "glitch-log: glitches logged with their cause data and kept, /info dump before the description"
