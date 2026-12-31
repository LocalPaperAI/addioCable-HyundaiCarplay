#!/bin/sh
# tests/aa-gal.sh - the Android Auto protocol version that is asked for, and the unknown-message guard.
#   vendor/aawireless.c, extracted into a library in front of a small libreceiver-lib.so whose functions call each
#   other as the car's do:
#   - 1.5 becomes 1.6, with "latest" 6.2; aa_gal / aa.gal can pin another version; aa.pdk15 and aa.off leave the car's own
#   - above 1.7 a message without a handler is dropped; handled ones, channel control and 1.x stay as they are
#   - a receiver bound at load time and a lazily bound one, from the very first connection on
#   - a firmware whose receiver does not call the guard gets 1.6, and so does a phone that refused 6.2
#   usb-control/payload.sh: the markers; templates/iap2_bridge.sh.in: set again at boot
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
SRC=${1:-$ROOT/vendor/aawireless.c}
CC=${CC:-cc}
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
fail() { echo "FAIL: $*"; exit 1; }

{ awk '/^static void \*aaw_self_dso_base\(void\)$/ { on = 1 } /^static void \*resolve_lhu_real_sym/ { exit } on { print }' "$SRC"
  awk '/^static int get_vma_prot\(uintptr_t addr\)$/ { on = 1 } on { print } on && /^}/ { exit }' "$SRC"
  awk '/^static int patch_got_entry/ { on = 1 } on { print } on && /^}/ { exit }' "$SRC"
  awk '/^static uintptr_t elf_dyn_ptr/ { on = 1 } on { print } on && /^}/ { exit }' "$SRC"
  awk '/^\/\* ---- Android Auto protocol \(GAL\) version/ { on = 1 } on { print } /^\/\* ---- end of GAL version/ { exit }' "$SRC"
} > "$TMP/gal.inc"
grep -q '^static int aaw_is_self_addr' "$TMP/gal.inc" && grep -q '^static int patch_got_entry' "$TMP/gal.inc" &&
	grep -q '^static uintptr_t elf_dyn_ptr' "$TMP/gal.inc" &&
	grep -q '^/\* ---- end of GAL version' "$TMP/gal.inc" || fail "blocks not found"

cat > "$TMP/shim.c" <<'E2'
#define _GNU_SOURCE
#include <dlfcn.h>
#include <elf.h>
#include <link.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>
#define AAW_GAL_RUN_FILE "./aa.gal"
#define AAW_GAL_OM_FILE  "./om_aa_gal"
enum { AAW_F_OFF = 1u << 0, AAW_F_PDK15 = 1u << 12 };
__attribute__((visibility("default"))) uint32_t t_flags;
__attribute__((visibility("default"))) char t_log[65536];
static int g_aa_ev_exe_ok = 1;
static uint32_t aaw_flags_get(void) { return t_flags; }
static int read_small_file(const char *path, char *buf, size_t cap)
{
	FILE *f = fopen(path, "r");
	if (!f) return -1;
	size_t n = fread(buf, 1, cap - 1, f);
	fclose(f);
	while (n > 0 && (buf[n - 1] == '\n' || buf[n - 1] == '\r')) n--;
	buf[n] = '\0';
	return 0;
}
static void cpaac_log_ext(const char *fmt, ...)
{
	size_t n = strlen(t_log);
	va_list ap;
	va_start(ap, fmt); vsnprintf(t_log + n, sizeof(t_log) - n, fmt, ap); va_end(ap);
	strncat(t_log, "\n", sizeof(t_log) - strlen(t_log) - 1);
}
#include "gal.inc"
E2

cat > "$TMP/recv.c" <<'E2'
/* The car's receiver, as far as this test needs it. Message types below 0x9000 have a handler. */
#include <stddef.h>
#include <stdint.h>
#include <string.h>
uint8_t t_vreq[6]; int t_unexpected, t_handled, t_status = -1;
void _ZN13MessageRouter24queueOutgoingUnencryptedEhPvm(void *r, uint8_t ch, void *buf, size_t len)
{ (void)r; (void)ch; if (len == 6) memcpy(t_vreq, buf, 6); }
int _ZN13MessageRouter21sendUnexpectedMessageEh(void *r, uint8_t ch) { (void)r; (void)ch; t_unexpected++; return 7; }
int _ZN13MessageRouter12routeMessageEhRK10shared_ptrI8IoBufferE(void *r, uint8_t ch, const void *sp)
{
	const void *io = *(void *const *)((const char *)sp + 8);
	const uint8_t *p = *(const uint8_t *const *)io + *(const size_t *)((const char *)io + 0x10);
	if ((p[0] << 8 | p[1]) < 0x9000) { t_handled++; return 0; }
	return _ZN13MessageRouter21sendUnexpectedMessageEh(r, ch);
}
int _ZN10Controller21handleVersionResponseEPvm(void *c, void *d, size_t len)
{ (void)c; (void)len; t_status = ((uint8_t *)d)[4]; return 0; }
void car_connect(void)
{ uint8_t v[6] = { 0, 1, 0, 1, 0, 5 }; _ZN13MessageRouter24queueOutgoingUnencryptedEhPvm(v, 0, v, 6); }
void car_answer(int maj, int min, int status)
{ uint8_t v[6] = { 0, (uint8_t)maj, 0, (uint8_t)min, (uint8_t)(status >> 8), (uint8_t)status };
  _ZN10Controller21handleVersionResponseEPvm(v, v, 6); }
