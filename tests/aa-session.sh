#!/bin/sh
# tests/aa-session.sh - wireless Android Auto in the shim, with stand-ins for the car's CAndroidAutoMain: the state files
# of a session, a session over the cable beside it, and the end of the guidance. Runs the shipped vendor/aawireless.c.
# Usage: tests/aa-session.sh [aawireless.c]          Linux only (accept4, /dev/pts, link.h)
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
SRC=${1:-$ROOT/vendor/aawireless.c}
[ "$(uname -s)" = Linux ] || { echo "aa-session: skipped (needs Linux)"; exit 0; }
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
cat > "$TMP/shim.c" <<E3
#define _GNU_SOURCE
#include "$SRC"
void test_engine(void *e) { g_engine_main = e; }
void test_caap(void *c) { g_caap_captured_ms = (uint64_t)aaw_mono_ms(); g_caap_ctrl = c; }
int test_cluster(int on, int clear) { return aaw_invoke_set_cluster_update(on, clear); }
void test_nav(int status) { aaw_nav_status_cb(NULL, status); }
E3
cat > "$TMP/car.c" <<'E3'
#define _GNU_SOURCE
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/socket.h>
#include <sys/un.h>
#include "aawireless.h"
typedef struct { char *p; size_t n; char b[16]; } Str;
typedef struct { const void *d; const char *n; } Arg;	/* as Qt's QGenericArgument: data, then type name */
enum { WIRED = 0, WIFI = 1, NONE = 2 };
#define STR "NSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"
#define SYM(s) __asm__(s)
static volatile int est, type = NONE, byebye, cleared, standby, started, cluster = -1;
/* The pipe of the car's ReadaheadThread: the thread closes its end when the session ends, TransportBase::abortReads()
 * closes the same number once more. What was opened in between is closed with it. */
static int ahead[2] = { -1, -1 };
static Str id; static void *dlm[8], *dm[16], *cb[2]; static long aam[4];
void *mainp SYM("_ZN5Timer7mAAMainE"), *cbp SYM("_ZN13RfcommManager22mDeviceManagerCallbackE");
void cpaac_log_ext(const char *f, ...) { va_list a; va_start(a, f); printf("   log: "); vprintf(f, a); puts(""); va_end(a); }
int cpaac_carplay_session_active(void) { return 0; }
int cpaac_teardown_wireless_session(void) { return 0; }
int cpaac_dual_nav_enabled(void) { return 0; }
int cpaac_resolve_night_mode(int raw) { return raw; }
void set1(void *a, unsigned char b) SYM("_ZN16CAndroidAutoMain18setAASettingStatusEb"); void set1(void *a, unsigned char b) {}
void set2(void *a, Str *p, void *w) SYM("_ZN16CAndroidAutoMain21setWifiConnectionInfoERK" STR "RK8WifiInfo"); void set2(void *a, Str *p, void *w) {}
void cbt(void *a, Str *p) SYM("_ZN16CAndroidAutoMain28sendCloseBluetoothConnectionERK" STR); void cbt(void *a, Str *p) {}
unsigned char isest(void *a) SYM("_ZN16CAndroidAutoMain16isAAPEstablishedEv"); unsigned char isest(void *a) { return est; }
void bye(void *a, int r) SYM("_ZN16CAndroidAutoMain20requestByeByeMessageEi"); void bye(void *a, int r) { byebye++; est = 0; type = NONE; id.n = 0; if (ahead[1] >= 0) close(ahead[1]); }
void wsvc(void *a, unsigned char b) SYM("_ZN13DeviceManager14setWifiServiceEb"); void wsvc(void *a, unsigned char b) {}
void ctcp(void *a, unsigned char b) SYM("_ZN13DeviceManager18closeTcpConnectionEb"); void ctcp(void *a, unsigned char b) { cleared++; if (ahead[1] >= 0) close(ahead[1]); ahead[1] = -1; }
int gett(void *a) SYM("_ZN13DeviceManager13getDeviceTypeEv"); int gett(void *a) { return type; }
void sett(void *a, int t) SYM("_ZN13DeviceManager13setDeviceTypeE10DeviceType"); void sett(void *a, int t) { type = t; }
void cdlm(void *a, Str *s, unsigned char b) SYM("_ZN13DeviceManager22clearDeviceListManagerERK" STR "b"); void cdlm(void *a, Str *s, unsigned char b) { cleared++; }
Str *cid(void *a) SYM("_ZN17DeviceListManager20getConnectedDeviceIdB5cxx11Ev"); Str *cid(void *a) { return &id; }
void rid(void *a, Str *s) SYM("_ZN17DeviceListManager28removeDeviceInfoWithDeviceIdERK" STR); void rid(void *a, Str *s) { id.n = 0; }
void rrf(void *a, Str *s) SYM("_ZN17DeviceListManager36removeDeviceInfoWithRfcommSocketPathERK" STR); void rrf(void *a, Str *s) {}
unsigned char inv(void *o, const char *m, int c, Arg r, Arg a, Arg b, Arg d, Arg e, Arg f, Arg g, Arg h, Arg i, Arg j, Arg k)
	SYM("_ZN11QMetaObject12invokeMethodEP7QObjectPKcN2Qt14ConnectionTypeE22QGenericReturnArgument16QGenericArgumentS7_S7_S7_S7_S7_S7_S7_S7_S7_");
