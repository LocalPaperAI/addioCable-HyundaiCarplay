#!/bin/sh
# tests/split-coldboot.sh - verifies cold-boot Split-View reconnect when wireless CarPlay
# connects during head-unit Standby before CCarPlayCtrl::onStandbyStatus(11) runs (ioniqApp#30),
# plus normal SetConfig resize reconnects (#78).
# Extracts the shipped pcl_carplay_split_wanted / resolve_reconnect_target_width /
# maybe_schedule_resize_reconnect / CarPlayAppFrameworkStart / CarPlayAppFrameworkSetConfig
# code directly from vendor/cpaac.c and exercises it against mocked PCL + AirPlay symbols.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
SRC=${1:-$ROOT/vendor/cpaac.c}
CC=${CC:-cc}
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

awk '/^static int conf_get\(const char \*path/ { on = 1 } on { print; if ($0 == "}") exit }' "$SRC" > "$TMP/conf.inc"
awk '/^static uint32_t effective_display_width\(void\)/ { on = 1 } on { print; if ($0 == "}") exit }' "$SRC" > "$TMP/effw.inc"
awk '/^#define NORESIZE_RECONN_FLAG/ { on = 1 } /^EXPORT int32_t _Z36CarPlayAppFrameworkSetRightHandDrive/ { exit } on { print }' "$SRC" > "$TMP/reconn.inc"

grep -q '^static int pcl_carplay_split_wanted(' "$TMP/reconn.inc" || { echo "FAIL: missing pcl_carplay_split_wanted in $SRC"; exit 1; }
grep -q '^static uint32_t resolve_reconnect_target_width(' "$TMP/reconn.inc" || { echo "FAIL: missing resolve_reconnect_target_width in $SRC"; exit 1; }
grep -q '_Z24CarPlayAppFrameworkStartP26CarPlayAppFrameworkPrivate' "$TMP/reconn.inc" || { echo "FAIL: missing CarPlayAppFrameworkStart hook in $SRC"; exit 1; }

cat > "$TMP/test.c" <<'EOF2'
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define EXPORT __attribute__((visibility("default")))
#define CPAAC_RUNDIR "."
#define DISPLAY_CONF "./cpaac.display"
#define ERR_PARAM (-6705)

static int g_off;
static int disabled(void) { return g_off; }

static pthread_mutex_t g_log_mu = PTHREAD_MUTEX_INITIALIZER;
static char g_last_log[512];
static void L(const char *f, ...)
{
	va_list a;
	pthread_mutex_lock(&g_log_mu);
	va_start(a, f);
	vsnprintf(g_last_log, sizeof g_last_log, f, a);
	va_end(a);
	printf("     log: %s\n", g_last_log);
	pthread_mutex_unlock(&g_log_mu);
}

static pthread_mutex_t g_sess_mu = PTHREAD_MUTEX_INITIALIZER;
static uint32_t g_cp_cfg_width;
static uint32_t g_sess_display_width;
static void *g_cp_priv;
static void *g_resize_sess;
static int g_resize_reconnect;
static int g_cp_started;
static int g_pcl_split_reconn_done;

static uint32_t g_last_split_w;
static int g_last_rhd = -1;
static void sync_split_flag(uint32_t w) { g_last_split_w = w; }
static void sync_rhd_flag(int rhd) { g_last_rhd = rhd; }

static int g_wireless = 1;
static int session_is_wireless(void *session) { return session != NULL && g_wireless; }

static int32_t real_cp_start(void *priv) { (void)priv; return 0; }
static int32_t real_cp_set_config(void *priv, const void *cfg) { (void)priv; (void)cfg; return 0; }
static void *next(const char *sym)
{
	if (strcmp(sym, "_Z24CarPlayAppFrameworkStartP26CarPlayAppFrameworkPrivate") == 0)
		return (void *)(uintptr_t)real_cp_start;
	if (strcmp(sym, "_Z28CarPlayAppFrameworkSetConfigP26CarPlayAppFrameworkPrivateP25CarPlayAppFrameworkConfig") == 0)
		return (void *)(uintptr_t)real_cp_set_config;
	return NULL;
}

/* Mocked runtime symbols resolved via dlsym(RTLD_DEFAULT, ...) */
static const char *g_mock_pcl_val = "1";
static int g_mock_pcl_rc = 1;
static int g_pcl_calls;
static int g_died_calls;
static void *g_died_last_sess;
static int32_t g_died_ret;