int car_message(int type)
{
	uint8_t raw[8] = { 0xee, 0xee, 0xee, (uint8_t)(type >> 8), (uint8_t)type, 1, 2, 3 };
	struct { uint8_t *data; size_t cap, start, end; } io = { raw, 8, 3, 8 };
	struct { void *count, *obj; } sp = { 0, &io };
	return _ZN13MessageRouter12routeMessageEhRK10shared_ptrI8IoBufferE(raw, 5, &sp);
}
int car_channel_control(void) { return _ZN13MessageRouter21sendUnexpectedMessageEh(0, 5); }
E2

cat > "$TMP/t.c" <<'E2'
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
extern uint32_t t_flags; extern char t_log[];
extern uint8_t t_vreq[6]; extern int t_unexpected, t_handled, t_status;
void car_connect(void); void car_answer(int, int, int); int car_message(int); int car_channel_control(void);
static void put(const char *p, const char *s) { FILE *f = fopen(p, "w"); assert(f); fputs(s, f); fclose(f); }
static int asked(void)
{
	static const uint8_t none[6];
	memcpy(t_vreq, none, 6); car_connect();
	assert(t_vreq[0] == 0 && t_vreq[1] == 1 && t_vreq[2] == 0 && t_vreq[4] == 0);
	return t_vreq[3] << 8 | t_vreq[5];
}
/* an unknown message reaches the phone as "unexpected", as from the car's own code */
static void want_stock_replies(void)
{ int n = t_unexpected; assert(car_message(0x9001) == 7 && t_unexpected == n + 1); }

int main(void)
{
	/* first of all, as in the car: no message has gone through the receiver yet */
	put("aa.gal", "latest\n"); assert(asked() == 0x602 && !strstr(t_log, "not in place"));
	car_answer(6, 2, 0); assert(t_status == 0 && strstr(t_log, "the phone answered 6.2 status=0"));
	int h = t_handled, n = t_unexpected;
	assert(car_message(0x8003) == 0 && t_handled == h + 1);
	for (int i = 0; i < 12; i++) assert(car_message(0x9001) == 0);
	assert(car_message(0x9002) == 0 && t_unexpected == n);
	assert(strstr(t_log, "dropped message ch=5 type=0x9001 len=3 #1 ") && strstr(t_log, "0x9001 len=3 #10 "));
	assert(!strstr(t_log, "0x9001 len=3 #4 ") && strstr(t_log, "0x9002 len=3 #1 "));
	assert(car_channel_control() == 7 && t_unexpected == n + 1);

	/* the settings; at 1.x nothing is dropped */
	unlink("aa.gal"); assert(asked() == 0x106); want_stock_replies();
	put("aa.gal", "1.6\n"); assert(asked() == 0x106); want_stock_replies();
	put("aa.gal", "1.5\n"); assert(asked() == 0x105); want_stock_replies();
	put("aa.gal", "5.1\n"); assert(asked() == 0x501); assert(car_message(0x9001) == 0);
	put("aa.gal", "1.0\n"); assert(asked() == 0x105);
	put("aa.gal", "abc\n"); assert(asked() == 0x106);
	put("aa.gal", "6.2x\n"); assert(asked() == 0x106);
	unlink("aa.gal");
	put("om_aa_gal", "latest\n"); assert(asked() == 0x602);
	t_flags = 1u << 12; assert(asked() == 0x105); want_stock_replies();
	t_flags = 1u << 0;  assert(asked() == 0x105); want_stock_replies();
	t_flags = 0;

	/* refused at 1.6: no change; refused at 6.2: 1.6 from the next connection on */
	put("aa.gal", "1.6"); assert(asked() == 0x106); car_answer(1, 7, 0xffff); unlink("aa.gal");	/* om_aa_gal: latest */
	assert(asked() == 0x602); car_answer(1, 7, 0xffff); assert(t_status == 0xff);
	assert(asked() == 0x106); want_stock_replies();
	return 0;
}
E2

# The guard alone not bound: the request goes through the shim, the receiver's own routeMessage calls do not
cat > "$TMP/half.c" <<'E2'
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
extern char t_log[]; extern uint8_t t_vreq[6]; extern int t_unexpected;
void car_connect(void); int car_message(int);
int main(void)
{
	FILE *f = fopen("aa.gal", "w"); assert(f); fputs("latest", f); fclose(f);
	car_connect();
	assert(t_vreq[3] == 1 && t_vreq[5] == 6 && strstr(t_log, "guard not in place"));
	assert(car_message(0x9001) == 7 && t_unexpected == 1);
	return 0;
}
E2