unsigned char inv(void *o, const char *m, int c, Arg r, Arg a, Arg b, Arg d, Arg e, Arg f, Arg g, Arg h, Arg i, Arg j, Arg k) {
	/* like Qt: no method for these type names, no call */
	if (!strcmp(m, "onStandbyStatus")) { if (!a.n || strcmp(a.n, "int")) return 0; standby = *(const int *)a.d; }
	if (!strcmp(m, "sigSetClusterUpdate")) { if (!a.n || !b.n || strcmp(a.n, "bool") || strcmp(b.n, "bool")) return 0; cluster = *(const unsigned char *)a.d * 2 + *(const unsigned char *)b.d; }
	if (!strcmp(m, "onStartAAPInterface")) started = standby == 11 ? 1 : -1;	/* the split screen setting has to be read before */
	return 1;
}
void *repl(Str *s, size_t o, size_t n, const char *c, size_t l) SYM("_ZNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEE10_M_replaceEmmPKcm");
void *repl(Str *s, size_t o, size_t n, const char *c, size_t l) { if (l > 15) s->p = malloc(l + 1); memcpy(s->p, c, l); s->p[l] = 0; s->n = l; return s; }
void del(void *p) SYM("_ZdlPv"); void del(void *p) { free(p); }
extern void test_engine(void *), test_caap(void *), test_nav(int);
extern int test_cluster(int, int);
extern long _ZN16CAndroidAutoMain6deinitEv(void *);

