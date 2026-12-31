#!/bin/sh
# tests/session-end.sh - the end of a CarPlay session: the phone may be back before the old session is torn down, and its
# pair-verify key must stay; a session that the shim ends itself is not a failed start of Ultra. Shipped code of cpaac.c.
# Usage: tests/session-end.sh [cpaac.c]
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
SRC=${1:-$ROOT/vendor/cpaac.c}
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
{
	awk '/^static pthread_mutex_t g_pairing_mu/ { on = 1 } /^EXPORT int32_t PairingSessionDeriveKey/ { on = 0 } on { print }' "$SRC"
	for f in 'EXPORT int32_t PairingSessionDeriveKey' 'static void forget_setup' 'static void end_tracked_session' 'static int is_wireless_rtsp_peer' 'int cpaac_teardown_wireless_session'; do
		F="$f" awk 'index($0, ENVIRON["F"]) == 1 { on = 1 } on { print } on && /^}/ { exit }' "$SRC"
	done
} > "$TMP/code.inc"
grep -q '^int cpaac_teardown_wireless_session' "$TMP/code.inc" || { echo "FAIL: could not take the code out of $SRC"; exit 1; }
cat > "$TMP/t.c" <<'E2'
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>
#include <stdarg.h>
#include <pthread.h>
#include <fcntl.h>
#include <unistd.h>
#include <dirent.h>
#include <sys/stat.h>
#include <sys/socket.h>
#include <netinet/in.h>
#include <net/if.h>
#define EXPORT
#define ERR_PARAM -1
typedef int32_t (*DeriveFn)(void*,const void*,size_t,const void*,size_t,size_t,void*);
#define ULTRA_BACKOFF_FLAG "ultra.backoff"
#define fsetxattr(a,b,c,d,e) 0
static int kinds[8];
static void L(const char*f,...){va_list a;va_start(a,f);printf("   log: ");vprintf(f,a);puts("");va_end(a);}
static pthread_mutex_t g_sess_mu=PTHREAD_MUTEX_INITIALIZER;
static void *g_session,*g_torn_session,*g_setup_session,*g_setup_pairing,*g_uisync_session,*g_resize_sess;
static int g_session_wireless,g_sess_display_width,g_resize_reconnect,g_playout_reset;
static double g_setup_start_ms,now=1000;static int g_setup_was_ultra,g_setup_was_corners,g_setup_was_vs_dock;
static int g_ultra_rapid_fails,g_corners_rapid_fails,g_vs_rapid_fails,g_ultra_backoff,g_corners_backoff,g_vs_backoff,g_ultra_backoff_file_written;
static unsigned long g_tun_in,g_tun_out,g_tun_fail;
static struct{int meant;}g_front;
static double mono_ms(void){return now;}
static void *pairing_now(void);
static int ultra_backoff_active(void){return g_ultra_backoff;}
static void clear_wired_session(void*s,const char*w){(void)s,(void)w;}
static int ds_shutdown_session(void*s){(void)s;return -1;}
static void cpaac_reset_screen_take_state(void){}
static int disabled(void){return 0;}
static void tun_send(int k,const void*p,int n){(void)p,(void)n;kinds[k]++;}
static int cpaac_carplay_session_active(void){return g_session!=NULL;}
static int rel_n; static void cfrel(const void*p){(void)p;rel_n++;} static const void*cfret(const void*p){return p;}
static int32_t rd(void*a,const void*b,size_t c,const void*d,size_t e,size_t f,void*g){(void)a,(void)b,(void)c,(void)d,(void)e,(void)f,(void)g;return 0;}
static void*fd(void*h,const char*n){(void)h;return !strcmp(n,"CFRelease")?(void*)cfrel:(void*)cfret;}
#undef RTLD_DEFAULT
#define RTLD_DEFAULT NULL
#define dlsym fd
#define next(x) rd
#include "code.inc"
static void setup(void*s){g_setup_session=s;g_setup_start_ms=now;g_setup_was_ultra=1;}
static void start(void*s){g_session=s;g_session_wireless=1;}

