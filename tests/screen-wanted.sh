#!/bin/sh
# tests/screen-wanted.sh - when ApplicationManager waits for CarPlay and the phone has not got the screen, the
# shim asks for it: from the custom button, the tile, after a missed answer and in a loop of the car, but
# without making a loop of its own (#74), and not for another app, a camera or a wired session.
# Runs the shipped code of vendor/cpaac.c on log lines from a car (CN7, 260820).
# Usage: tests/screen-wanted.sh [cpaac.c]
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
SRC=${1:-$ROOT/vendor/cpaac.c}
CC=${CC:-cc}
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
fail() { echo "FAIL: $*"; exit 1; }

{
	awk '/^#define NOREQUI_TAKE_FLAG/ { on = 1 } /^\/\* ---- the screen that nobody/ { exit } on { print }' "$SRC"
	awk '/^\/\* ---- the screen that nobody asked the phone for ----/ { on = 1 } /^\/\* ---- end of the screen that nobody/ { exit } on { print }' "$SRC"
} > "$TMP/code.inc"
for w in 'poll_screen_wanted(' 'cpaac_reset_screen_take_state(' 'CpFrameworkModeChanges'; do
	grep -qF "$w" "$TMP/code.inc" || fail "could not take $w out of $SRC"
done

cat > "$TMP/t.c" <<'E2'
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>
#ifndef CLOCK_BOOTTIME
#define CLOCK_BOOTTIME CLOCK_MONOTONIC
#endif
#define fsetxattr(...) 0
static int no_fstat;
static void run(double s);
#define syscall(what, fd, st) (no_fstat ? -1 : fstat(fd, st))	/* the shim makes the call without glibc */
#define CPAAC_RUNDIR "."
#define APPMGR_LOG "am.log"
static int g_dual_nav_test;
static int cpaac_dual_nav_enabled(void) { return g_dual_nav_test; }
static double clk = 1e6;
static double mono_ms(void) { return clk; }
static char last[400];
static int logs;
static void L(const char *f, ...) { va_list a; va_start(a, f); vsnprintf(last, sizeof last, f, a); va_end(a); logs++; puts(last); }
static pthread_mutex_t g_sess_mu = PTHREAD_MUTEX_INITIALIZER;
static void *g_cp_priv, *g_session;
static unsigned g_session_no;
static uint32_t g_hid_btn_id;
static int g_hid_btn_ready;
static int wireless = 1, off;
static int disabled(void) { return off; }
#define ERR_PARAM -1
#define EXPORT
#define maybe_schedule_resize_reconnect(...) ((void)0)
static int session_is_wireless(void *s) { (void)s; return wireless; }
static int cms, uis, ui_any, untake, audio, last_tbt, gets_screen;
static char last_ui_url[32];
static unsigned char priv[0x300];
#define CUR (*(int32_t *)(priv + 0x1f0))
#define BORROW (*(int32_t *)(priv + 0x1e8))
static int32_t fake_cm(void *p, void *m) { (void)p; cms++; untake = *(int32_t *)m; audio = *(int32_t *)((char *)m + 0x30); last_tbt = *(int32_t *)((char *)m + 0x68); return 0; }
static int real_lib;
static int32_t lib_cm(void *p, void *m);
static int32_t fake_ui(void *p, const char *u) { (void)p; uis += u && !*u; ui_any++; snprintf(last_ui_url, sizeof last_ui_url, "%s", u ? u : "<null>"); if (real_lib ? BORROW == 0 : gets_screen) CUR = 1; return 0; }
static int32_t real_cm_or_fake(void *p, void *m) { return real_lib ? lib_cm(p, m) : fake_cm(p, m); }
static void *next(const char *n) { return strstr(n, "ChangeModes") ? (void *)real_cm_or_fake : strstr(n, "RequestUI") ? (void *)fake_ui : NULL; }
#include "code.inc"
/* The counting of the car's libCarPlayAppFramework (260128): updateScreenMode 0x6fec, handleSessionCopyProperty 0x16921.
 * The phone counts along: it has the screen when it asks for it and no borrow is open. A take ends all of them. */