static int bad;
static void check(int ok, const char *w) { printf("%s: %s\n", ok ? "ok" : "FAIL", w); fflush(stdout); bad |= !ok; }
static int dial(const char *p) {
	int f = socket(AF_UNIX, SOCK_STREAM, 0); struct sockaddr_un s = { AF_UNIX }; strcpy(s.sun_path, p);
	for (int i = 0; connect(f, (void *)&s, sizeof s); i++) { if (i > 100) { perror(p); exit(1); } usleep(100000); }
	return f;
}
static void put(const char *n, const char *v) { FILE *f = fopen(n, "w"); fputs(v, f); fclose(f); }
static long size(const char *n) { FILE *f = fopen(n, "r"); if (!f) return -1; fseek(f, 0, SEEK_END); long r = ftell(f); fclose(f); return r; }
static int waitfile(const char *n) { for (int i = 0; i < 40; i++) { if (size(n) >= 0) return 1; usleep(100000); } return 0; }
static int nav; static int ends(int ms) {	/* "S 0" messages */
	char b[4096]; int n = 0; ssize_t r;
	usleep(ms * 1000);
	while ((r = recv(nav, b, sizeof b - 1, MSG_DONTWAIT)) > 0) { b[r] = 0; for (char *p = b; (p = strstr(p, "S\t0")); p++) n++; }
	return n;
}
static int arrives(const char *w) {	/* one message, whatever comes before it */
	char b[4096]; ssize_t r;
	while ((r = recv(nav, b, sizeof b - 1, MSG_DONTWAIT)) > 0) { b[r] = 0; if (!strcmp(b, w)) return 1; }
	return 0;
}
#define R CPAAC_RUNDIR "/"
int main(void) {
	static long engine; test_engine(&engine);
	id.p = id.b; dm[6] = dm; dm[8] = dlm; cb[1] = dm; cbp = cb;
	put(R "mode", "both\n"); put(R "aa.env", "ssid=t\npsk=t\nbssid=02:00:00:00:00:01\n");
	nav = socket(AF_UNIX, SOCK_DGRAM, 0); struct sockaddr_un s = { AF_UNIX }; strcpy(s.sun_path, AAW_NAV_SOCK);
	if (bind(nav, (void *)&s, sizeof s)) { perror("nav"); return 1; }

	put(R "aa.active", "1\n"); put(R "aa.handover", "1\n"); put(R "aa.rx_seq", "12345678");
	aaw_init("/app/bin/AppProjection");
	check(size(R "aa.active") < 0 && size(R "aa.handover") < 0 && size(R "aa.rx_seq") < 0, "nothing is left of a killed session");
	unlink(R "aa.active"); unlink(R "aa.handover"); unlink(R "aa.rx_seq");

	/* a cold start: CAAPCtrl is there, CAndroidAutoMain is made by onStartAAPInterface() */
	static long caap; test_caap(&caap);
	for (int i = 0; i < 60 && !started; i++) usleep(100000);
	check(started == 1, "the split screen setting is read before Android Auto starts");
	check(test_cluster(1, 0) && cluster == 2 && test_cluster(0, 1) && cluster == 1, "the cluster update reaches the car");
	mainp = aam;

	if (pipe(ahead)) { perror("pipe"); return 1; }
	int a = dial(R "aa_spp.sock"); usleep(300000); est = 1; type = WIFI;
	check(waitfile(R "aa.active") && waitfile(R "aa.rx_seq"), "a wireless session has its files");
	int c = dial(AAW_CTRL_SOCK); char b[16]; if (write(c, "DISCONNECT\n", 11) != 11 || read(c, b, 15) < 1) return 1; close(c); close(a);
	a = dial(R "aa_spp.sock"); usleep(300000); est = 1; type = WIFI;
	check(waitfile(R "aa.active") && waitfile(R "aa.rx_seq"), "the next one at once: it has its own files");
	test_nav(1);
	check(arrives("S\t1\n"), "guidance arrives after a forced reconnect that came before the first route");
	est = 0; usleep(700000); close(a); id.n = 0; type = NONE; usleep(300000);
	check(size(R "aa.active") < 0 && ends(0) > 0, "its end");

	byebye = cleared = 0; est = 1; type = WIRED; strcpy(id.b, "cable"); id.n = 5; usleep(1200000);
	for (int i = 0; i < 2; i++) { a = dial(R "aa_spp.sock"); usleep(1600000); close(a); }
	check(est && !byebye && !cleared && size(R "aa.active") < 0, "a session over the cable is left alone");
	check(ends(0) == 0, "its guidance goes on");
	est = 0; id.n = 0; type = NONE;
	check(ends(2500) == 1, "the cable is pulled: the guidance ends once");
	a = dial(R "aa_spp.sock"); usleep(300000); est = 1; type = WIFI;
	check(waitfile(R "aa.active"), "wireless works after the cable");

	/* Driver profile switch: CAndroidAutoMain::deinit() frees old aa_main, then new profile creates a fresh one */
	static long aam2[4];
	_ZN16CAndroidAutoMain6deinitEv(aam);
	mainp = NULL; est = 0; type = NONE; id.n = 0;
	usleep(400000);
	close(a);
	check(size(R "aa.active") < 0, "profile switch deinit clears active session without UAF");
	started = standby = 0;
	for (int i = 0; i < 30 && !started; i++) usleep(100000);
	check(started == 1, "and it is read again for the new profile");
	mainp = aam2;
	usleep(400000);
	a = dial(R "aa_spp.sock"); usleep(300000); est = 1; type = WIFI;
	check(waitfile(R "aa.active"), "wireless AA recovers cleanly on new profile after deinit");
	close(a);
	return bad;
}
E3
mkdir "$TMP/run"
${CC:-cc} -w -g -rdynamic -DCPAAC_RUNDIR="\"$TMP/run\"" -I"$ROOT/vendor" -o "$TMP/t" "$TMP/shim.c" "$TMP/car.c" -ldl -lpthread -lm
"$TMP/t" > "$TMP/out" 2>&1 || { cat "$TMP/out"; echo "aa-session: FAILED"; exit 1; }
grep -v '^   log' "$TMP/out"
echo "aa-session: ok"