static int bad;
#define CHECK(c, m) do { if (!(c)) { printf("FAIL: %s\n", m); bad = 1; } } while (0)
static void verify(void *key) { char o[32]; PairingSessionDeriveKey(key, "Control-Salt", 12, "", 0, 32, o); }
static void tidy(void *s) { end_tracked_session(s, "TearDown"); end_tracked_session(s, "Finalize"); g_ultra_rapid_fails = 0; memset(kinds, 0, sizeof kinds); }
#define SETUP(s) do { setup(s); g_setup_pairing = pairing_now(); } while (0)

int main(void)
{
	int A, B, ka, kb;

	verify(&ka); SETUP(&A); start(&A); now += 60000;
	end_tracked_session(&A, "TearDown");
	CHECK(!g_pairing && rel_n == 1 && kinds[3] == 1 && !kinds[4], "one session: its key is released once");
	tidy(&A);

	verify(&ka); SETUP(&A); start(&A); now += 60000;
	verify(&kb); end_tracked_session(&A, "TearDown"); end_tracked_session(&A, "Finalize");
	CHECK(g_pairing == &kb, "the phone is back, then the old session ends: the new key is gone");
	SETUP(&B); start(&B); now += 60000; end_tracked_session(&B, "TearDown");
	CHECK(!g_pairing, "the second session releases its own key");
	tidy(&B);

	verify(&ka); SETUP(&A); start(&A); now += 60000;
	verify(&kb); g_torn_session = &A; g_session = NULL; SETUP(&B); g_sess_display_width = 1920;	/* what B's SETUP does */
	end_tracked_session(&A, "Finalize");
	CHECK(g_pairing == &kb && g_sess_display_width == 1920, "the old session ends during the next SETUP: key or width gone");
	now += 1000; end_tracked_session(&B, "TearDown");
	CHECK(!g_pairing && kinds[4] == 1, "a SETUP that fails still releases its key");
	tidy(&B);

	for (int i = 0; i < 3; i++) {
		SETUP(&A); start(&A); now += 3000; cpaac_teardown_wireless_session(); now += 50;
		end_tracked_session(&A, "TearDown"); end_tracked_session(&A, "Finalize"); now += 20000;
	}
	CHECK(!g_ultra_rapid_fails && !g_ultra_backoff, "ended by us for Android Auto: Ultra is switched off");
	CHECK(kinds[3] == 3 && !kinds[4], "ended by us: reported once, not as a failed SETUP");

	SETUP(&A); start(&A); now += 3000; end_tracked_session(&A, "TearDown");
	CHECK(g_ultra_rapid_fails == 1 && !g_ultra_backoff, "one real failure");
	SETUP(&A); start(&A); now += 60000; cpaac_teardown_wireless_session();
	CHECK(!g_ultra_rapid_fails, "a session that worked clears the count, whoever ends it");
	for (int i = 0; i < 2; i++) { SETUP(&A); start(&A); now += 3000; end_tracked_session(&A, "TearDown"); }
	CHECK(g_ultra_backoff, "two real failures in a row: Classic");
	g_ultra_backoff = 0;

	/* Classic with the climate dock: two short sessions switch it off, one that lasted brings it back */
#define DOCK(ms) do { SETUP(&A); g_setup_was_ultra = 0; g_setup_was_vs_dock = !g_vs_backoff; start(&A); now += (ms); end_tracked_session(&A, "TearDown"); } while (0)
	DOCK(3000); DOCK(3000);
	CHECK(g_vs_backoff && g_corners_backoff, "two short sessions: standard CarPlay");
	DOCK(20000);
	CHECK(g_vs_backoff && g_corners_backoff, "20 s is not long enough to offer it again");
	DOCK(60000);
	CHECK(!g_vs_backoff && !g_corners_backoff, "a session that lasted: climate and dock are offered again");
	DOCK(3000);
	CHECK(!g_vs_backoff, "and it takes two short ones again");
	DOCK(3000);
	CHECK(g_vs_backoff, "a feature that breaks the phone is switched off again");
	DOCK(60000);
	CHECK(g_vs_backoff && g_corners_backoff, "and stays off: offered again only once");
	if (!bad) puts("session-end: ok");
	return bad;
}
E2
${CC:-cc} -std=gnu11 -w -I"$TMP" -o "$TMP/t" "$TMP/t.c" -lpthread
cd "$TMP" && ./t