static int takes, take_prio, first_mode;
static int32_t lib_cm(void *p, void *m)
{
	CpFrameworkResourceChange *c = m;
	if (c->type == 1) { takes++; take_prio = c->priority; BORROW = 0; first_mode = 1; if (!g_session) CUR = 2; }
	if (c->type == 3) { first_mode = 3; if (g_session) BORROW++; CUR = 2; }
	if (c->type == 4) { if (!g_session) BORROW = 1; BORROW--; }
	return fake_cm(p, m);
}
static void lib_connect(void) { g_session = &wireless; BORROW = first_mode == 3; cpaac_reset_screen_take_state(); }
/* the next session starts, at the same address or another one */
static void next_session(void *s) { g_session_no++; g_session = s; }

#define CHECK(c, m) do { if (!(c)) { printf("FAIL: %s (asked %d/%d)\n", m, cms, uis); exit(1); } } while (0)
#define ROLL "LWP[4388]: XXXXXXXXX ResponseHandler::rollbackTransition [1][11][110] XXXXXXXXXXXX | (2026-12-27)@ \n"
#define SHOW(app, id, r) "LWP[4388]: requestShow AppId[" app "][" id "] reason[" r "] display[1] AvMode[76] Command[0] Temoral[0] UsingReturn[1] | (2026-12-27)@ \n"
#define CP SHOW("APP_CARPLAY", "110", "316")
#define TILE SHOW("APP_CARPLAY", "110", "41")
#define HOME SHOW("APP_HOME", "11", "30")
#define request_ui() _Z28CarPlayAppFrameworkRequestUIP26CarPlayAppFrameworkPrivatePKc(priv, "")
static void add(const char *s)	/* @ = the time now */
{
	FILE *f = fopen("am.log", "a");
	long ms = (long)clk % 86400000L;
	for (; *s; s++)
		if (*s == '@') fprintf(f, "%02ld:%02ld:%02ld.%03ld", ms / 3600000, ms / 60000 % 60, ms / 1000 % 60, ms % 1000);
		else fputc(*s, f);
	fclose(f);
}
/* Another file takes the place of the log: <by> bytes longer than the old one, the first line is s */
static void replace(const char *s, int by, int with_gap)
{
	struct stat st;
	stat("am.log", &st);
	rename("am.log", "am.old");
	if (with_gap) run(1);
	add(s);
	FILE *f = fopen("am.log", "a");
	fseek(f, 0, SEEK_END);
	while (ftell(f) < (long)st.st_size + by - 1) fputc('x', f);
	fputc('\n', f);
	fclose(f);
}
static int phase(void) { int p = 0; FILE *f = fopen("cpaac.opening", "r"); if (f) { if (fscanf(f, "%d", &p) != 1) p = -1; fclose(f); } return p; }
static void run(double s) { for (; s > 0; s -= 0.25) { clk += 250; poll_screen_wanted(); } }
static void fresh(void) { add(HOME); run(12); clk += 60000; g_lost_ms = 0; run(1); cms = uis = 0; gets_screen = 0; CUR = 2; BORROW = 0; g_session = &wireless; wireless = 1; cpaac_reset_screen_take_state(); }
/* a tap on the tile, as AppProjection handles it */
static void tap(void) { add(TILE); request_ui(); }