EXPORT int pclKeyReadData(unsigned int ldbid, const char *resource_id,
                          unsigned int user_no, unsigned int seat_no,
                          unsigned char *data, unsigned int size)
{
	g_pcl_calls++;
	if (ldbid != 0 || user_no != 0 || seat_no != 0) return -1;
	if (!resource_id || strcmp(resource_id, "APP_SETTING_CONNECTIVITY_APPLE_CARPLAY_SS") != 0) return -1;
	if (g_mock_pcl_rc <= 0 || !g_mock_pcl_val) return g_mock_pcl_rc;
	size_t n = strlen(g_mock_pcl_val);
	if (n >= size) n = size - 1;
	memcpy(data, g_mock_pcl_val, n);
	data[n] = '\0';
	return (int)n;
}

EXPORT void *CFStringCreateWithCString(void *alloc, const char *cstr, uint32_t enc)
{
	(void)alloc;
	(void)enc;
	return strdup(cstr ? cstr : "");
}

EXPORT int32_t AirPlayReceiverServerControl(void *server, uint32_t flags, const void *cmd,
                                            const void *qual, const void *params, void **out)
{
	(void)server;
	(void)flags;
	(void)params;
	(void)out;
	if (cmd && strcmp((const char *)cmd, "sessionDied") == 0) {
		g_died_calls++;
		g_died_last_sess = (void *)qual;
	}
	return g_died_ret;
}

#include "conf.inc"
#include "effw.inc"
#include "reconn.inc"

static int failed;
static void check(int ok, const char *what)
{
	printf("%s %s\n", ok ? "ok  " : "FAIL", what);
	failed |= !ok;
}

static void put_priv_ptrs(unsigned char *priv, void *srv, void *sess)
{
	memcpy(priv + 0x238, &srv, sizeof(srv));
	memcpy(priv + 0x240, &sess, sizeof(sess));
}

static void make_cfg(unsigned char *cfg, uint32_t w, int32_t rhd)
{
	memset(cfg, 0, 0x48);
	memcpy(cfg + 0x08, &w, sizeof(w));
	memcpy(cfg + 0x3c, &rhd, sizeof(rhd));
}