# not a "( ) || fail": the shell would ignore set -e in there
cat > "$TMP/build.sh" <<'E2'
set -eu
F="-g -Wall -Wextra -Werror ${SAN:-}"
L="-Wl,--no-as-needed -Wl,-rpath,$PWD"
"$CC" $F -Wno-unused-function -shared -fPIC -fvisibility=hidden -o libshim.so shim.c -ldl -lpthread
mkdir plt lazy half
"$CC" $F -O0 -shared -fPIC -Wl,-soname,libreceiver-lib.so -Wl,-z,relro,-z,now -o plt/libreceiver-lib.so recv.c
"$CC" $F -O0 -shared -fPIC -Wl,-soname,libreceiver-lib.so -Wl,-z,lazy -o lazy/libreceiver-lib.so recv.c
# hidden aliases: only the two guard functions are called directly
sed -e 's/return _ZN13MessageRouter21sendUnexpectedMessageEh(r, ch)/return own_unexp(r, ch)/' \
    -e 's/return _ZN13MessageRouter12routeMessageEhRK10shared_ptrI8IoBufferE(raw/return own_route(raw/' \
    -e 's/^int _ZN13MessageRouter12route/static int own_unexp(void *r, uint8_t ch) { (void)r; (void)ch; t_unexpected++; return 7; }\nint _ZN13MessageRouter12route/' \
    -e 's/^int car_message/extern __typeof(_ZN13MessageRouter12routeMessageEhRK10shared_ptrI8IoBufferE) own_route __attribute__((alias("_ZN13MessageRouter12routeMessageEhRK10shared_ptrI8IoBufferE"), visibility("hidden")));\nint car_message/' \
    -e '/^int car_channel_control/d' recv.c > recv_half.c
"$CC" $F -O0 -shared -fPIC -Wl,-soname,libreceiver-lib.so -o half/libreceiver-lib.so recv_half.c
"$CC" $F -o t t.c -Wl,-z,lazy $L ./libshim.so plt/libreceiver-lib.so
"$CC" $F -o h half.c $L ./libshim.so half/libreceiver-lib.so
LD_LIBRARY_PATH=$PWD/plt ./t
rm -f aa.gal om_aa_gal
LD_LIBRARY_PATH=$PWD/lazy ./t
LD_LIBRARY_PATH=$PWD/half ./h
E2
(cd "$TMP" && CC=$CC sh ./build.sh) || fail "C part"

# --- the markers ---
mkdir -p "$TMP/bin" "$TMP/run"
for c in mount systemctl chsmack; do printf '#!/bin/sh\nexit 0\n' > "$TMP/bin/$c"; chmod +x "$TMP/bin/$c"; done
PATH=$TMP/bin:$PATH; export PATH
sed -e "s|/tmp/|$TMP/|g; s|/rw_data|$TMP/rw|g; s|/etc/systemd|$TMP/etc|g; s|/run/|$TMP/run/|g" \
	-e 's|^reboot_hu() {$|reboot_hu() { return 0|' "$ROOT/usb-control/payload.sh" > "$TMP/payload.sh"
grep -q '^reboot_hu() { return 0' "$TMP/payload.sh" || fail "reboot_hu not replaced"
stick() {	# <marker> <version, or nothing for the default>
	rm -rf "$TMP/usb"; mkdir -p "$TMP/usb" "$TMP/run/iap2bt"; rm -f "$TMP/run/iap2bt/aa.reconn"
	cp "$TMP/payload.sh" "$TMP/usb/payload.sh"; : > "$TMP/usb/$1"
	sh "$TMP/usb/payload.sh" "$TMP/usb" > "$TMP/out" 2>&1 || fail "$1: $(cat "$TMP/out")"
	[ -f "$TMP/run/iap2bt/aa.reconn" ] || fail "$1: no reconnect"
	[ -f "$TMP/usb/${1%.txt}.done" ] || fail "$1: not consumed"
	for f in "$TMP/rw/om/iap2/aa_gal" "$TMP/run/iap2bt/aa.gal"; do
		[ "$(cat "$f" 2>/dev/null)" = "$2" ] || fail "$1: $f"
	done
}
stick aa-gal-latest latest
stick aa-gal-stock 1.5
stick aa-gal-16 ""
stick aa-gal-latest.txt latest
stick aa-gal-16 ""
grep -q 'aa_gal" \]' "$ROOT/templates/iap2_bridge.sh.in" || fail "not set again at boot"
echo "PASS: aa-gal (1.6 by default, 6.2 as an option, unknown messages dropped, 1.x as before, fallback to 1.6, settings, markers)"