int main(void)
{
	memcpy(priv + 0x240, &(void *){&wireless}, sizeof(void *));
	CUR = 2, g_session = &wireless, g_cp_priv = priv;

	run(3);
	CHECK(logs == 1 && strstr(last, "cannot open"), "no log yet: one line, not one per poll");
	add(CP); add(CP); run(5);
	CHECK(cms == 0, "a request from before the start was used");
	/* first-boot rotation before any prior line was ever read (seen == -1) */
	fclose(fopen("am.log", "w")); add(CP); run(1.5);
	CHECK(cms == 1, "first-boot log rotation before any prior line was read");

	/* the custom button: AppProjection does not ask */
	fresh(); gets_screen = 1;
	add(CP); run(0.5);
	CHECK(cms == 0, "asked at once, without giving AppProjection its time");
	run(0.75);
	CHECK(cms == 1 && uis == 1 && untake == 2 && audio == 0 && CUR == 1, "the phone was not asked for the screen");
	run(8);
	CHECK(cms == 1, "asked again although the phone has the screen");

	/* the phone misses the first one: once more in the same request, not a third time */
	fresh(); add(CP); run(3);
	CHECK(cms == 1, "the second try came too early");
	run(3); CHECK(cms == 2 && uis == 2, "no second try");
	run(3); CHECK(cms == 2, "a third try");

	/* the car goes on by itself and nothing helps: requests 1, 2, 3, 6, 9, twice each */
	fresh();
	for (int i = 0; i < 10; i++) { add(i ? ROLL CP : CP); run(10); if (i == 4) CHECK(cms == 6, "requests 1 to 5"); }
	CHECK(cms == 10 && uis == 10, "requests 6 to 10");
	/* and then the driver tries again: a new chain */
	add(ROLL); run(5); add(CP); run(3);
	CHECK(cms == 11, "the limit is still on for a new press");

	/* #74: a locked phone, where each Untake makes the car want CarPlay again. It has to end by itself. */
	fresh();
	int n = 0;
	for (int was = -1; n < 20 && cms != was; n++) { was = cms; add(n ? ROLL CP : CP); run(10); }
	CHECK(n == 4, "button: the loop that we cause does not end after 3 requests");
	fresh(); tap(); n = 1;
	for (int was = 0; n < 20; n++) { run(10); if (cms == was) break; was = cms; add(ROLL); request_ui(); add(CP); }
	CHECK(n <= 3, "tile: the loop that we cause does not end");

	/* a tap on the tile */
	fresh(); gets_screen = 1; tap(); run(9);
	CHECK(cms == 1 && uis == 1, "a good tap needs no help");
	fresh(); tap(); run(3);
	CHECK(cms == 1 && uis == 1, "the phone had no time to answer the tap");
	run(3); CHECK(cms == 2 && uis == 2, "no second try after a tap");
	run(4); add(ROLL); request_ui();
	CHECK(cms == 2, "the RequestUI after a rollback was promoted (#74)");
	run(3); tap(); CHECK(cms == 3, "the next tap was ignored");
	run(2); request_ui(); CHECK(cms == 4, "a quick second tap was ignored");
	clk += 300; request_ui(); CHECK(cms == 4, "one tap counted twice");
	/* our own try, then the rollback of a request that AppProjection had not asked for, long after the last tap */
	fresh(); tap(); add(HOME); run(60); cms = 0;
	add(CP); run(10); CHECK(cms == 2, "button after a tap"); add(ROLL); request_ui();
	CHECK(cms == 2, "promoted at the rollback of the button's request");
	fresh(); add(CP); run(10); cms = 0; add(ROLL); request_ui();
	CHECK(cms == 0, "promoted at the first rollback of a session");
	/* the request log cannot be read: only the old rule of 15 s */
	fresh(); g_want_seen_ms = 0; request_ui(); clk += 5000; request_ui(); clk += 10050; request_ui();
	CHECK(cms == 1, "without the log: promoted too early");
	clk += 15000; request_ui(); CHECK(cms == 2, "without the log: 15 s");

	/* the phone has the screen, but no picture came: RequestUI alone */
	fresh(); CUR = 1; add(CP); run(9); CHECK(uis == 0, "asked although the phone has the screen");
	run(1); add(ROLL CP); run(2);
	CHECK(uis == 1 && cms == 0, "no picture: the phone was not asked again");

	fresh(); add(CP); run(0.5); add(HOME); run(4); CHECK(cms == 0, "the driver went Home");
	fresh(); add(CP); run(0.5); add(ROLL); run(4); CHECK(cms == 0, "rolled back and not wanted again");
	fresh(); add(SHOW("APP_CAMERA", "12", "800")); run(4); CHECK(cms == 0, "camera");
	fresh(); add(SHOW("APP_ANDROIDAUTO", "111", "42")); run(4); CHECK(cms == 0, "Android Auto");
	fresh(); BORROW = 1; add(CP); run(4); CHECK(cms == 0, "the camera has borrowed the screen");
	BORROW = 0; run(1); CHECK(cms == 1, "the camera gave the screen back");
	fresh(); wireless = 0; add(CP); run(4); CHECK(cms == 0, "wired session");
	fresh(); g_session = NULL; add(CP); run(3); CHECK(cms == 0, "no session");
	g_session = &wireless; run(1); CHECK(cms == 1, "the session came a moment later");
	fresh(); off = 1; add(CP); run(4); off = 0; CHECK(cms == 0, "shim switched off");

	/* tapped again half a second after the car gave up: a new try, not a leftover of the last one */
	fresh(); tap(); run(10); add(ROLL); request_ui(); run(0.5); cms = 0; tap(); run(1.25);
	CHECK(cms == 1, "the tap right after a rollback got no help");
	/* the button before the phone is there: the car's requests until then do not count */
	fresh(); g_session = NULL;
	for (int i = 0; i < 4; i++) { add(i ? ROLL CP : CP); run(10); }
	add(ROLL CP); run(2); CHECK(cms == 0, "asked without a phone");
	g_session = &wireless; run(1); CHECK(cms == 1, "not asked as soon as the phone was there");
	/* the car took the screen back: not asked over the driver's choice */
	fresh(); gets_screen = 1; add(CP); run(2); CHECK(cms == 1, "asked"); CUR = 2; run(7);
	CHECK(cms == 1, "asked again although the phone had the screen");
	/* AppProjection calls RequestUI at each rollback: no Untake from it, and ours go on */
	fresh();
	for (int i = 0; i < 4; i++) { if (i) { add(ROLL); request_ui(); } add(CP); run(10); }
	CHECK(cms == 6, "the RequestUI at a rollback was taken for an answer");

	/* what the driver is told */
	fresh(); CHECK(phase() == 0, "told something without a request");
	add(CP); run(0.5); CHECK(phase() == 1, "not told that CarPlay opens");
	run(9.5); add(ROLL); run(1); CHECK(phase() == 2, "not told that the phone did not answer");
	run(9); CHECK(phase() == 0, "told for too long");
	add(CP); run(1); CHECK(phase() == 1, "new try"); add(HOME); run(0.5); CHECK(phase() == 0, "the driver went Home");
	fresh(); gets_screen = 1; add(CP); run(0.5); CHECK(phase() == 1, "opening before screen taken");
	run(1); CHECK(CUR == 1 && phase() == 0, "cpaac.opening cleared as soon as CarPlay takes screen");

	/* the session breaks off while CarPlay is in front: the car goes Home, and the driver is told until it is back */
	fresh(); CUR = 1; run(1); g_session = NULL; CUR = 2; run(0.5); CHECK(phase() == 3, "not told that CarPlay broke off");
	add(HOME); run(10); CHECK(phase() == 3, "forgotten as the car went Home");
	g_session = &wireless; run(1); CHECK(phase() == 3, "forgotten before CarPlay is back");
	add(CP); run(1); CHECK(phase() == 1, "opening it again"); CUR = 1; run(1); CHECK(phase() == 0, "CarPlay is back");
	add(HOME); CUR = 2; run(3); g_session = NULL; run(2); CHECK(phase() == 0, "the driver had left CarPlay before");
	fresh(); CUR = 1; run(1); g_session = NULL; run(1); add(SHOW("APP_RADIO", "2", "30")); run(1);
	CHECK(phase() == 0, "the driver went to the radio");
	/* the driver leaves CarPlay, and the session ends <ms> later: nothing has broken off */
	for (int radio = 0; radio < 2; radio++) for (int slow = 0; slow < 2; slow++) for (int ms = 250; ms <= 2500; ms += 250) {
		fresh(); add(CP); CUR = 1; run(5);
		add(radio ? SHOW("APP_RADIO", "2", "30") : HOME); if (!slow) CUR = 2;	/* slow: the phone still has it */
		run(ms / 1e3); g_session = NULL; CUR = 2; run(0.25); CHECK(phase() == 0, "the driver had just left CarPlay");
		run(1); CHECK(phase() == 0, "the driver had just left CarPlay, a moment later");
	}
	/* the car gives the screen back just before the session ends, and goes Home after it or between the same two looks */
	fresh(); add(CP); CUR = 1; run(5); CUR = 2; run(0.5); g_session = NULL; run(0.25); add(HOME); run(1);
	CHECK(phase() == 3, "broke off, the screen was given back first");
	fresh(); add(CP); CUR = 1; run(5); add(HOME); g_session = NULL; CUR = 2; run(1);
	CHECK(phase() == 3, "Home and the end between the same two looks");
	/* left and came back, by a request or because the car did not change after all */
	fresh(); add(CP); CUR = 1; run(5); add(HOME); CUR = 2; run(1); add(CP); CUR = 1; run(0.5); g_session = NULL; run(0.5);
	CHECK(phase() == 3, "back in CarPlay when it broke off");
	fresh(); add(CP); CUR = 1; run(5); add(HOME); run(4); g_session = NULL; run(0.5);
	CHECK(phase() == 3, "CarPlay stayed in front");
	/* a camera is not the driver leaving: before the end, and after it */
	fresh(); add(CP); CUR = 1; run(5); add(SHOW("APP_CAMERA", "12", "800")); run(1); g_session = NULL; run(0.5);
	CHECK(phase() == 3, "broke off behind the camera");
	add(SHOW("APP_CAMERAFRONT", "25", "800")); run(1); CHECK(phase() == 3, "the camera ended it");
	/* the next session starts before anybody saw the end of this one: CarPlay is gone from the screen all the same */
	static int other;
	for (int same = 0; same < 2; same++) for (int ends = 0; ends < 2; ends++) {
		void *b = same ? (void *)&wireless : (void *)&other;
		fresh(); add(CP); CUR = 1; run(5); next_session(b); CUR = 2; run(0.5);
		CHECK(phase() == 3, "replaced while CarPlay was in front");
		if (ends) { g_session = NULL; run(1); CHECK(phase() == 3, "the new one ended too"); }
		else { CUR = 1; run(0.5); CHECK(phase() == 0, "the new one has the screen"); }
		fresh(); add(CP); CUR = 1; run(5); next_session(b); run(3); CHECK(phase() == 0, "replaced, and CarPlay stayed on the screen");
		/* what the driver did in the old session says nothing about the new one, and the other way round */
		fresh(); add(CP); CUR = 1; run(5); add(HOME); run(0.5); next_session(b); CUR = 2; run(0.5);
		CHECK(phase() == 0, "left, then replaced"); if (ends) g_session = NULL; run(1); CHECK(phase() == 0, "left, replaced, ended");
		for (int seen = 0; seen < 2; seen++) {
			fresh(); add(CP); CUR = 1; run(5); add(HOME); CUR = 2; run(0.5);
			if (seen) { g_session = NULL; run(0.5); }
			next_session(b); CUR = 1; run(0.5); g_session = NULL; CUR = 2; run(0.5);
			CHECK(phase() == 3, "the new session broke off soon after the old one was left");
		}
	}
	/* one that comes and goes between two looks */
	fresh(); add(CP); CUR = 1; run(5); next_session(&other); g_session = NULL; CUR = 2; run(0.5); CHECK(phase() == 3, "two ends at once");
	fresh(); add(HOME); run(5); g_session = NULL; run(1); next_session(&other); g_session = NULL; run(1); CHECK(phase() == 0, "a short one that never had the screen");
	/* we end one ourselves */
	fresh(); add(CP); CUR = 1; run(5); g_front.meant = 1; next_session(&other); CUR = 2; run(2); CHECK(phase() == 0, "ended by us, and the next one is there");
	fresh(); add(CP); CUR = 1; run(5); g_session = NULL; g_front.meant = 1; run(2); CHECK(phase() == 0, "ended by us");
	g_session = &wireless; CUR = 1; run(1); g_session = NULL; run(1); CHECK(phase() == 3, "and the next one that breaks off");
	fresh(); CUR = 1; run(1); g_session = NULL; CUR = 2; run(100); CHECK(phase() == 3, "a slow return, 83 s in the car, is too late"); run(22); CHECK(phase() == 0, "told for too long that it broke off");

	/* a line with a NUL, one written in two parts, and a log that starts again */
	fresh(); { FILE *f = fopen("am.log", "a"); fwrite("x\0y\n", 1, 4, f); fclose(f); }
	add("LWP[4388]: requestShow AppId[APP_CARPLAY][11"); run(3);
	CHECK(cms == 0, "half a line");
	add("0] reason[316] display[1] AvMode[76]\n"); run(1.5);
	CHECK(cms == 1, "the second half");
	fresh(); fclose(fopen("am.log", "w")); run(1); add(CP); run(1.5);
	CHECK(cms == 1, "new log file");
	fresh(); fclose(fopen("am.log", "w")); clk += 100; add(CP); run(1.5);
	CHECK(cms == 1, "a request that is the first line of a new log file");
	fresh(); fclose(fopen("am.log", "w")); clk -= 80000; add(CP); clk += 80000; run(3);
	CHECK(cms == 0, "an old request copied to a new log file");
	fresh(); fclose(fopen("am.log", "w")); add(CP); add(HOME); run(3);
	CHECK(cms == 0, "a request and Home in the same millisecond, in a new log file");
#define OLD "LWP[4388]: requestShow AppId[APP_CARPLAY][110] reason[316] display[1] | (2026-12-26)"
	fresh(); fclose(fopen("am.log", "w"));
	{ long ms = ((long)clk + 3600000L) % 86400000L; char l[200];
	  snprintf(l, sizeof l, OLD "%02ld:%02ld:%02ld.000 \n", ms / 3600000, ms / 60000 % 60, ms / 1000 % 60); add(l); }
	run(3);
	CHECK(cms == 0, "a request of yesterday, later in the day, copied to a new log file");
	/* a new file that is as long as the old one, or longer */
	for (int by = -1; by < 2; by++) for (int gap = 0; gap < 2; gap++) {
		fresh(); clk += 100; replace(CP, by, gap); run(1.5);
		CHECK(cms == 1, "a request at the start of another file");
		fresh(); clk -= 80000; replace(CP, by, gap); clk += 80000; run(3);
		CHECK(cms == 0, "an old request at the start of another file");
	}
	fresh(); clk += 100; replace(CP HOME, 200, 0); run(3); CHECK(cms == 0, "Home after the request, in another file");
	fresh(); clk += 100; replace(CP, 20000, 0); run(3); CHECK(cms == 0, "only the last 8 KB are read");
	fresh(); no_fstat = 1; fclose(fopen("am.log", "w")); clk += 100; add(CP); run(1.5);
	CHECK(cms == 1, "a shorter file, without fstat");
	fresh(); add(CP); run(1.5); CHECK(cms == 1, "no other file, only no fstat"); no_fstat = 0;
	fresh(); add(CP); run(1.5); CHECK(cms == 1, "fstat works again");

	/* external CarPlay RequestUI trigger (/run/iap2bt/cpaac.requi, Issue #81) */
	fresh(); ui_any = 0; last_ui_url[0] = '\0';
	{ FILE *f = fopen("cpaac.requi", "w"); fputs("maps:\n", f); fclose(f); }
	run(0.25);
	CHECK(cms == 1 && ui_any == 1 && strcmp(last_ui_url, "maps:") == 0 && access("cpaac.requi", F_OK) != 0,
	      "requi maps: unlinks file, untakes when CUR!=1, and calls RequestUI('maps:')");
	/* already in front (CUR == 1): skips Untake and calls RequestUI('nowplaying:') directly */
	fresh(); CUR = 1; ui_any = 0; last_ui_url[0] = '\0';
	{ FILE *f = fopen("cpaac.requi", "w"); fputs("nowplaying:\r\n", f); fclose(f); }
	run(0.25);
	CHECK(cms == 0 && ui_any == 1 && strcmp(last_ui_url, "nowplaying:") == 0,
	      "requi nowplaying: when CUR==1 skips Untake and calls RequestUI('nowplaying:')");
	/* 1-byte "\n" file -> CarPlay Home ("") */
	fresh(); CUR = 1; ui_any = 0; last_ui_url[0] = 'X';
	{ FILE *f = fopen("cpaac.requi", "w"); fputs("\n", f); fclose(f); }
	run(0.25);
	CHECK(cms == 0 && ui_any == 1 && strcmp(last_ui_url, "") == 0,
	      "requi 1-byte newline calls RequestUI('') for CarPlay Home");
	/* invalid URL rejected */
	fresh(); ui_any = 0; last_ui_url[0] = '\0';
	{ FILE *f = fopen("cpaac.requi", "w"); fputs("waze://evil\n", f); fclose(f); }
	run(0.5);
	CHECK(cms == 0 && ui_any == 0 && access("cpaac.requi", F_OK) != 0,
	      "requi rejects non-allowlisted URL and unlinks file");
	/* queued while disconnected, fires as soon as wireless session connects within 15 s */
	fresh(); g_session = NULL; ui_any = 0; last_ui_url[0] = '\0';
	{ FILE *f = fopen("cpaac.requi", "w"); fputs("music:\n", f); fclose(f); }
	run(3.0);
	CHECK(cms == 0 && ui_any == 0, "requi waits while disconnected");
	g_session = &wireless; run(0.25);
	CHECK(cms == 1 && ui_any == 1 && strcmp(last_ui_url, "music:") == 0,
	      "requi fires queued music: as soon as wireless session connects");
	/* expires after 15 s if still disconnected */
	fresh(); g_session = NULL; ui_any = 0; last_ui_url[0] = '\0';
	{ FILE *f = fopen("cpaac.requi", "w"); fputs("phone:\n", f); fclose(f); }
	run(16.0); g_session = &wireless; run(0.5);
	CHECK(cms == 0 && ui_any == 0, "requi expires after 15 s TTL");
	/* the driver opens another screen while it waits for the phone: that one stays. What the car itself shows after a
	 * camera or the start screen is no choice, and nothing opens over these two (car logs: 12, 25, then 11 or 110
	 * with reason 800; 10, then 11 with reason 12) */
	{
		static const struct { const char *before, *then, *after; int at_once, want; const char *what; } c[] = {
			{0, SHOW("APP_RADIO", "1", "30"), 0, 0, 0, "requi: radio after the key"},
			{0, HOME, 0, 0, 0, "requi: Home after the key"},
			{0, HOME, 0, 1, 1, "requi: Home that comes with the key itself"},
			{0, SHOW("APP_CAMERA", "25", "800"), 0, 0, 0, "requi: not over the camera"},
			{0, SHOW("APP_CAMERA", "25", "800"), SHOW("APP_HOME", "11", "800"), 0, 1, "requi: after the camera"},
			{SHOW("APP_CAMERA", "12", "800"), SHOW("APP_HOME", "11", "800"), 0, 0, 1, "requi: key during the camera"},
			{SHOW("APP_STANDBY", "10", "10"), SHOW("APP_HOME", "11", "12"), 0, 0, 1, "requi: key on the start screen"},
			{SHOW("APP_CAMERA", "12", "800"), SHOW("APP_HOME", "11", "800"), SHOW("APP_RADIO", "1", "30"), 0, 0, "requi: camera, Home, then radio"},
			{0, 0, 0, 0, 1, "requi: no other screen"},
		};
		for (unsigned i = 0; i < sizeof c / sizeof c[0]; i++) {
			fresh(); g_session = NULL; ui_any = 0;
			if (c[i].before) { add(c[i].before); run(1.0); }
			{ FILE *f = fopen("cpaac.requi", "w"); fputs("maps:\n", f); fclose(f); }
			run(c[i].at_once ? 0.5 : 3.0);
			if (c[i].then) { add(c[i].then); run(3.0); }
			if (c[i].after) { add(c[i].after); run(1.0); }
			g_session = &wireless; run(1.0);
			CHECK(ui_any == c[i].want && cms == c[i].want, c[i].what);
			add(HOME); run(16.0);
		}
	}
	/* wired session: never calls RequestUI */
	fresh(); wireless = 0; ui_any = 0; last_ui_url[0] = '\0';
	{ FILE *f = fopen("cpaac.requi", "w"); fputs("maps:\n", f); fclose(f); }
	run(1.0);
	CHECK(cms == 0 && ui_any == 0, "requi does not touch wired CarPlay session");
	wireless = 1; run(16.0);

	/* Issue #146 Dual Navigation: ChangeModes(turn_by_turn=1) cleared to 0 only when dual_nav ON */
	{
		CpFrameworkModeChanges mc;
		memset(&mc, 0, sizeof mc);
		mc.screen.type = 2; mc.main_audio.type = 1; mc.turn_by_turn = 1;
		g_dual_nav_test = 0; last_tbt = -1;
		_Z30CarPlayAppFrameworkChangeModesP26CarPlayAppFrameworkPrivate30CarPlayAppFrameworkModeChanges(priv, &mc);
		CHECK(last_tbt == 1, "dual_nav OFF passes turn_by_turn=1 through");
		memset(&mc, 0, sizeof mc);
		mc.screen.type = 2; mc.main_audio.type = 1; mc.turn_by_turn = 1;
		g_dual_nav_test = 1; last_tbt = -1;
		_Z30CarPlayAppFrameworkChangeModesP26CarPlayAppFrameworkPrivate30CarPlayAppFrameworkModeChanges(priv, &mc);
		CHECK(last_tbt == 0 && untake == 2 && audio == 1,
		      "dual_nav ON clears turn_by_turn=1 while preserving screen/audio mode changes");
		g_dual_nav_test = 0;
	}

	/* The phone connects while the start screen has borrowed the screen: that borrow counts, the confirm screen borrows
	 * once more, and only one of the two is given back (IONIQ 5, 260128: 25.0, 37.5, 49.1, 50.1 s). CarPlay opened
	 * after that got no picture until the car took the screen at its rollback, 11 s later. */
	{
#define CAR(t) do { CpFrameworkModeChanges mc; memset(&mc, 0, sizeof mc); mc.screen.type = t; \
	_Z30CarPlayAppFrameworkChangeModesP26CarPlayAppFrameworkPrivate30CarPlayAppFrameworkModeChanges(priv, &mc); } while (0)
#define OPEN() do { add(TILE); CAR(2); request_ui(); } while (0)
#define BOOT() do { fresh(); add(SHOW("APP_STANDBY", "10", "10")); run(1); g_session = NULL; first_mode = takes = 0; real_lib = 1; CAR(3); \
	lib_connect(); run(12); CAR(3); add(HOME); run(1); CAR(4); run(6); } while (0)
		BOOT(); CHECK(BORROW == 1 && CUR == 2, "start: one borrow is left over");
		OPEN(); CHECK(CUR == 1, "start: no picture, the borrow of the start screen is still open");
		CHECK(takes == 1 && take_prio == 500 && BORROW == 0, "start: the car did not take the screen first");
		run(9); request_ui(); CHECK(takes == 1, "start: taken again");
		/* the confirm screen borrows while the session is being set up, and again after it: two are left over (seen too) */
		fresh(); g_session = NULL; first_mode = takes = 0; CAR(3); g_session = &wireless; BORROW = 1; CAR(3);
		cpaac_reset_screen_take_state(); CAR(3); CAR(4); run(18); CHECK(BORROW == 2, "start: two borrows are left over");
		OPEN(); CHECK(CUR == 1 && takes == 1 && BORROW == 0, "start: two left over, no picture");
		/* the phone connects after Home: nothing is left over, nothing to take */
		fresh(); g_session = NULL; first_mode = takes = 0; CAR(3); CAR(3); CAR(1); takes = 0; lib_connect(); run(3); OPEN();
		CHECK(CUR == 1 && takes == 0, "connected after Home: taken without need");
		/* a camera or pop-up that is open now is no leftover, alone or on top of one; when it ends, it is */
		fresh(); first_mode = 1; lib_connect(); takes = 0; CAR(3); OPEN(); run(9);
		CHECK(CUR == 2 && takes == 0, "taken from an open pop-up");
		BOOT(); CAR(3); OPEN(); CHECK(takes == 0, "taken from a pop-up that came after the start");
		CAR(4); OPEN(); CHECK(takes == 1 && CUR == 1, "not taken after the pop-up");
		BOOT(); CAR(3); CAR(3); CAR(4); OPEN(); CHECK(takes == 0, "one of two open pop-ups is still there");
		/* connected while the reverse camera is on: the count is 1, and the camera is really there */
		fresh(); add(SHOW("APP_CAMERA", "12", "800")); run(1); g_session = NULL; first_mode = takes = 0; CAR(3); lib_connect(); run(1);
		CAR(2); request_ui(); CHECK(takes == 0, "taken from the reverse camera");
		add(SHOW("APP_HOME", "11", "800")); CAR(4); run(1); OPEN(); CHECK(takes == 0 && CUR == 1, "after the camera");
		/* not for wired CarPlay, and not when switched off */
		BOOT(); wireless = 0; OPEN(); CHECK(takes == 0, "wired"); wireless = 1;
		BOOT(); fclose(fopen("cpaac.norequi_take", "w")); OPEN(); unlink("cpaac.norequi_take"); CHECK(takes == 0, "opt-out");
		/* a locked phone (#74): it does not take the screen, and we take it only once */
		BOOT(); real_lib = 2; OPEN(); CUR = 2;
		for (int i = 0; i < 4; i++) { run(10); CUR = 2; add(ROLL); request_ui(); CUR = 2; add(TILE); }
		CHECK(takes == 1, "locked phone: taken more than once");
		real_lib = 0;
	}

	puts("PASS");
	return 0;
}
E2
$CC -std=gnu11 -O1 -Wall -Wextra -Wno-unused-function -o "$TMP/t" "$TMP/t.c" -lpthread
(cd "$TMP" && ./t) > "$TMP/out" || { cat "$TMP/out"; exit 1; }
# every place that takes a new session counts it
[ "$(grep -c '^[[:space:]]*g_session = session;' "$SRC")" = "$(grep -c '^[[:space:]]*if (g_session != session) g_session_no++;' "$SRC")" ] || fail "a session that is not counted"
grep -q '^PASS' "$TMP/out" || fail "test did not finish"
echo "PASS: the phone is asked for the screen when the car waits for CarPlay and nobody has asked"