int main(void)
{
	unsigned char priv[0x260];
	unsigned char cfg[0x48];
	int srv_obj = 1, sess1 = 101, sess2 = 102, sess3 = 103;
	memset(priv, 0, sizeof(priv));

	/* 1. Startup before CarPlayAppFrameworkStart: initial SetConfig(1920), no session yet */
	make_cfg(cfg, 1920, 0);
	_Z28CarPlayAppFrameworkSetConfigP26CarPlayAppFrameworkPrivateP25CarPlayAppFrameworkConfig(priv, cfg);
	_Z24CarPlayAppFrameworkStartP26CarPlayAppFrameworkPrivate(priv);
	check(g_cp_started == 1 && g_cp_cfg_width == 1920, "startup records SetConfig(1920) and CarPlayAppFrameworkStart");

	/* 2. Wireless session T1 connects at ~15 s during cold-boot Standby:
	 * PCL already returns "1", but startSession passes allow_pcl=0 because onStandbyStatus(11)
	 * has not yet armed AppProjection's m_bSplitConfigDirty (0xd0cb0). Must NOT tear down yet. */
	g_sess_display_width = 1920;
	put_priv_ptrs(priv, &srv_obj, &sess1);
	g_mock_pcl_val = "1";
	g_mock_pcl_rc = 1;
	maybe_schedule_resize_reconnect(priv, &sess1, "startSession", 0);
	usleep(300000);
	check(g_died_calls == 0 && g_resize_reconnect == 0,
	      "startSession during Standby (allow_pcl=0) does not prematurely tear down Session T1");

	/* 3. Head unit leaves Standby (~38-50 s): CCarPlayCtrl::onStandbyStatus(11) skips SetConfig(1280)
	 * because m_bSessionActive==1, and CCarPlayEngine::run() calls SetConfig(1920) (0xec064).
	 * Post-Start SetConfig passes allow_pcl=1, reads PCL==1, and fires one-shot sessionDied! */
	_Z28CarPlayAppFrameworkSetConfigP26CarPlayAppFrameworkPrivateP25CarPlayAppFrameworkConfig(priv, cfg);
	usleep(300000);
	check(g_died_calls == 1 && g_died_last_sess == &sess1 && g_resize_reconnect == 1 && g_pcl_split_reconn_done == 1,
	      "post-Standby SetConfig(1920) reads PCL==1 and triggers one-shot Split-Screen reconnect");
	check(strstr(g_last_log, "1920 -> 1280 (SetConfig/PCL)") != NULL,
	      "  and logs 1920 -> 1280 (SetConfig/PCL)");

	/* 4. One-shot guard: if another 1920 call arrives before SetConfig(1280), do not loop */
	g_resize_sess = NULL;
	maybe_schedule_resize_reconnect(priv, &sess1, "RequestUI", 1);
	usleep(300000);
	check(g_died_calls == 1, "one-shot PCL guard prevents duplicate 1920 -> 1280 reconnect loops");

	/* 5. After Session T1 ends, AppProjection runs onCarplaySessionFinalized() -> SetConfig(1280),
	 * clearing g_pcl_split_reconn_done, and Session T2 connects at 1280x720 */
	put_priv_ptrs(priv, &srv_obj, NULL);
	make_cfg(cfg, 1280, 0);
	_Z28CarPlayAppFrameworkSetConfigP26CarPlayAppFrameworkPrivateP25CarPlayAppFrameworkConfig(priv, cfg);
	check(g_cp_cfg_width == 1280 && g_pcl_split_reconn_done == 0 && g_last_split_w == 1280,
	      "SetConfig(1280) resets one-shot PCL guard and updates Split-Screen width");

	/* 6. Non-cv:5 unit path: post-Standby SetConfig(1920) never ran, user/autoproj opens CarPlay UI
	 * via RequestUI / ChangeModes while session is 1920 and PCL==1 -> triggers reconnect */
	make_cfg(cfg, 1920, 0);
	g_cp_started = 0;
	_Z28CarPlayAppFrameworkSetConfigP26CarPlayAppFrameworkPrivateP25CarPlayAppFrameworkConfig(priv, cfg);
	_Z24CarPlayAppFrameworkStartP26CarPlayAppFrameworkPrivate(priv);
	g_sess_display_width = 1920;
	g_resize_sess = NULL;
	g_resize_reconnect = 0;
	put_priv_ptrs(priv, &srv_obj, &sess2);
	maybe_schedule_resize_reconnect(priv, NULL, "RequestUI", 1);
	usleep(300000);
	check(g_died_calls == 2 && g_died_last_sess == &sess2,
	      "RequestUI/ChangeModes post-Standby path also triggers PCL Split-Screen reconnect");

	/* 7. Full-Screen preference (PCL=="0"), explicit n3=1920 override, wired USB session, or noresize flag:
	 * none of these may trigger a PCL Split-Screen reconnect */
	g_pcl_split_reconn_done = 0;
	g_resize_sess = NULL;
	put_priv_ptrs(priv, &srv_obj, &sess3);
	g_mock_pcl_val = "0";
	maybe_schedule_resize_reconnect(priv, NULL, "RequestUI", 1);
	usleep(300000);
	check(g_died_calls == 2, "no reconnect when user prefers Full-Screen (PCL==\"0\")");

	g_mock_pcl_val = "1";
	FILE *df = fopen(DISPLAY_CONF, "w");
	fprintf(df, "n3=1920\n");
	fclose(df);
	maybe_schedule_resize_reconnect(priv, NULL, "RequestUI", 1);
	usleep(300000);
	unlink(DISPLAY_CONF);
	check(g_died_calls == 2, "no PCL reconnect when cpaac.display explicitly overrides n3=1920");

	g_wireless = 0;
	maybe_schedule_resize_reconnect(priv, NULL, "RequestUI", 1);
	usleep(300000);
	g_wireless = 1;
	check(g_died_calls == 2, "no reconnect on wired USB CarPlay sessions");

	int nf = open(NORESIZE_RECONN_FLAG, O_CREAT | O_WRONLY, 0600);
	close(nf);
	maybe_schedule_resize_reconnect(priv, NULL, "RequestUI", 1);
	usleep(300000);
	unlink(NORESIZE_RECONN_FLAG);
	check(g_died_calls == 2, "cpaac.noresize_reconn disables reconnect");

	return failed;
}
EOF2

$CC -std=gnu11 -O1 -g -Wall -Wno-unused-function -rdynamic -I"$TMP" -o "$TMP/test" "$TMP/test.c" -lpthread -ldl
cd "$TMP"
./test
echo "PASS: split-coldboot"
