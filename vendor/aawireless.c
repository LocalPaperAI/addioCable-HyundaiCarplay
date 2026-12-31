/* aawireless.c - in-process Wireless Android Auto controller for Gen5W_L (AppProjection).
 *
 * Clean-room implementation for Hyundai/Kia Gen5W_L (260128 / 260820):
 *   - Captures CAAPCtrl* via QTimer::QTimer(QObject*) interposition without hardcoded offsets.
 *   - Starts the OEM AAP interface (onStartAAPInterface) and enables Wi-Fi AA service.
 *   - Bridges RFCOMM WPP frames from iap2bt (/run/iap2bt/aa_spp.sock) to a POSIX PTY passed
 *     to CAndroidAutoMain::setWifiConnectionInfo().
 *   - Keeps the PTY open across the Wi-Fi + TCP :5288 handover window (45 s) and resets
 *     cleanly when the session ends or times out.
 */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <ctype.h>
#include <dlfcn.h>
#include <elf.h>
#include <errno.h>
#include <fcntl.h>
#include <link.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <pthread.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <sys/xattr.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

#include "aawireless.h"

#define AAW_MODE_FILE   CPAAC_RUNDIR "/mode"
#define AAW_OFF_FLAG    CPAAC_RUNDIR "/aa.off"
#define AAW_CPAAC_OFF_FLAG CPAAC_RUNDIR "/cpaac.off"
#define AAW_ENV_FILE    CPAAC_RUNDIR "/aa.env"
#define AAW_SOCK_PATH   CPAAC_RUNDIR "/aa_spp.sock"
#define AAW_READY_FILE  CPAAC_RUNDIR "/aa.ready"
#define AAW_FAILED_FILE CPAAC_RUNDIR "/aa.failed"
#define AAW_ACTIVE_FILE CPAAC_RUNDIR "/aa.active"
#define AAW_RX_SEQ_FILE CPAAC_RUNDIR "/aa.rx_seq"
#define AAW_HANDOVER_FILE    CPAAC_RUNDIR "/aa.handover"
#define AAW_NO_AUTOFG_FLAG   CPAAC_RUNDIR "/aa.no_autofg"
#define AAW_NOSPLIT_RECONN_FLAG CPAAC_RUNDIR "/aa.nosplit_reconn"
#define AAW_NO_EV_FLAG       CPAAC_RUNDIR "/aa.no_ev"
#define AAW_PDK15_FLAG       CPAAC_RUNDIR "/aa.pdk15"
#define AAW_EV_DISABLED_FILE CPAAC_RUNDIR "/aa.ev_disabled"
#define AAW_EV_FORCE_FILE    CPAAC_RUNDIR "/aa.ev_force"
#define AAW_EV_BIN_FILE      CPAAC_RUNDIR "/aa_ev.bin"
#ifndef AAW_DPI_RUN_FILE
#define AAW_DPI_RUN_FILE      CPAAC_RUNDIR "/aa.dpi"
#endif
#ifndef AAW_DPI_IONIQAPP_FILE
#define AAW_DPI_IONIQAPP_FILE "/rw_data/ioniqapp/aa_dpi"
#endif
#ifndef AAW_DPI_OM_FILE
#define AAW_DPI_OM_FILE       "/rw_data/om/iap2/aa_dpi"
#endif
#ifndef AAW_DISPLAY_CONF_FILE
#define AAW_DISPLAY_CONF_FILE "/rw_data/om/iap2/display.conf"
#endif
#ifndef AAW_RECONN_FILE
#define AAW_RECONN_FILE       CPAAC_RUNDIR "/aa.reconn"
#endif
#ifndef AAW_DHU_RUN_FILE
#define AAW_DHU_RUN_FILE      CPAAC_RUNDIR "/aa.dhu"
#endif
#ifndef AAW_DHU_OM_FILE
#define AAW_DHU_OM_FILE       "/rw_data/om/iap2/aa_dhu"
#endif
#ifndef AAW_GAL_RUN_FILE
#define AAW_GAL_RUN_FILE      CPAAC_RUNDIR "/aa.gal"
#endif
#ifndef AAW_GAL_OM_FILE
#define AAW_GAL_OM_FILE       "/rw_data/om/iap2/aa_gal"
#endif
#define AAW_DPI_MIN 80
#define AAW_DPI_MAX 400

#define AA_EV_MAGIC            0x41414556u
#define AA_EV_VERSION          1u
#define AA_EV_FLAG_READY       0x01u
#define AA_EV_FLAG_LOW_BATTERY 0x02u
#define AA_EV_FLAG_CHARGING    0x04u
#define AA_EV_MAX_MODEL_LEN    4096u

#define AAW_BUF_SIZE    4096

/* liblinux-head-unit.so enum DeviceType (verified from DeviceManager::setDeviceType @ 0x5d9d0) */
#define AA_DEV_TYPE_USB   0
#define AA_DEV_TYPE_WIFI  1
#define AA_DEV_TYPE_NONE  2

/* Stock GAL PeriodicPingChecker uses a 3000 ms wired-USB single-ping timeout with gettimeofday().
 * Over 5 GHz Wi-Fi (Android background scans + BCM4359 BT/Wi-Fi coexistence), widen to 15000 ms
 * on CLOCK_MONOTONIC unless /run/iap2bt/aa.stock_ping is present.
 * Independently of the disconnect timeout, log elevated ping RTTs >= 200 ms (or /run/iap2bt/aa.ping_log_ms)
 * and >= 400 ms :5288 RX gaps with full kernel TCP_INFO stats for Wi-Fi scan diagnostics (#61). */
#define AAW_PING_DIAG_LOG_MS      200L
#define AAW_PING_WIRED_TIMEOUT_MS 3000L
#define AAW_PING_WIFI_TIMEOUT_MS  15000L
#define AAW_TCP_RCVTIMEO_SEC      300
#define AAW_PING_LOG_MS_FILE      CPAAC_RUNDIR "/aa.ping_log_ms"
#define AAW_AUDIO_RUN_CONF        CPAAC_RUNDIR "/aa.audio"
#define AAW_AUDIO_PERSIST_CONF    "/rw_data/om/iap2/aa_audio.conf"
#define AAW_PREBUF_DEFAULT_FRAMES 4
#define AAW_REBUF_INIT_FRAMES     8
#define AAW_REBUF_STALL_FRAMES    24
#define AAW_REBUF_STEP_FRAMES     6
#define AAW_REBUF_MAX_FRAMES      36
#define AAW_REBUF_LIVE_WINDOW_MS  4000.0
#define AAW_REBUF_STALE_FLUSH_MS  350.0
#define AAW_ALSABUF_DEFAULT_MS    240

/* ---- Global state for QTimer / TCP / VideoSink / EV Sensor interposers ---- */
static int g_aaw_want_capture = 0;
static int g_aaw_hooks_active = 0;
static int g_aa_ev_exe_ok = 0;
static int g_aa_ev_active_fast = 0;
static int g_aa_sdr_has_1080p = -1;
static int g_aa_tcp_fd = -1;
static uint64_t g_aa_tcp_accept_gen = 0;
static uint64_t g_aa_tcp_accept_ms = 0;
static void *g_caap_ctrl = NULL;
static void *g_engine_main = NULL;
static uint64_t g_caap_captured_ms = 0;
static double g_aaw_proc_start_ms = 0.0;
static pthread_t g_aaw_tid;
static int g_aaw_tid_valid = 0;

/* ---- GCC std::__cxx11::basic_string<char> ABI (32 bytes) ---- */
typedef struct {
	char *ptr;
	size_t len;
	union {
		char buf[16];
		size_t cap;
	} u;
} CxxString;
_Static_assert(sizeof(CxxString) == 32, "CxxString ABI size");

/* ---- liblinux-head-unit.so WifiInfo ABI (176 = 0xB0 bytes) ---- */
typedef struct {
	CxxString bssid;          /* +0x00: lowercase wlan0 MAC "aa:bb:cc:dd:ee:ff" */
	int32_t   channel_type;   /* +0x20: 0 = CHANNELS_5GHZ_ONLY (freq >= 5000), 2 = CHANNELS_DUAL_BAND (2.4 GHz; phones reject 1 = CHANNELS_24GHZ_ONLY) */
	int32_t   _pad0;          /* +0x24 */
	CxxString ip_address;     /* +0x28: "10.42.0.1" */
	int32_t   port;           /* +0x48: 5288 */
	int32_t   _pad1;          /* +0x4C */
	CxxString ssid;           /* +0x50: AP SSID */
	CxxString password;       /* +0x70: AP WPA2 PSK */
	int32_t   security_mode;  /* +0x90: 5 (maps to WPP WPA2_PERSONAL = 8) */
	int32_t   _pad2;          /* +0x94 */
	int32_t  *chan_begin;     /* +0x98: std::vector<int32_t> begin (&freq_mhz) */
	int32_t  *chan_end;       /* +0xA0: std::vector<int32_t> end   (&freq_mhz + 1) */
	int32_t  *chan_cap;       /* +0xA8: std::vector<int32_t> cap   (&freq_mhz + 1) */
} AaWifiInfo;
_Static_assert(sizeof(AaWifiInfo) == 0xB0, "AaWifiInfo ABI size");

static int32_t aaw_wifi_channel_type(int32_t freq_mhz)
{
	/* liblinux-head-unit WifiChannelType: 0=CHANNELS_5GHZ_ONLY, 1=CHANNELS_24GHZ_ONLY,
	 * 2=CHANNELS_DUAL_BAND. Modern Android Auto phones reject CHANNELS_24GHZ_ONLY (1) in
	 * WifiVersionResponse (32 B negative status); advertise DUAL_BAND (2) on 2.4 GHz so WPP
	 * completes and hands over the 2.4 GHz SSID/PSK (#61). */
	return (freq_mhz >= 5000) ? 0 : 2;
}

/* ---- Qt5 QMetaObject::invokeMethod ABI ---- */
/* QGenericArgument holds the data first, then the type name. The other way round Qt finds no such
 * method and returns false. */
typedef struct {
	const void *data;
	const char *name;
} QGenArg;

typedef unsigned char (*InvokeMethodFn)(
	void *obj, const char *member, int conn_type,
	QGenArg ret,
	QGenArg v0, QGenArg v1, QGenArg v2, QGenArg v3, QGenArg v4,
	QGenArg v5, QGenArg v6, QGenArg v7, QGenArg v8, QGenArg v9);

/* ---- Dynamic symbol table ---- */
typedef void (*SetAaSettingFn)(void *, unsigned char);
typedef void (*SetWifiInfoFn)(void *, const CxxString *, const AaWifiInfo *);
typedef void (*CloseBtConnFn)(void *, const CxxString *);
typedef unsigned char (*IsAapEstFn)(void *);
typedef void (*SetWifiSvcFn)(void *, unsigned char);
typedef void (*CloseTcpConnFn)(void *, unsigned char);
typedef int (*GetDevTypeFn)(void *);
typedef void (*SetDevTypeFn)(void *, int);
typedef void (*ClearDlmFn)(void *, const CxxString *, unsigned char);
typedef const CxxString *(*GetConnDevIdFn)(void *);
typedef void (*RemoveDevFn)(void *, const CxxString *);
typedef void (*ReqByeByeFn)(void *, int);
typedef void *(*CxxStrReplaceFn)(CxxString *, size_t, size_t, const char *, size_t);
typedef void (*CxxDeleteFn)(void *);

typedef struct {
	void **p_aa_main;
	void **p_dm_cb;
	SetAaSettingFn set_aa_setting;
	SetWifiInfoFn set_wifi_info;
	CloseBtConnFn close_bt_conn;
	IsAapEstFn is_aap_est;
	SetWifiSvcFn set_wifi_svc;
	CloseTcpConnFn close_tcp_conn;
	GetDevTypeFn get_dev_type;
	SetDevTypeFn set_dev_type;
	ClearDlmFn clear_dlm;
	GetConnDevIdFn get_conn_dev_id;
	RemoveDevFn remove_dev_id;
	RemoveDevFn remove_dev_rfcomm;
	ReqByeByeFn req_byebye;
	InvokeMethodFn invoke_method;
	CxxStrReplaceFn cxx_str_replace;
	CxxDeleteFn cxx_delete;
} AawSyms;

/* ---- Runtime environment from /run/iap2bt/aa.env ---- */
typedef struct {
	char ssid[128];
	char psk[128];
	char bssid[32];
	char ip[64];
	int32_t port;
	int32_t freq;
} AaEnv;

/* ---- Forwarding ring/offset buffer ---- */
typedef struct {
	unsigned char data[AAW_BUF_SIZE];
	size_t off;
	size_t len;
} FwdBuf;

static double aaw_mono_ms(void)
{
	struct timespec t;
	clock_gettime(CLOCK_MONOTONIC, &t);
	return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

/* 1 s monotonic cached hot-path flag bitmask (AAW-03 / AAW-13) */
enum {
	AAW_F_OFF            = 1u << 0,
	AAW_F_DIAG           = 1u << 1,
	AAW_F_STOCK_PING     = 1u << 2,
	AAW_F_STOCK_GST      = 1u << 3,
	AAW_F_NO_NP          = 1u << 4,
	AAW_F_NO_EV          = 1u << 5,
	AAW_F_EV_DISABLED    = 1u << 6,
	AAW_F_EV_FORCE       = 1u << 7,
	AAW_F_STOCK_UNACKED  = 1u << 8,
	AAW_F_STOCK_AUNACKED = 1u << 9,
	AAW_F_STOCK_RCVTIMEO = 1u << 10,
	AAW_F_STOCK_RCVBUF   = 1u << 11,
	AAW_F_PDK15          = 1u << 12,
	AAW_F_STOCK_ACKS     = 1u << 13,
};

static pthread_mutex_t g_aaw_flags_mu = PTHREAD_MUTEX_INITIALIZER;
static double g_aaw_flags_ms = 0.0;
static uint32_t g_aaw_flags_mask = 0;
static long g_aaw_ping_diag_ms = AAW_PING_DIAG_LOG_MS;
static int g_aaw_flags_init = 0;
static int read_small_file(const char *path, char *buf, size_t cap);

static uint32_t aaw_flags_get(void)
{
	double now = aaw_mono_ms();
	pthread_mutex_lock(&g_aaw_flags_mu);
	if (!g_aaw_flags_init || (now - g_aaw_flags_ms) >= 1000.0) {
		uint32_t m = 0;
		if (access(AAW_OFF_FLAG, F_OK) == 0 || access(AAW_CPAAC_OFF_FLAG, F_OK) == 0) m |= AAW_F_OFF;
		if (access(CPAAC_RUNDIR "/cpaac.diag", F_OK) == 0) m |= AAW_F_DIAG;
		if (access(CPAAC_RUNDIR "/aa.stock_ping", F_OK) == 0) m |= AAW_F_STOCK_PING;
		if (access(CPAAC_RUNDIR "/aa.stock_gst", F_OK) == 0) m |= AAW_F_STOCK_GST;
		if (access(CPAAC_RUNDIR "/aa.no_np", F_OK) == 0) m |= AAW_F_NO_NP;
		if (access(AAW_NO_EV_FLAG, F_OK) == 0) m |= AAW_F_NO_EV;
		if (access(AAW_EV_DISABLED_FILE, F_OK) == 0) m |= AAW_F_EV_DISABLED;
		if (access(AAW_EV_FORCE_FILE, F_OK) == 0) m |= AAW_F_EV_FORCE;
		if (access(CPAAC_RUNDIR "/aa.stock_unacked", F_OK) == 0) m |= AAW_F_STOCK_UNACKED;
		if (access(CPAAC_RUNDIR "/aa.stock_audio_unacked", F_OK) == 0) m |= AAW_F_STOCK_AUNACKED;
		if (access(CPAAC_RUNDIR "/aa.stock_rcvtimeo", F_OK) == 0) m |= AAW_F_STOCK_RCVTIMEO;
		if (access(CPAAC_RUNDIR "/aa.stock_rcvbuf", F_OK) == 0) m |= AAW_F_STOCK_RCVBUF;
		if (access(AAW_PDK15_FLAG, F_OK) == 0) m |= AAW_F_PDK15;
		if (access(CPAAC_RUNDIR "/aa.stock_acks", F_OK) == 0) m |= AAW_F_STOCK_ACKS;
		long pms = AAW_PING_DIAG_LOG_MS;
		char pbuf[32];
		if (read_small_file(AAW_PING_LOG_MS_FILE, pbuf, sizeof(pbuf)) == 0 && pbuf[0]) {
			char *endp = NULL;
			long v = strtol(pbuf, &endp, 10);
			if (endp != pbuf && v >= 20L && v <= 15000L) pms = v;
		}
		g_aaw_ping_diag_ms = pms;
		g_aaw_flags_mask = m;
		g_aaw_flags_ms = now;
		g_aaw_flags_init = 1;
	}
	uint32_t out = g_aaw_flags_mask;
	pthread_mutex_unlock(&g_aaw_flags_mu);
	return out;
}

static long aaw_ping_diag_threshold_ms(void)
{
	(void)aaw_flags_get();
	pthread_mutex_lock(&g_aaw_flags_mu);
	long v = g_aaw_ping_diag_ms;
	pthread_mutex_unlock(&g_aaw_flags_mu);
	return v;
}

static int aaw_diag_enabled(void)
{
	return (aaw_flags_get() & (AAW_F_OFF | AAW_F_DIAG)) == AAW_F_DIAG;
}

static int ptr_plausible(const void *p)
{
	uintptr_t v = (uintptr_t)p;
	return v >= 0x10000u && (v & 7u) == 0;
}

static int get_vma_prot(uintptr_t addr);
static pthread_mutex_t g_vtable_mu = PTHREAD_MUTEX_INITIALIZER;
static void aa_ev_on_disconnect(void);
static int is_aa_5288_sock(int fd);

static void trim_right(char *s)
{
	size_t n = strlen(s);
	while (n > 0 && (s[n - 1] == '\r' || s[n - 1] == '\n' || s[n - 1] == ' ' || s[n - 1] == '\t')) {
		s[--n] = '\0';
	}
}

static int read_small_file(const char *path, char *buf, size_t cap)
{
	if (!buf || cap == 0) return -1;
	buf[0] = '\0';
	int fd = open(path, O_RDONLY | O_CLOEXEC);
	if (fd < 0) return -1;
	ssize_t n = read(fd, buf, cap - 1);
	close(fd);
	if (n < 0) {
		buf[0] = '\0';
		return -1;
	}
	buf[n] = '\0';
	trim_right(buf);
	return 0;
}

static void write_status_file(const char *path, const char *content)
{
	int fd = open(path, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC | O_NOFOLLOW, 0644);
	if (fd < 0) return;
	if (content && content[0]) {
		(void)!write(fd, content, strlen(content));
	}
	(void)fchmod(fd, 0644);
	(void)fsetxattr(fd, "security.SMACK64", "*", 1, 0);
	close(fd);
}

static void cxx_str_init(const AawSyms *syms, CxxString *s, const char *cstr)
{
	s->ptr = s->u.buf;
	s->len = 0;
	s->u.buf[0] = '\0';
	if (cstr && cstr[0]) {
		syms->cxx_str_replace(s, 0, 0, cstr, strlen(cstr));
	}
}

static void cxx_str_destroy(const AawSyms *syms, CxxString *s)
{
	if (s->ptr && s->ptr != s->u.buf) {
		syms->cxx_delete(s->ptr);
	}
	s->ptr = s->u.buf;
	s->len = 0;
	s->u.buf[0] = '\0';
}

static void *get_device_manager(void *aa_main, void **p_dm_cb)
{
	if (p_dm_cb && ptr_plausible(*p_dm_cb)) {
		void *dm = *((void **)(*p_dm_cb) + 1);
		if (ptr_plausible(dm)) return dm;
	}
	if (!ptr_plausible(aa_main)) return NULL;
	void *dm = *(void **)((char *)aa_main + 0x80160);
	return ptr_plausible(dm) ? dm : NULL;
}

static void read_aa_env(AaEnv *env)
{
	memset(env, 0, sizeof(*env));
	snprintf(env->ip, sizeof(env->ip), "10.42.0.1");
	env->port = 5288;
	env->freq = 5745;

	FILE *f = fopen(AAW_ENV_FILE, "r");
	if (f) {
		char line[256];
		while (fgets(line, sizeof(line), f)) {
			trim_right(line);
			char *eq = strchr(line, '=');
			if (!eq) continue;
			*eq = '\0';
			char *k = line;
			char *v = eq + 1;
			while (*k == ' ' || *k == '\t') k++;
			trim_right(k);
			if (strcmp(k, "ssid") == 0) {
				snprintf(env->ssid, sizeof(env->ssid), "%s", v);
			} else if (strcmp(k, "psk") == 0) {
				snprintf(env->psk, sizeof(env->psk), "%s", v);
			} else if (strcmp(k, "bssid") == 0) {
				snprintf(env->bssid, sizeof(env->bssid), "%s", v);
			} else if (strcmp(k, "ip") == 0) {
				if (v[0]) snprintf(env->ip, sizeof(env->ip), "%s", v);
			} else if (strcmp(k, "port") == 0) {
				long p = strtol(v, NULL, 10);
				if (p > 0 && p <= 65535) env->port = (int32_t)p;
			} else if (strcmp(k, "freq") == 0) {
				long fr = strtol(v, NULL, 10);
				if (fr >= 2400 && fr <= 7125) env->freq = (int32_t)fr;
			}
		}
		fclose(f);
	}

	if (!env->bssid[0]) {
		(void)read_small_file("/sys/class/net/wlan0/address", env->bssid, sizeof(env->bssid));
	}
	for (size_t i = 0; env->bssid[i]; i++) {
		env->bssid[i] = (char)tolower((unsigned char)env->bssid[i]);
	}
}

static void log_wpp_frame(const char *dir, const unsigned char *buf, size_t len)
{
	if (len >= 4 && buf[2] == 0 && buf[3] >= 1 && buf[3] <= 7) {
		cpaac_log_ext("aaw: %s %zu B (WPP msg_id=%u)", dir, len, (unsigned)buf[3]);
	} else {
		cpaac_log_ext("aaw: %s %zu B", dir, len);
	}
}

static int set_nonblock(int fd)
{
	int fl = fcntl(fd, F_GETFL, 0);
	if (fl < 0) return -1;
	return fcntl(fd, F_SETFL, fl | O_NONBLOCK);
}

/* ---- Wireless Android Auto Cluster/HUD Turn-by-Turn bridge ----
 * Stock Gen5W_L AppProjection leaves CAAPCtrlCBBase::callbackNavi* as empty stubs, while
 * libreceiver-lib.so already decodes NavigationStatusEndpoint (0x8003..0x8005) and dispatches
 * through NavigationStatusCallback's vtable in liblinux-head-unit.so. We hook those 3 vtable
 * slots (self-verified against their dlsym addresses) and emit non-blocking datagrams to iap2bt
 * (/run/iap2bt/aa_nav.sock), which renders Gen3 / Classic2D CAN + ISO-TP frames via hud.rs. */
typedef void (*NavStatusCbFn)(void *self, int status);
typedef void (*NavTurnCbFn)(void *self, const CxxString *road, int turn_side, int event,
			    const CxxString *image, int turn_angle, int turn_number);
typedef void (*NavDistCbFn)(void *self, int dist_m, int time_s, int disp_e3, int unit);

static NavStatusCbFn g_orig_nav_status = NULL;
static NavTurnCbFn   g_orig_nav_turn   = NULL;
static NavDistCbFn   g_orig_nav_dist   = NULL;
static int g_nav_dummy_installed = 0;
static pthread_mutex_t g_nav_mu = PTHREAD_MUTEX_INITIALIZER;

/* Crash-proof dummy INavigationStatusServiceCB (zero hardcoded offsets).
 * Stock AppProjection never calls setInstanceINavigationStatusServiceCB, leaving
 * CAndroidAutoMain::mEnableNavigationStatusService == 0 so NavigationStatusService is omitted
 * from ServiceDiscoveryResponse. Passing this dummy instance enables the service and gives
 * CEventThread::handleOptionCallbackEvent a valid vtable if it ever dispatches to mNavStatusCB. */
static intptr_t aaw_dummy_nav_cb_noop(void) { return 0; }
static void *const g_dummy_nav_cb_vtable[32] = {
	(void *)aaw_dummy_nav_cb_noop, (void *)aaw_dummy_nav_cb_noop,
	(void *)aaw_dummy_nav_cb_noop, (void *)aaw_dummy_nav_cb_noop,
	(void *)aaw_dummy_nav_cb_noop, (void *)aaw_dummy_nav_cb_noop,
	(void *)aaw_dummy_nav_cb_noop, (void *)aaw_dummy_nav_cb_noop,
	(void *)aaw_dummy_nav_cb_noop, (void *)aaw_dummy_nav_cb_noop,
	(void *)aaw_dummy_nav_cb_noop, (void *)aaw_dummy_nav_cb_noop,
	(void *)aaw_dummy_nav_cb_noop, (void *)aaw_dummy_nav_cb_noop,
	(void *)aaw_dummy_nav_cb_noop, (void *)aaw_dummy_nav_cb_noop,
	(void *)aaw_dummy_nav_cb_noop, (void *)aaw_dummy_nav_cb_noop,
	(void *)aaw_dummy_nav_cb_noop, (void *)aaw_dummy_nav_cb_noop,
	(void *)aaw_dummy_nav_cb_noop, (void *)aaw_dummy_nav_cb_noop,
	(void *)aaw_dummy_nav_cb_noop, (void *)aaw_dummy_nav_cb_noop,
	(void *)aaw_dummy_nav_cb_noop, (void *)aaw_dummy_nav_cb_noop,
	(void *)aaw_dummy_nav_cb_noop, (void *)aaw_dummy_nav_cb_noop,
	(void *)aaw_dummy_nav_cb_noop, (void *)aaw_dummy_nav_cb_noop,
	(void *)aaw_dummy_nav_cb_noop, (void *)aaw_dummy_nav_cb_noop,
};
typedef struct {
	void *const *vptr;
} DummyNavServiceCb;
static const DummyNavServiceCb g_dummy_nav_cb = { g_dummy_nav_cb_vtable };

static void enable_nav_status_service(void *aa_main)
{
	if (!aa_main) return;
	typedef void (*SetNavCbFn)(void *, void *);
	static SetNavCbFn set_nav_cb = NULL;
	SetNavCbFn fn = __atomic_load_n(&set_nav_cb, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (SetNavCbFn)dlsym(RTLD_DEFAULT,
			"_ZN16CAndroidAutoMain37setInstanceINavigationStatusServiceCBEP26INavigationStatusServiceCB");
		if (fn) __atomic_store_n(&set_nav_cb, fn, __ATOMIC_RELEASE);
	}
	if (!fn) return;
	__atomic_store_n(&g_nav_dummy_installed, 1, __ATOMIC_RELEASE);
	fn(aa_main, (void *)&g_dummy_nav_cb);
	static int logged = 0;
	if (!__atomic_exchange_n(&logged, 1, __ATOMIC_ACQ_REL)) {
		cpaac_log_ext("aaw-nav: enabled NavigationStatusService in ServiceDiscoveryResponse");
	}
}

static void aaw_nav_send(const char *msg, size_t len)
{
	if (!msg || len == 0) return;
	struct sockaddr_un sa;
	memset(&sa, 0, sizeof(sa));
	sa.sun_family = AF_UNIX;
	snprintf(sa.sun_path, sizeof(sa.sun_path), "%s", AAW_NAV_SOCK);

	/* A socket for each message, never one that is kept: at the end of a session the car's
	 * TransportBase::abortReads() closes the pipe ends that ReadaheadThread and WriteaheadThread
	 * have closed already. A kept socket that was first opened by the "S 0" of a teardown got such
	 * a number, was closed with it, and every later message was lost until the next start. */
	pthread_mutex_lock(&g_nav_mu);
	int fd = socket(AF_UNIX, SOCK_DGRAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
	if (fd >= 0) {
		(void)fsetxattr(fd, "security.SMACK64IPIN", "*", 1, 0);
		(void)fsetxattr(fd, "security.SMACK64IPOUT", "@", 1, 0);
		(void)sendto(fd, msg, len, MSG_DONTWAIT | MSG_NOSIGNAL,
			     (const struct sockaddr *)&sa, sizeof(sa));
		close(fd);
	}
	pthread_mutex_unlock(&g_nav_mu);
}

static void aaw_nav_status_cb(void *self, int status)
{
	char pkt[48];
	int n = snprintf(pkt, sizeof(pkt), "S\t%d\n", status);
	if (n > 0) aaw_nav_send(pkt, (size_t)n);
	cpaac_log_ext("aaw-nav: status=%d", status);
	if (!__atomic_load_n(&g_nav_dummy_installed, __ATOMIC_ACQUIRE)) {
		NavStatusCbFn orig = __atomic_load_n(&g_orig_nav_status, __ATOMIC_ACQUIRE);
		if (orig) orig(self, status);
	}
}

static void aaw_nav_turn_cb(void *self, const CxxString *road, int turn_side, int event,
			    const CxxString *image, int turn_angle, int turn_number)
{
	char clean_road[192];
	size_t rlen = (road && road->ptr && road->len > 0) ? road->len : 0;
	if (rlen >= sizeof(clean_road)) rlen = sizeof(clean_road) - 1;
	for (size_t i = 0; i < rlen; i++) {
		char c = road->ptr[i];
		clean_road[i] = (c == '\t' || c == '\r' || c == '\n' || c == '\0') ? ' ' : c;
	}
	clean_road[rlen] = '\0';

	char pkt[320];
	int n = snprintf(pkt, sizeof(pkt), "T\t%d\t%d\t%d\t%d\t%s\n",
			 turn_side, event, turn_angle, turn_number, clean_road);
	if (n > 0) {
		size_t plen = (size_t)n < sizeof(pkt) ? (size_t)n : sizeof(pkt) - 1;
		aaw_nav_send(pkt, plen);
	}
	if (aaw_diag_enabled()) {
		cpaac_log_ext("aaw-nav: turn event=%d side=%d angle=%d num=%d road='%s'",
			      event, turn_side, turn_angle, turn_number, clean_road);
	} else {
		cpaac_log_ext("aaw-nav: turn event=%d side=%d angle=%d num=%d road_len=%zu",
			      event, turn_side, turn_angle, turn_number, rlen);
	}
	if (!__atomic_load_n(&g_nav_dummy_installed, __ATOMIC_ACQUIRE)) {
		NavTurnCbFn orig = __atomic_load_n(&g_orig_nav_turn, __ATOMIC_ACQUIRE);
		if (orig) orig(self, road, turn_side, event, image, turn_angle, turn_number);
	}
}

static void aaw_nav_dist_cb(void *self, int dist_m, int time_s, int disp_e3, int unit)
{
	char pkt[128];
	int n = snprintf(pkt, sizeof(pkt), "D\t%d\t%d\t%d\t%d\n",
			 dist_m, time_s, disp_e3, unit);
	if (n > 0) aaw_nav_send(pkt, (size_t)n);
	if (!__atomic_load_n(&g_nav_dummy_installed, __ATOMIC_ACQUIRE)) {
		NavDistCbFn orig = __atomic_load_n(&g_orig_nav_dist, __ATOMIC_ACQUIRE);
		if (orig) orig(self, dist_m, time_s, disp_e3, unit);
	}
}

static void install_nav_vtable_hooks(void)
{
	static int installed = 0;
	if (__atomic_load_n(&installed, __ATOMIC_ACQUIRE)) return;

	pthread_mutex_lock(&g_vtable_mu);
	if (__atomic_load_n(&installed, __ATOMIC_RELAXED)) {
		pthread_mutex_unlock(&g_vtable_mu);
		return;
	}

	void **vtv = (void **)dlsym(RTLD_DEFAULT, "_ZTV24NavigationStatusCallback");
	void *fn_st = dlsym(RTLD_DEFAULT, "_ZN24NavigationStatusCallback24navigationStatusCallbackEi");
	void *fn_tn = dlsym(RTLD_DEFAULT, "_ZN24NavigationStatusCallback26navigationNextTurnCallbackERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEiiS7_ii");
	void *fn_ds = dlsym(RTLD_DEFAULT, "_ZN24NavigationStatusCallback34navigationNextTurnDistanceCallbackEiii45NavigationNextTurnDistanceEvent_DistanceUnits");
	if (!vtv || !fn_st || !fn_tn || !fn_ds) {
		pthread_mutex_unlock(&g_vtable_mu);
		cpaac_log_ext("aaw-nav: NavigationStatusCallback symbols unavailable (vtv=%p st=%p tn=%p ds=%p)",
			      (void *)vtv, fn_st, fn_tn, fn_ds);
		return;
	}
	if (vtv[4] != fn_st || vtv[5] != fn_tn || vtv[6] != fn_ds) {
		pthread_mutex_unlock(&g_vtable_mu);
		cpaac_log_ext("aaw-nav: vtable layout mismatch ([4]=%p [5]=%p [6]=%p) - left stock",
			      vtv[4], vtv[5], vtv[6]);
		return;
	}

	long psize = sysconf(_SC_PAGESIZE);
	if (psize <= 0) psize = 4096;
	uintptr_t mask = ~(uintptr_t)(psize - 1);
	uintptr_t p0 = (uintptr_t)&vtv[4] & mask;
	uintptr_t p1 = ((uintptr_t)(&vtv[7]) + (uintptr_t)psize - 1) & mask;
	int orig_prot = get_vma_prot((uintptr_t)&vtv[4]);
	int need_mprot = (orig_prot < 0 || !(orig_prot & PROT_WRITE));
	if (need_mprot && mprotect((void *)p0, (size_t)(p1 - p0), PROT_READ | PROT_WRITE) != 0) {
		pthread_mutex_unlock(&g_vtable_mu);
		cpaac_log_ext("aaw-nav: mprotect RW failed (errno=%d)", errno);
		return;
	}
	__atomic_store_n(&g_orig_nav_status, (NavStatusCbFn)fn_st, __ATOMIC_RELEASE);
	__atomic_store_n(&g_orig_nav_turn,   (NavTurnCbFn)fn_tn,   __ATOMIC_RELEASE);
	__atomic_store_n(&g_orig_nav_dist,   (NavDistCbFn)fn_ds,   __ATOMIC_RELEASE);
	vtv[4] = (void *)aaw_nav_status_cb;
	vtv[5] = (void *)aaw_nav_turn_cb;
	vtv[6] = (void *)aaw_nav_dist_cb;
	if (need_mprot) {
		(void)mprotect((void *)p0, (size_t)(p1 - p0), orig_prot >= 0 ? orig_prot : PROT_READ);
	}
	__atomic_store_n(&installed, 1, __ATOMIC_RELEASE);
	pthread_mutex_unlock(&g_vtable_mu);
	cpaac_log_ext("aaw-nav: hooked NavigationStatusCallback vtable for Wireless AA Cluster/HUD TBT");
}

/* ---- Wireless Android Auto Cluster "Now Playing" bridge ----
 * Stock Gen5W_L AppProjection already implements CAAPCtrlCBBase::callbackMediaMetadata (0x9b540)
 * and CAAPNotifyFuncBase::sendClusterDataProgress (0x9f700 -> E_CLUSTER_OP_STATE=2 + 0x46F Artist
 * ISO-TP + 0x4F4 Song Title ISO-TP), plus split-screen metadata and AA-AlbumArt saving.
 * However, sendClusterDataProgress / sendCanArtistTpMessage / sendCanTpMessage drop all cluster
 * updates whenever CAAPNotifyFuncBase::mbClusterUpdate (+0x10) is 0, and stock AppProjection:
 *   1. Only sets mbClusterUpdate = 1 inside AvModeStateAndroidAuto() after AudioManager's async
 *      onAMReceiveAudioConnect(1, 0x4D), which often arrives AFTER GAL delivers initial Wi-Fi
 *      MediaPlaybackMetadata (or never fires when media resumes after a call / source switch / A2DP).
 *   2. Never emits sigClusterTrackInfoUpdate() from callbackMediaPlaybackStatus() when playback
 *      transitions PAUSED/STOPPED -> PLAYING (2) for already-cached track metadata.
 *
 * We hook MediaPlaybackStatusCallback's 2 vtable slots in liblinux-head-unit.so (self-verified
 * against their dlsym addresses, zero hardcoded AppProjection offsets):
 *   - While Wireless AA is active and state == PLAYING (2), we queue CAAPCtrlBase::sigSetClusterUpdate(true, false)
 *     on Qt's FIFO main-thread queue BEFORE forwarding to stock EventMessage::push, guaranteeing
 *     mbClusterUpdate == 1 before CEventThread's native sigClusterTrackInfoUpdate() executes, while
 *     leaving cluster display untouched (e.g. FM/DAB radio) whenever AA media is PAUSED/STOPPED.
 *   - When state transitions != 2 -> PLAYING (2) with already-received track metadata (or metadata
 *     arrived first at session start), we arm a 220 ms coalesced refresh so aaw_thread emits
 *     sigClusterTrackInfoUpdate() once if no fresh metadata packet superseded it.
 * Opt-out marker for A/B testing: /run/iap2bt/aa.no_np. */

#define AA_MEDIA_STATE_STOPPED 1u
#define AA_MEDIA_STATE_PLAYING 2u
#define AA_MEDIA_STATE_PAUSED  3u

typedef struct {
	uint32_t  state;            /* +0x00: 1=STOPPED, 2=PLAYING, 3=PAUSED */
	uint32_t  _pad0;            /* +0x04 */
	CxxString media_source;     /* +0x08: e.g. "Spotify", "YouTube Music" */
	uint32_t  playback_seconds; /* +0x28 */
	uint8_t   shuffle;          /* +0x2c */
	uint8_t   repeat;           /* +0x2d */
	uint8_t   repeat_one;       /* +0x2e */
	uint8_t   _pad1;            /* +0x2f */
} AaMediaPlaybackStatus;
_Static_assert(offsetof(AaMediaPlaybackStatus, media_source) == 0x08, "AaMediaPlaybackStatus media_source offset");
_Static_assert(offsetof(AaMediaPlaybackStatus, playback_seconds) == 0x28, "AaMediaPlaybackStatus playback_seconds offset");

typedef struct {
	CxxString song;             /* +0x00 */
	CxxString album;            /* +0x20 */
	CxxString artist;           /* +0x40 */
	CxxString album_art;        /* +0x60: raw PNG/JPEG bytes */
	CxxString playlist;         /* +0x80 */
	uint32_t  duration_seconds; /* +0xa0 */
	int32_t   rating;           /* +0xa4 */
} AaMediaPlaybackMetadata;
_Static_assert(offsetof(AaMediaPlaybackMetadata, artist) == 0x40, "AaMediaPlaybackMetadata artist offset");
_Static_assert(offsetof(AaMediaPlaybackMetadata, duration_seconds) == 0xa0, "AaMediaPlaybackMetadata duration_seconds offset");
_Static_assert(offsetof(AaMediaPlaybackMetadata, rating) == 0xa4, "AaMediaPlaybackMetadata rating offset");

typedef void (*MediaStatusCbFn)(void *self, const AaMediaPlaybackStatus *st);
typedef void (*MediaMetaCbFn)(void *self, const AaMediaPlaybackMetadata *md);

static MediaStatusCbFn g_orig_media_status = NULL;
static MediaMetaCbFn   g_orig_media_meta   = NULL;
static InvokeMethodFn  g_np_invoke_method  = NULL;
static pthread_mutex_t g_np_mu = PTHREAD_MUTEX_INITIALIZER;
static uint32_t g_np_media_state = 0;
static int      g_np_have_song = 0;
static int      g_np_cluster_forced_on = 0;
static double   g_np_refresh_at_ms = 0.0;
static double   g_np_reassert_at_ms = 0.0;
static char     g_np_last_app[64] = "";
static char     g_np_last_sig[256] = "";

static int aaw_np_wireless_active(void)
{
	if (!__atomic_load_n(&g_aaw_hooks_active, __ATOMIC_ACQUIRE)) return 0;
	if (aaw_flags_get() & (AAW_F_OFF | AAW_F_NO_NP)) return 0;
	if (__atomic_load_n(&g_aa_tcp_fd, __ATOMIC_ACQUIRE) >= 0) return 1;
	return access(AAW_ACTIVE_FILE, F_OK) == 0;
}

static InvokeMethodFn aaw_get_invoke_method(void)
{
	InvokeMethodFn fn = __atomic_load_n(&g_np_invoke_method, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (InvokeMethodFn)dlsym(RTLD_DEFAULT,
			"_ZN11QMetaObject12invokeMethodEP7QObjectPKcN2Qt14ConnectionTypeE22QGenericReturnArgument16QGenericArgumentS7_S7_S7_S7_S7_S7_S7_S7_S7_");
		if (fn) __atomic_store_n(&g_np_invoke_method, fn, __ATOMIC_RELEASE);
	}
	return fn;
}

static int aaw_invoke_set_cluster_update(int on, int must_clear)
{
	void *caap = __atomic_load_n(&g_caap_ctrl, __ATOMIC_ACQUIRE);
	InvokeMethodFn fn = aaw_get_invoke_method();
	if (!caap || !fn) return 0;
	unsigned char b_on = on ? 1u : 0u;
	unsigned char b_clear = must_clear ? 1u : 0u;
	QGenArg z = { NULL, NULL };
	QGenArg a0 = { &b_on, "bool" };
	QGenArg a1 = { &b_clear, "bool" };
	return fn(caap, "sigSetClusterUpdate", 2 /* Qt::QueuedConnection */,
		  z, a0, a1, z, z, z, z, z, z, z, z) != 0;
}

static int aaw_invoke_cluster_track_update(void)
{
	void *caap = __atomic_load_n(&g_caap_ctrl, __ATOMIC_ACQUIRE);
	InvokeMethodFn fn = aaw_get_invoke_method();
	if (!caap || !fn) return 0;
	QGenArg z = { NULL, NULL };
	return fn(caap, "sigClusterTrackInfoUpdate", 2 /* Qt::QueuedConnection */,
		  z, z, z, z, z, z, z, z, z, z, z) != 0;
}

static void sanitize_cxx_str(const CxxString *s, char *out, size_t cap)
{
	if (!out || cap == 0) return;
	size_t n = (s && s->ptr && s->len > 0) ? s->len : 0;
	if (n >= cap) n = cap - 1;
	for (size_t i = 0; i < n; i++) {
		unsigned char c = (unsigned char)s->ptr[i];
		out[i] = (c < 0x20u || c == 0x7fu) ? ' ' : (char)c;
	}
	out[n] = '\0';
}

static void aaw_media_status_cb(void *self, const AaMediaPlaybackStatus *st)
{
	MediaStatusCbFn orig = __atomic_load_n(&g_orig_media_status, __ATOMIC_ACQUIRE);
	if (st && aaw_np_wireless_active()) {
		char app[64];
		sanitize_cxx_str(&st->media_source, app, sizeof(app));
		uint32_t state = st->state;
		int do_arm_cluster = 0;
		int log_change = 0;

		pthread_mutex_lock(&g_np_mu);
		uint32_t prev_state = g_np_media_state;
		if (state != prev_state || strcmp(app, g_np_last_app) != 0) {
			g_np_media_state = state;
			snprintf(g_np_last_app, sizeof(g_np_last_app), "%s", app);
			log_change = 1;
		}
		if (state == AA_MEDIA_STATE_PLAYING) {
			if (prev_state != AA_MEDIA_STATE_PLAYING || !g_np_cluster_forced_on) {
				do_arm_cluster = 1;
				g_np_cluster_forced_on = 1;
				double now_ms = aaw_mono_ms();
				g_np_reassert_at_ms = now_ms + 1500.0;
				if (g_np_have_song) {
					g_np_refresh_at_ms = now_ms + 220.0;
				}
			}
		} else if (prev_state == AA_MEDIA_STATE_PLAYING) {
			g_np_refresh_at_ms = 0.0;
			g_np_reassert_at_ms = 0.0;
		}
		pthread_mutex_unlock(&g_np_mu);

		if (do_arm_cluster) {
			(void)aaw_invoke_set_cluster_update(1, 0);
		}
		if (log_change) {
			char pkt[96];
			int n = snprintf(pkt, sizeof(pkt), "M\t%u\t%s\n", (unsigned)state, app);
			if (n > 0) aaw_nav_send(pkt, (size_t)n);	/* for "pause on mute" */
			cpaac_log_ext("aaw-np: status=%u app='%s' pos=%us",
				      (unsigned)state, app, (unsigned)st->playback_seconds);
		}
	}
	if (orig) orig(self, st);
}

static void aaw_media_meta_cb(void *self, const AaMediaPlaybackMetadata *md)
{
	MediaMetaCbFn orig = __atomic_load_n(&g_orig_media_meta, __ATOMIC_ACQUIRE);
	if (md && aaw_np_wireless_active()) {
		char song[96], artist[80], album[80];
		sanitize_cxx_str(&md->song, song, sizeof(song));
		sanitize_cxx_str(&md->artist, artist, sizeof(artist));
		sanitize_cxx_str(&md->album, album, sizeof(album));
		size_t art_len = (md->album_art.ptr && md->album_art.len > 0) ? md->album_art.len : 0;
		int have_song = (song[0] != '\0' || artist[0] != '\0' || album[0] != '\0');

		char sig[256];
		snprintf(sig, sizeof(sig), "%s|%s|%s|%u",
			 song, artist, album, (unsigned)md->duration_seconds);

		int do_arm_cluster = 0;
		int log_change = 0;
		pthread_mutex_lock(&g_np_mu);
		g_np_have_song = have_song;
		/* Native callbackMediaMetadata emits sigClusterTrackInfoUpdate after writing AAPSTATE,
		 * so cancel any pending status-triggered refresh to avoid overlapping MICOM ISO-TP timers. */
		if (have_song) {
			g_np_refresh_at_ms = 0.0;
		}
		if (strcmp(sig, g_np_last_sig) != 0) {
			snprintf(g_np_last_sig, sizeof(g_np_last_sig), "%s", sig);
			log_change = have_song;
		}
		if (have_song && g_np_media_state == AA_MEDIA_STATE_PLAYING &&
		    (log_change || !g_np_cluster_forced_on)) {
			do_arm_cluster = 1;
			g_np_cluster_forced_on = 1;
		}
		pthread_mutex_unlock(&g_np_mu);

		/* Post sigSetClusterUpdate(true, false) to Qt's FIFO queue BEFORE orig() pushes 0xd0
		 * to CEventThread so mbClusterUpdate is guaranteed 1 when sendClusterDataProgress runs. */
		if (do_arm_cluster) {
			(void)aaw_invoke_set_cluster_update(1, 0);
		}
		if (log_change) {
			if (aaw_diag_enabled()) {
				cpaac_log_ext("aaw-np: track title='%s' artist='%s' album='%s' dur=%us art=%zuB",
					      song, artist, album, (unsigned)md->duration_seconds, art_len);
			} else {
				cpaac_log_ext("aaw-np: track title_len=%zu artist_len=%zu album_len=%zu dur=%us art=%zuB",
					      strlen(song), strlen(artist), strlen(album), (unsigned)md->duration_seconds, art_len);
			}
		}
	}
	if (orig) orig(self, md);
}

static void aaw_np_poll_refresh(double now_ms)
{
	int fire_refresh = 0;
	int fire_reassert = 0;
	pthread_mutex_lock(&g_np_mu);
	if (g_np_refresh_at_ms > 0.0 && now_ms >= g_np_refresh_at_ms) {
		g_np_refresh_at_ms = 0.0;
		if (g_np_media_state == AA_MEDIA_STATE_PLAYING && g_np_have_song) {
			g_np_cluster_forced_on = 1;
			fire_refresh = 1;
		}
	}
	if (g_np_reassert_at_ms > 0.0 && now_ms >= g_np_reassert_at_ms) {
		g_np_reassert_at_ms = 0.0;
		if (g_np_media_state == AA_MEDIA_STATE_PLAYING) {
			g_np_cluster_forced_on = 1;
			fire_reassert = 1;
		}
	}
	pthread_mutex_unlock(&g_np_mu);

	if (!aaw_np_wireless_active()) return;
	if (fire_refresh) {
		(void)aaw_invoke_set_cluster_update(1, 0);
		int ok = aaw_invoke_cluster_track_update();
		cpaac_log_ext("aaw-np: refreshed cluster Now Playing on PLAYING transition (queued=%d)", ok);
	} else if (fire_reassert) {
		(void)aaw_invoke_set_cluster_update(1, 0);
	}
}

static void aaw_np_on_disconnect(void)
{
	int need_clear = 0;
	pthread_mutex_lock(&g_np_mu);
	int had_state = g_np_media_state != 0;
	need_clear = g_np_cluster_forced_on;
	g_np_media_state = 0;
	g_np_have_song = 0;
	g_np_cluster_forced_on = 0;
	g_np_refresh_at_ms = 0.0;
	g_np_reassert_at_ms = 0.0;
	g_np_last_app[0] = '\0';
	g_np_last_sig[0] = '\0';
	pthread_mutex_unlock(&g_np_mu);

	if (had_state) aaw_nav_send("M\t0\n", 4);
	if (need_clear) {
		(void)aaw_invoke_set_cluster_update(0, 1);
	}
}

static void install_media_vtable_hooks(void)
{
	static int installed = 0;
	if (__atomic_load_n(&installed, __ATOMIC_ACQUIRE)) return;

	pthread_mutex_lock(&g_vtable_mu);
	if (__atomic_load_n(&installed, __ATOMIC_RELAXED)) {
		pthread_mutex_unlock(&g_vtable_mu);
		return;
	}

	void **vtv = (void **)dlsym(RTLD_DEFAULT, "_ZTV27MediaPlaybackStatusCallback");
	void *fn_st = dlsym(RTLD_DEFAULT,
		"_ZN27MediaPlaybackStatusCallback27mediaPlaybackStatusCallbackERK25MediaPlaybackStatusStruct");
	void *fn_md = dlsym(RTLD_DEFAULT,
		"_ZN27MediaPlaybackStatusCallback29mediaPlaybackMetadataCallbackERK27MediaPlaybackMetadataStruct");
	if (!vtv || !fn_st || !fn_md) {
		pthread_mutex_unlock(&g_vtable_mu);
		cpaac_log_ext("aaw-np: MediaPlaybackStatusCallback symbols unavailable (vtv=%p st=%p md=%p)",
			      (void *)vtv, fn_st, fn_md);
		return;
	}
	if (vtv[4] != fn_st || vtv[5] != fn_md) {
		pthread_mutex_unlock(&g_vtable_mu);
		cpaac_log_ext("aaw-np: vtable layout mismatch ([4]=%p [5]=%p) - left stock",
			      vtv[4], vtv[5]);
		return;
	}

	long psize = sysconf(_SC_PAGESIZE);
	if (psize <= 0) psize = 4096;
	uintptr_t mask = ~(uintptr_t)(psize - 1);
	uintptr_t p0 = (uintptr_t)&vtv[4] & mask;
	uintptr_t p1 = ((uintptr_t)(&vtv[6]) + (uintptr_t)psize - 1) & mask;
	int orig_prot = get_vma_prot((uintptr_t)&vtv[4]);
	int need_mprot = (orig_prot < 0 || !(orig_prot & PROT_WRITE));
	if (need_mprot && mprotect((void *)p0, (size_t)(p1 - p0), PROT_READ | PROT_WRITE) != 0) {
		pthread_mutex_unlock(&g_vtable_mu);
		cpaac_log_ext("aaw-np: mprotect RW failed (errno=%d)", errno);
		return;
	}
	__atomic_store_n(&g_orig_media_status, (MediaStatusCbFn)fn_st, __ATOMIC_RELEASE);
	__atomic_store_n(&g_orig_media_meta,   (MediaMetaCbFn)fn_md,   __ATOMIC_RELEASE);
	vtv[4] = (void *)aaw_media_status_cb;
	vtv[5] = (void *)aaw_media_meta_cb;
	if (need_mprot) {
		(void)mprotect((void *)p0, (size_t)(p1 - p0), orig_prot >= 0 ? orig_prot : PROT_READ);
	}
	__atomic_store_n(&installed, 1, __ATOMIC_RELEASE);
	pthread_mutex_unlock(&g_vtable_mu);
	cpaac_log_ext("aaw-np: hooked MediaPlaybackStatusCallback vtable for Wireless AA Cluster Now Playing");
}

static int is_aa_5288_sock(int fd)
{
	if (fd < 0) return 0;
	struct sockaddr_storage local, peer;
	socklen_t llen = sizeof(local), plen = sizeof(peer);
	int stype = 0;
	socklen_t slen = sizeof(stype);
	if (getsockname(fd, (struct sockaddr *)&local, &llen) != 0) return 0;
	if (local.ss_family != AF_INET && local.ss_family != AF_INET6) return 0;
	if (getsockopt(fd, SOL_SOCKET, SO_TYPE, &stype, &slen) != 0 || stype != SOCK_STREAM) return 0;
	uint16_t lport = (local.ss_family == AF_INET)
		? ntohs(((struct sockaddr_in *)&local)->sin_port)
		: ntohs(((struct sockaddr_in6 *)&local)->sin6_port);
	if (lport != 5288) return 0;
	if (getpeername(fd, (struct sockaddr *)&peer, &plen) != 0) return 0;
	return 1;
}

static void aaw_ack_reset_all(void);

/* Purge any active/stale TCP :5288 client + server and DeviceListManager entries (both by the
 * phone's real mDeviceId and by the /dev/pts/N rfcommSocketPath) so isPossibleWirelessStart()
 * always returns true on the very next reconnect or CP->AA switch-back. */
static void reset_aa_dlm_and_tcp(const AawSyms *syms, void *aa_main, const char *rfcomm_path, int wait_gal_stop)
{
	aaw_ack_reset_all();
	if (wait_gal_stop && aa_main && syms->req_byebye &&
	    syms->is_aap_est && syms->is_aap_est(aa_main) != 0) {
		syms->req_byebye(aa_main, 2 /* DEVICE_SWITCH */);
		for (int w = 0; w < 30 && syms->is_aap_est(aa_main) != 0; w++) {
			usleep(20000);
		}
	}
	int tfd = __atomic_exchange_n(&g_aa_tcp_fd, -1, __ATOMIC_ACQ_REL);
	if (tfd >= 0 && is_aa_5288_sock(tfd)) {
		(void)shutdown(tfd, SHUT_RDWR);
	}

	int have_path = (rfcomm_path && rfcomm_path[0] != '\0');
	CxxString path_cxx;
	if (have_path) {
		cxx_str_init(syms, &path_cxx, rfcomm_path);
		if (syms->close_bt_conn) {
			syms->close_bt_conn(aa_main, &path_cxx);
		}
	}

	void *dm = get_device_manager(aa_main, syms->p_dm_cb);
	if (dm) {
		/* Wait up to 2.5 s for GAL's reader thread to notice SHUT_RDWR / ByeBye and run
		 * DeviceManager::disconnectDevice() BEFORE we clear DeviceListManager; otherwise
		 * disconnectDevice() sees an empty connectedDeviceId and skips setDeviceType(NONE=2). */
		if (wait_gal_stop) {
			for (int w = 0; w < 125; w++) {
				int est_now = (syms->is_aap_est && syms->is_aap_est(aa_main) != 0);
				int dt_now = syms->get_dev_type ? syms->get_dev_type(dm) : AA_DEV_TYPE_NONE;
				if (!est_now && dt_now != AA_DEV_TYPE_WIFI) break;
				usleep(20000);
			}
		}
		if (syms->close_tcp_conn && *(void **)((char *)dm + 0x30) != NULL) {
			syms->close_tcp_conn(dm, 1);
		}
		void *dlm = *(void **)((char *)dm + 0x40);
		char saved_dev_id[128] = "";
		if (dlm && syms->get_conn_dev_id) {
			const CxxString *cid = syms->get_conn_dev_id(dlm);
			if (cid && cid->ptr && cid->len > 0 && cid->len < sizeof(saved_dev_id)) {
				memcpy(saved_dev_id, cid->ptr, cid->len);
				saved_dev_id[cid->len] = '\0';
			}
		}
		if (saved_dev_id[0] != '\0') {
			CxxString id_cxx;
			cxx_str_init(syms, &id_cxx, saved_dev_id);
			if (syms->clear_dlm) syms->clear_dlm(dm, &id_cxx, 0);
			if (dlm && syms->remove_dev_id) syms->remove_dev_id(dlm, &id_cxx);
			cxx_str_destroy(syms, &id_cxx);
		} else if (have_path && syms->clear_dlm) {
			syms->clear_dlm(dm, &path_cxx, 0);
		}
		if (dlm && syms->remove_dev_rfcomm && have_path) {
			syms->remove_dev_rfcomm(dlm, &path_cxx);
		}
		/* Guarantee mDeviceType is restored from WIFI(1) to NONE(2) so subsequent Wireless AA
		 * (:5288 setAcquirementDeviceType(1)) and physical Wired USB AA (setAcquirementDeviceType(0))
		 * can never wedge on getDeviceType() != DEVICE_TYPE_NONE(2). Never overwrite USB(0). */
		if (syms->get_dev_type && syms->set_dev_type &&
		    syms->get_dev_type(dm) == AA_DEV_TYPE_WIFI) {
			cpaac_log_ext("aaw: resetting stale DeviceManager mDeviceType WIFI(1) -> NONE(2)");
			syms->set_dev_type(dm, AA_DEV_TYPE_NONE);
		}
	}

	if (have_path) {
		cxx_str_destroy(syms, &path_cxx);
	}
	aaw_nav_send("S\t0\n", 4);
	aaw_np_on_disconnect();
	aa_ev_on_disconnect();
}

static void teardown_pty(const AawSyms *syms, void *aa_main,
			 int *rfcomm_fd, int *pty_m, char *pty_path, size_t pty_path_cap,
			 int *was_established, double *handover_deadline_ms,
			 FwdBuf *pty_to_bt, FwdBuf *bt_to_pty)
{
	if (*rfcomm_fd >= 0) {
		close(*rfcomm_fd);
		*rfcomm_fd = -1;
	}
	int had_est = *was_established;
	if (had_est) {
		aaw_nav_send("S\t0\n", 4);
	}
	reset_aa_dlm_and_tcp(syms, aa_main, pty_path, had_est);
	if (*pty_m >= 0) {
		close(*pty_m);
		*pty_m = -1;
	}
	if (pty_path_cap > 0) pty_path[0] = '\0';
	*was_established = 0;
	*handover_deadline_ms = 0.0;
	__atomic_store_n(&g_aa_sdr_has_1080p, -1, __ATOMIC_RELEASE);
	pty_to_bt->off = pty_to_bt->len = 0;
	bt_to_pty->off = bt_to_pty->len = 0;
	unlink(AAW_ACTIVE_FILE);
	unlink(AAW_RX_SEQ_FILE);
	unlink(AAW_HANDOVER_FILE);
}

static uint64_t g_aam_deinit_gen;
static uint64_t g_aam_deinit_done_gen;
static uint64_t g_aam_deinit_ms;
static uint64_t g_own_deinit_gen;	/* the deinit() that our own teardown brings, only for the AA thread */
static double   g_own_deinit_ms;

/* Our ByeBye makes the car call deinit() too, but then it keeps CAndroidAutoMain for the next session (IONIQ 6,
 * 2026-12-31). A driver profile switch comes without our ByeBye and may free it. */
static int aaw_own_deinit_done(uint64_t gen)
{
	return gen == g_own_deinit_gen &&
	       __atomic_load_n(&g_aam_deinit_done_gen, __ATOMIC_ACQUIRE) == gen &&
	       (double)__atomic_load_n(&g_aam_deinit_ms, __ATOMIC_ACQUIRE) - g_own_deinit_ms < 5000.0;
}

static int force_teardown_aa(const AawSyms *syms, void *aa_main,
			     int *rfcomm_fd, int *pty_m, char *pty_path, size_t pty_path_cap,
			     int *was_established, double *handover_deadline_ms,
			     FwdBuf *pty_to_bt, FwdBuf *bt_to_pty)
{
	int est = (syms->is_aap_est && syms->is_aap_est(aa_main) != 0);
	int tracked_fd = __atomic_load_n(&g_aa_tcp_fd, __ATOMIC_ACQUIRE);
	void *dm = get_device_manager(aa_main, syms->p_dm_cb);
	int dev_type = (dm && syms->get_dev_type) ? syms->get_dev_type(dm) : AA_DEV_TYPE_NONE;
	if (dev_type == AA_DEV_TYPE_USB && *pty_m < 0 && *rfcomm_fd < 0 && tracked_fd < 0) {
		cpaac_log_ext("aaw: force_teardown_aa: wired USB AA active - leaving untouched");
		return 0;
	}
	void *dlm = dm ? *(void **)((char *)dm + 0x40) : NULL;
	const CxxString *cid = (dlm && syms->get_conn_dev_id) ? syms->get_conn_dev_id(dlm) : NULL;
	int have_dlm_id = (cid && cid->ptr && cid->len > 0);
	if (!est && !*was_established && *pty_m < 0 && *rfcomm_fd < 0 && tracked_fd < 0 && !have_dlm_id) {
		unlink(AAW_ACTIVE_FILE);
		unlink(AAW_RX_SEQ_FILE);
		unlink(AAW_HANDOVER_FILE);
		return 0;
	}

	cpaac_log_ext("aaw: force_teardown_aa (est=%d was_est=%d pty=%d rfcomm=%d tcp_fd=%d dlm_id=%d)",
		      est, *was_established, *pty_m, *rfcomm_fd, tracked_fd, have_dlm_id);

	if (est && syms->req_byebye) {
		g_own_deinit_gen = __atomic_load_n(&g_aam_deinit_gen, __ATOMIC_ACQUIRE) + 1;
		g_own_deinit_ms = aaw_mono_ms();
		syms->req_byebye(aa_main, 2 /* DEVICE_SWITCH */);
		for (int w = 0; w < 30; w++) {
			usleep(20000);
			if (!syms->is_aap_est || !syms->is_aap_est(aa_main)) {
				est = 0;
				break;
			}
		}
	}

	*was_established = 1;
	teardown_pty(syms, aa_main, rfcomm_fd, pty_m, pty_path, pty_path_cap,
		     was_established, handover_deadline_ms, pty_to_bt, bt_to_pty);

	if (syms->is_aap_est) {
		for (int w = 0; w < 50 && syms->is_aap_est(aa_main) != 0; w++) {
			usleep(20000);
		}
	}
	if (dm && syms->get_dev_type && syms->set_dev_type &&
	    (!syms->is_aap_est || !syms->is_aap_est(aa_main)) &&
	    syms->get_dev_type(dm) == AA_DEV_TYPE_WIFI) {
		syms->set_dev_type(dm, AA_DEV_TYPE_NONE);
	}
	unlink(AAW_ACTIVE_FILE);
	unlink(AAW_RX_SEQ_FILE);
	return 1;
}

static int wired_aa_active(const AawSyms *syms, void *aa_main)
{
	if (!syms->is_aap_est || !syms->get_dev_type || !syms->is_aap_est(aa_main)) return 0;
	void *dm = get_device_manager(aa_main, syms->p_dm_cb);
	return dm && syms->get_dev_type(dm) == AA_DEV_TYPE_USB;
}

/* The teardown of a wireless session tells iap2bt that the guidance is over. With a cable there is no teardown here:
 * without this the last arrow stays in the cluster until its 10 minute limit. Two polls, so that a flicker is no end. */
static void wired_aa_watch(const AawSyms *syms, void *aa_main, int *seen, int *gone)
{
	if (wired_aa_active(syms, aa_main)) {
		*seen = 1;
		*gone = 0;
	} else if (*seen && !(syms->is_aap_est && syms->is_aap_est(aa_main)) && ++*gone >= 2) {
		cpaac_log_ext("aaw: Android Auto over the cable has ended");
		aaw_nav_send("S\t0\n", 4);
		*seen = *gone = 0;
	}
}

static void write_aa_rx_seq(int *rx_fd, uint64_t *rx_seq)
{
	if (*rx_fd < 0) {
		int fd = open(AAW_RX_SEQ_FILE, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC | O_NOFOLLOW, 0644);
		if (fd < 0) return;
		(void)fchmod(fd, 0644);
		(void)fsetxattr(fd, "security.SMACK64", "*", 1, 0);
		*rx_fd = fd;
	}
	uint64_t next = ++(*rx_seq);
	(void)!pwrite(*rx_fd, &next, sizeof(next), 0);
}

static void close_aa_rx_seq(int *rx_fd)
{
	if (*rx_fd >= 0) {
		close(*rx_fd);
		*rx_fd = -1;
	}
	unlink(AAW_RX_SEQ_FILE);
}

typedef int (*SetsockoptFn)(int, int, int, const void *, socklen_t);
static SetsockoptFn real_setsockopt_fn(void);

static void format_aa_tcp_info(int tfd, char *out, size_t cap)
{
	if (!out || cap == 0) return;
	out[0] = '\0';
#ifdef TCP_INFO
	if (tfd >= 0 && is_aa_5288_sock(tfd)) {
		struct tcp_info ti;
		memset(&ti, 0, sizeof(ti));
		socklen_t tilen = sizeof(ti);
		if (getsockopt(tfd, IPPROTO_TCP, TCP_INFO, &ti, &tilen) == 0 &&
		    tilen >= offsetof(struct tcp_info, tcpi_total_retrans) + sizeof(uint32_t)) {
			snprintf(out, cap,
				 " [retrans=%u total_retrans=%u lost=%u sacked=%u unacked=%u backoff=%u rto_ms=%u srtt_ms=%u rttvar_ms=%u cwnd=%u last_data_rx_ms=%u last_ack_rx_ms=%u]",
				 (unsigned)ti.tcpi_retransmits, (unsigned)ti.tcpi_total_retrans,
				 (unsigned)ti.tcpi_lost, (unsigned)ti.tcpi_sacked,
				 (unsigned)ti.tcpi_unacked, (unsigned)ti.tcpi_backoff,
				 (unsigned)(ti.tcpi_rto / 1000u), (unsigned)(ti.tcpi_rtt / 1000u),
				 (unsigned)(ti.tcpi_rttvar / 1000u), (unsigned)ti.tcpi_snd_cwnd,
				 (unsigned)ti.tcpi_last_data_recv, (unsigned)ti.tcpi_last_ack_recv);
		}
	}
#else
	(void)tfd;
#endif
}

static void aap_note_wifi_stall(void);
static void aaw_ack_flush_idle(double now_ms);

/* Query kernel TCP_INFO on :5288 to detect Wi-Fi off-channel scan stalls or TX queue pressure.
 * Hold outbound ACK flushes as soon as >= 1 segment is unacked or retransmitting so 1 in-flight ACK
 * + 1..2 PeriodicPing/control frames stays < 4 (packets_out < 4 keeps Linux 4.1 TCP_THIN_LINEAR_TIMEOUTS
 * active across the entire scan instead of triggering exponential backoff from retransmit #1). */
static int aaw_tcp_tx_busy(int fd)
{
#ifdef TCP_INFO
	if (fd < 0) return 0;
	struct tcp_info ti;
	memset(&ti, 0, sizeof(ti));
	socklen_t tilen = sizeof(ti);
	if (getsockopt(fd, IPPROTO_TCP, TCP_INFO, &ti, &tilen) == 0 &&
	    tilen >= offsetof(struct tcp_info, tcpi_retrans) + sizeof(uint32_t)) {
		return (ti.tcpi_unacked >= 1u || ti.tcpi_retrans > 0u || ti.tcpi_retransmits > 0u) ? 1 : 0;
	}
#else
	(void)fd;
#endif
	return 0;
}

static int aaw_tcp_is_stalled_for_bulk(int fd)
{
#ifdef TCP_INFO
	if (fd < 0) return 0;
	struct tcp_info ti;
	memset(&ti, 0, sizeof(ti));
	socklen_t tilen = sizeof(ti);
	if (getsockopt(fd, IPPROTO_TCP, TCP_INFO, &ti, &tilen) == 0 &&
	    tilen >= offsetof(struct tcp_info, tcpi_last_data_recv) + sizeof(uint32_t)) {
		if (ti.tcpi_unacked >= 1u || ti.tcpi_ca_state != 0u ||
		    ti.tcpi_retrans > 0u || ti.tcpi_retransmits > 0u || ti.tcpi_last_data_recv >= 250u) {
			return 1;
		}
	}
#else
	(void)fd;
#endif
	return 0;
}

/* Zero-ioctl kernel TCP_INFO heartbeat for iap2bt: advances /run/iap2bt/aa.rx_seq once per second
 * while :5288 is actively receiving Wi-Fi frames with 0 TCP retransmits, so iap2bt never needs to
 * spawn `wl -i wlan0 assoclist` (PCIe dongle ioctl) every second during active streaming (#61).
 * Also re-asserts Linux one-shot TCP_QUICKACK on :5288 at 1 Hz and logs >= 400 ms RX silence gaps
 * or TCP retransmission increments (catching off-channel phone Wi-Fi scans between 1 s pings). */
static void poll_aa_rx_heartbeat(int *rx_fd, uint64_t *rx_seq)
{
	int tfd = __atomic_load_n(&g_aa_tcp_fd, __ATOMIC_ACQUIRE);
	if (tfd < 0 || !is_aa_5288_sock(tfd)) return;
#ifdef TCP_QUICKACK
	SetsockoptFn sfn = real_setsockopt_fn();
	if (sfn) {
		int one = 1;
		(void)sfn(tfd, IPPROTO_TCP, TCP_QUICKACK, &one, sizeof(one));
	}
#endif
#ifdef TCP_INFO
	struct tcp_info ti;
	memset(&ti, 0, sizeof(ti));
	socklen_t tilen = sizeof(ti);
	if (getsockopt(tfd, IPPROTO_TCP, TCP_INFO, &ti, &tilen) == 0 &&
	    tilen >= offsetof(struct tcp_info, tcpi_total_retrans) + sizeof(uint32_t)) {
		static int prev_fd = -1;
		static uint32_t prev_tot_retrans = 0;
		static unsigned int gap_logs = 0;
		if (tfd != prev_fd) {
			prev_fd = tfd;
			prev_tot_retrans = ti.tcpi_total_retrans;
		}
		uint32_t d_retrans = (ti.tcpi_total_retrans >= prev_tot_retrans)
			? (ti.tcpi_total_retrans - prev_tot_retrans) : ti.tcpi_total_retrans;
		prev_tot_retrans = ti.tcpi_total_retrans;
		if (ti.tcpi_state == TCP_ESTABLISHED &&
		    (ti.tcpi_last_data_recv >= 350u || ti.tcpi_retransmits > 0u || d_retrans > 0u)) {
			aap_note_wifi_stall();
		}
		if (ti.tcpi_state == TCP_ESTABLISHED &&
		    (ti.tcpi_last_data_recv >= 400u || ti.tcpi_retransmits > 0u || d_retrans > 0u)) {
			unsigned int n = ++gap_logs;
			if (aaw_diag_enabled() || n <= 60u || (n % 20u) == 0u) {
				cpaac_log_ext("aaw-tcp: :5288 Wi-Fi stall/retrans (#%u, +retrans=%u) [retrans=%u total_retrans=%u lost=%u sacked=%u unacked=%u backoff=%u rto_ms=%u srtt_ms=%u rttvar_ms=%u cwnd=%u last_data_rx_ms=%u last_ack_rx_ms=%u]",
					      n, (unsigned)d_retrans,
					      (unsigned)ti.tcpi_retransmits, (unsigned)ti.tcpi_total_retrans,
					      (unsigned)ti.tcpi_lost, (unsigned)ti.tcpi_sacked,
					      (unsigned)ti.tcpi_unacked, (unsigned)ti.tcpi_backoff,
					      (unsigned)(ti.tcpi_rto / 1000u), (unsigned)(ti.tcpi_rtt / 1000u),
					      (unsigned)(ti.tcpi_rttvar / 1000u), (unsigned)ti.tcpi_snd_cwnd,
					      (unsigned)ti.tcpi_last_data_recv, (unsigned)ti.tcpi_last_ack_recv);
			}
		}
		if (ti.tcpi_state == TCP_ESTABLISHED && ti.tcpi_unacked == 0u &&
		    ti.tcpi_retrans == 0u && ti.tcpi_retransmits == 0u) {
			aaw_ack_flush_idle(aaw_mono_ms());
		}
		if (ti.tcpi_state == TCP_ESTABLISHED &&
		    ti.tcpi_retransmits == 0 &&
		    ti.tcpi_backoff == 0 &&
		    ti.tcpi_last_data_recv < 2800) {
			write_aa_rx_seq(rx_fd, rx_seq);
		}
	}
#endif
}

/* Non-destructive TCP liveness probe for an active :5288 Wireless AA socket (`PROBE\n` on
 * AAW_CTRL_SOCK). Called by iap2bt ONLY when the same Android phone opens a fresh Bluetooth WPP
 * RFCOMM channel while `/run/iap2bt/aa.active` is still set (e.g. the user toggled Wi-Fi & BT
 * OFF->ON on the phone within PeriodicPingChecker's 15 s timeout, leaving a zombie ESTABLISHED
 * :5288 socket in /proc/net/tcp with no FIN/RST).
 * Returns 1 if :5288 is genuinely alive and receiving ACKs/data, or 0 if dead/unreachable. */
static int probe_aa_tcp_alive(const AawSyms *syms, void *aa_main)
{
	if (!syms->is_aap_est || syms->is_aap_est(aa_main) == 0) {
		return 0;
	}
	int tfd = __atomic_load_n(&g_aa_tcp_fd, __ATOMIC_ACQUIRE);
	if (tfd < 0 || !is_aa_5288_sock(tfd)) {
		return 0;
	}
#ifdef TCP_INFO
	struct tcp_info ti;
	memset(&ti, 0, sizeof(ti));
	socklen_t tilen = sizeof(ti);
	if (getsockopt(tfd, IPPROTO_TCP, TCP_INFO, &ti, &tilen) == 0 &&
	    tilen >= offsetof(struct tcp_info, tcpi_last_ack_recv) + sizeof(uint32_t)) {
		if (ti.tcpi_state != TCP_ESTABLISHED) {
			cpaac_log_ext("aaw: PROBE fd=%d state=%u != ESTABLISHED -> DEAD",
				      tfd, (unsigned)ti.tcpi_state);
			return 0;
		}
		/* PeriodicPingChecker sends a GAL PingRequest every 1 s; if the phone's Wi-Fi turned
		 * off without FIN/RST, Linux enters TCP retransmission within ~200-400 ms
		 * (tcpi_retransmits > 0 / tcpi_backoff > 0) or stops receiving ACKs/data (> 3500 ms). */
		if (ti.tcpi_retransmits > 0 || ti.tcpi_backoff > 0 ||
		    (ti.tcpi_unacked > 0 && ti.tcpi_last_ack_recv > 900) ||
		    ti.tcpi_last_data_recv > 3500) {
			cpaac_log_ext("aaw: PROBE fd=%d dead/zombie TCP (retrans=%u backoff=%u unacked=%u last_data=%u ms last_ack=%u ms) -> tearing down",
				      tfd, (unsigned)ti.tcpi_retransmits, (unsigned)ti.tcpi_backoff,
				      (unsigned)ti.tcpi_unacked, (unsigned)ti.tcpi_last_data_recv,
				      (unsigned)ti.tcpi_last_ack_recv);
			return 0;
		}
	}
#endif
	return 1;
}

static int open_raw_pty(char *slave_path, size_t slave_cap)
{
	int m = posix_openpt(O_RDWR | O_NOCTTY | O_CLOEXEC);
	if (m < 0) {
		cpaac_log_ext("aaw: posix_openpt failed: errno=%d", errno);
		return -1;
	}
	if (grantpt(m) != 0 || unlockpt(m) != 0 || ptsname_r(m, slave_path, slave_cap) != 0) {
		cpaac_log_ext("aaw: pty setup failed: errno=%d", errno);
		close(m);
		return -1;
	}
	struct termios tio;
	if (tcgetattr(m, &tio) == 0) {
		cfmakeraw(&tio);
		(void)tcsetattr(m, TCSANOW, &tio);
	}
	(void)set_nonblock(m);
	return m;
}

static int flush_buf(int fd, FwdBuf *fb)
{
	while (fb->off < fb->len) {
		ssize_t w = write(fd, fb->data + fb->off, fb->len - fb->off);
		if (w > 0) {
			fb->off += (size_t)w;
		} else if (w < 0 && (errno == EAGAIN || errno == EWOULDBLOCK)) {
			return 0;
		} else if (w < 0 && errno == EINTR) {
			continue;
		} else {
			return -1;
		}
	}
	fb->off = 0;
	fb->len = 0;
	return 0;
}

/* ---- setsockopt / accept / accept4 interposers: unleash 6 MB Linux TCP autotuning + WMM AC_VI QoS ---- */

static SetsockoptFn real_setsockopt_fn(void)
{
	static SetsockoptFn real = NULL;
	SetsockoptFn fn = __atomic_load_n(&real, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (SetsockoptFn)dlsym(RTLD_NEXT, "setsockopt");
		if (fn) __atomic_store_n(&real, fn, __ATOMIC_RELEASE);
	}
	return fn;
}

static void apply_aa_tcp_tuning(SetsockoptFn fn, int fd, int family)
{
	int one = 1;
	(void)fn(fd, IPPROTO_TCP, TCP_NODELAY, &one, sizeof(one));
#ifdef TCP_QUICKACK
	(void)fn(fd, IPPROTO_TCP, TCP_QUICKACK, &one, sizeof(one));
#endif
#ifndef TCP_THIN_LINEAR_TIMEOUTS
#define TCP_THIN_LINEAR_TIMEOUTS 16
#endif
#ifndef TCP_THIN_DUPACK
#define TCP_THIN_DUPACK 17
#endif
	(void)fn(fd, IPPROTO_TCP, TCP_THIN_LINEAR_TIMEOUTS, &one, sizeof(one));
	(void)fn(fd, IPPROTO_TCP, TCP_THIN_DUPACK, &one, sizeof(one));
	(void)fn(fd, SOL_SOCKET, SO_KEEPALIVE, &one, sizeof(one));
#ifdef TCP_KEEPIDLE
	int keep_idle = 15;
	(void)fn(fd, IPPROTO_TCP, TCP_KEEPIDLE, &keep_idle, sizeof(keep_idle));
#endif
#ifdef TCP_KEEPINTVL
	int keep_intvl = 5;
	(void)fn(fd, IPPROTO_TCP, TCP_KEEPINTVL, &keep_intvl, sizeof(keep_intvl));
#endif
#ifdef TCP_KEEPCNT
	int keep_cnt = 4;
	(void)fn(fd, IPPROTO_TCP, TCP_KEEPCNT, &keep_cnt, sizeof(keep_cnt));
#endif
	int prio = 5;
	(void)fn(fd, SOL_SOCKET, SO_PRIORITY, &prio, sizeof(prio));
	int tos = 0x88;
	if (family == AF_INET6) {
		(void)fn(fd, IPPROTO_IPV6, IPV6_TCLASS, &tos, sizeof(tos));
	} else {
		(void)fn(fd, IPPROTO_IP, IP_TOS, &tos, sizeof(tos));
	}
}

static void tune_accepted_aa_client(int cfd)
{
	uint32_t fl = aaw_flags_get();
	if (cfd < 0 || !__atomic_load_n(&g_aaw_hooks_active, __ATOMIC_ACQUIRE) ||
	    (fl & AAW_F_OFF)) {
		return;
	}
	int saved_errno = errno;
	struct sockaddr_storage local;
	socklen_t llen = sizeof(local);
	if (getsockname(cfd, (struct sockaddr *)&local, &llen) == 0 &&
	    (local.ss_family == AF_INET || local.ss_family == AF_INET6)) {
		uint16_t lport = (local.ss_family == AF_INET)
			? ntohs(((struct sockaddr_in *)&local)->sin_port)
			: ntohs(((struct sockaddr_in6 *)&local)->sin6_port);
		if (lport == 5288) {
			SetsockoptFn fn = real_setsockopt_fn();
			int widened_rcvtimeo = 0;
			if (fn) {
				apply_aa_tcp_tuning(fn, cfd, local.ss_family);
				/* TcpServer::setSocketOption sets SO_RCVTIMEO = 5 s on the listening
				 * socket BEFORE bind(5288), and accept() inherits sk_rcvtimeo onto cfd.
				 * Apply SO_RCVTIMEO = 300 s directly on the accepted :5288 client fd. */
				if (!(fl & AAW_F_STOCK_RCVTIMEO)) {
					struct timeval wide_tv;
					wide_tv.tv_sec = AAW_TCP_RCVTIMEO_SEC;
					wide_tv.tv_usec = 0;
					if (fn(cfd, SOL_SOCKET, SO_RCVTIMEO, &wide_tv, sizeof(wide_tv)) == 0) {
						widened_rcvtimeo = 1;
					}
				}
			}
			__atomic_store_n(&g_aa_tcp_fd, cfd, __ATOMIC_RELEASE);
			__atomic_store_n(&g_aa_tcp_accept_ms, (uint64_t)aaw_mono_ms(), __ATOMIC_RELEASE);
			__atomic_add_fetch(&g_aa_tcp_accept_gen, 1, __ATOMIC_ACQ_REL);
			cpaac_log_ext("aaw: accepted :5288 client fd=%d (TCP_NODELAY + QUICKACK + THIN_TCP + KEEPALIVE + WMM AC_VI%s)",
				      cfd, widened_rcvtimeo ? " + SO_RCVTIMEO=300s" : "");
		}
	}
	errno = saved_errno;
}

__attribute__((visibility("default")))
int setsockopt(int fd, int level, int optname, const void *optval, socklen_t optlen)
{
	SetsockoptFn fn = real_setsockopt_fn();
	if (!fn) {
		errno = ENOSYS;
		return -1;
	}

	uint32_t fl = __atomic_load_n(&g_aaw_hooks_active, __ATOMIC_ACQUIRE) ? aaw_flags_get() : AAW_F_OFF;
	if (level == SOL_SOCKET && !(fl & AAW_F_OFF)) {
		/* Stock TcpServer::setSocketOption (liblinux-head-unit.so 0x41056) sets
		 * SO_RCVTIMEO = 5 s on the blocking :5288 client socket, while TcpTransport::readBytes
		 * (0x5b4c0) treats ANY negative read() return — including EAGAIN/EWOULDBLOCK when the
		 * phone stops sending video/touch frames while AA is backgrounded on Home/Nav — as a
		 * fatal TCP error! PeriodicPingChecker already monitors GAL link liveness via PingRequest.
		 * Widen small (< 30 s) SO_RCVTIMEO on :5288 TCP sockets to 300 s (opt-out: aa.stock_rcvtimeo). */
		if (optname == SO_RCVTIMEO &&
		    optval && optlen >= (socklen_t)sizeof(struct timeval) &&
		    !(fl & AAW_F_STOCK_RCVTIMEO)) {
			const struct timeval *tv = (const struct timeval *)optval;
			if (tv->tv_sec > 0 && tv->tv_sec < 30) {
				struct sockaddr_storage local;
				socklen_t llen = sizeof(local);
				int stype = 0;
				socklen_t slen = sizeof(stype);
				if (getsockname(fd, (struct sockaddr *)&local, &llen) == 0 &&
				    (local.ss_family == AF_INET || local.ss_family == AF_INET6) &&
				    getsockopt(fd, SOL_SOCKET, SO_TYPE, &stype, &slen) == 0 &&
				    stype == SOCK_STREAM) {
					uint16_t lport = (local.ss_family == AF_INET)
						? ntohs(((struct sockaddr_in *)&local)->sin_port)
						: ntohs(((struct sockaddr_in6 *)&local)->sin6_port);
					if (lport == 5288) {
						struct timeval wide_tv;
						wide_tv.tv_sec = AAW_TCP_RCVTIMEO_SEC;
						wide_tv.tv_usec = 0;
						cpaac_log_ext("aaw: widened TCP SO_RCVTIMEO %lds -> %ds on fd=%d (lport=%u, prevents idle background disconnect)",
							      (long)tv->tv_sec, AAW_TCP_RCVTIMEO_SEC, fd, (unsigned)lport);
						return fn(fd, level, optname, &wide_tv, sizeof(wide_tv));
					}
				}
			}
		}

		if (optname == SO_RCVBUF &&
		    optval && optlen >= (socklen_t)sizeof(int) &&
		    !(fl & AAW_F_STOCK_RCVBUF)) {
			int req = *(const int *)optval;
			if (req > 0 && req < 262144) {
				struct sockaddr_storage local;
				socklen_t llen = sizeof(local);
				int stype = 0;
				socklen_t slen = sizeof(stype);
				if (getsockname(fd, (struct sockaddr *)&local, &llen) == 0 &&
				    (local.ss_family == AF_INET || local.ss_family == AF_INET6) &&
				    getsockopt(fd, SOL_SOCKET, SO_TYPE, &stype, &slen) == 0 &&
				    stype == SOCK_STREAM) {
					struct sockaddr_storage peer;
					socklen_t plen = sizeof(peer);
					int is_client = (getpeername(fd, (struct sockaddr *)&peer, &plen) == 0);
					uint16_t lport = (local.ss_family == AF_INET)
						? ntohs(((struct sockaddr_in *)&local)->sin_port)
						: ntohs(((struct sockaddr_in6 *)&local)->sin6_port);
					if (lport == 5288) {
						if (is_client) {
							__atomic_store_n(&g_aa_tcp_fd, fd, __ATOMIC_RELEASE);
						}
						apply_aa_tcp_tuning(fn, fd, local.ss_family);
						cpaac_log_ext("aaw: unlocked 6MB tcp_rmem autotuning + WMM AC_VI QoS on fd=%d (skipped %d B SO_RCVBUF lock, client=%d)",
							      fd, req, is_client);
						return 0;
					}
				}
			}
		}
	}

	return fn(fd, level, optname, optval, optlen);
}

__attribute__((visibility("default")))
int accept(int sockfd, struct sockaddr *addr, socklen_t *addrlen)
{
	typedef int (*AcceptFn)(int, struct sockaddr *, socklen_t *);
	static AcceptFn real = NULL;
	AcceptFn fn = __atomic_load_n(&real, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (AcceptFn)dlsym(RTLD_NEXT, "accept");
		if (fn) __atomic_store_n(&real, fn, __ATOMIC_RELEASE);
	}
	if (!fn) {
		errno = ENOSYS;
		return -1;
	}
	int cfd = fn(sockfd, addr, addrlen);
	if (cfd >= 0) tune_accepted_aa_client(cfd);
	return cfd;
}

__attribute__((visibility("default")))
int accept4(int sockfd, struct sockaddr *addr, socklen_t *addrlen, int flags)
{
	typedef int (*Accept4Fn)(int, struct sockaddr *, socklen_t *, int);
	static Accept4Fn real = NULL;
	Accept4Fn fn = __atomic_load_n(&real, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (Accept4Fn)dlsym(RTLD_NEXT, "accept4");
		if (fn) __atomic_store_n(&real, fn, __ATOMIC_RELEASE);
	}
	if (!fn) {
		errno = ENOSYS;
		return -1;
	}
	int cfd = fn(sockfd, addr, addrlen, flags);
	if (cfd >= 0) tune_accepted_aa_client(cfd);
	return cfd;
}

/* ---- PeriodicPingChecker monotonic clock + Wi-Fi ping timeout interposers ----
 * Stock PeriodicPingChecker (liblinux-head-unit.so 0x725e0..0x73340) has two fatal bugs over Wi-Fi:
 *   1. getTimestamp() (0x725e0) calls gettimeofday() (CLOCK_REALTIME). Whenever GPS/DAB/cellular
 *      steps system wall-clock time forward > 3 s ("systemd[1]: Time has been changed"),
 *      checkTimeout() (0x728a0) computes now - sent_ts > 3000 ms, logs "Response time is too long",
 *      and SKIPS Timer::delete_timer(), so the monotonic 3.0 s timer fires handlePingNotResponse()
 *      -> CAAPCtrl::onCBNoPingUSB() -> CAndroidAutoInterface::deinit(), killing a healthy session!
 *   2. handlePingRequest() (0x73270) arms a 3000 ms wired-USB single-ping death timer, which trips
 *      on transient 3-5 s Wi-Fi scans or BCM4359 BT/Wi-Fi coexistence pauses.
 *
 * CRITICAL ELF DT_NEEDED NOTE (#34):
 * In /app/bin/AppProjection, `liblinux-head-unit.so` is DT_NEEDED #5 whereas
 * `libCarPlayAppFramework.so` (this shim) is DT_NEEDED #8 (and `libreceiver-lib.so` is loaded
 * after #8 as a child dependency of `liblinux-head-unit.so`). Therefore, symbols defined in
 * `liblinux-head-unit.so` resolve to #5 ahead of #8 unless we explicitly rebind
 * `liblinux-head-unit.so`'s `.got.plt` / `.got` relocation slots via `dl_iterate_phdr()`
 * (`install_lhu_got_hooks()`) and resolve their real implementations from `liblinux-head-unit.so`'s
 * own symbol table rather than `RTLD_NEXT`.
 * Opt-out marker for A/B testing: /run/iap2bt/aa.stock_ping. */
typedef long (*PpcGetTsFn)(void *);
typedef int  (*LhuSetTimerFn)(void *, int *, long, void (*)(int, void *), void *);
typedef long (*PpcCheckTimeoutFn)(void *, long, long);
typedef long (*DmSetByeByeFn)(void *, int);
typedef long (*TbSetIoErrFn)(void *, unsigned char);
typedef long (*AamDeinitFn)(void *);
typedef void (*MsbSendConfigFn)(void *, int);
typedef void (*MsbAckFramesFn)(void *, int, uint32_t);

static PpcGetTsFn        g_real_ppc_get_ts        = NULL;
static LhuSetTimerFn     g_real_lhu_set_timer     = NULL;
static PpcCheckTimeoutFn g_real_ppc_check_timeout = NULL;
static DmSetByeByeFn     g_real_dm_set_byebye     = NULL;
static TbSetIoErrFn      g_real_tb_set_io_err     = NULL;
static AamDeinitFn       g_real_aam_deinit        = NULL;
static MsbSendConfigFn   g_real_msb_send_config   = NULL;
static MsbAckFramesFn    g_real_msb_ack_frames    = NULL;

static void *aaw_self_dso_base(void)
{
	static void *cached = NULL;
	void *b = __atomic_load_n(&cached, __ATOMIC_ACQUIRE);
	if (b) return b;
	Dl_info dli;
	if (dladdr((const void *)aaw_self_dso_base, &dli) != 0 && dli.dli_fbase != NULL) {
		__atomic_store_n(&cached, dli.dli_fbase, __ATOMIC_RELEASE);
		return dli.dli_fbase;
	}
	return NULL;
}

static int aaw_is_self_addr(const void *p)
{
	if (!p) return 0;
	void *self_base = aaw_self_dso_base();
	if (!self_base) return 0;
	Dl_info dli;
	return (dladdr(p, &dli) != 0 && dli.dli_fbase == self_base);
}

static void *resolve_lhu_real_sym(const char *sym_name)
{
	void *p = dlsym(RTLD_NEXT, sym_name);
	if (p && !aaw_is_self_addr(p)) return p;

	static const char * const lhu_paths[] = {
		"/usr/lib/liblinux-head-unit.so",
		"/app/lib/liblinux-head-unit.so",
		"liblinux-head-unit.so",
	};
	for (size_t i = 0; i < sizeof(lhu_paths) / sizeof(lhu_paths[0]); i++) {
		void *h = dlopen(lhu_paths[i], RTLD_LAZY | RTLD_NOLOAD);
		if (!h) continue;
		p = dlsym(h, sym_name);
		dlclose(h);
		if (p && !aaw_is_self_addr(p)) return p;
	}
	return NULL;
}

static int aaw_ping_fix_enabled(void)
{
	return __atomic_load_n(&g_aaw_hooks_active, __ATOMIC_ACQUIRE) &&
	       (aaw_flags_get() & (AAW_F_OFF | AAW_F_STOCK_PING)) == 0;
}

/* Note: each hook body is `static` so `install_lhu_got_hooks()` takes a direct PC-relative
 * function address inside libcpaac.so rather than going through libcpaac.so's own GOT
 * (which ld.so would otherwise bind to DT_NEEDED #5 `liblinux-head-unit.so`). */
static long aaw_hook_ppc_getTimestamp(void *self)
{
	if (aaw_ping_fix_enabled()) {
		struct timespec ts;
		if (clock_gettime(CLOCK_MONOTONIC, &ts) == 0) {
			/* +1e9 ms offset keeps timestamps strictly positive right after cold boot */
			return (long)ts.tv_sec * 1000L + (long)(ts.tv_nsec / 1000000L) + 1000000000L;
		}
	}
	PpcGetTsFn fn = __atomic_load_n(&g_real_ppc_get_ts, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (PpcGetTsFn)resolve_lhu_real_sym("_ZN19PeriodicPingChecker12getTimestampEv");
		if (fn) __atomic_store_n(&g_real_ppc_get_ts, fn, __ATOMIC_RELEASE);
	}
	return fn ? fn(self) : 0L;
}

__attribute__((visibility("default")))
long _ZN19PeriodicPingChecker12getTimestampEv(void *self)
{
	return aaw_hook_ppc_getTimestamp(self);
}

static int aaw_hook_lhu_set_timer(
	void *self, int *key, long ms, void (*cb)(int, void *), void *arg)
{
	static void *ping_cb = NULL;
	static int ping_cb_looked_up = 0;

	LhuSetTimerFn fn = __atomic_load_n(&g_real_lhu_set_timer, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (LhuSetTimerFn)resolve_lhu_real_sym("_ZN5Timer9set_timerEPilPFviPvES1_");
		if (fn) __atomic_store_n(&g_real_lhu_set_timer, fn, __ATOMIC_RELEASE);
	}
	if (!fn) return -1;

	if (ms == AAW_PING_WIRED_TIMEOUT_MS && cb != NULL && aaw_ping_fix_enabled()) {
		void *target_cb = __atomic_load_n(&ping_cb, __ATOMIC_ACQUIRE);
		if (!target_cb && !__atomic_load_n(&ping_cb_looked_up, __ATOMIC_ACQUIRE)) {
			target_cb = dlsym(RTLD_DEFAULT, "_Z16pingTimerHandleriPv");
			__atomic_store_n(&ping_cb, target_cb, __ATOMIC_RELEASE);
			__atomic_store_n(&ping_cb_looked_up, 1, __ATOMIC_RELEASE);
		}
		if (target_cb != NULL && (void *)cb == target_cb) {
			static int logged = 0;
			if (!__atomic_exchange_n(&logged, 1, __ATOMIC_ACQ_REL)) {
				cpaac_log_ext("aaw: widened PeriodicPingChecker timeout %ld -> %ld ms on CLOCK_MONOTONIC",
					      ms, AAW_PING_WIFI_TIMEOUT_MS);
			}
			ms = AAW_PING_WIFI_TIMEOUT_MS;
		}
	}
	return fn(self, key, ms, cb, arg);
}

__attribute__((visibility("default")))
int _ZN5Timer9set_timerEPilPFviPvES1_(
	void *self, int *key, long ms, void (*cb)(int, void *), void *arg)
{
	return aaw_hook_lhu_set_timer(self, key, ms, cb, arg);
}

static long aaw_hook_ppc_checkTimeout(void *self, long rtt, long sent_ts)
{
	PpcCheckTimeoutFn fn = __atomic_load_n(&g_real_ppc_check_timeout, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (PpcCheckTimeoutFn)resolve_lhu_real_sym("_ZN19PeriodicPingChecker12checkTimeoutEll");
		if (fn) __atomic_store_n(&g_real_ppc_check_timeout, fn, __ATOMIC_RELEASE);
	}
	if (!fn) return 0L;

	if (aaw_ping_fix_enabled()) {
		long diag_ms = aaw_ping_diag_threshold_ms();
		if (rtt < 0) {
			rtt = 0;
		} else if (rtt >= diag_ms && rtt <= AAW_PING_WIRED_TIMEOUT_MS) {
			static unsigned int diag_logs = 0;
			unsigned int n = __atomic_add_fetch(&diag_logs, 1, __ATOMIC_RELAXED);
			if (aaw_diag_enabled() || n <= 60u || (n % 20u) == 0u) {
				char ti_buf[240] = "";
				format_aa_tcp_info(__atomic_load_n(&g_aa_tcp_fd, __ATOMIC_ACQUIRE), ti_buf, sizeof(ti_buf));
				cpaac_log_ext("aaw-ping: elevated Wi-Fi ping RTT=%ld ms (>= %ld ms diag threshold, #%u)%s",
					      rtt, diag_ms, n, ti_buf);
			}
		} else if (rtt > AAW_PING_WIRED_TIMEOUT_MS) {
			char ti_buf[240] = "";
			format_aa_tcp_info(__atomic_load_n(&g_aa_tcp_fd, __ATOMIC_ACQUIRE), ti_buf, sizeof(ti_buf));
			if (rtt <= AAW_PING_WIFI_TIMEOUT_MS) {
				static unsigned int spike_logs = 0;
				unsigned int n = __atomic_add_fetch(&spike_logs, 1, __ATOMIC_RELAXED);
				if (n <= 30 || (n % 50) == 0) {
					cpaac_log_ext("aaw: tolerated Wi-Fi ping spike RTT=%ld ms (> %ld ms wired threshold, #%u)%s",
						      rtt, AAW_PING_WIRED_TIMEOUT_MS, n, ti_buf);
				}
				rtt = AAW_PING_WIRED_TIMEOUT_MS - 500L;
			} else {
				cpaac_log_ext("aaw: Wi-Fi ping RTT=%ld ms exceeded %ld ms wireless limit%s",
					      rtt, AAW_PING_WIFI_TIMEOUT_MS, ti_buf);
			}
		}
	}
	return fn(self, rtt, sent_ts);
}

__attribute__((visibility("default")))
long _ZN19PeriodicPingChecker12checkTimeoutEll(void *self, long rtt, long sent_ts)
{
	return aaw_hook_ppc_checkTimeout(self, rtt, sent_ts);
}

/* ---- GAL disconnect-cause diagnostic passthrough interposers ---- */
static long aaw_hook_dm_setByeByeReason(void *self, int reason)
{
	DmSetByeByeFn fn = __atomic_load_n(&g_real_dm_set_byebye, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (DmSetByeByeFn)resolve_lhu_real_sym("_ZN13DeviceManager15setByeByeReasonE12ByeByeReason");
		if (fn) __atomic_store_n(&g_real_dm_set_byebye, fn, __ATOMIC_RELEASE);
	}
	if (__atomic_load_n(&g_aaw_hooks_active, __ATOMIC_ACQUIRE)) {
		cpaac_log_ext("aaw-diag: DeviceManager::setByeByeReason(%d)", reason);
	}
	return fn ? fn(self, reason) : 0L;
}

__attribute__((visibility("default")))
long _ZN13DeviceManager15setByeByeReasonE12ByeByeReason(void *self, int reason)
{
	return aaw_hook_dm_setByeByeReason(self, reason);
}

static long aaw_hook_tb_setIOErrorStatus(void *self, unsigned char status)
{
	int saved_errno = errno;
	TbSetIoErrFn fn = __atomic_load_n(&g_real_tb_set_io_err, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (TbSetIoErrFn)resolve_lhu_real_sym("_ZN13TransportBase16setIOErrorStatusEb");
		if (fn) __atomic_store_n(&g_real_tb_set_io_err, fn, __ATOMIC_RELEASE);
	}
	if (status != 0 && __atomic_load_n(&g_aaw_hooks_active, __ATOMIC_ACQUIRE)) {
		cpaac_log_ext("aaw-diag: TransportBase::setIOErrorStatus(1) (self=%p errno=%d)",
			      self, saved_errno);
	}
	errno = saved_errno;
	return fn ? fn(self, status) : 0L;
}

__attribute__((visibility("default")))
long _ZN13TransportBase16setIOErrorStatusEb(void *self, unsigned char status)
{
	return aaw_hook_tb_setIOErrorStatus(self, status);
}

static void aaw_night_lock(void);
static void aaw_night_unlock(void);
static void aaw_stop_tracked_audio_pipes(void);
static int  g_aa_applied_night = -1;
static uint64_t g_aam_deinit_gen = 0;
static uint64_t g_aam_deinit_done_gen = 0;
static int      g_aam_invalidated = 0;
static uint64_t g_aam_deinit_ms = 0;

static long aaw_hook_aam_deinit(void *self)
{
	AamDeinitFn fn = __atomic_load_n(&g_real_aam_deinit, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (AamDeinitFn)resolve_lhu_real_sym("_ZN16CAndroidAutoMain6deinitEv");
		if (fn) __atomic_store_n(&g_real_aam_deinit, fn, __ATOMIC_RELEASE);
	}
	/* Mark CAndroidAutoMain invalidated BEFORE fn(self) frees CAndroidAutoMain/DeviceManager
	 * (e.g. during driver profile switch), shut down :5288 synchronously, and stop tracked AA
	 * GStreamer audio pipelines so AudioManager releases 0x4D focus cleanly for AppEURadio. */
	__atomic_store_n(&g_aam_invalidated, 1, __ATOMIC_RELEASE);
	uint64_t gen = __atomic_add_fetch(&g_aam_deinit_gen, 1ull, __ATOMIC_ACQ_REL);
	__atomic_store_n(&g_aam_deinit_ms, (uint64_t)aaw_mono_ms(), __ATOMIC_RELEASE);
	if (__atomic_load_n(&g_aaw_hooks_active, __ATOMIC_ACQUIRE)) {
		cpaac_log_ext("aaw-diag: CAndroidAutoMain::deinit() called (gen=%llu)",
			      (unsigned long long)gen);
	}
	int tfd = __atomic_exchange_n(&g_aa_tcp_fd, -1, __ATOMIC_ACQ_REL);
	if (tfd >= 0 && is_aa_5288_sock(tfd)) {
		(void)shutdown(tfd, SHUT_RDWR);
	}
	aaw_stop_tracked_audio_pipes();
	aaw_night_lock();
	__atomic_store_n(&g_aa_applied_night, -1, __ATOMIC_RELEASE);
	aaw_ack_reset_all();
	aaw_nav_send("S\t0\n", 4);
	aaw_np_on_disconnect();
	aa_ev_on_disconnect();
	long rc = fn ? fn(self) : 0L;
	__atomic_store_n(&g_aam_deinit_done_gen, gen, __ATOMIC_RELEASE);
	aaw_night_unlock();
	return rc;
}

__attribute__((visibility("default")))
long _ZN16CAndroidAutoMain6deinitEv(void *self)
{
	return aaw_hook_aam_deinit(self);
}

/* ---- MediaSinkBase::sendConfig (+0x28 mMaxUnacked) & MediaSinkBase::ackFrames coalescing ----
 * Verified in libreceiver-lib.so:
 *   - MediaSinkBase+0x20 = available_type (MediaCodecType: 1 = AUDIO_PCM, 3 = VIDEO_H264_BP)
 *   - MediaSinkBase+0x28 = mMaxUnacked    (100 on VideoSink, 4096 on AudioSink; read in sendConfig @ 0xd493e)
 * Widen VideoSink mMaxUnacked 100 -> 240 (4.0 s @ 60 fps) without touching +0x20 or AudioSink, and
 * coalesce outbound 0x8004 Ack frames so :5288 TCP stays in Linux 4.1 thin-stream mode (packets_out < 4)
 * across phone off-channel Wi-Fi scans instead of hitting exponential RTO backoff. */
#define AAW_ACK_SLOTS             4
#define AAW_ACK_VIDEO_BATCH       8u
#define AAW_ACK_AUDIO_BATCH       4u
#define AAW_ACK_VIDEO_AGE_MS      135.0
#define AAW_ACK_AUDIO_AGE_MS      170.0
#define AAW_ACK_VIDEO_HOLD_MAX    64u
#define AAW_ACK_AUDIO_HOLD_MAX    128u
#define AAW_ACK_IDLE_FLUSH_MS     150.0
#define AAW_VIDEO_MAX_UNACKED     240

typedef struct {
	void    *sink;
	int      session_id;
	uint32_t pending;
	int      is_video;
	double   first_ms;
} AawAckSlot;

static pthread_mutex_t g_aaw_ack_mu = PTHREAD_MUTEX_INITIALIZER;
static pthread_mutex_t g_aaw_ack_flush_mu = PTHREAD_MUTEX_INITIALIZER;
static AawAckSlot g_aaw_ack_slots[AAW_ACK_SLOTS];

static int aaw_ack_should_flush(int is_video, uint32_t pending, double age_ms, int tcp_congested)
{
	if (pending == 0) return 0;
	if (tcp_congested) {
		return pending >= (is_video ? AAW_ACK_VIDEO_HOLD_MAX : AAW_ACK_AUDIO_HOLD_MAX);
	}
	uint32_t batch = is_video ? AAW_ACK_VIDEO_BATCH : AAW_ACK_AUDIO_BATCH;
	double max_age = is_video ? AAW_ACK_VIDEO_AGE_MS : AAW_ACK_AUDIO_AGE_MS;
	return (pending >= batch || age_ms >= max_age) ? 1 : 0;
}

static void aaw_ack_reset_all(void)
{
	pthread_mutex_lock(&g_aaw_ack_flush_mu);
	pthread_mutex_lock(&g_aaw_ack_mu);
	memset(g_aaw_ack_slots, 0, sizeof(g_aaw_ack_slots));
	pthread_mutex_unlock(&g_aaw_ack_mu);
	pthread_mutex_unlock(&g_aaw_ack_flush_mu);
}

static void aaw_ack_clear_sink(void *sink)
{
	if (!sink) return;
	pthread_mutex_lock(&g_aaw_ack_mu);
	for (int i = 0; i < AAW_ACK_SLOTS; i++) {
		if (g_aaw_ack_slots[i].sink == sink) {
			memset(&g_aaw_ack_slots[i], 0, sizeof(g_aaw_ack_slots[i]));
		}
	}
	pthread_mutex_unlock(&g_aaw_ack_mu);
}

static void aaw_ack_flush_idle(double now_ms)
{
	MsbAckFramesFn fn = __atomic_load_n(&g_real_msb_ack_frames, __ATOMIC_ACQUIRE);
	if (!fn) return;
	if (__atomic_load_n(&g_aa_tcp_fd, __ATOMIC_ACQUIRE) < 0) return;

	pthread_mutex_lock(&g_aaw_ack_flush_mu);
	if (__atomic_load_n(&g_aa_tcp_fd, __ATOMIC_ACQUIRE) >= 0) {
		AawAckSlot to_send[AAW_ACK_SLOTS];
		int n_send = 0;
		pthread_mutex_lock(&g_aaw_ack_mu);
		for (int i = 0; i < AAW_ACK_SLOTS; i++) {
			AawAckSlot *sl = &g_aaw_ack_slots[i];
			if (sl->sink != NULL && sl->pending > 0 &&
			    (now_ms - sl->first_ms) >= AAW_ACK_IDLE_FLUSH_MS) {
				to_send[n_send++] = *sl;
				sl->pending = 0;
				sl->first_ms = 0.0;
			}
		}
		pthread_mutex_unlock(&g_aaw_ack_mu);
		for (int i = 0; i < n_send; i++) {
			fn(to_send[i].sink, to_send[i].session_id, to_send[i].pending);
		}
	}
	pthread_mutex_unlock(&g_aaw_ack_flush_mu);
}

static void aaw_hook_msb_sendConfig(void *self, int status)
{
	MsbSendConfigFn fn = __atomic_load_n(&g_real_msb_send_config, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (MsbSendConfigFn)dlsym(RTLD_NEXT, "_ZN13MediaSinkBase10sendConfigEi");
		if (fn && !aaw_is_self_addr((const void *)fn)) {
			__atomic_store_n(&g_real_msb_send_config, fn, __ATOMIC_RELEASE);
		} else {
			fn = NULL;
		}
	}
	if (!fn) return;

	aaw_ack_clear_sink(self);

	if (self != NULL &&
	    __atomic_load_n(&g_aaw_hooks_active, __ATOMIC_ACQUIRE) &&
	    (aaw_flags_get() & (AAW_F_OFF | AAW_F_STOCK_UNACKED)) == 0 &&
	    (__atomic_load_n(&g_aa_tcp_fd, __ATOMIC_ACQUIRE) >= 0 || access(AAW_ACTIVE_FILE, F_OK) == 0)) {
		int32_t avail_type = *(const int32_t *)((const unsigned char *)self + 0x20);
		int32_t *p_max_unacked = (int32_t *)((unsigned char *)self + 0x28);
		if (avail_type == 3 && *p_max_unacked == 100) {
			*p_max_unacked = AAW_VIDEO_MAX_UNACKED;
			cpaac_log_ext("aaw: increased VideoSink mMaxUnacked 100 -> %d (+0x28, avail_type=3) for Wi-Fi streaming",
				      AAW_VIDEO_MAX_UNACKED);
		}
	}
	fn(self, status);
}

static void aaw_hook_msb_ackFrames(void *self, int session_id, uint32_t num_frames)
{
	MsbAckFramesFn fn = __atomic_load_n(&g_real_msb_ack_frames, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (MsbAckFramesFn)dlsym(RTLD_NEXT, "_ZN13MediaSinkBase9ackFramesEij");
		if (fn && !aaw_is_self_addr((const void *)fn)) {
			__atomic_store_n(&g_real_msb_ack_frames, fn, __ATOMIC_RELEASE);
		} else {
			fn = NULL;
		}
	}
	if (!fn) return;

	int tfd = __atomic_load_n(&g_aa_tcp_fd, __ATOMIC_ACQUIRE);
	if (self == NULL || num_frames == 0 || tfd < 0 ||
	    !__atomic_load_n(&g_aaw_hooks_active, __ATOMIC_ACQUIRE) ||
	    (aaw_flags_get() & (AAW_F_OFF | AAW_F_STOCK_ACKS)) != 0) {
		fn(self, session_id, num_frames);
		return;
	}

	int is_video = (*(const int32_t *)((const unsigned char *)self + 0x20) == 3) ? 1 : 0;
	double now_ms = aaw_mono_ms();
	int congested = aaw_tcp_tx_busy(tfd);

	int flush_prev = 0;
	int prev_sid = 0;
	uint32_t prev_cnt = 0;
	int flush_cur = 0;
	uint32_t cur_cnt = 0;

	pthread_mutex_lock(&g_aaw_ack_mu);
	int slot = -1;
	for (int i = 0; i < AAW_ACK_SLOTS; i++) {
		if (g_aaw_ack_slots[i].sink == self) {
			slot = i;
			break;
		}
		if (slot < 0 && g_aaw_ack_slots[i].sink == NULL) {
			slot = i;
		}
	}
	if (slot < 0) {
		pthread_mutex_unlock(&g_aaw_ack_mu);
		fn(self, session_id, num_frames);
		return;
	}
	AawAckSlot *sl = &g_aaw_ack_slots[slot];
	if (sl->sink == self && sl->pending > 0 && sl->session_id != session_id) {
		flush_prev = 1;
		prev_sid = sl->session_id;
		prev_cnt = sl->pending;
		sl->pending = 0;
		sl->first_ms = 0.0;
	}
	sl->sink = self;
	sl->session_id = session_id;
	sl->is_video = is_video;
	if (sl->pending == 0) sl->first_ms = now_ms;
	if (UINT32_MAX - sl->pending < num_frames) sl->pending = UINT32_MAX;
	else sl->pending += num_frames;

	double age_ms = (now_ms >= sl->first_ms) ? (now_ms - sl->first_ms) : 0.0;
	if (aaw_ack_should_flush(is_video, sl->pending, age_ms, congested)) {
		flush_cur = 1;
		cur_cnt = sl->pending;
		sl->pending = 0;
		sl->first_ms = 0.0;
	}
	pthread_mutex_unlock(&g_aaw_ack_mu);

	if (flush_prev && prev_cnt > 0) fn(self, prev_sid, prev_cnt);
	if (flush_cur && cur_cnt > 0) fn(self, session_id, cur_cnt);
}

/* ---- ELF GOT binder for liblinux-head-unit.so & libAAPMediaFramework.so ---- */
typedef int  (*ApStartPipeFn)(void *);
typedef uint8_t (*ApDeqEncFn)(void *, void *);
typedef int  (*VpStartPipeFn)(void *);
typedef int  (*GstSetStateFn)(void *, int);
typedef void (*MfiQueueEosFn)(void *, int, long);
typedef void (*GObjectSetFn)(void *, const char *, ...);
typedef void *(*GObjectClassFindPropFn)(void *, const char *);
typedef unsigned int (*GSignalLookupFn)(const char *, size_t);
typedef unsigned long (*GSignalConnectDataFn)(void *, const char *, void *, void *, void *, int);

static ApStartPipeFn g_real_ap_start_pipe  = NULL;
static ApDeqEncFn    g_real_ap_deq_enc     = NULL;
static int           g_aaw_deq_got_bound   = 0;
static VpStartPipeFn g_real_vp_start_pipe  = NULL;
static GstSetStateFn g_real_gst_set_state  = NULL;
static MfiQueueEosFn g_real_mfi_queue_eos  = NULL;
static GObjectSetFn  g_real_g_object_set   = NULL;
static GObjectClassFindPropFn g_real_g_object_class_find_property = NULL;
static GSignalLookupFn g_real_g_signal_lookup = NULL;
static GSignalConnectDataFn g_real_g_signal_connect_data = NULL;

typedef struct {
	void *pipe;
	int   playing;
} AapPipeSlot;

typedef struct {
	void    *player;
	void    *pipe;
	void    *queue;
	int      had_frame;
	int      rebuf_armed;
	int      is_initial;
	int      after_stale_flush;
	int      target_rebuf_frames;
	double   underrun_at_ms;
	size_t   last_qlen;
	double   last_growth_ms;
	unsigned rebuf_count;
} AapRebufSlot;

static pthread_mutex_t g_aap_gst_mu = PTHREAD_MUTEX_INITIALIZER;
static AapPipeSlot  g_aap_audio_pipes[4];
static AapRebufSlot g_aap_rebuf_slots[4];

static int aaw_gst_fix_enabled(void)
{
	return __atomic_load_n(&g_aaw_hooks_active, __ATOMIC_ACQUIRE) &&
	       (aaw_flags_get() & (AAW_F_OFF | AAW_F_STOCK_GST)) == 0;
}

static void **aaw_vtv_audio_player(void)
{
	static void **vtv = NULL;
	static int looked = 0;
	void **vt = __atomic_load_n(&vtv, __ATOMIC_ACQUIRE);
	if (!vt && !__atomic_load_n(&looked, __ATOMIC_ACQUIRE)) {
		vt = (void **)dlsym(RTLD_DEFAULT, "_ZTV11AudioPlayer");
		__atomic_store_n(&vtv, vt, __ATOMIC_RELEASE);
		__atomic_store_n(&looked, 1, __ATOMIC_RELEASE);
	}
	return vt;
}

static void **aaw_vtv_video_player(void)
{
	static void **vtv = NULL;
	static int looked = 0;
	void **vt = __atomic_load_n(&vtv, __ATOMIC_ACQUIRE);
	if (!vt && !__atomic_load_n(&looked, __ATOMIC_ACQUIRE)) {
		vt = (void **)dlsym(RTLD_DEFAULT, "_ZTV11VideoPlayer");
		__atomic_store_n(&vtv, vt, __ATOMIC_RELEASE);
		__atomic_store_n(&looked, 1, __ATOMIC_RELEASE);
	}
	return vt;
}

static GObjectSetFn aaw_get_g_object_set(void)
{
	GObjectSetFn fn = __atomic_load_n(&g_real_g_object_set, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (GObjectSetFn)dlsym(RTLD_DEFAULT, "g_object_set");
		if (fn) __atomic_store_n(&g_real_g_object_set, fn, __ATOMIC_RELEASE);
	}
	return fn;
}

static GObjectClassFindPropFn aaw_get_g_object_class_find_property(void)
{
	GObjectClassFindPropFn fn = __atomic_load_n(&g_real_g_object_class_find_property, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (GObjectClassFindPropFn)dlsym(RTLD_DEFAULT, "g_object_class_find_property");
		if (fn) __atomic_store_n(&g_real_g_object_class_find_property, fn, __ATOMIC_RELEASE);
	}
	return fn;
}

static GSignalLookupFn aaw_get_g_signal_lookup(void)
{
	GSignalLookupFn fn = __atomic_load_n(&g_real_g_signal_lookup, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (GSignalLookupFn)dlsym(RTLD_DEFAULT, "g_signal_lookup");
		if (fn) __atomic_store_n(&g_real_g_signal_lookup, fn, __ATOMIC_RELEASE);
	}
	return fn;
}

static GSignalConnectDataFn aaw_get_g_signal_connect_data(void)
{
	GSignalConnectDataFn fn = __atomic_load_n(&g_real_g_signal_connect_data, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (GSignalConnectDataFn)dlsym(RTLD_DEFAULT, "g_signal_connect_data");
		if (fn) __atomic_store_n(&g_real_g_signal_connect_data, fn, __ATOMIC_RELEASE);
	}
	return fn;
}

static void aap_track_audio_pipe(void *pipe)
{
	if (!pipe) return;
	pthread_mutex_lock(&g_aap_gst_mu);
	int empty = -1;
	for (int i = 0; i < 4; i++) {
		if (g_aap_audio_pipes[i].pipe == pipe) {
			g_aap_audio_pipes[i].playing = 0;
			pthread_mutex_unlock(&g_aap_gst_mu);
			return;
		}
		if (empty < 0 && g_aap_audio_pipes[i].pipe == NULL) {
			empty = i;
		}
	}
	int slot = (empty >= 0) ? empty : 0;
	g_aap_audio_pipes[slot].pipe = pipe;
	g_aap_audio_pipes[slot].playing = 0;
	pthread_mutex_unlock(&g_aap_gst_mu);
}

static void aaw_read_audio_tuning(int *out_prebuf_frames, int *out_alsabuf_ms,
				  int *out_rebuf_frames, int *out_rebuf_explicit)
{
	int prebuf = AAW_PREBUF_DEFAULT_FRAMES;
	int alsabuf = AAW_ALSABUF_DEFAULT_MS;
	int rebuf = AAW_REBUF_INIT_FRAMES;
	int rebuf_explicit = 0;
	const char * const paths[2] = { AAW_AUDIO_RUN_CONF, AAW_AUDIO_PERSIST_CONF };
	for (int p = 0; p < 2; p++) {
		FILE *f = fopen(paths[p], "r");
		if (!f) continue;
		char line[128];
		while (fgets(line, sizeof(line), f)) {
			trim_right(line);
			char *eq = strchr(line, '=');
			if (!eq) continue;
			*eq = '\0';
			char *k = line, *v = eq + 1;
			while (*k == ' ' || *k == '\t') k++;
			trim_right(k);
			while (*v == ' ' || *v == '\t') v++;
			char *endp = NULL;
			long val = strtol(v, &endp, 10);
			if (endp == v) continue;
			if (strcmp(k, "prebuf_frames") == 0 && val >= 4L && val <= 120L) {
				prebuf = (int)val;
			} else if (strcmp(k, "alsabuf_ms") == 0 && val >= 100L && val <= 1000L) {
				alsabuf = (int)val;
			} else if (strcmp(k, "rebuf_frames") == 0 && val >= 0L && val <= 120L) {
				rebuf = (int)val;
				rebuf_explicit = 1;
			}
		}
		fclose(f);
		break;
	}
	if (out_prebuf_frames) *out_prebuf_frames = prebuf;
	if (out_alsabuf_ms) *out_alsabuf_ms = alsabuf;
	if (out_rebuf_frames) *out_rebuf_frames = rebuf;
	if (out_rebuf_explicit) *out_rebuf_explicit = rebuf_explicit;
}

static void aaw_on_audio_queue_underrun(void *queue, void *user_data)
{
	if (!queue || !user_data || !aaw_gst_fix_enabled()) return;
	double now_ms = aaw_mono_ms();
	pthread_mutex_lock(&g_aap_gst_mu);
	for (int i = 0; i < 4; i++) {
		if (g_aap_rebuf_slots[i].player == user_data &&
		    g_aap_rebuf_slots[i].queue == queue) {
			if (!g_aap_rebuf_slots[i].rebuf_armed) {
				g_aap_rebuf_slots[i].had_frame = 0;
				g_aap_rebuf_slots[i].rebuf_armed = 1;
				g_aap_rebuf_slots[i].underrun_at_ms = now_ms;
				g_aap_rebuf_slots[i].last_qlen = 0;
				g_aap_rebuf_slots[i].last_growth_ms = 0.0;
			}
			break;
		}
	}
	pthread_mutex_unlock(&g_aap_gst_mu);
}

static void aap_register_media_rebuf(void *player, void *pipe, void *queue)
{
	if (!player || !pipe || !queue) return;
	pthread_mutex_lock(&g_aap_gst_mu);
	int slot = -1;
	for (int i = 0; i < 4; i++) {
		if (g_aap_rebuf_slots[i].player == player) {
			slot = i;
			break;
		}
		if (slot < 0 && g_aap_rebuf_slots[i].player == NULL) {
			slot = i;
		}
	}
	if (slot < 0) slot = 0;
	g_aap_rebuf_slots[slot].player = player;
	g_aap_rebuf_slots[slot].pipe = pipe;
	g_aap_rebuf_slots[slot].queue = queue;
	g_aap_rebuf_slots[slot].had_frame = 0;
	g_aap_rebuf_slots[slot].rebuf_armed = 1;
	g_aap_rebuf_slots[slot].is_initial = 1;
	g_aap_rebuf_slots[slot].after_stale_flush = 0;
	g_aap_rebuf_slots[slot].target_rebuf_frames = AAW_REBUF_INIT_FRAMES;
	g_aap_rebuf_slots[slot].underrun_at_ms = 0.0;
	g_aap_rebuf_slots[slot].last_qlen = 0;
	g_aap_rebuf_slots[slot].last_growth_ms = 0.0;
	g_aap_rebuf_slots[slot].rebuf_count = 0;
	pthread_mutex_unlock(&g_aap_gst_mu);
}

static void aap_clear_rebuf_for_pipe_locked(void *pipe)
{
	if (!pipe) return;
	for (int i = 0; i < 4; i++) {
		if (g_aap_rebuf_slots[i].pipe == pipe) {
			memset(&g_aap_rebuf_slots[i], 0, sizeof(g_aap_rebuf_slots[i]));
		}
	}
}

/* Arm 24-frame (~1,286 ms) cushion proactively as soon as :5288 sees a Wi-Fi scan stall or retransmit. */
static void aap_note_wifi_stall(void)
{
	pthread_mutex_lock(&g_aap_gst_mu);
	for (int i = 0; i < 4; i++) {
		if (g_aap_rebuf_slots[i].player != NULL &&
		    g_aap_rebuf_slots[i].target_rebuf_frames < AAW_REBUF_STALL_FRAMES) {
			g_aap_rebuf_slots[i].target_rebuf_frames = AAW_REBUF_STALL_FRAMES;
		}
	}
	pthread_mutex_unlock(&g_aap_gst_mu);
}

/* Stock AudioPlayer::startPipeline (libAAPMediaFramework.so 0xb38d / 0xb424 / 0xb4e9):
 *   1. Caps appsrc (+0xf8) `max-bytes` at 200,000 B (~1.04 s of 48 kHz 16-bit stereo PCM).
 *   2. Leaves downstream GstQueue (+0x108) at its 1.0 s `max-size-time` / 200-buffer defaults, AND
 *      keeps the pipeline in GST_STATE_PLAYING across pauses and track-skip gaps.
 *   3. Note: GstQueue `min-threshold-bytes` MUST NOT be used (gst_queue_is_empty @ 0x2ddf0 never
 *      clears `cur_min.bytes` except on EOS, deadlocking after the first drain).
 * Fix (#61, #177): apply buffer widening ONLY to 48 kHz stereo Media AudioPlayer instances so 16 kHz
 * mono Guidance / Gemini voice / System chimes keep 100% stock wired-USB latency. For 48 kHz stereo
 * Media, widen appsrc + GstQueue to 2,097,152 B, set `alsasink` `buffer-time` to 240 ms, and start
 * `aaw_hook_ap_dequeueEncodedFrame` at an 8-frame cushion that steps up (+6 -> 14 -> 20 -> 26 -> 28)
 * only after genuine live mid-stream GstQueue underruns (ignoring pauses / stale tail flushes). */
/* GObject starts with GTypeInstance { GTypeClass *g_class; }, whose first field is GType (size_t).
 * AudioPlayer+0x108 holds GstAudioConvert on Gen5W_L 260128/260319/260820 rather than GstQueue (#180);
 * check GLib property/signal metadata before touching queue-only members so GLib emits zero warnings. */
static int aaw_gobj_has_property(void *obj, const char *prop)
{
	if (!ptr_plausible(obj) || !prop) return 0;
	void *g_class = *(void * const *)obj;
	if (!ptr_plausible(g_class)) return 0;
	GObjectClassFindPropFn find_prop = aaw_get_g_object_class_find_property();
	if (!find_prop) return 0;
	return find_prop(g_class, prop) != NULL;
}

static int aaw_gobj_has_signal(void *obj, const char *sig)
{
	if (!ptr_plausible(obj) || !sig) return 0;
	void *g_class = *(void * const *)obj;
	if (!ptr_plausible(g_class)) return 0;
	size_t g_type = *(const size_t *)g_class;
	if (g_type == 0) return 0;
	GSignalLookupFn lookup = aaw_get_g_signal_lookup();
	if (!lookup) return 0;
	return lookup(sig, g_type) != 0u;
}

static int aaw_hook_ap_startPipeline(void *self)
{
	ApStartPipeFn fn = __atomic_load_n(&g_real_ap_start_pipe, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (ApStartPipeFn)dlsym(RTLD_DEFAULT, "_ZN11AudioPlayer13startPipelineEv");
		if (fn && !aaw_is_self_addr((const void *)fn)) {
			__atomic_store_n(&g_real_ap_start_pipe, fn, __ATOMIC_RELEASE);
		}
	}
	if (!fn || aaw_is_self_addr((const void *)fn)) return -1;

	int rc = fn(self);
	void **vt = aaw_vtv_audio_player();
	if (ptr_plausible(self) && vt != NULL && *(void * const *)self == (void *)(vt + 2)) {
		void *pipe = *(void * const *)((const char *)self + 0xf0);
		aap_track_audio_pipe(pipe);
		if (aaw_gst_fix_enabled()) {
			uint32_t sample_rate = *(const uint32_t *)((const char *)self + 0x08);
			uint32_t num_channels = *(const uint32_t *)((const char *)self + 0x0c);
			if (sample_rate == 48000u && num_channels == 2u) {
				void *appsrc = *(void * const *)((const char *)self + 0xf8);
				void *alsasink = *(void * const *)((const char *)self + 0x100);
				void *aqueue = *(void * const *)((const char *)self + 0x108);
				GObjectSetFn gset = aaw_get_g_object_set();
				int alsabuf_ms = AAW_ALSABUF_DEFAULT_MS;
				int rebuf_frames = AAW_REBUF_INIT_FRAMES;
				int rebuf_explicit = 0;
				aaw_read_audio_tuning(NULL, &alsabuf_ms, &rebuf_frames, &rebuf_explicit);
				if (appsrc != NULL && gset != NULL) {
					gset(appsrc, "max-bytes", (uint64_t)2097152ULL, (const char *)NULL);
				}
				int queue_tuned = 0;
				if (aaw_gobj_has_property(aqueue, "max-size-time") && gset != NULL) {
					gset(aqueue,
					     "max-size-bytes", (unsigned int)2097152U,
					     "max-size-buffers", (unsigned int)0U,
					     "max-size-time", (uint64_t)0ULL,
					     (const char *)NULL);
					queue_tuned = 1;
				}
				if (ptr_plausible(alsasink) && gset != NULL) {
					int64_t buf_us = (int64_t)alsabuf_ms * 1000LL;
					gset(alsasink, "buffer-time", buf_us, (const char *)NULL);
				}
				int underrun_hooked = 0;
				if (pipe != NULL && (!rebuf_explicit || rebuf_frames > 0)) {
					aap_register_media_rebuf(self, pipe, aqueue);
					if (aaw_gobj_has_signal(aqueue, "underrun")) {
						GSignalConnectDataFn gsig = aaw_get_g_signal_connect_data();
						if (gsig != NULL) {
							(void)gsig(aqueue, "underrun", (void *)aaw_on_audio_queue_underrun,
								   self, NULL, 0);
							underrun_hooked = 1;
						}
					}
				}
				static int logged = 0;
				if (!__atomic_exchange_n(&logged, 1, __ATOMIC_ACQ_REL)) {
					int deq_got = __atomic_load_n(&g_aaw_deq_got_bound, __ATOMIC_ACQUIRE);
					if (rebuf_explicit) {
						cpaac_log_ext("aaw-gst: 48kHz stereo Media appsrc -> 2097152 B, queue -> %s, alsasink -> %d ms, Media rebuf -> %d frames (fixed, deq_got=%d, underrun-sig=%s; 16kHz voice untouched)",
							      queue_tuned ? "2097152 B" : "skipped",
							      alsabuf_ms, rebuf_frames, deq_got,
							      underrun_hooked ? "on" : "n/a");
					} else {
						cpaac_log_ext("aaw-gst: 48kHz stereo Media appsrc -> 2097152 B, queue -> %s, alsasink -> %d ms, Media rebuf -> %d..%d frames (adaptive, deq_got=%d, underrun-sig=%s; 16kHz voice untouched)",
							      queue_tuned ? "2097152 B" : "skipped",
							      alsabuf_ms, AAW_REBUF_INIT_FRAMES, AAW_REBUF_MAX_FRAMES, deq_got,
							      underrun_hooked ? "on" : "n/a");
					}
				}
			}
		}
	}
	return rc;
}

static uint8_t aaw_hook_ap_dequeueEncodedFrame(void *self, void *out_vec)
{
	ApDeqEncFn fn = __atomic_load_n(&g_real_ap_deq_enc, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (ApDeqEncFn)dlsym(RTLD_DEFAULT,
			"_ZN11AudioPlayer19dequeueEncodedFrameERSt6vectorIhSaIhEE");
		if (fn && !aaw_is_self_addr((const void *)fn)) {
			__atomic_store_n(&g_real_ap_deq_enc, fn, __ATOMIC_RELEASE);
		}
	}
	if (!fn || aaw_is_self_addr((const void *)fn)) return 0;
	if (!ptr_plausible(self) || !aaw_gst_fix_enabled()) return fn(self, out_vec);

	int armed = 0;
	int slot_idx = -1;
	pthread_mutex_lock(&g_aap_gst_mu);
	for (int i = 0; i < 4; i++) {
		if (g_aap_rebuf_slots[i].player == self) {
			slot_idx = i;
			armed = g_aap_rebuf_slots[i].rebuf_armed;
			break;
		}
	}
	pthread_mutex_unlock(&g_aap_gst_mu);
	if (slot_idx < 0) return fn(self, out_vec);

	if (!armed) {
		uint8_t got = fn(self, out_vec);
		if (got != 0) {
			if (!__atomic_load_n(&g_aap_rebuf_slots[slot_idx].had_frame, __ATOMIC_RELAXED)) {
				__atomic_store_n(&g_aap_rebuf_slots[slot_idx].had_frame, 1, __ATOMIC_RELEASE);
			}
			return got;
		}
		if (!__atomic_load_n(&g_aap_rebuf_slots[slot_idx].had_frame, __ATOMIC_ACQUIRE)) {
			return 0;
		}
		void **vt = aaw_vtv_audio_player();
		if (!vt || *(void * const *)self != (void *)(vt + 2)) {
			return 0;
		}
		int cfg_rebuf = AAW_REBUF_INIT_FRAMES;
		int rebuf_explicit = 0;
		aaw_read_audio_tuning(NULL, NULL, &cfg_rebuf, &rebuf_explicit);
		uint8_t running = *(const uint8_t *)((const char *)self + 0xe8);
		uint8_t stopping = *(const uint8_t *)((const char *)self + 0xe9);
		uint8_t play_called = *(const uint8_t *)((const char *)self + 0xea);
		void *main_loop = *(void * const *)((const char *)self + 0x128);
		uint8_t eos_queued = *(const uint8_t *)((const char *)self + 0x13b);
		uint8_t eos_frame_queued = *(const uint8_t *)((const char *)self + 0x175);
		if ((!rebuf_explicit || cfg_rebuf > 0) && running != 0 && stopping == 0 &&
		    play_called != 0 && main_loop != NULL && eos_queued == 0 && eos_frame_queued == 0) {
			double now_ms = aaw_mono_ms();
			pthread_mutex_lock(&g_aap_gst_mu);
			if (g_aap_rebuf_slots[slot_idx].player == self &&
			    !g_aap_rebuf_slots[slot_idx].rebuf_armed &&
			    g_aap_rebuf_slots[slot_idx].had_frame) {
				g_aap_rebuf_slots[slot_idx].had_frame = 0;
				g_aap_rebuf_slots[slot_idx].rebuf_armed = 1;
				g_aap_rebuf_slots[slot_idx].is_initial = 0;
				g_aap_rebuf_slots[slot_idx].underrun_at_ms = now_ms;
				g_aap_rebuf_slots[slot_idx].last_qlen = 0;
				g_aap_rebuf_slots[slot_idx].last_growth_ms = 0.0;
			}
			pthread_mutex_unlock(&g_aap_gst_mu);
		}
		return 0;
	}

	void **vt = aaw_vtv_audio_player();
	if (!vt || *(void * const *)self != (void *)(vt + 2)) {
		return fn(self, out_vec);
	}

	int cfg_rebuf = AAW_REBUF_INIT_FRAMES;
	int rebuf_explicit = 0;
	aaw_read_audio_tuning(NULL, NULL, &cfg_rebuf, &rebuf_explicit);
	uint8_t running = *(const uint8_t *)((const char *)self + 0xe8);
	uint8_t stopping = *(const uint8_t *)((const char *)self + 0xe9);
	uint8_t play_called = *(const uint8_t *)((const char *)self + 0xea);
	void *main_loop = *(void * const *)((const char *)self + 0x128);
	uint8_t eos_queued = *(const uint8_t *)((const char *)self + 0x13b);
	uint8_t eos_frame_queued = *(const uint8_t *)((const char *)self + 0x175);

	pthread_mutex_t *fl_mu = (pthread_mutex_t *)((char *)self + 0x18);
	pthread_mutex_lock(fl_mu);
	size_t qlen = *(const size_t *)((const char *)self + 0x80);
	const void *list_hdr = (const void *)((const char *)self + 0x70);
	const void *head = *(void * const *)list_hdr;
	int front_is_eos = (qlen > 0 && ptr_plausible(head) && head != list_hdr &&
			    *(const uint8_t *)((const char *)head + 0x28) != 0);
	pthread_mutex_unlock(fl_mu);

	if ((rebuf_explicit && cfg_rebuf <= 0) || running == 0 || stopping != 0 || play_called == 0 ||
	    main_loop == NULL || eos_queued != 0 || eos_frame_queued != 0 || front_is_eos) {
		pthread_mutex_lock(&g_aap_gst_mu);
		if (g_aap_rebuf_slots[slot_idx].player == self) {
			g_aap_rebuf_slots[slot_idx].rebuf_armed = 0;
			g_aap_rebuf_slots[slot_idx].last_qlen = 0;
			g_aap_rebuf_slots[slot_idx].last_growth_ms = 0.0;
		}
		pthread_mutex_unlock(&g_aap_gst_mu);
		return fn(self, out_vec);
	}

	if (qlen == 0) {
		pthread_mutex_lock(&g_aap_gst_mu);
		if (g_aap_rebuf_slots[slot_idx].player == self) {
			g_aap_rebuf_slots[slot_idx].last_qlen = 0;
			g_aap_rebuf_slots[slot_idx].last_growth_ms = 0.0;
		}
		pthread_mutex_unlock(&g_aap_gst_mu);
		return 0;
	}

	double now_ms = aaw_mono_ms();
	int ready_to_flush = 0;
	int stale_flush = 0;
	int used_target = AAW_REBUF_INIT_FRAMES;
	int next_target = AAW_REBUF_INIT_FRAMES;
	unsigned log_cnt = 0;
	pthread_mutex_lock(&g_aap_gst_mu);
	if (g_aap_rebuf_slots[slot_idx].player == self && g_aap_rebuf_slots[slot_idx].rebuf_armed) {
		AapRebufSlot *sl = &g_aap_rebuf_slots[slot_idx];
		if (sl->target_rebuf_frames < AAW_REBUF_INIT_FRAMES) {
			sl->target_rebuf_frames = AAW_REBUF_INIT_FRAMES;
		}
		double since_underrun = (sl->underrun_at_ms > 0.0) ? (now_ms - sl->underrun_at_ms) : -1.0;
		int target = rebuf_explicit ? cfg_rebuf : sl->target_rebuf_frames;
		if (!rebuf_explicit && !sl->is_initial &&
		    since_underrun > AAW_REBUF_LIVE_WINDOW_MS &&
		    target > AAW_REBUF_INIT_FRAMES) {
			/* Stream sat idle longer than a live Wi-Fi scan (user Pause -> Play): resume
			 * quickly at the initial 8-frame threshold while preserving target_rebuf_frames
			 * for future live Wi-Fi scan bursts. */
			target = AAW_REBUF_INIT_FRAMES;
		}
		used_target = target;
		next_target = rebuf_explicit ? cfg_rebuf : sl->target_rebuf_frames;
		if (qlen >= (size_t)target) {
			int was_initial = sl->is_initial;
			int was_stale = sl->after_stale_flush;
			sl->rebuf_armed = 0;
			sl->is_initial = 0;
			sl->after_stale_flush = 0;
			sl->underrun_at_ms = 0.0;
			sl->last_qlen = 0;
			sl->last_growth_ms = 0.0;
			if (!rebuf_explicit && !was_initial && !was_stale &&
			    since_underrun >= 0.0 && since_underrun <= AAW_REBUF_LIVE_WINDOW_MS) {
				int stepped = (sl->target_rebuf_frames < AAW_REBUF_STALL_FRAMES)
					? AAW_REBUF_STALL_FRAMES
					: (sl->target_rebuf_frames + AAW_REBUF_STEP_FRAMES);
				if (stepped > AAW_REBUF_MAX_FRAMES) stepped = AAW_REBUF_MAX_FRAMES;
				sl->target_rebuf_frames = stepped;
			}
			next_target = rebuf_explicit ? cfg_rebuf : sl->target_rebuf_frames;
			log_cnt = ++sl->rebuf_count;
			ready_to_flush = 1;
		} else {
			if (qlen != sl->last_qlen || sl->last_growth_ms <= 0.0) {
				sl->last_qlen = qlen;
				sl->last_growth_ms = now_ms;
			} else if ((now_ms - sl->last_growth_ms) >= AAW_REBUF_STALE_FLUSH_MS) {
				/* Stream paused mid-accumulation: flush buffered tail cleanly; GstQueue's
				 * subsequent "underrun" signal will re-arm cushion recovery without stepping up. */
				sl->rebuf_armed = 0;
				sl->is_initial = 0;
				sl->after_stale_flush = 1;
				sl->underrun_at_ms = 0.0;
				sl->last_qlen = 0;
				sl->last_growth_ms = 0.0;
				ready_to_flush = 1;
				stale_flush = 1;
			}
		}
	} else {
		ready_to_flush = 1;
	}
	pthread_mutex_unlock(&g_aap_gst_mu);

	if (!ready_to_flush) {
		return 0;
	}
	if (!stale_flush && log_cnt > 0 && (log_cnt <= 10u || (log_cnt % 25u) == 0u)) {
		cpaac_log_ext("aaw-gst: rebuilt Media AudioPlayer Wi-Fi cushion (%zu/%d frames, next=%d) (#%u)",
			      qlen, used_target, next_target, log_cnt);
	}
	uint8_t got = fn(self, out_vec);
	if (got != 0) {
		__atomic_store_n(&g_aap_rebuf_slots[slot_idx].had_frame, 1, __ATOMIC_RELEASE);
	}
	return got;
}

static int aaw_hook_vp_startPipeline(void *self)
{
	VpStartPipeFn fn = __atomic_load_n(&g_real_vp_start_pipe, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (VpStartPipeFn)dlsym(RTLD_DEFAULT, "_ZN11VideoPlayer13startPipelineEv");
		if (fn && !aaw_is_self_addr((const void *)fn)) {
			__atomic_store_n(&g_real_vp_start_pipe, fn, __ATOMIC_RELEASE);
		}
	}
	if (!fn || aaw_is_self_addr((const void *)fn)) return 0;

	int rc = fn(self);
	void **vt = aaw_vtv_video_player();
	if (ptr_plausible(self) && vt != NULL && *(void * const *)self == (void *)(vt + 2) && aaw_gst_fix_enabled()) {
		void *vqueue = *(void * const *)((const char *)self + 0x88);
		GObjectSetFn gset = aaw_get_g_object_set();
		if (vqueue != NULL && gset != NULL) {
			gset(vqueue, "max-size-bytes", (unsigned int)4194304U, (const char *)NULL);
			static int logged = 0;
			if (!__atomic_exchange_n(&logged, 1, __ATOMIC_ACQ_REL)) {
				cpaac_log_ext("aaw-gst: widened VideoPlayer videoqueue max-size-bytes 1000000 -> 4194304 B");
			}
		}
	}
	return rc;
}

/* Bound ONLY in libAAPMediaFramework.so's GOT: stock AudioPlayer::queueMediaFrame (0xd581) forgets
 * to check `!m_bIsGSTPlayStartCalled` ([rbx+0x168]), so whenever `m_frameList.size() > threshold`
 * during a Wi-Fi burst it re-invokes `gst_element_set_state(pipeline, GST_STATE_PLAYING)` on GAL's
 * shared :5288 Video+Audio TCP reader thread. Deduplicate redundant PLAYING->PLAYING transitions
 * for tracked AudioPlayer pipelines while passing NULL/PAUSED/READY and VideoPlayer straight through. */
static int aaw_hook_gst_element_set_state(void *element, int state)
{
	GstSetStateFn fn = __atomic_load_n(&g_real_gst_set_state, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (GstSetStateFn)dlsym(RTLD_DEFAULT, "gst_element_set_state");
		if (fn && !aaw_is_self_addr((const void *)fn)) {
			__atomic_store_n(&g_real_gst_set_state, fn, __ATOMIC_RELEASE);
		}
	}
	if (!fn || aaw_is_self_addr((const void *)fn)) return 0;

	if (element != NULL) {
		int is_audio_pipe = 0;
		int already_playing = 0;
		pthread_mutex_lock(&g_aap_gst_mu);
		for (int i = 0; i < 4; i++) {
			if (g_aap_audio_pipes[i].pipe == element) {
				is_audio_pipe = 1;
				if (state != 4 /* GST_STATE_PLAYING */) {
					g_aap_audio_pipes[i].playing = 0;
					if (state <= 2 /* GST_STATE_NULL / GST_STATE_READY */) {
						aap_clear_rebuf_for_pipe_locked(element);
					}
					if (state == 1 /* GST_STATE_NULL */) {
						/* AudioPlayer::stopPipeline() unrefs/frees the pipeline right after
						 * GST_STATE_NULL; drop the tracked pointer immediately to prevent UAF. */
						g_aap_audio_pipes[i].pipe = NULL;
					}
				} else if (g_aap_audio_pipes[i].playing) {
					already_playing = 1;
				}
				break;
			}
		}
		pthread_mutex_unlock(&g_aap_gst_mu);

		if (is_audio_pipe && state == 4 && aaw_gst_fix_enabled()) {
			if (already_playing) {
				return 1; /* GST_STATE_CHANGE_SUCCESS */
			}
			int rc = fn(element, state);
			if (rc != 0 /* != GST_STATE_CHANGE_FAILURE */) {
				pthread_mutex_lock(&g_aap_gst_mu);
				for (int i = 0; i < 4; i++) {
					if (g_aap_audio_pipes[i].pipe == element) {
						g_aap_audio_pipes[i].playing = 1;
						break;
					}
				}
				pthread_mutex_unlock(&g_aap_gst_mu);
			}
			return rc;
		}
	}
	return fn(element, state);
}

static void aaw_stop_tracked_audio_pipes(void)
{
	void *pipes[4] = { NULL, NULL, NULL, NULL };
	int np = 0;
	pthread_mutex_lock(&g_aap_gst_mu);
	for (int i = 0; i < 4; i++) {
		if (g_aap_audio_pipes[i].pipe != NULL) {
			if (g_aap_audio_pipes[i].playing != 0) {
				pipes[np++] = g_aap_audio_pipes[i].pipe;
			}
			g_aap_audio_pipes[i].pipe = NULL;
			g_aap_audio_pipes[i].playing = 0;
		}
	}
	memset(g_aap_rebuf_slots, 0, sizeof(g_aap_rebuf_slots));
	pthread_mutex_unlock(&g_aap_gst_mu);

	if (np == 0) return;
	GstSetStateFn fn = __atomic_load_n(&g_real_gst_set_state, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (GstSetStateFn)dlsym(RTLD_DEFAULT, "gst_element_set_state");
		if (fn && !aaw_is_self_addr((const void *)fn)) {
			__atomic_store_n(&g_real_gst_set_state, fn, __ATOMIC_RELEASE);
		}
	}
	if (!fn || aaw_is_self_addr((const void *)fn)) return;
	for (int i = 0; i < np; i++) {
		if (ptr_plausible(pipes[i])) {
			(void)fn(pipes[i], 1 /* GST_STATE_NULL */);
		}
	}
}

/* Flush ultra-short (< 10-frame) guidance/notification chimes immediately on EOS so widening
 * AudioPlayer::queueMediaFrame's pre-buffer threshold from 4 -> 10 frames never drops a short beep
 * at AudioPlayer::queueEOSFrame's `if (!m_bIsGSTPlayStartCalled) onEndOfStream()` check (0xf8c1). */
static void aaw_hook_mfi_queueEOSFrame(void *mfi, int session_id, long ts)
{
	MfiQueueEosFn fn = __atomic_load_n(&g_real_mfi_queue_eos, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (MfiQueueEosFn)dlsym(RTLD_DEFAULT, "_ZN23MediaFrameworkInterface13queueEOSFrameEil");
		if (fn && !aaw_is_self_addr((const void *)fn)) {
			__atomic_store_n(&g_real_mfi_queue_eos, fn, __ATOMIC_RELEASE);
		}
	}
	if (!fn || aaw_is_self_addr((const void *)fn)) return;

	if (mfi != NULL && aaw_gst_fix_enabled()) {
		void **vt = aaw_vtv_audio_player();
		void *player = *(void * const *)mfi;
		if (ptr_plausible(player) && vt != NULL && *(void * const *)player == (void *)(vt + 2)) {
			uint8_t play_called = *(const uint8_t *)((const char *)player + 0xea);
			uint8_t gst_started = *(const uint8_t *)((const char *)player + 0x168);
			size_t qlen         = *(const size_t *)((const char *)player + 0x80);
			void *pipe          = *(void * const *)((const char *)player + 0xf0);
			if (play_called != 0 && gst_started == 0 && qlen > 0 && pipe != NULL) {
				(void)aaw_hook_gst_element_set_state(pipe, 4 /* GST_STATE_PLAYING */);
				*(uint8_t *)((char *)player + 0x168) = 1;
				*(uint8_t *)((char *)player + 0x174) = 1;
			}
		}
	}
	fn(mfi, session_id, ts);
}

typedef struct {
	const char *name;
	const char *def_dso;
	const char *patch_dso;
	void       *hook_fn;
	void      **real_slot;
} LhuGotHookSpec;

static int get_vma_prot(uintptr_t addr)
{
	FILE *f = fopen("/proc/self/maps", "r");
	if (!f) return -1;
	char line[512];
	int prot = -1;
	while (fgets(line, sizeof(line), f)) {
		unsigned long lo = 0, hi = 0;
		char perms[8] = "";
		if (sscanf(line, "%lx-%lx %7s", &lo, &hi, perms) == 3) {
			if (addr >= (uintptr_t)lo && addr < (uintptr_t)hi) {
				prot = 0;
				if (perms[0] == 'r') prot |= PROT_READ;
				if (perms[1] == 'w') prot |= PROT_WRITE;
				if (perms[2] == 'x') prot |= PROT_EXEC;
				break;
			}
		}
	}
	fclose(f);
	return prot;
}

static int patch_got_entry(void **slot, void *new_fn)
{
	if (!slot || !new_fn) return 0;
	if (__atomic_load_n(slot, __ATOMIC_ACQUIRE) == new_fn) return 0;

	int orig_prot = get_vma_prot((uintptr_t)slot);
	if (orig_prot >= 0 && (orig_prot & PROT_WRITE)) {
		__atomic_store_n(slot, new_fn, __ATOMIC_RELEASE);
		return 1;
	}

	long psize = sysconf(_SC_PAGESIZE);
	if (psize <= 0) psize = 4096;
	uintptr_t page = (uintptr_t)slot & ~(uintptr_t)(psize - 1);
	if (mprotect((void *)page, (size_t)psize, PROT_READ | PROT_WRITE) != 0) {
		return 0;
	}
	__atomic_store_n(slot, new_fn, __ATOMIC_RELEASE);
	if (orig_prot >= 0 && !(orig_prot & PROT_WRITE)) {
		(void)mprotect((void *)page, (size_t)psize, orig_prot);
	}
	return 1;
}

static uintptr_t elf_dyn_ptr(Elf64_Addr base, Elf64_Addr ptr)
{
	return (base != 0 && ptr < base) ? (uintptr_t)(base + ptr) : (uintptr_t)ptr;
}

typedef struct {
	LhuGotHookSpec *specs;
	size_t          nspecs;
	void           *self_base;
	const char     *cur_dso_name;
	int             pass;
	int             patched;
	int             modules_patched;
} LhuGotWalkCtx;

static void scan_rela_table(Elf64_Addr base, int resolve_only,
			    const Elf64_Rela *rela, size_t rela_bytes,
			    const Elf64_Sym *symtab, const char *strtab, size_t strsz,
			    LhuGotWalkCtx *ctx)
{
	if (!rela || !symtab || !strtab || rela_bytes < sizeof(Elf64_Rela)) return;
	size_t count = rela_bytes / sizeof(Elf64_Rela);
	for (size_t i = 0; i < count; i++) {
		uint32_t rtype = (uint32_t)ELF64_R_TYPE(rela[i].r_info);
		if (rtype != R_X86_64_JUMP_SLOT && rtype != R_X86_64_GLOB_DAT) continue;
		uint32_t sym_idx = (uint32_t)ELF64_R_SYM(rela[i].r_info);
		if (sym_idx == 0) continue;
		const Elf64_Sym *sym = &symtab[sym_idx];
		if (sym->st_name == 0 || (strsz > 0 && sym->st_name >= strsz)) continue;
		const char *sname = strtab + sym->st_name;

		for (size_t k = 0; k < ctx->nspecs; k++) {
			LhuGotHookSpec *sp = &ctx->specs[k];
			if (strcmp(sname, sp->name) != 0) continue;

			if (resolve_only) {
				if (sp->def_dso != NULL && strstr(ctx->cur_dso_name, sp->def_dso) == NULL) {
					break;
				}
				if (!__atomic_load_n(sp->real_slot, __ATOMIC_ACQUIRE) &&
				    sym->st_shndx != SHN_UNDEF && sym->st_value != 0) {
					void *cand = (void *)(base + sym->st_value);
					if (!aaw_is_self_addr(cand)) {
						__atomic_store_n(sp->real_slot, cand, __ATOMIC_RELEASE);
					}
				}
			} else {
				if (sp->patch_dso != NULL && strstr(ctx->cur_dso_name, sp->patch_dso) == NULL) {
					break;
				}
				void *real_fn = __atomic_load_n(sp->real_slot, __ATOMIC_ACQUIRE);
				if (real_fn && real_fn != sp->hook_fn) {
					void **slot = (void **)(base + rela[i].r_offset);
					if (patch_got_entry(slot, sp->hook_fn)) {
						ctx->patched++;
						if (sp->hook_fn == (void *)aaw_hook_ap_dequeueEncodedFrame) {
							__atomic_fetch_add(&g_aaw_deq_got_bound, 1, __ATOMIC_RELAXED);
						}
					}
				}
			}
			break;
		}
	}
}

static int lhu_phdr_cb(struct dl_phdr_info *info, size_t size, void *data)
{
	(void)size;
	LhuGotWalkCtx *ctx = (LhuGotWalkCtx *)data;
	if (!info || !info->dlpi_phdr) return 0;

	const char *name = info->dlpi_name ? info->dlpi_name : "";
	ctx->cur_dso_name = name;
	if (strstr(name, "linux-vdso") != NULL) return 0;
	if (ctx->self_base != NULL && (void *)info->dlpi_addr == ctx->self_base) return 0;
	if (strstr(name, "libcpaac.so") != NULL || strstr(name, "libCarPlayAppFramework.so") != NULL) {
		return 0;
	}

	int is_def_mod = (name[0] != '\0' &&
			  (strstr(name, "liblinux-head-unit.so") != NULL ||
			   strstr(name, "libreceiver-lib.so") != NULL ||
			   strstr(name, "libAAPMediaFramework.so") != NULL ||
			   strstr(name, "libgstreamer-1.0.so") != NULL));
	if (ctx->pass == 1 && !is_def_mod) return 0;

	const Elf64_Dyn *dyn = NULL;
	for (Elf64_Half i = 0; i < info->dlpi_phnum; i++) {
		if (info->dlpi_phdr[i].p_type == PT_DYNAMIC) {
			dyn = (const Elf64_Dyn *)(info->dlpi_addr + info->dlpi_phdr[i].p_vaddr);
			break;
		}
	}
	if (!dyn) return 0;

	const char       *strtab   = NULL;
	const Elf64_Sym  *symtab   = NULL;
	size_t            strsz    = 0;
	const Elf64_Rela *jmprel   = NULL;
	size_t            pltrelsz = 0;
	int64_t           pltrel   = DT_RELA;
	const Elf64_Rela *rela     = NULL;
	size_t            relasz   = 0;

	for (const Elf64_Dyn *d = dyn; d->d_tag != DT_NULL; d++) {
		switch (d->d_tag) {
		case DT_STRTAB:   strtab   = (const char *)elf_dyn_ptr(info->dlpi_addr, d->d_un.d_ptr); break;
		case DT_SYMTAB:   symtab   = (const Elf64_Sym *)elf_dyn_ptr(info->dlpi_addr, d->d_un.d_ptr); break;
		case DT_STRSZ:    strsz    = (size_t)d->d_un.d_val; break;
		case DT_JMPREL:   jmprel   = (const Elf64_Rela *)elf_dyn_ptr(info->dlpi_addr, d->d_un.d_ptr); break;
		case DT_PLTRELSZ: pltrelsz = (size_t)d->d_un.d_val; break;
		case DT_PLTREL:   pltrel   = (int64_t)d->d_un.d_val; break;
		case DT_RELA:     rela     = (const Elf64_Rela *)elf_dyn_ptr(info->dlpi_addr, d->d_un.d_ptr); break;
		case DT_RELASZ:   relasz   = (size_t)d->d_un.d_val; break;
		default: break;
		}
	}
	if (!strtab || !symtab) return 0;

	if (ctx->pass == 1) {
		if (jmprel && pltrelsz > 0 && pltrel == DT_RELA) {
			scan_rela_table(info->dlpi_addr, 1, jmprel, pltrelsz, symtab, strtab, strsz, ctx);
		}
		if (rela && relasz > 0) {
			scan_rela_table(info->dlpi_addr, 1, rela, relasz, symtab, strtab, strsz, ctx);
		}
		void *lhu_dl = dlopen(name, RTLD_LAZY | RTLD_NOLOAD);
		if (lhu_dl) {
			for (size_t k = 0; k < ctx->nspecs; k++) {
				LhuGotHookSpec *sp = &ctx->specs[k];
				if (sp->def_dso != NULL && strstr(name, sp->def_dso) == NULL) continue;
				if (__atomic_load_n(sp->real_slot, __ATOMIC_ACQUIRE)) continue;
				void *cand = dlsym(lhu_dl, sp->name);
				if (cand && !aaw_is_self_addr(cand)) {
					__atomic_store_n(sp->real_slot, cand, __ATOMIC_RELEASE);
				}
			}
			dlclose(lhu_dl);
		}
		return 0;
	}

	int before = ctx->patched;
	if (jmprel && pltrelsz > 0 && pltrel == DT_RELA) {
		scan_rela_table(info->dlpi_addr, 0, jmprel, pltrelsz, symtab, strtab, strsz, ctx);
	}
	if (rela && relasz > 0) {
		scan_rela_table(info->dlpi_addr, 0, rela, relasz, symtab, strtab, strsz, ctx);
	}
	if (ctx->patched > before) {
		ctx->modules_patched++;
	}
	return 0;
}

/* Self-verified in-memory threshold tuning for libAAPMediaFramework.so (#61):
 *   1. AudioPlayer::queueMediaFrame (+0x145): widen startup pre-buffer from > 3 (4 frames = ~42-80 ms,
 *      starves on normal 100-200 ms 5 GHz Wi-Fi scans) -> > 9 (10 frames = ~110-210 ms cushion).
 *   2. AudioPlayer::dequeueAudioFrame (+0xdd): widen `_M_clear()` queue-wipe threshold from > 40
 *      (0x28 = ~0.42-0.85 s, causing 0.5-1.0 s Spotify/Google Maps cutouts on Wi-Fi bursts) -> > 127
 *      (0x7f = ~1.35-2.70 s).
 * Fails closed without touching memory if surrounding instruction bytes differ on any unit. */
static int patch_verified_text_u8(uint8_t *site, size_t len, const uint8_t *expect,
				  size_t imm_off, uint8_t new_imm)
{
	if (!site || !expect || imm_off >= len) return 0;
	for (size_t i = 0; i < len; i++) {
		if (i == imm_off) {
			if (site[i] != expect[i] && site[i] != new_imm) return 0;
		} else if (site[i] != expect[i]) {
			return 0;
		}
	}
	if (site[imm_off] == new_imm) return 1;

	long psize = sysconf(_SC_PAGESIZE);
	if (psize <= 0) psize = 4096;
	uintptr_t page = (uintptr_t)(site + imm_off) & ~(uintptr_t)(psize - 1);
	int orig_prot = get_vma_prot((uintptr_t)(site + imm_off));
	if (orig_prot < 0) orig_prot = PROT_READ | PROT_EXEC;
	if (mprotect((void *)page, (size_t)psize, PROT_READ | PROT_WRITE | PROT_EXEC) != 0) {
		if (mprotect((void *)page, (size_t)psize, PROT_READ | PROT_WRITE) != 0) {
			return 0;
		}
	}
	__atomic_store_n(site + imm_off, new_imm, __ATOMIC_RELEASE);
	(void)mprotect((void *)page, (size_t)psize, orig_prot);
	return 1;
}

static void install_aap_audio_patches(void)
{
	if (!aaw_gst_fix_enabled()) return;

	static const uint8_t qmf_sig[27] = {
		0x80, 0xbb, 0xea, 0x00, 0x00, 0x00, 0x00,
		0x0f, 0x84, 0x9f, 0x02, 0x00, 0x00,
		0x48, 0x83, 0xbb, 0x80, 0x00, 0x00, 0x00, 0x03,
		0x0f, 0x86, 0x91, 0x02, 0x00, 0x00
	};
	static const uint8_t daf_sig[17] = {
		0x48, 0x8b, 0x83, 0x80, 0x00, 0x00, 0x00,
		0x48, 0x89, 0x04, 0x24,
		0x48, 0x83, 0xf8, 0x28,
		0x76, 0x39
	};

	int prebuf_frames = AAW_PREBUF_DEFAULT_FRAMES;
	aaw_read_audio_tuning(&prebuf_frames, NULL, NULL, NULL);

	uint8_t *qmf = (uint8_t *)dlsym(RTLD_DEFAULT, "_ZN11AudioPlayer15queueMediaFrameEimPhml");
	uint8_t *daf = (uint8_t *)dlsym(RTLD_DEFAULT, "_ZN11AudioPlayer17dequeueAudioFrameEP10AudioFrame");
	int ok_prebuf = 0, ok_cap = 0;
	if (prebuf_frames > 4 && qmf && !aaw_is_self_addr(qmf)) {
		uint8_t prebuf_imm = (uint8_t)(prebuf_frames - 1);
		ok_prebuf = patch_verified_text_u8(qmf + 0x131, sizeof(qmf_sig), qmf_sig, 20, prebuf_imm);
	}
	if (daf && !aaw_is_self_addr(daf)) {
		ok_cap = patch_verified_text_u8(daf + 0xcf, sizeof(daf_sig), daf_sig, 14, 0x7f);
	}
	if (prebuf_frames > 4) {
		cpaac_log_ext("aaw-gst: AudioPlayer Wi-Fi buffer tuning prebuf_4_to_%d=%d drop_cap_40_to_127=%d",
			      prebuf_frames, ok_prebuf, ok_cap);
	} else {
		cpaac_log_ext("aaw-gst: AudioPlayer Wi-Fi buffer tuning prebuf=stock(4) drop_cap_40_to_127=%d",
			      ok_cap);
	}
}

static void install_lhu_got_hooks(void)
{
	static int installed = 0;
	if (__atomic_exchange_n(&installed, 1, __ATOMIC_ACQ_REL)) return;

	LhuGotHookSpec specs[] = {
		{ "_ZN19PeriodicPingChecker12getTimestampEv",
		  "liblinux-head-unit.so", NULL,
		  (void *)aaw_hook_ppc_getTimestamp,
		  (void **)&g_real_ppc_get_ts },
		{ "_ZN5Timer9set_timerEPilPFviPvES1_",
		  "liblinux-head-unit.so", NULL,
		  (void *)aaw_hook_lhu_set_timer,
		  (void **)&g_real_lhu_set_timer },
		{ "_ZN19PeriodicPingChecker12checkTimeoutEll",
		  "liblinux-head-unit.so", NULL,
		  (void *)aaw_hook_ppc_checkTimeout,
		  (void **)&g_real_ppc_check_timeout },
		{ "_ZN13MediaSinkBase10sendConfigEi",
		  "libreceiver-lib.so", NULL,
		  (void *)aaw_hook_msb_sendConfig,
		  (void **)&g_real_msb_send_config },
		{ "_ZN13MediaSinkBase9ackFramesEij",
		  "libreceiver-lib.so", "liblinux-head-unit.so",
		  (void *)aaw_hook_msb_ackFrames,
		  (void **)&g_real_msb_ack_frames },
		{ "_ZN13DeviceManager15setByeByeReasonE12ByeByeReason",
		  "liblinux-head-unit.so", NULL,
		  (void *)aaw_hook_dm_setByeByeReason,
		  (void **)&g_real_dm_set_byebye },
		{ "_ZN13TransportBase16setIOErrorStatusEb",
		  "liblinux-head-unit.so", NULL,
		  (void *)aaw_hook_tb_setIOErrorStatus,
		  (void **)&g_real_tb_set_io_err },
		{ "_ZN16CAndroidAutoMain6deinitEv",
		  "liblinux-head-unit.so", NULL,
		  (void *)aaw_hook_aam_deinit,
		  (void **)&g_real_aam_deinit },
		{ "_ZN11AudioPlayer13startPipelineEv",
		  "libAAPMediaFramework.so", NULL,
		  (void *)aaw_hook_ap_startPipeline,
		  (void **)&g_real_ap_start_pipe },
		{ "_ZN11AudioPlayer19dequeueEncodedFrameERSt6vectorIhSaIhEE",
		  "libAAPMediaFramework.so", "libAAPMediaFramework.so",
		  (void *)aaw_hook_ap_dequeueEncodedFrame,
		  (void **)&g_real_ap_deq_enc },
		{ "_ZN11VideoPlayer13startPipelineEv",
		  "libAAPMediaFramework.so", NULL,
		  (void *)aaw_hook_vp_startPipeline,
		  (void **)&g_real_vp_start_pipe },
		{ "gst_element_set_state",
		  "libgstreamer-1.0.so", "libAAPMediaFramework.so",
		  (void *)aaw_hook_gst_element_set_state,
		  (void **)&g_real_gst_set_state },
		{ "_ZN23MediaFrameworkInterface13queueEOSFrameEil",
		  "libAAPMediaFramework.so", NULL,
		  (void *)aaw_hook_mfi_queueEOSFrame,
		  (void **)&g_real_mfi_queue_eos },
	};

	LhuGotWalkCtx ctx;
	ctx.specs           = specs;
	ctx.nspecs          = sizeof(specs) / sizeof(specs[0]);
	ctx.self_base       = aaw_self_dso_base();
	ctx.cur_dso_name    = "";
	ctx.pass            = 1;
	ctx.patched         = 0;
	ctx.modules_patched = 0;

	/* Pass 1: resolve real definitions inside target DSOs */
	dl_iterate_phdr(lhu_phdr_cb, &ctx);
	if (!__atomic_load_n(&g_real_gst_set_state, __ATOMIC_ACQUIRE)) {
		void * gs = dlsym(RTLD_DEFAULT, "gst_element_set_state");
		if (gs && !aaw_is_self_addr(gs)) {
			__atomic_store_n(&g_real_gst_set_state, (GstSetStateFn)gs, __ATOMIC_RELEASE);
		}
	}

	/* Pass 2: rebind GOT/PLT slots across AppProjection, liblinux-head-unit.so, libAAPMediaFramework.so, etc. */
	ctx.pass = 2;
	dl_iterate_phdr(lhu_phdr_cb, &ctx);

	cpaac_log_ext("aaw: bound %d GOT slot(s) across %d module(s) for LHU + AAPMediaFramework (CLOCK_MONOTONIC + 15s Wi-Fi ping + VideoSink + GStreamer buffers)",
		      ctx.patched, ctx.modules_patched);
	install_aap_audio_patches();
}

/* ---- Issue #146: Dual Navigation GOT hooks for CAndroidAutoInterface ----
 * `liblinux-head-unit.so` precedes `libCarPlayAppFramework.so` (libcpaac.so) in AppProjection's
 * DT_NEEDED list, so PLT calls in AppProjection to `CAndroidAutoInterface::{C1Eb,init,D1Ev,
 * sendNaviFocusChange}` must be rebound via GOT rather than plain ELF symbol interposition.
 * Installed unconditionally at AppProjection startup (whenever cpaac.off is absent) so:
 *   1. `g_aa_iface` is captured at cold boot before any route starts (even if dual_nav is toggled
 *      live mid-drive or is already on at boot).
 *   2. When `cpaac_dual_nav_enabled()` is on, `sendNaviFocusChange(1 = NATIVE)` from onboard
 *      AppNavi is dropped so Google Maps / Waze navigation stays active on Android Auto.
 *   3. When `cpaac.c` suppresses `set_navi_route_guide_application(0x6f, true)`, it calls
 *      `aaw_dual_nav_grant_aa_focus()` -> real `sendNaviFocusChange(2 = PROJECTED)` directly. */
typedef void    (*AaIfaceCtorFn)(void *, uint8_t);
typedef uint8_t (*AaIfaceInitFn)(void *, uint32_t);
typedef void    (*AaIfaceDeinitFn)(void *);
typedef void    (*AaIfaceDtorFn)(void *);
typedef void    (*AaSendNaviFocusFn)(void *, int);
typedef void    (*AaSendNightModeFn)(void *, uint8_t);

#ifndef AAW_CPAAC_OFF_FLAG
#define AAW_CPAAC_OFF_FLAG CPAAC_RUNDIR "/cpaac.off"
#endif

static pthread_once_t   g_aa_night_mu_once = PTHREAD_ONCE_INIT;
static pthread_mutex_t  g_aa_night_mu;
static void aaw_night_mu_init(void)
{
	pthread_mutexattr_t attr;
	pthread_mutexattr_init(&attr);
	pthread_mutexattr_settype(&attr, PTHREAD_MUTEX_RECURSIVE);
	pthread_mutex_init(&g_aa_night_mu, &attr);
	pthread_mutexattr_destroy(&attr);
}
static void aaw_night_lock(void)
{
	pthread_once(&g_aa_night_mu_once, aaw_night_mu_init);
	pthread_mutex_lock(&g_aa_night_mu);
}
static void aaw_night_unlock(void)
{
	pthread_mutex_unlock(&g_aa_night_mu);
}

static void             *g_aa_iface;
static int               g_aa_inited;
static int               g_aa_raw_night;
static int               g_aa_raw_night_seen;
static AaIfaceCtorFn     g_real_aa_iface_ctor;
static AaIfaceInitFn     g_real_aa_iface_init;
static AaIfaceDeinitFn   g_real_aa_iface_deinit;
static AaIfaceDtorFn     g_real_aa_iface_dtor;
static AaSendNaviFocusFn g_real_aa_send_navi_focus;
static AaSendNightModeFn g_real_aa_send_night_mode;

static void aaw_hook_aa_iface_ctor(void *self, uint8_t arg)
{
	AaIfaceCtorFn fn = __atomic_load_n(&g_real_aa_iface_ctor, __ATOMIC_ACQUIRE);
	if (fn) fn(self, arg);
	if (self) {
		aaw_night_lock();
		__atomic_store_n(&g_aa_iface, self, __ATOMIC_RELEASE);
		__atomic_store_n(&g_aa_inited, 0, __ATOMIC_RELEASE);
		__atomic_store_n(&g_aa_applied_night, -1, __ATOMIC_RELEASE);
		aaw_night_unlock();
	}
}

static uint8_t aaw_hook_aa_iface_init(void *self, uint32_t arg)
{
	if (self) __atomic_store_n(&g_aa_iface, self, __ATOMIC_RELEASE);
	AaIfaceInitFn fn = __atomic_load_n(&g_real_aa_iface_init, __ATOMIC_ACQUIRE);
	uint8_t ok = fn ? fn(self, arg) : 0;
	if (self) {
		int log_want = -1, log_raw = -1;
		aaw_night_lock();
		__atomic_store_n(&g_aa_iface, self, __ATOMIC_RELEASE);
		__atomic_store_n(&g_aa_inited, ok ? 1 : 0, __ATOMIC_RELEASE);
		__atomic_store_n(&g_aa_applied_night, -1, __ATOMIC_RELEASE);
		if (ok && access(AAW_CPAAC_OFF_FLAG, F_OK) != 0) {
			AaSendNightModeFn nfn = __atomic_load_n(&g_real_aa_send_night_mode, __ATOMIC_ACQUIRE);
			if (nfn) {
				int raw = __atomic_load_n(&g_aa_raw_night_seen, __ATOMIC_ACQUIRE)
					  ? __atomic_load_n(&g_aa_raw_night, __ATOMIC_RELAXED)
					  : -1;
				int want = cpaac_resolve_night_mode(raw);
				if (want >= 0) {
					nfn(self, (uint8_t)(want ? 1 : 0));
					__atomic_store_n(&g_aa_applied_night, want, __ATOMIC_RELEASE);
					log_want = want;
					log_raw = raw;
				}
			}
		}
		aaw_night_unlock();
		if (log_want >= 0) {
			cpaac_log_ext("aa-theme: init sync -> %s (sensor=%d)",
				      log_want ? "dark" : "light", log_raw);
		}
	}
	return ok;
}

static void aaw_hook_aa_iface_deinit(void *self)
{
	AaIfaceDeinitFn fn = __atomic_load_n(&g_real_aa_iface_deinit, __ATOMIC_ACQUIRE);
	aaw_night_lock();
	__atomic_store_n(&g_aa_inited, 0, __ATOMIC_RELEASE);
	__atomic_store_n(&g_aa_applied_night, -1, __ATOMIC_RELEASE);
	if (fn) fn(self);
	aaw_night_unlock();
}

static void aaw_hook_aa_iface_dtor(void *self)
{
	AaIfaceDtorFn fn = __atomic_load_n(&g_real_aa_iface_dtor, __ATOMIC_ACQUIRE);
	aaw_night_lock();
	if (self) {
		void *expected = self;
		if (__atomic_compare_exchange_n(&g_aa_iface, &expected, NULL, 0,
						__ATOMIC_RELEASE, __ATOMIC_RELAXED)) {
			__atomic_store_n(&g_aa_inited, 0, __ATOMIC_RELEASE);
			__atomic_store_n(&g_aa_applied_night, -1, __ATOMIC_RELEASE);
		}
	}
	if (fn) fn(self);
	aaw_night_unlock();
}

static void aaw_hook_aa_send_navi_focus(void *self, int focus)
{
	if (self) __atomic_store_n(&g_aa_iface, self, __ATOMIC_RELEASE);
	if (focus == 1 && cpaac_dual_nav_enabled()) {
		cpaac_log_ext("dual_nav: dropped AA sendNaviFocusChange(1=NATIVE) so phone nav stays active");
		return;
	}
	AaSendNaviFocusFn fn = __atomic_load_n(&g_real_aa_send_navi_focus, __ATOMIC_ACQUIRE);
	if (fn) fn(self, focus);
}

void aaw_dual_nav_grant_aa_focus(void)
{
	void *aa = __atomic_load_n(&g_aa_iface, __ATOMIC_ACQUIRE);
	AaSendNaviFocusFn fn = __atomic_load_n(&g_real_aa_send_navi_focus, __ATOMIC_ACQUIRE);
	if (!aa || !fn) {
		cpaac_log_ext("dual_nav: cannot synthesize AA sendNaviFocusChange(2) (aa=%p fn=%p)",
			      aa, (void *)fn);
		return;
	}
	cpaac_log_ext("dual_nav: synthesizing AA sendNaviFocusChange(2=PROJECTED) after suppressing AppManager cancel");
	fn(aa, 2);
}

static void aaw_hook_aa_send_night_mode(void *self, uint8_t is_night)
{
	AaSendNightModeFn fn = __atomic_load_n(&g_real_aa_send_night_mode, __ATOMIC_ACQUIRE);
	int raw = is_night ? 1 : 0;
	__atomic_store_n(&g_aa_raw_night, raw, __ATOMIC_RELAXED);
	__atomic_store_n(&g_aa_raw_night_seen, 1, __ATOMIC_RELEASE);
	if (access(AAW_CPAAC_OFF_FLAG, F_OK) == 0) {
		if (fn) fn(self, is_night);
		return;
	}
	int want = cpaac_resolve_night_mode(raw);
	if (want < 0) want = raw;
	int prev;
	aaw_night_lock();
	if (self) __atomic_store_n(&g_aa_iface, self, __ATOMIC_RELEASE);
	prev = __atomic_exchange_n(&g_aa_applied_night, want, __ATOMIC_ACQ_REL);
	if (fn) fn(self, (uint8_t)(want ? 1 : 0));
	aaw_night_unlock();
	if (want != raw || want != prev) {
		cpaac_log_ext("aa-theme: sendNightModeData sensor=%d -> applied=%d", raw, want);
	}
}

void aaw_poll_vehicle_gui_theme(void)
{
	if (access(AAW_CPAAC_OFF_FLAG, F_OK) == 0) return;
	int raw = __atomic_load_n(&g_aa_raw_night_seen, __ATOMIC_ACQUIRE)
		  ? __atomic_load_n(&g_aa_raw_night, __ATOMIC_RELAXED)
		  : -1;
	int want = cpaac_resolve_night_mode(raw);
	int cur = __atomic_load_n(&g_aa_applied_night, __ATOMIC_ACQUIRE);
	if (want < 0 || want == cur) return;
	int sent = 0;
	aaw_night_lock();
	void *aa = __atomic_load_n(&g_aa_iface, __ATOMIC_ACQUIRE);
	int inited = __atomic_load_n(&g_aa_inited, __ATOMIC_ACQUIRE);
	AaSendNightModeFn fn = __atomic_load_n(&g_real_aa_send_night_mode, __ATOMIC_ACQUIRE);
	if (aa && inited && fn) {
		fn(aa, (uint8_t)(want ? 1 : 0));
		__atomic_store_n(&g_aa_applied_night, want, __ATOMIC_RELEASE);
		sent = 1;
	}
	aaw_night_unlock();
	if (sent) {
		cpaac_log_ext("aa-theme: live transition -> %s (sensor=%d)",
			      want ? "dark" : "light", raw);
	}
}

static void install_dual_nav_got_hooks(void);

/* ---- Issue #128: Console TUNE Press -> AA Play/Pause GOT hook ---- */
typedef void (*AaSendKeyEventFn)(void *, unsigned int, int);
static AaSendKeyEventFn g_real_aa_send_key_event;
extern int cpaac_tune_rewrite_aa_key(unsigned int *keycode, int action);

static void aaw_hook_aa_send_key_event(void *self, unsigned int keycode, int action)
{
	if (access(AAW_CPAAC_OFF_FLAG, F_OK) != 0) {
		(void)cpaac_tune_rewrite_aa_key(&keycode, action);
	}
	AaSendKeyEventFn fn = __atomic_load_n(&g_real_aa_send_key_event, __ATOMIC_ACQUIRE);
	if (fn) fn(self, keycode, action);
}

/* ---- mute keys ---- */
#define AA_MUTE_SETTLE_MS 1500.0	/* the phone may tell its new state this late; iap2bt asks again after 2 s */
/* PAUSE and PLAY for "pause on mute" (ioniqApp#58) in wireless Android Auto. Pressed is the play/pause toggle, as
 * for the TUNE switch, and so only when the phone is in the other state. Only from cp_ctrl_thread.
 * Returns 0 when Android Auto plays nothing here (then it is CarPlay's), else 1 and in *why NULL = sent. */
int aaw_media_key(int play, const char **why)
{
	static double pressed_ms;
	static int pressed_play;
	pthread_mutex_lock(&g_np_mu);
	uint32_t state = g_np_media_state;
	pthread_mutex_unlock(&g_np_mu);
	if (!state || !aaw_np_wireless_active()) return 0;
	double now = aaw_mono_ms();
	int playing = state == AA_MEDIA_STATE_PLAYING;
	if (pressed_ms > 0.0 && now - pressed_ms < AA_MUTE_SETTLE_MS) playing = pressed_play;
	*why = play ? "Android Auto plays already" : "Android Auto does not play";
	if (playing == !!play) return 1;
	*why = "Android Auto takes no keys now";
	aaw_night_lock();	/* the session cannot end meanwhile */
	void *aa = __atomic_load_n(&g_aa_iface, __ATOMIC_ACQUIRE);
	AaSendKeyEventFn fn = __atomic_load_n(&g_real_aa_send_key_event, __ATOMIC_ACQUIRE);
	if (aa && fn && __atomic_load_n(&g_aa_inited, __ATOMIC_ACQUIRE)) {
		fn(aa, 0x55u, 0);	/* KEYCODE_MEDIA_PLAY_PAUSE (85), down and up */
		fn(aa, 0x55u, 1);
		pressed_ms = now;
		pressed_play = !!play;
		*why = NULL;
	}
	aaw_night_unlock();
	if (!*why) cpaac_log_ext("mute: %s (Android Auto)", play ? "Play" : "Pause");
	return 1;
}
/* ---- end of mute keys ---- */

static void install_dual_nav_got_hooks(void)
{
	static int installed = 0;
	if (__atomic_exchange_n(&installed, 1, __ATOMIC_ACQ_REL)) return;

	LhuGotHookSpec specs[] = {
		{ "_ZN21CAndroidAutoInterfaceC1Eb",
		  "liblinux-head-unit.so", NULL,
		  (void *)aaw_hook_aa_iface_ctor,
		  (void **)&g_real_aa_iface_ctor },
		{ "_ZN21CAndroidAutoInterface4initEj",
		  "liblinux-head-unit.so", NULL,
		  (void *)aaw_hook_aa_iface_init,
		  (void **)&g_real_aa_iface_init },
		{ "_ZN21CAndroidAutoInterface6deinitEv",
		  "liblinux-head-unit.so", NULL,
		  (void *)aaw_hook_aa_iface_deinit,
		  (void **)&g_real_aa_iface_deinit },
		{ "_ZN21CAndroidAutoInterfaceD1Ev",
		  "liblinux-head-unit.so", NULL,
		  (void *)aaw_hook_aa_iface_dtor,
		  (void **)&g_real_aa_iface_dtor },
		{ "_ZN21CAndroidAutoInterface19sendNaviFocusChangeEi",
		  "liblinux-head-unit.so", NULL,
		  (void *)aaw_hook_aa_send_navi_focus,
		  (void **)&g_real_aa_send_navi_focus },
		{ "_ZN21CAndroidAutoInterface17sendNightModeDataEb",
		  "liblinux-head-unit.so", NULL,
		  (void *)aaw_hook_aa_send_night_mode,
		  (void **)&g_real_aa_send_night_mode },
		{ "_ZN21CAndroidAutoInterface12sendKeyEventEji",
		  "liblinux-head-unit.so", NULL,
		  (void *)aaw_hook_aa_send_key_event,
		  (void **)&g_real_aa_send_key_event },
	};

	LhuGotWalkCtx ctx;
	ctx.specs           = specs;
	ctx.nspecs          = sizeof(specs) / sizeof(specs[0]);
	ctx.self_base       = aaw_self_dso_base();
	ctx.cur_dso_name    = "";
	ctx.pass            = 1;
	ctx.patched         = 0;
	ctx.modules_patched = 0;

	dl_iterate_phdr(lhu_phdr_cb, &ctx);
	ctx.pass = 2;
	dl_iterate_phdr(lhu_phdr_cb, &ctx);
	cpaac_log_ext("dual_nav: bound %d GOT slot(s) across %d module(s) for CAndroidAutoInterface",
		      ctx.patched, ctx.modules_patched);
}

void aaw_ensure_tune_got_hook(void)
{
	install_dual_nav_got_hooks();
}

/* AudioSink::mMaxUnacked (+0x28) is already 4096 in stock libreceiver-lib.so; +0x20 is
 * available_type (1 = AUDIO_PCM) and must stay untouched. */

/* ---- CAndroidAutoMain::initOptionalServices PLT interposer ---- */
__attribute__((visibility("default")))
unsigned char _ZN16CAndroidAutoMain20initOptionalServicesEPh(void *aa_main, unsigned char *next_chan_id)
{
	typedef unsigned char (*InitOptSvcFn)(void *, unsigned char *);
	static InitOptSvcFn real = NULL;
	InitOptSvcFn fn = __atomic_load_n(&real, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (InitOptSvcFn)dlsym(RTLD_NEXT, "_ZN16CAndroidAutoMain20initOptionalServicesEPh");
		if (fn) __atomic_store_n(&real, fn, __ATOMIC_RELEASE);
	}
	if (!fn) return 0;

	if (__atomic_load_n(&g_aaw_hooks_active, __ATOMIC_ACQUIRE) &&
	    !(aaw_flags_get() & AAW_F_OFF) &&
	    aa_main != NULL) {
		if (access(CPAAC_RUNDIR "/aa.no_tbt", F_OK) != 0) {
			install_nav_vtable_hooks();
			enable_nav_status_service(aa_main);
		}
		if (access(CPAAC_RUNDIR "/aa.no_np", F_OK) != 0) {
			install_media_vtable_hooks();
		}
	}
	return fn(aa_main, next_chan_id);
}

/* ---- Clean-room Android Auto Google Maps EV Routing (GAL SensorSource 6 / 23 / 25) ----
 * Stock libreceiver-lib.so validates SensorType only up to 22 (TOLL_CARD), dropping SensorRequest
 * (0x8001) for 23 (VEHICLE_ENERGY_MODEL) and 25 (RAW_VEHICLE_ENERGY_MODEL). We interpose:
 *   1. MessageRouter::queueOutgoing: rewrites ServiceDiscoveryResponse (ch=0, msg=0x0006) to
 *      advertise Sensor(6), Sensor(23), Sensor(25), supported_fuel_types = ELECTRIC (10), and
 *      supported_ev_connector_types; piggybacks periodic 0x8003 SensorBatch updates on GAL's own
 *      thread whenever the phone has subscribed and live SocketCAN EV telemetry is ready.
 *   2. SensorSource::routeMessage: handles SensorRequest (0x8001) for types 6, 23, and 25,
 *      answers with SensorStartResponse (0x8002, STATUS_SUCCESS=0), and pushes an immediate
 *      0x8003 SensorBatch from /run/iap2bt/aa_ev.bin (written atomically by iap2bt). */

typedef struct {
	uint32_t magic;
	uint16_t version;
	uint8_t  flags;
	uint8_t  soc_pct;
	uint32_t seq;
	uint16_t range_km;
	uint8_t  n_connectors;
	uint8_t  _reserved;
	uint8_t  connectors[8];
	uint32_t model_len;
	uint32_t _pad;
} AaEvSnapshotHdr;
_Static_assert(sizeof(AaEvSnapshotHdr) == 32, "AaEvSnapshotHdr ABI size");

typedef void (*QueueOutgoingFn)(void *router, uint8_t ch, void *buf, size_t len);
typedef int  (*SensorRouteMsgFn)(void *self, uint8_t ch, uint16_t msg_id, const void *io_sp);

typedef struct {
	void           *router;
	void           *sensor_self;
	uint8_t         sensor_ch;
	int             active;
	int             sub_6;
	int             sub_23;
	int             sub_25;
	int64_t         period_ms;
	double          last_file_check_ms;
	double          last_push_ms;
	uint32_t        last_pushed_seq;
	uint64_t        sent_batches;
	int             have_hdr;
	AaEvSnapshotHdr hdr;
	uint8_t         model[AA_EV_MAX_MODEL_LEN];
} AaEvState;

static pthread_mutex_t g_aa_ev_mu = PTHREAD_MUTEX_INITIALIZER;
static AaEvState g_aa_ev;
static __thread __attribute__((tls_model("initial-exec"))) int g_ev_reentry = 0;

static void aa_ev_on_disconnect(void)
{
	__atomic_store_n(&g_aa_ev_active_fast, 0, __ATOMIC_RELEASE);
	pthread_mutex_lock(&g_aa_ev_mu);
	g_aa_ev.active = 0;
	g_aa_ev.router = NULL;
	g_aa_ev.sensor_self = NULL;
	g_aa_ev.sub_6 = 0;
	g_aa_ev.sub_23 = 0;
	g_aa_ev.sub_25 = 0;
	pthread_mutex_unlock(&g_aa_ev_mu);
}

static QueueOutgoingFn real_queue_outgoing_fn(void)
{
	static QueueOutgoingFn real = NULL;
	QueueOutgoingFn fn = __atomic_load_n(&real, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (QueueOutgoingFn)dlsym(RTLD_NEXT, "_ZN13MessageRouter13queueOutgoingEhPvm");
		if (fn) __atomic_store_n(&real, fn, __ATOMIC_RELEASE);
	}
	return fn;
}

/* Check AppProjection's own /proc/self/cmdline for AppLauncher's -et:<N> ecoType flag:
 * -et:8 = pure Battery EV; -et:0 = ICE, -et:16 = PHEV, -et:24 = HEV. */
static int aa_self_is_non_ev(void)
{
	static int cached = 0; /* 0 = unknown, 1 = EV, 2 = non-EV */
	int st = __atomic_load_n(&cached, __ATOMIC_ACQUIRE);
	if (st != 0) return (st == 2);

	int res = 1;
	int fd = open("/proc/self/cmdline", O_RDONLY | O_CLOEXEC);
	if (fd >= 0) {
		char buf[2048];
		ssize_t n = read(fd, buf, sizeof(buf) - 1);
		close(fd);
		if (n > 0) {
			buf[n] = '\0';
			ssize_t i = 0;
			while (i < n) {
				const char *arg = buf + i;
				size_t alen = strlen(arg);
				if (strncmp(arg, "-et:", 4) == 0 && arg[4] != '\0') {
					char *endp = NULL;
					long code = strtol(arg + 4, &endp, 10);
					if (endp && *endp == '\0') {
						res = (code == 8) ? 1 : 2;
						break;
					}
				}
				i += (ssize_t)alen + 1;
			}
		}
	}
	__atomic_store_n(&cached, res, __ATOMIC_RELEASE);
	return (res == 2);
}

static int aa_ev_enabled(void)
{
	if (!__atomic_load_n(&g_aa_ev_exe_ok, __ATOMIC_ACQUIRE)) return 0;
	uint32_t f = aaw_flags_get();
	if (f & (AAW_F_OFF | AAW_F_NO_EV | AAW_F_EV_DISABLED)) return 0;
	if (f & AAW_F_EV_FORCE) return 1;
	return !aa_self_is_non_ev();
}

static int pread_full(int fd, void *buf, size_t n, off_t off)
{
	uint8_t *p = (uint8_t *)buf;
	size_t done = 0;
	while (done < n) {
		ssize_t r = pread(fd, p + done, n - done, off + (off_t)done);
		if (r > 0) {
			done += (size_t)r;
		} else if (r < 0 && errno == EINTR) {
			continue;
		} else {
			return -1;
		}
	}
	return 0;
}

/* Refresh cached /run/iap2bt/aa_ev.bin using lseek+pread (never fstat() on glibc 2.25). */
static void aa_ev_refresh_locked(double now_ms, int force)
{
	if (!force && g_aa_ev.last_file_check_ms > 0.0 &&
	    (now_ms - g_aa_ev.last_file_check_ms) < 1000.0) {
		return;
	}
	g_aa_ev.last_file_check_ms = now_ms;

	int fd = open(AAW_EV_BIN_FILE, O_RDONLY | O_CLOEXEC);
	if (fd < 0) return;

	off_t fsize = lseek(fd, 0, SEEK_END);
	if (fsize < (off_t)sizeof(AaEvSnapshotHdr) ||
	    fsize > (off_t)(sizeof(AaEvSnapshotHdr) + AA_EV_MAX_MODEL_LEN)) {
		close(fd);
		return;
	}

	AaEvSnapshotHdr hdr;
	if (pread_full(fd, &hdr, sizeof(hdr), 0) != 0 ||
	    hdr.magic != AA_EV_MAGIC ||
	    hdr.version != AA_EV_VERSION ||
	    hdr.model_len > AA_EV_MAX_MODEL_LEN ||
	    sizeof(AaEvSnapshotHdr) + (size_t)hdr.model_len > (size_t)fsize) {
		close(fd);
		return;
	}

	if (!g_aa_ev.have_hdr || hdr.seq != g_aa_ev.hdr.seq) {
		if (hdr.model_len > 0) {
			uint8_t *tmp_model = (uint8_t *)malloc(hdr.model_len);
			if (!tmp_model ||
			    pread_full(fd, tmp_model, hdr.model_len, (off_t)sizeof(AaEvSnapshotHdr)) != 0) {
				free(tmp_model);
				close(fd);
				return;
			}
			memcpy(g_aa_ev.model, tmp_model, hdr.model_len);
			free(tmp_model);
		}
		g_aa_ev.hdr = hdr;
		g_aa_ev.have_hdr = 1;
	}
	close(fd);
}

/* ---- Minimal bounds-checked Protobuf wire reader/writer ---- */
typedef struct {
	uint8_t *data;
	size_t   len;
	size_t   cap;
	int      oom;
} PbBuf;

static void pb_buf_init(PbBuf *b)
{
	b->data = NULL;
	b->len = 0;
	b->cap = 0;
	b->oom = 0;
}

static void pb_buf_free(PbBuf *b)
{
	free(b->data);
	b->data = NULL;
	b->len = b->cap = 0;
}

static void pb_buf_put(PbBuf *b, const uint8_t *src, size_t n)
{
	if (b->oom || n == 0) return;
	if (b->len + n > b->cap) {
		size_t ncap = b->cap ? b->cap * 2 : 256;
		while (ncap < b->len + n) ncap *= 2;
		uint8_t *p = (uint8_t *)realloc(b->data, ncap);
		if (!p) {
			b->oom = 1;
			return;
		}
		b->data = p;
		b->cap = ncap;
	}
	memcpy(b->data + b->len, src, n);
	b->len += n;
}

static void pb_buf_varint(PbBuf *b, uint64_t v)
{
	uint8_t tmp[10];
	size_t n = 0;
	while (v >= 0x80) {
		tmp[n++] = (uint8_t)(v | 0x80u);
		v >>= 7;
	}
	tmp[n++] = (uint8_t)v;
	pb_buf_put(b, tmp, n);
}

static void pb_buf_tag(PbBuf *b, uint32_t field, uint8_t wt)
{
	pb_buf_varint(b, ((uint64_t)field << 3) | (uint64_t)wt);
}

static void pb_buf_bytes(PbBuf *b, uint32_t field, const uint8_t *payload, size_t plen)
{
	pb_buf_tag(b, field, 2);
	pb_buf_varint(b, (uint64_t)plen);
	pb_buf_put(b, payload, plen);
}

static int pb_read_varint(const uint8_t *buf, size_t len, size_t *pos, uint64_t *out)
{
	uint64_t val = 0;
	unsigned shift = 0;
	while (*pos < len && shift <= 63) {
		uint8_t byte = buf[(*pos)++];
		if (shift == 63 && byte > 1) return -1;
		val |= ((uint64_t)(byte & 0x7Fu)) << shift;
		if ((byte & 0x80u) == 0) {
			*out = val;
			return 0;
		}
		shift += 7;
	}
	return -1;
}

typedef struct {
	uint32_t       field;
	uint8_t        wt;
	size_t         raw_off;
	size_t         raw_len;
	uint64_t       varint;
	const uint8_t *bytes;
	size_t         blen;
} PbField;

static int pb_next(const uint8_t *buf, size_t len, size_t *pos, PbField *f)
{
	if (*pos >= len) return 0;
	size_t start = *pos;
	uint64_t tag = 0;
	if (pb_read_varint(buf, len, pos, &tag) != 0) return -1;
	uint32_t field = (uint32_t)(tag >> 3);
	uint8_t wt = (uint8_t)(tag & 0x07u);
	if (field == 0) return -1;

	memset(f, 0, sizeof(*f));
	f->field = field;
	f->wt = wt;
	f->raw_off = start;

	if (wt == 0) {
		if (pb_read_varint(buf, len, pos, &f->varint) != 0) return -1;
	} else if (wt == 1) {
		if (*pos + 8 > len) return -1;
		*pos += 8;
	} else if (wt == 2) {
		uint64_t bl = 0;
		if (pb_read_varint(buf, len, pos, &bl) != 0 || bl > len - *pos) return -1;
		f->bytes = buf + *pos;
		f->blen = (size_t)bl;
		*pos += (size_t)bl;
	} else if (wt == 5) {
		if (*pos + 4 > len) return -1;
		*pos += 4;
	} else {
		return -1;
	}
	f->raw_len = *pos - start;
	return 1;
}

static int aa_parse_sensor_entry_type(const uint8_t *buf, size_t len, uint32_t *out_type)
{
	size_t pos = 0;
	PbField f;
	int rc;
	while ((rc = pb_next(buf, len, &pos, &f)) > 0) {
		if (f.field == 1 && f.wt == 0) {
			*out_type = (uint32_t)f.varint;
			return 0;
		}
	}
	return -1;
}

/* ---- Issue #148: Android Auto display DPI / density override ----
 * Valid custom DPI: 80..400 (0 or absent = stock 240 DPI untouched).
 * Precedence (bypassed ONLY by cpaac.off, so it works on Wireless :5288 AA and Wired USB AA
 * across mode=both, mode=aa, and mode=carplay):
 *   1. /run/iap2bt/aa.dpi
 *   2. /rw_data/ioniqapp/aa_dpi
 *   3. /rw_data/om/iap2/aa_dpi
 *   4. aa_dpi=<80..400> inside /rw_data/om/iap2/display.conf
 * Note: an explicit 0 in a higher-priority file overrides lower-priority files back to stock. */
static pthread_mutex_t g_aaw_dpi_mu = PTHREAD_MUTEX_INITIALIZER;
static double g_aaw_dpi_ms = 0.0;
static int g_aaw_dpi_val = 0;
static int g_aaw_dpi_init = 0;

static int aaw_parse_dpi_str(const char *s, int *out_dpi)
{
	if (!s || !out_dpi) return 0;
	while (*s == ' ' || *s == '\t') s++;
	if (*s < '0' || *s > '9') return 0;
	char *endp = NULL;
	errno = 0;
	long v = strtol(s, &endp, 10);
	if (endp == s || errno == ERANGE) return 0;
	while (*endp == ' ' || *endp == '\t' || *endp == '\r' || *endp == '\n') endp++;
	if (*endp != '\0' && *endp != '#') return 0;
	if (v == 0) {
		*out_dpi = 0;
		return 1;
	}
	if (v >= AAW_DPI_MIN && v <= AAW_DPI_MAX) {
		*out_dpi = (int)v;
		return 1;
	}
	return 0;
}

static int aaw_read_dpi_file(const char *path, int *out_dpi)
{
	char buf[64];
	if (read_small_file(path, buf, sizeof(buf)) != 0) return 0;
	return aaw_parse_dpi_str(buf, out_dpi);
}

static int aaw_read_display_conf_dpi(const char *path, int *out_dpi)
{
	FILE *f = fopen(path, "r");
	if (!f) return 0;
	char line[256];
	int found = 0;
	while (fgets(line, sizeof(line), f)) {
		char *hash = strchr(line, '#');
		if (hash) *hash = '\0';
		char *eq = strchr(line, '=');
		if (!eq) continue;
		*eq = '\0';
		char *k = line;
		while (*k == ' ' || *k == '\t') k++;
		char *ke = k + strlen(k);
		while (ke > k && (ke[-1] == ' ' || ke[-1] == '\t' || ke[-1] == '\r' || ke[-1] == '\n')) *--ke = '\0';
		if (strcmp(k, "aa_dpi") != 0) continue;
		if (aaw_parse_dpi_str(eq + 1, out_dpi)) {
			found = 1;
			break;
		}
	}
	fclose(f);
	return found;
}

static int aaw_get_custom_dpi_ex(int force)
{
	double now = aaw_mono_ms();
	pthread_mutex_lock(&g_aaw_dpi_mu);
	if (!force && g_aaw_dpi_init && (now - g_aaw_dpi_ms) < 1000.0) {
		int cached = g_aaw_dpi_val;
		pthread_mutex_unlock(&g_aaw_dpi_mu);
		return cached;
	}
	pthread_mutex_unlock(&g_aaw_dpi_mu);

	int dpi = 0;
	if (access(AAW_CPAAC_OFF_FLAG, F_OK) != 0) {
		if (aaw_read_dpi_file(AAW_DPI_RUN_FILE, &dpi)) {
			/* resolved from /run/iap2bt/aa.dpi */
		} else if (aaw_read_dpi_file(AAW_DPI_IONIQAPP_FILE, &dpi)) {
			/* resolved from /rw_data/ioniqapp/aa_dpi */
		} else if (aaw_read_dpi_file(AAW_DPI_OM_FILE, &dpi)) {
			/* resolved from /rw_data/om/iap2/aa_dpi */
		} else if (aaw_read_display_conf_dpi(AAW_DISPLAY_CONF_FILE, &dpi)) {
			/* resolved from /rw_data/om/iap2/display.conf */
		} else {
			dpi = 0;
		}
	}

	pthread_mutex_lock(&g_aaw_dpi_mu);
	g_aaw_dpi_val = dpi;
	g_aaw_dpi_ms = now;
	g_aaw_dpi_init = 1;
	pthread_mutex_unlock(&g_aaw_dpi_mu);
	return dpi;
}

static int aaw_get_custom_dpi(void)
{
	return aaw_get_custom_dpi_ex(0);
}

static int aaw_rewrite_video_config_dpi(const uint8_t *in_vc, size_t in_len, int custom_dpi, PbBuf *vc_out)
{
	size_t pos = 0;
	PbField f;
	int rc;
	int had_density = 0;
	while ((rc = pb_next(in_vc, in_len, &pos, &f)) > 0) {
		if (f.field == 5 && f.wt == 0) {
			/* VideoConfiguration.density (field 5, varint) */
			pb_buf_tag(vc_out, 5, 0);
			pb_buf_varint(vc_out, (uint64_t)custom_dpi);
			had_density = 1;
		} else {
			/* Preserve field 9 (real_density) and all other fields bit-for-bit */
			pb_buf_put(vc_out, in_vc + f.raw_off, f.raw_len);
		}
	}
	if (rc < 0) return -1;
	if (!had_density) {
		pb_buf_tag(vc_out, 5, 0);
		pb_buf_varint(vc_out, (uint64_t)custom_dpi);
	}
	return vc_out->oom ? -1 : 0;
}

static int aaw_rewrite_sdr(const uint8_t *in_proto, size_t in_len,
			   int do_ev, const uint8_t *conns, size_t n_conns,
			   int custom_dpi,
			   int *out_sensor_ch, int *out_video_cfgs,
			   uint8_t **out_frame, size_t *out_frame_len)
{
	*out_sensor_ch = -1;
	*out_video_cfgs = 0;
	*out_frame = NULL;
	*out_frame_len = 0;

	PbBuf top;
	pb_buf_init(&top);
	static const uint8_t sdr_hdr[2] = { 0x00, 0x06 };
	pb_buf_put(&top, sdr_hdr, 2);

	size_t pos = 0;
	PbField f;
	int rc;
	int found_sss = 0;
	int video_cfgs = 0;

	while ((rc = pb_next(in_proto, in_len, &pos, &f)) > 0) {
		if (f.field != 1 || f.wt != 2) {
			pb_buf_put(&top, in_proto + f.raw_off, f.raw_len);
			continue;
		}

		/* Inspect Service submessage for field 1 (id), field 2 (SensorSourceService),
		 * and field 3 (MediaSinkService). */
		size_t spos = 0;
		PbField sf;
		int src;
		int svc_id = -1;
		int has_sss = 0;
		int has_mss = 0;
		while ((src = pb_next(f.bytes, f.blen, &spos, &sf)) > 0) {
			if (sf.field == 1 && sf.wt == 0) svc_id = (int)sf.varint;
			else if (sf.field == 2 && sf.wt == 2) has_sss = 1;
			else if (sf.field == 3 && sf.wt == 2) has_mss = 1;
		}
		if (src < 0) {
			pb_buf_free(&top);
			return -1;
		}
		int rewrite_sss = (do_ev && has_sss && svc_id > 0 && svc_id <= 255);
		int rewrite_mss = (custom_dpi > 0 && has_mss);
		if (!rewrite_sss && !rewrite_mss) {
			pb_buf_put(&top, in_proto + f.raw_off, f.raw_len);
			continue;
		}

		if (rewrite_sss) {
			found_sss = 1;
			*out_sensor_ch = svc_id;
		}

		PbBuf svc_out;
		pb_buf_init(&svc_out);
		spos = 0;
		while ((src = pb_next(f.bytes, f.blen, &spos, &sf)) > 0) {
			if (sf.field == 2 && sf.wt == 2 && rewrite_sss) {
				PbBuf sss_out;
				pb_buf_init(&sss_out);
				int had_6 = 0, had_23 = 0, had_25 = 0;
				size_t ppos = 0;
				PbField pf;
				int prc;
				while ((prc = pb_next(sf.bytes, sf.blen, &ppos, &pf)) > 0) {
					if (pf.field == 3 || pf.field == 4) {
						/* Replace existing fuel/connector lists cleanly below */
						continue;
					}
					if (pf.field == 1 && pf.wt == 2) {
						uint32_t st = 0;
						if (aa_parse_sensor_entry_type(pf.bytes, pf.blen, &st) == 0) {
							if (st == 6) had_6 = 1;
							else if (st == 23) had_23 = 1;
							else if (st == 25) had_25 = 1;
						}
					}
					pb_buf_put(&sss_out, sf.bytes + pf.raw_off, pf.raw_len);
				}
				if (prc < 0) {
					pb_buf_free(&sss_out);
					pb_buf_free(&svc_out);
					pb_buf_free(&top);
					return -1;
				}

				if (!had_6) {
					static const uint8_t s6[4] = { 0x0A, 0x02, 0x08, 0x06 };
					pb_buf_put(&sss_out, s6, sizeof(s6));
				}
				if (!had_23) {
					static const uint8_t s23[4] = { 0x0A, 0x02, 0x08, 0x17 };
					pb_buf_put(&sss_out, s23, sizeof(s23));
				}
				if (!had_25) {
					static const uint8_t s25[4] = { 0x0A, 0x02, 0x08, 0x19 };
					pb_buf_put(&sss_out, s25, sizeof(s25));
				}

				/* Unpacked supported_fuel_types = FUEL_TYPE_ELECTRIC (10) */
				static const uint8_t fuel_ev[2] = { 0x18, 0x0A };
				pb_buf_put(&sss_out, fuel_ev, sizeof(fuel_ev));

				/* Unpacked supported_ev_connector_types */
				for (size_t i = 0; i < n_conns; i++) {
					if (conns[i] == 0) continue;
					uint8_t cev[2] = { 0x20, conns[i] };
					pb_buf_put(&sss_out, cev, sizeof(cev));
				}

				if (sss_out.oom) {
					svc_out.oom = 1;
				} else {
					pb_buf_bytes(&svc_out, 2, sss_out.data, sss_out.len);
				}
				pb_buf_free(&sss_out);
				continue;
			}

			if (sf.field == 3 && sf.wt == 2 && rewrite_mss) {
				PbBuf mss_out;
				pb_buf_init(&mss_out);
				size_t mpos = 0;
				PbField mf;
				int mrc;
				while ((mrc = pb_next(sf.bytes, sf.blen, &mpos, &mf)) > 0) {
					if (mf.field == 4 && mf.wt == 2) {
						/* MediaSinkService.video_configs (field 4, repeated VideoConfiguration) */
						PbBuf vc_out;
						pb_buf_init(&vc_out);
						if (aaw_rewrite_video_config_dpi(mf.bytes, mf.blen, custom_dpi, &vc_out) != 0) {
							pb_buf_free(&vc_out);
							pb_buf_free(&mss_out);
							pb_buf_free(&svc_out);
							pb_buf_free(&top);
							return -1;
						}
						pb_buf_bytes(&mss_out, 4, vc_out.data, vc_out.len);
						pb_buf_free(&vc_out);
						video_cfgs++;
					} else {
						pb_buf_put(&mss_out, sf.bytes + mf.raw_off, mf.raw_len);
					}
				}
				if (mrc < 0) {
					pb_buf_free(&mss_out);
					pb_buf_free(&svc_out);
					pb_buf_free(&top);
					return -1;
				}
				if (mss_out.oom) {
					svc_out.oom = 1;
				} else {
					pb_buf_bytes(&svc_out, 3, mss_out.data, mss_out.len);
				}
				pb_buf_free(&mss_out);
				continue;
			}

			pb_buf_put(&svc_out, f.bytes + sf.raw_off, sf.raw_len);
		}
		if (svc_out.oom) {
			top.oom = 1;
		} else {
			pb_buf_bytes(&top, 1, svc_out.data, svc_out.len);
		}
		pb_buf_free(&svc_out);
	}

	if (rc < 0 || (!found_sss && video_cfgs == 0) || top.oom) {
		pb_buf_free(&top);
		return -1;
	}

	*out_video_cfgs = video_cfgs;
	*out_frame = top.data;
	*out_frame_len = top.len;
	return 0;
}
/* ---- end of Issue #148 DPI + unified SDR rewriter ---- */

/* ---- Issue #199: opt-in Desktop Head Unit (DHU) names for official parked apps ----
 * Android Auto on the phone offers its parked apps (YouTube, Layby) only to head units it knows, or to
 * a developer head unit: make "Google", model "Desktop Head Unit". With AAW_DHU_RUN_FILE or
 * AAW_DHU_OM_FILE present, the car's names in the outgoing ServiceDiscoveryResponse are replaced:
 *   make(2), model(3)                       what libreceiver-lib.so sends
 *   headunit_info(17) { make(1), model(2) } newer schema: rewritten only if present, never added
 * Tested on an IONIQ 5: YouTube needs these two; head_unit_make(7) / head_unit_model(8) alone do not
 * bring it, so they stay the car's. All else (services, year, vehicle_id, software versions) stays
 * bit-for-bit. The phone may keep the old answer per car until the car is forgotten in Android Auto.
 * Parked use only: this block must never alter or hold back a driving status or speed message, with
 * which the car (sendDrivingData, setSpeedData) makes the phone block video as soon as it moves. */
#define AAW_DHU_MAKE  "Google"
#define AAW_DHU_MODEL "Desktop Head Unit"

/* Read once per ServiceDiscoveryResponse (one per session), so no cache is needed. */
static int aaw_dhu_enabled(void)
{
	if (access(AAW_CPAAC_OFF_FLAG, F_OK) == 0) return 0;
	return access(AAW_DHU_RUN_FILE, F_OK) == 0 || access(AAW_DHU_OM_FILE, F_OK) == 0;
}

/* Copies a message without its make and model fields, then appends them with the DHU names. */
static int aaw_dhu_put_names(const uint8_t *in, size_t in_len, uint32_t make, uint32_t model,
			     uint32_t info_field, PbBuf *out)
{
	size_t pos = 0;
	PbField f;
	int rc;
	while ((rc = pb_next(in, in_len, &pos, &f)) > 0) {
		if (f.field == make || f.field == model) continue;
		if (info_field != 0 && f.field == info_field && f.wt == 2) {
			PbBuf info;
			pb_buf_init(&info);
			if (aaw_dhu_put_names(f.bytes, f.blen, 1, 2, 0, &info) != 0) {
				pb_buf_free(&info);
				return -1;
			}
			pb_buf_bytes(out, info_field, info.data, info.len);
			pb_buf_free(&info);
			continue;
		}
		pb_buf_put(out, in + f.raw_off, f.raw_len);
	}
	if (rc < 0) return -1;
	pb_buf_bytes(out, make, (const uint8_t *)AAW_DHU_MAKE, strlen(AAW_DHU_MAKE));
	pb_buf_bytes(out, model, (const uint8_t *)AAW_DHU_MODEL, strlen(AAW_DHU_MODEL));
	return out->oom ? -1 : 0;
}

/* in_proto: ServiceDiscoveryResponse without its 2-byte message id; *out_frame: with it (free()). */
static int aaw_rewrite_sdr_dhu(const uint8_t *in_proto, size_t in_len,
			       uint8_t **out_frame, size_t *out_frame_len)
{
	static const uint8_t sdr_hdr[2] = { 0x00, 0x06 };
	PbBuf top;
	*out_frame = NULL;
	*out_frame_len = 0;
	pb_buf_init(&top);
	pb_buf_put(&top, sdr_hdr, sizeof(sdr_hdr));
	if (aaw_dhu_put_names(in_proto, in_len, 2, 3, 17, &top) != 0) {
		pb_buf_free(&top);
		return -1;
	}
	*out_frame = top.data;
	*out_frame_len = top.len;
	return 0;
}
/* ---- end of DHU identity ---- */

/* ---- Issue #149: Wireless Android Auto cold-boot & live Split-Screen sync ----
 * On Gen5W_L (260128/260820), AppProjection starts with CCommonData::m_bAndroidAutoSS (+0xb5) = 0
 * and calls CAAPCtrlBase::initProjection() (0x8cf20) before Standby completes, so VideoSink
 * advertises 1920x1080 (codec_resolution == 3) in ServiceDiscoveryResponse on the first session
 * even when APP_SETTING_CONNECTIVITY_ANDROID_AUTO_SS == "1" in PCL. Worse, onStandbyStatus(11)
 * (0x8c6e0) never re-calls initProjection(), whereas CAAPCtrlBase::procConnectivity(false)
 * (0x8ed60 -> 0x8eb8b) unconditionally reads APP_SETTING_CONNECTIVITY_ANDROID_AUTO_SS via
 * pclKeyReadData(0, ..., 0, 0) and calls initProjection() so the next session omits 1920x1080
 * and renders Hyundai's right-hand split-screen pane.
 * Zero AppProjection internal offsets: detect active SDR 1080p directly on the wire (0x00 0x06),
 * compare with pclKeyReadData, and bounce Wireless AA cleanly once per mismatched setting. */
static int aaw_sdr_scan_has_1080p(const uint8_t *in_proto, size_t in_len)
{
	if (!in_proto || in_len == 0) return -1;
	size_t pos = 0;
	PbField f;
	int rc;
	int saw_vc = 0;
	int has_1080p = 0;

	while ((rc = pb_next(in_proto, in_len, &pos, &f)) > 0) {
		if (f.field != 1 || f.wt != 2) continue;
		size_t spos = 0;
		PbField sf;
		int src;
		while ((src = pb_next(f.bytes, f.blen, &spos, &sf)) > 0) {
			if (sf.field != 3 || sf.wt != 2) continue;
			size_t mpos = 0;
			PbField mf;
			int mrc;
			while ((mrc = pb_next(sf.bytes, sf.blen, &mpos, &mf)) > 0) {
				if (mf.field != 4 || mf.wt != 2) continue;
				saw_vc = 1;
				size_t vpos = 0;
				PbField vf;
				int vrc;
				while ((vrc = pb_next(mf.bytes, mf.blen, &vpos, &vf)) > 0) {
					if (vf.field == 1 && vf.wt == 0 && vf.varint == 3u) {
						has_1080p = 1;
					}
				}
				if (vrc < 0) return -1;
			}
			if (mrc < 0) return -1;
		}
		if (src < 0) return -1;
	}
	if (rc < 0 || !saw_vc) return -1;
	return has_1080p ? 1 : 0;
}

static int aaw_split_mismatch_should_bounce(int sdr_has_1080p, int want_split,
					    int *last_want_split, int *bounced_for)
{
	if (sdr_has_1080p < 0 || (want_split != 0 && want_split != 1)) return 0;

	int prev_want = last_want_split ? *last_want_split : -1;
	if (last_want_split) *last_want_split = want_split;

	if ((want_split == 1 && sdr_has_1080p == 0) ||
	    (want_split == 0 && sdr_has_1080p == 1)) {
		if (bounced_for) *bounced_for = -1;
		return 0;
	}

	/* Cold boot #149 or live toggle OFF -> ON: SDR still advertises 1920x1080 while PCL wants split.
	 * Live toggle ON -> OFF: require prev_want == 1 so non-wide 8" displays (which never advertise
	 * 1080p) never trigger a false-positive bounce on cold boot with split disabled. */
	int mismatch = (want_split == 1 && sdr_has_1080p == 1) ||
		       (want_split == 0 && sdr_has_1080p == 0 && prev_want == 1);
	if (!mismatch) return 0;

	if (bounced_for && *bounced_for == want_split) return 0;
	if (bounced_for) *bounced_for = want_split;
	return 1;
}
typedef int (*AawPclKeyReadDataFn)(unsigned int ldbid, const char *resource_id,
				   unsigned int user_no, unsigned int seat_no,
				   unsigned char *buffer, unsigned int buffer_size);

static int pcl_aa_split_decode(const unsigned char *buf)
{
	const char *p = (const char *)buf;
	while (*p == ' ' || *p == '\t') p++;
	if (p[0] == '1' && (p[1] == '\0' || p[1] == '\r' || p[1] == '\n' || p[1] == ' ')) return 1;
	if (p[0] == '0' && (p[1] == '\0' || p[1] == '\r' || p[1] == '\n' || p[1] == ' ')) return 0;
	return -1;
}

/* Read Hyundai Settings "Use Split Screen on Android Auto" from Persistence Client Library.
 * Match /app/bin/AppProjection (0x8c723/0x8ed77 -> 0x609d6): always read ldbid=0, user_no=0,
 * seat_no=0 first (UserProfileManager projects the active profile's setting into user_no=0).
 * Only fall back to per-driver user_no (1..8) if user_no=0 is absent or unparseable.
 * Returns: 1 = Split-Screen ON, 0 = OFF, -1 = unavailable. */
static int pcl_aa_split_read_with(AawPclKeyReadDataFn pcl_read)
{
	unsigned char buf[64];
	int rc;

	if (!pcl_read) return -1;
	memset(buf, 0, sizeof(buf));
	rc = pcl_read(0, "APP_SETTING_CONNECTIVITY_ANDROID_AUTO_SS", 0, 0, buf, (unsigned int)(sizeof(buf) - 1));
	if (rc > 0) {
		buf[sizeof(buf) - 1] = '\0';
		int v = pcl_aa_split_decode(buf);
		if (v >= 0) return v;
	}

	memset(buf, 0, sizeof(buf));
	if (pcl_read(0, "APP_SETTING_PROFILE_CURRENT_DRIVER", 0, 0, buf, (unsigned int)(sizeof(buf) - 1)) > 0) {
		buf[sizeof(buf) - 1] = '\0';
		char *endp = NULL;
		long drv = strtol((const char *)buf, &endp, 10);
		if (endp != (char *)buf && drv > 0 && drv <= 8) {
			memset(buf, 0, sizeof(buf));
			rc = pcl_read(0, "APP_SETTING_CONNECTIVITY_ANDROID_AUTO_SS", (unsigned int)drv, 0, buf, (unsigned int)(sizeof(buf) - 1));
			if (rc > 0) {
				buf[sizeof(buf) - 1] = '\0';
				return pcl_aa_split_decode(buf);
			}
		}
	}
	return -1;
}
/* ---- end of Issue #149 AA Split-Screen sync ---- */

static int pcl_aa_split_wanted(void)
{
	static pthread_mutex_t pcl_mu = PTHREAD_MUTEX_INITIALIZER;
	static int pcl_resolved = 0;
	static AawPclKeyReadDataFn pcl_read = NULL;
	int res;

	pthread_mutex_lock(&pcl_mu);
	if (!pcl_resolved) {
		pcl_read = (AawPclKeyReadDataFn)dlsym(RTLD_DEFAULT, "pclKeyReadData");
		pcl_resolved = 1;
	}
	res = pcl_aa_split_read_with(pcl_read);
	pthread_mutex_unlock(&pcl_mu);
	return res;
}

static uint8_t *aa_ev_build_batch_locked(size_t *out_len)
{
	*out_len = 0;
	if (!g_aa_ev.have_hdr ||
	    !(g_aa_ev.hdr.flags & AA_EV_FLAG_READY) ||
	    g_aa_ev.hdr.model_len == 0) {
		return NULL;
	}
	if (!g_aa_ev.sub_6 && !g_aa_ev.sub_23 && !g_aa_ev.sub_25) {
		return NULL;
	}

	PbBuf batch;
	pb_buf_init(&batch);
	static const uint8_t hdr_8003[2] = { 0x80, 0x03 };
	pb_buf_put(&batch, hdr_8003, 2);

	if (g_aa_ev.sub_6) {
		PbBuf fl;
		pb_buf_init(&fl);
		pb_buf_tag(&fl, 1, 0);
		pb_buf_varint(&fl, (uint64_t)g_aa_ev.hdr.soc_pct);
		if (g_aa_ev.hdr.range_km > 0) {
			pb_buf_tag(&fl, 2, 0);
			pb_buf_varint(&fl, (uint64_t)g_aa_ev.hdr.range_km);
		}
		pb_buf_tag(&fl, 3, 0);
		pb_buf_varint(&fl, (g_aa_ev.hdr.flags & AA_EV_FLAG_LOW_BATTERY) ? 1u : 0u);
		if (fl.oom) {
			batch.oom = 1;
		} else {
			pb_buf_bytes(&batch, 6, fl.data, fl.len);
		}
		pb_buf_free(&fl);
	}
	if (g_aa_ev.sub_23) {
		pb_buf_bytes(&batch, 23, g_aa_ev.model, g_aa_ev.hdr.model_len);
	}
	if (g_aa_ev.sub_25) {
		PbBuf raw;
		pb_buf_init(&raw);
		pb_buf_bytes(&raw, 1, g_aa_ev.model, g_aa_ev.hdr.model_len);
		if (raw.oom) {
			batch.oom = 1;
		} else {
			pb_buf_bytes(&batch, 25, raw.data, raw.len);
		}
		pb_buf_free(&raw);
	}

	if (batch.oom || batch.len <= 2) {
		pb_buf_free(&batch);
		return NULL;
	}
	*out_len = batch.len;
	return batch.data;
}

__attribute__((visibility("default")))
void _ZN13MessageRouter13queueOutgoingEhPvm(void *router, uint8_t ch, void *buf, size_t len)
{
	QueueOutgoingFn fn = real_queue_outgoing_fn();
	if (!fn) return;
	if (g_ev_reentry) {
		fn(router, ch, buf, len);
		return;
	}

	uint8_t *dhu = NULL;	/* the frame with the DHU names; the EV/DPI rewrite below then works on it */
	if (ch == 0 && buf != NULL && len >= 4) {
		const uint8_t *u8 = (const uint8_t *)buf;
		if (u8[0] == 0x00 && u8[1] == 0x06) {
			if (aaw_dhu_enabled()) {
				size_t dhu_len = 0;
				if (aaw_rewrite_sdr_dhu(u8 + 2, len - 2, &dhu, &dhu_len) == 0) {
					cpaac_log_ext("aaw-dhu: car reported as " AAW_DHU_MAKE " / " AAW_DHU_MODEL " (%zu->%zu B)",
						      len, dhu_len);
					buf = dhu;
					len = dhu_len;
					u8 = dhu;
				} else {
					cpaac_log_ext("aaw-dhu: ServiceDiscoveryResponse not understood, sent unchanged");
				}
			}
			int sdr_1080p = aaw_sdr_scan_has_1080p(u8 + 2, len - 2);
			if (sdr_1080p >= 0) {
				__atomic_store_n(&g_aa_sdr_has_1080p, sdr_1080p, __ATOMIC_RELEASE);
			}
			int do_ev = aa_ev_enabled();
			int custom_dpi = aaw_get_custom_dpi();
			if (!do_ev) {
				__atomic_store_n(&g_aa_ev_active_fast, 0, __ATOMIC_RELEASE);
			}
			if (!do_ev && custom_dpi <= 0) {
				fn(router, ch, buf, len);
				free(dhu);
				return;
			}

			double now_ms = aaw_mono_ms();
			uint8_t conns[8] = { 5, 2, 0, 0, 0, 0, 0, 0 }; /* CCS2 + Type 2 fallback */
			size_t n_conns = 2;
			int sensor_ch = -1;
			int video_cfgs = 0;
			uint8_t *rewritten = NULL;
			size_t rewritten_len = 0;

			if (do_ev) {
				pthread_mutex_lock(&g_aa_ev_mu);
				aa_ev_refresh_locked(now_ms, 1);
				if (g_aa_ev.have_hdr && g_aa_ev.hdr.n_connectors > 0 && g_aa_ev.hdr.n_connectors <= 8) {
					n_conns = g_aa_ev.hdr.n_connectors;
					memcpy(conns, g_aa_ev.hdr.connectors, n_conns);
				}
				if (aaw_rewrite_sdr(u8 + 2, len - 2, 1, conns, n_conns, custom_dpi,
						    &sensor_ch, &video_cfgs, &rewritten, &rewritten_len) == 0 &&
				    rewritten != NULL) {
					if (sensor_ch > 0) {
						g_aa_ev.router = router;
						g_aa_ev.sensor_self = NULL;
						g_aa_ev.sensor_ch = (uint8_t)sensor_ch;
						g_aa_ev.active = 1;
						g_aa_ev.sub_6 = 0;
						g_aa_ev.sub_23 = 0;
						g_aa_ev.sub_25 = 0;
						g_aa_ev.period_ms = 5000;
						g_aa_ev.last_push_ms = 0.0;
						g_aa_ev.last_pushed_seq = 0;
						g_aa_ev.sent_batches = 0;
						__atomic_store_n(&g_aa_ev_active_fast, 1, __ATOMIC_RELEASE);
					}
				} else {
					free(rewritten);
					rewritten = NULL;
				}
				pthread_mutex_unlock(&g_aa_ev_mu);
			} else {
				if (aaw_rewrite_sdr(u8 + 2, len - 2, 0, conns, 0, custom_dpi,
						    &sensor_ch, &video_cfgs, &rewritten, &rewritten_len) != 0) {
					free(rewritten);
					rewritten = NULL;
				}
			}

			if (rewritten != NULL) {
				if (sensor_ch > 0) {
					cpaac_log_ext("aaw-ev: advertised EV SensorSource in ServiceDiscoveryResponse (ch=%d, fuel=ELECTRIC, connectors=%zu, %zu->%zu B)",
						      sensor_ch, n_conns, len, rewritten_len);
				}
				if (video_cfgs > 0 && custom_dpi > 0) {
					cpaac_log_ext("aaw-dpi: overrode VideoConfiguration density -> %d DPI (%d video_configs, %zu->%zu B)",
						      custom_dpi, video_cfgs, len, rewritten_len);
				}
				g_ev_reentry++;
				fn(router, 0, rewritten, rewritten_len);
				g_ev_reentry--;
				free(rewritten);
				free(dhu);
				return;
			}
		}
	}

	fn(router, ch, buf, len);
	free(dhu);

	/* Piggyback periodic 0x8003 SensorBatch updates on GAL's own MessageRouter thread */
	if (ch != 0 && __atomic_load_n(&g_aa_ev_active_fast, __ATOMIC_ACQUIRE) && aa_ev_enabled()) {
		uint8_t *batch = NULL;
		size_t batch_len = 0;
		uint8_t send_ch = 0;
		uint8_t log_soc = 0;
		uint16_t log_range = 0;
		uint64_t log_cnt = 0;

		pthread_mutex_lock(&g_aa_ev_mu);
		if (g_aa_ev.active && router == g_aa_ev.router && g_aa_ev.sensor_ch > 0 &&
		    (g_aa_ev.sub_6 || g_aa_ev.sub_23 || g_aa_ev.sub_25)) {
			int ch_open = 1;
			if (g_aa_ev.sensor_self != NULL) {
				ch_open = (*(const uint8_t *)((const char *)g_aa_ev.sensor_self + 0x08) != 0);
			}
			if (ch_open) {
				double now_ms = aaw_mono_ms();
				aa_ev_refresh_locked(now_ms, 0);
				if (g_aa_ev.have_hdr && (g_aa_ev.hdr.flags & AA_EV_FLAG_READY) &&
				    g_aa_ev.hdr.model_len > 0) {
					double gap = (g_aa_ev.hdr.seq != g_aa_ev.last_pushed_seq)
						? 1000.0
						: (double)g_aa_ev.period_ms;
					if ((g_aa_ev.last_push_ms <= 0.0 ||
					     (now_ms - g_aa_ev.last_push_ms) >= gap) &&
					    !aaw_tcp_is_stalled_for_bulk(__atomic_load_n(&g_aa_tcp_fd, __ATOMIC_ACQUIRE))) {
						batch = aa_ev_build_batch_locked(&batch_len);
						if (batch != NULL) {
							send_ch = g_aa_ev.sensor_ch;
							g_aa_ev.last_push_ms = now_ms;
							g_aa_ev.last_pushed_seq = g_aa_ev.hdr.seq;
							log_cnt = ++g_aa_ev.sent_batches;
							log_soc = g_aa_ev.hdr.soc_pct;
							log_range = g_aa_ev.hdr.range_km;
						}
					}
				}
			}
		}
		pthread_mutex_unlock(&g_aa_ev_mu);

		if (batch != NULL) {
			g_ev_reentry++;
			fn(router, send_ch, batch, batch_len);
			g_ev_reentry--;
			free(batch);
			if (log_cnt <= 3 || (log_cnt % 60) == 0) {
				cpaac_log_ext("aaw-ev: sent SensorBatch #%llu (%zu B, soc=%u%%, range=%u km) on ch=%u",
					      (unsigned long long)log_cnt, batch_len,
					      (unsigned)log_soc, (unsigned)log_range, (unsigned)send_ch);
			}
		}
	}
}

__attribute__((visibility("default")))
int _ZN12SensorSource12routeMessageEhtRK10shared_ptrI8IoBufferE(
	void *self, uint8_t ch, uint16_t msg_id, const void *io_sp)
{
	static SensorRouteMsgFn real = NULL;
	SensorRouteMsgFn fn = __atomic_load_n(&real, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (SensorRouteMsgFn)dlsym(RTLD_NEXT,
			"_ZN12SensorSource12routeMessageEhtRK10shared_ptrI8IoBufferE");
		if (fn) __atomic_store_n(&real, fn, __ATOMIC_RELEASE);
	}
	if (!fn) return -1;

	if (msg_id == 0x8001 && self != NULL && io_sp != NULL &&
	    __atomic_load_n(&g_aa_ev_active_fast, __ATOMIC_ACQUIRE) && aa_ev_enabled()) {
		const void *iob = *(void * const *)((const char *)io_sp + 0x08);
		if (iob != NULL) {
			const uint8_t *base = *(const uint8_t * const *)iob;
			size_t start = *(const size_t *)((const char *)iob + 0x10);
			size_t end   = *(const size_t *)((const char *)iob + 0x18);
			if (base != NULL && end >= start + 2 && (end - start) <= 65536) {
				const uint8_t *proto = base + start + 2;
				size_t plen = (end - start) - 2;
				size_t pos = 0;
				PbField f;
				int rc;
				uint32_t req_type = 0;
				int64_t req_period = -1;
				int got_type = 0;
				while ((rc = pb_next(proto, plen, &pos, &f)) > 0) {
					if (f.field == 1 && f.wt == 0) {
						req_type = (uint32_t)f.varint;
						got_type = 1;
					} else if (f.field == 2 && f.wt == 0) {
						req_period = (int64_t)f.varint;
					}
				}
				if (rc >= 0 && got_type &&
				    (req_type == 6 || req_type == 23 || req_type == 25)) {
					uint8_t opened  = *(const uint8_t *)((const char *)self + 0x08);
					uint8_t self_ch = *(const uint8_t *)((const char *)self + 0x09);
					void   *router  = *(void * const *)((const char *)self + 0x10);
					uint8_t send_ch = (self_ch != 0) ? self_ch : ch;
					uint8_t *init_batch = NULL;
					size_t init_len = 0;
					uint8_t log_soc = 0;
					uint16_t log_range = 0;

					pthread_mutex_lock(&g_aa_ev_mu);
					g_aa_ev.sensor_self = self;
					if (router != NULL) g_aa_ev.router = router;
					if (send_ch != 0) g_aa_ev.sensor_ch = send_ch;
					else send_ch = g_aa_ev.sensor_ch;

					if (req_type == 6) g_aa_ev.sub_6 = 1;
					else if (req_type == 23) g_aa_ev.sub_23 = 1;
					else if (req_type == 25) g_aa_ev.sub_25 = 1;

					if (req_period >= 1000 && req_period <= 10000) {
						g_aa_ev.period_ms = req_period;
					} else if (req_period > 10000) {
						g_aa_ev.period_ms = 10000;
					}

					double now_ms = aaw_mono_ms();
					aa_ev_refresh_locked(now_ms, 1);
					if (opened && router != NULL && send_ch != 0) {
						init_batch = aa_ev_build_batch_locked(&init_len);
						if (init_batch != NULL) {
							g_aa_ev.last_push_ms = now_ms;
							g_aa_ev.last_pushed_seq = g_aa_ev.hdr.seq;
							g_aa_ev.sent_batches++;
							log_soc = g_aa_ev.hdr.soc_pct;
							log_range = g_aa_ev.hdr.range_km;
						}
					}
					pthread_mutex_unlock(&g_aa_ev_mu);

					QueueOutgoingFn qfn = real_queue_outgoing_fn();
					if (qfn && router != NULL && send_ch != 0) {
						uint8_t ok_resp[4] = { 0x80, 0x02, 0x08, 0x00 };
						g_ev_reentry++;
						qfn(router, send_ch, ok_resp, sizeof(ok_resp));
						if (init_batch != NULL) {
							qfn(router, send_ch, init_batch, init_len);
						}
						g_ev_reentry--;
					}
					free(init_batch);
					cpaac_log_ext("aaw-ev: subscribed SensorRequest(type=%u, period=%lld ms) on ch=%u -> STATUS_SUCCESS (init_batch=%zu B, soc=%u%%, range=%u km)",
						      (unsigned)req_type, (long long)req_period, (unsigned)send_ch,
						      init_len, (unsigned)log_soc, (unsigned)log_range);
					return 0;
				}
			}
		}
	}

	return fn(self, ch, msg_id, io_sp);
}

/* ---- Android Auto protocol (GAL) version + unknown-message guard ----
 * Stock Gen5W_L libreceiver-lib.so sends VERSION_REQUEST 1.5 (00 01 00 01 00 05). The phone gates
 * features on the version that is asked for:
 *   1.6  rich navigation: 0x8006 (destinations, multi-step lookahead, lane guidance), 0x8007 (remaining
 *        destination distance, ETA, time_to_arrival_seconds) and 0x8003 REROUTING (3) (#45)
 *   > 1.7  the newer display, audio and media gates, among them parked video apps (YouTube) without
 *        the Desktop Head Unit names of #199, as far as the phone allows them
 * We ask for 1.6, or with the option aa-gal-latest for AAW_GAL_LATEST. The 1.5 receiver has no handler for some messages of the newer versions:
 * the endpoint returns "unexpected", MessageRouter::routeMessage then calls sendUnexpectedMessage
 * (00 ff), and the phone ends the session on that. The guard below drops such a message and logs its
 * channel, type and length (never its content) instead.
 *
 * No firmware offsets: plain symbol interposition, as for queueOutgoing. Before a version above 1.7 is
 * asked for, aaw_gal_guard_bound() checks in the relocations of the loaded libreceiver-lib.so that its
 * own calls really land here (260128 and 260820 bind them at load time; slots of a lazily bound build that
 * still point into the library itself are set to the guard there). On a firmware where they do not, 1.6 is asked for, as before the guard.
 * The same after the phone has refused the newer version once.
 *
 * AAW_GAL_RUN_FILE / AAW_GAL_OM_FILE: "latest", "1.5" (stock), or any other "M.m" to find the step that a
 * phone has trouble with; without them 1.6. /run/iap2bt/aa.pdk15 still means stock. Read at each connection. */
typedef void (*QueueOutgoingUnencFn)(void *, uint8_t, void *, size_t);
typedef int (*NavRouteMsgFn)(void *, uint8_t, uint16_t, const void *);
typedef int (*MrRouteMsgFn)(void *, uint8_t, const void *);
typedef int (*MrUnexpectedFn)(void *, uint8_t);
typedef int (*CtlVersionRespFn)(void *, void *, size_t);

/* (major << 8) | minor */
#define AAW_GAL_STOCK   0x0105u
#define AAW_GAL_NAV     0x0106u
#define AAW_GAL_UNGUARD 0x0107u	/* the highest version that does not need the guard */
#define AAW_GAL_LATEST  0x0602u	/* the highest version that Android Auto 18.2 answers with */

#define AAW_SYM_MR_ROUTE "_ZN13MessageRouter12routeMessageEhRK10shared_ptrI8IoBufferE"
#define AAW_SYM_MR_UNEXP "_ZN13MessageRouter21sendUnexpectedMessageEh"

static int g_gal_hi      = 0;	/* the last VersionRequest asked for more than AAW_GAL_UNGUARD */
static int g_gal_refused = 0;	/* the phone refused such a request: 1.6 until AppProjection restarts */

/* The message that routeMessage is working on, per thread. pthread keys, as __thread would need __tls_get_addr. */
typedef struct {
	uint16_t type;
	size_t   len;
} AawGalMsg;
static pthread_key_t  g_gal_key;
static int            g_gal_key_ok = 0;
static pthread_once_t g_gal_key_once = PTHREAD_ONCE_INIT;
static void aaw_gal_key_init(void)
{
	if (pthread_key_create(&g_gal_key, NULL) == 0) __atomic_store_n(&g_gal_key_ok, 1, __ATOMIC_RELEASE);
}

static unsigned aaw_gal_wanted(void)
{
	char v[32] = "";
	if ((read_small_file(AAW_GAL_RUN_FILE, v, sizeof(v)) != 0 || !v[0]) &&
	    (read_small_file(AAW_GAL_OM_FILE, v, sizeof(v)) != 0 || !v[0])) {
		return AAW_GAL_NAV;
	}
	if (strcmp(v, "latest") == 0) return AAW_GAL_LATEST;
	unsigned maj = 0, min = 0;
	char extra = 0;
	if (sscanf(v, "%3u.%3u%c", &maj, &min, &extra) == 2 && maj >= 1 && maj <= 255 && min <= 255) {
		unsigned ver = (maj << 8) | min;
		return ver < AAW_GAL_STOCK ? AAW_GAL_STOCK : ver;
	}
	return AAW_GAL_NAV;
}

int _ZN13MessageRouter12routeMessageEhRK10shared_ptrI8IoBufferE(void *router, uint8_t ch, const void *io_sp);
int _ZN13MessageRouter21sendUnexpectedMessageEh(void *router, uint8_t ch);

typedef struct {
	int route, unexp;	/* 1 = libreceiver-lib.so calls ours, -1 = it calls another one, 0 = no such call */
} AawGalBound;

static int aaw_gal_phdr_cb(struct dl_phdr_info *info, size_t size, void *data)
{
	(void)size;
	AawGalBound *b = (AawGalBound *)data;
	if (!info || !info->dlpi_phdr || !info->dlpi_name ||
	    strstr(info->dlpi_name, "libreceiver-lib.so") == NULL) return 0;

	const Elf64_Dyn *dyn = NULL;
	for (Elf64_Half i = 0; i < info->dlpi_phnum; i++) {
		if (info->dlpi_phdr[i].p_type == PT_DYNAMIC) {
			dyn = (const Elf64_Dyn *)(info->dlpi_addr + info->dlpi_phdr[i].p_vaddr);
			break;
		}
	}
	const char       *strtab = NULL;
	const Elf64_Sym  *symtab = NULL;
	const Elf64_Rela *jmprel = NULL;
	size_t            pltrelsz = 0;
	for (const Elf64_Dyn *d = dyn; d && d->d_tag != DT_NULL; d++) {
		switch (d->d_tag) {
		case DT_STRTAB:   strtab   = (const char *)elf_dyn_ptr(info->dlpi_addr, d->d_un.d_ptr); break;
		case DT_SYMTAB:   symtab   = (const Elf64_Sym *)elf_dyn_ptr(info->dlpi_addr, d->d_un.d_ptr); break;
		case DT_JMPREL:   jmprel   = (const Elf64_Rela *)elf_dyn_ptr(info->dlpi_addr, d->d_un.d_ptr); break;
		case DT_PLTRELSZ: pltrelsz = (size_t)d->d_un.d_val; break;
		default: break;
		}
	}
	if (!strtab || !symtab || !jmprel) return 1;
	for (size_t i = 0; i < pltrelsz / sizeof(Elf64_Rela); i++) {
		if (ELF64_R_TYPE(jmprel[i].r_info) != R_X86_64_JUMP_SLOT) continue;
		const char *s = strtab + symtab[ELF64_R_SYM(jmprel[i].r_info)].st_name;
		int *res = strcmp(s, AAW_SYM_MR_ROUTE) == 0 ? &b->route :
			   strcmp(s, AAW_SYM_MR_UNEXP) == 0 ? &b->unexp : NULL;
		if (!res) continue;
		void **slot = (void **)(info->dlpi_addr + jmprel[i].r_offset);
		void *target = __atomic_load_n(slot, __ATOMIC_ACQUIRE);
		void *ours = res == &b->route ? (void *)_ZN13MessageRouter12routeMessageEhRK10shared_ptrI8IoBufferE
					      : (void *)_ZN13MessageRouter21sendUnexpectedMessageEh;
		Dl_info dli;
		/* not called yet (lazy binding) or bound to the library's own function; a hook of others is left alone */
		if (aaw_is_self_addr(ours) && dladdr(target, &dli) != 0 &&
		    (uintptr_t)dli.dli_fbase == (uintptr_t)info->dlpi_addr && patch_got_entry(slot, ours)) {
			target = ours;
		}
		*res = aaw_is_self_addr(target) ? 1 : -1;
	}
	return 1;
}

/* Does the guard see each message that the receiver cannot handle? (once per connection) */
static int aaw_gal_guard_bound(void)
{
	AawGalBound b = { 0, 0 };
	(void)pthread_once(&g_gal_key_once, aaw_gal_key_init);
	dl_iterate_phdr(aaw_gal_phdr_cb, &b);
	int ok = b.route == 1 && b.unexp == 1 && __atomic_load_n(&g_gal_key_ok, __ATOMIC_ACQUIRE) &&
		 dlsym(RTLD_NEXT, AAW_SYM_MR_ROUTE) != NULL && dlsym(RTLD_NEXT, AAW_SYM_MR_UNEXP) != NULL;
	if (!ok) {
		cpaac_log_ext("aaw-gal: unknown-message guard not in place on this firmware (route=%d unexpected=%d)",
			      b.route, b.unexp);
	}
	return ok;
}

__attribute__((visibility("default")))
void _ZN13MessageRouter24queueOutgoingUnencryptedEhPvm(
	void *router, uint8_t ch, void *buf, size_t len)
{
	static QueueOutgoingUnencFn real = NULL;
	QueueOutgoingUnencFn fn = __atomic_load_n(&real, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (QueueOutgoingUnencFn)dlsym(RTLD_NEXT,
			"_ZN13MessageRouter24queueOutgoingUnencryptedEhPvm");
		if (fn) __atomic_store_n(&real, fn, __ATOMIC_RELEASE);
	}
	if (!fn) return;

	const uint8_t *u8 = (const uint8_t *)buf;
	if (ch == 0 && buf != NULL && len == 6 && u8[0] == 0x00 && u8[1] == 0x01) {
		unsigned have = u8[2] == 0 && u8[4] == 0 ? ((unsigned)u8[3] << 8) | u8[5] : 0;
		unsigned want = have;
		if (have >= 0x0100u && have <= AAW_GAL_STOCK &&
		    __atomic_load_n(&g_aa_ev_exe_ok, __ATOMIC_ACQUIRE) &&
		    (aaw_flags_get() & (AAW_F_OFF | AAW_F_PDK15)) == 0) {
			want = aaw_gal_wanted();
			if (want == AAW_GAL_STOCK) want = have;
			if (want > AAW_GAL_UNGUARD) {
				if (__atomic_load_n(&g_gal_refused, __ATOMIC_ACQUIRE)) {
					cpaac_log_ext("aaw-gal: the phone refused a newer version before, asking for 1.6");
					want = AAW_GAL_NAV;
				} else if (!aaw_gal_guard_bound()) {
					want = AAW_GAL_NAV;
				}
			}
		}
		__atomic_store_n(&g_gal_hi, want > AAW_GAL_UNGUARD, __ATOMIC_RELEASE);
		if (want != have) {
			uint8_t vreq[6] = { 0x00, 0x01, 0x00, (uint8_t)(want >> 8), 0x00, (uint8_t)want };
			cpaac_log_ext("aaw-gal: upgraded GAL VersionRequest %u.%u -> %u.%u%s",
				      have >> 8, have & 0xffu, want >> 8, want & 0xffu,
				      want > AAW_GAL_UNGUARD ? " (messages unknown to the receiver are dropped)" : "");
			fn(router, ch, vreq, sizeof(vreq));
			return;
		}
	}

	fn(router, ch, buf, len);
}

/* The phone's answer: major, minor, status (big-endian 16 bit each); the receiver takes status 0 only. */
__attribute__((visibility("default")))
int _ZN10Controller21handleVersionResponseEPvm(void *self, void *data, size_t len)
{
	static CtlVersionRespFn real = NULL;
	CtlVersionRespFn fn = __atomic_load_n(&real, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (CtlVersionRespFn)dlsym(RTLD_NEXT, "_ZN10Controller21handleVersionResponseEPvm");
		if (fn) __atomic_store_n(&real, fn, __ATOMIC_RELEASE);
	}
	if (data != NULL && len >= 6) {
		const uint8_t *d = (const uint8_t *)data;
		unsigned status = ((unsigned)d[4] << 8) | d[5];
		int hi = __atomic_load_n(&g_gal_hi, __ATOMIC_ACQUIRE);
		cpaac_log_ext("aaw-gal: the phone answered %u.%u status=%u",
			      ((unsigned)d[0] << 8) | d[1], ((unsigned)d[2] << 8) | d[3], status);
		if (status != 0 && hi) {
			__atomic_store_n(&g_gal_refused, 1, __ATOMIC_RELEASE);
			cpaac_log_ext("aaw-gal: version refused, the next connection asks for 1.6");
		}
	}
	return fn ? fn(self, data, len) : -1;
}

__attribute__((visibility("default")))
int _ZN13MessageRouter12routeMessageEhRK10shared_ptrI8IoBufferE(void *router, uint8_t ch, const void *io_sp)
{
	static MrRouteMsgFn real = NULL;
	MrRouteMsgFn fn = __atomic_load_n(&real, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (MrRouteMsgFn)dlsym(RTLD_NEXT, AAW_SYM_MR_ROUTE);
		if (fn) __atomic_store_n(&real, fn, __ATOMIC_RELEASE);
	}
	if (!fn) return -1;
	/* g_gal_hi is only set after the key was made */
	if (!__atomic_load_n(&g_gal_hi, __ATOMIC_ACQUIRE) || !__atomic_load_n(&g_gal_key_ok, __ATOMIC_ACQUIRE)) {
		return fn(router, ch, io_sp);
	}

	AawGalMsg m = { 0, 0 };
	const void *iob = io_sp ? *(void * const *)((const char *)io_sp + 0x08) : NULL;
	if (iob != NULL) {
		const uint8_t *base = *(const uint8_t * const *)iob;
		size_t start = *(const size_t *)((const char *)iob + 0x10);
		size_t end   = *(const size_t *)((const char *)iob + 0x18);
		if (base != NULL && end >= start && end - start >= 2) {
			m.type = (uint16_t)(((unsigned)base[start] << 8) | base[start + 1]);
			m.len  = end - start - 2;
		}
	}
	void *prev = pthread_getspecific(g_gal_key);
	(void)pthread_setspecific(g_gal_key, &m);
	int rc = fn(router, ch, io_sp);
	(void)pthread_setspecific(g_gal_key, prev);
	return rc;
}

/* One line for the 1st to 3rd, 10th, 100th, 1000th and then each 10000th message of a kind. */
static void aaw_gal_log_dropped(uint8_t ch, const AawGalMsg *m)
{
	static pthread_mutex_t mu = PTHREAD_MUTEX_INITIALIZER;
	static struct { uint8_t ch; uint16_t type; unsigned long n; } kinds[32];
	static size_t nkinds = 0;
	unsigned long n = 0;
	pthread_mutex_lock(&mu);
	size_t k = 0;
	while (k < nkinds && (kinds[k].ch != ch || kinds[k].type != m->type)) k++;
	if (k < sizeof(kinds) / sizeof(kinds[0])) {
		if (k == nkinds) {
			kinds[k].ch = ch;
			kinds[k].type = m->type;
			nkinds++;
		}
		n = ++kinds[k].n;
	}
	pthread_mutex_unlock(&mu);
	if ((n >= 1 && n <= 3) || n == 10 || n == 100 || n == 1000 || (n > 0 && n % 10000 == 0)) {
		cpaac_log_ext("aaw-gal: dropped message ch=%u type=0x%04x len=%zu #%lu (unknown to the receiver)",
			      (unsigned)ch, (unsigned)m->type, m->len, n);
	}
}

__attribute__((visibility("default")))
int _ZN13MessageRouter21sendUnexpectedMessageEh(void *router, uint8_t ch)
{
	static MrUnexpectedFn real = NULL;
	/* Only from within routeMessage: the receiver's other caller, for channel control messages, stays as it is */
	const AawGalMsg *m = __atomic_load_n(&g_gal_key_ok, __ATOMIC_ACQUIRE)
		? (const AawGalMsg *)pthread_getspecific(g_gal_key) : NULL;
	if (m != NULL) {
		aaw_gal_log_dropped(ch, m);
		return 0;
	}
	MrUnexpectedFn fn = __atomic_load_n(&real, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (MrUnexpectedFn)dlsym(RTLD_NEXT, AAW_SYM_MR_UNEXP);
		if (fn) __atomic_store_n(&real, fn, __ATOMIC_RELEASE);
	}
	return fn ? fn(router, ch) : -1;
}
/* ---- end of GAL version ---- */

/* Strip inline PNG bitmap bytes (NavigationStep field 5 cue_icon & NavigationLane image fields)
 * from GAL 0x8006 NavigationNotification so multi-step RHD roundabouts and CarAppService apps
 * like ABRP (10-30 KB raw) shrink to < 1 KB and never get dropped before reaching hud.rs. */
#define AAW_NAV_RAW_MAX 65536u
#define AAW_NAV_OUT_MAX 8192u

static int aaw_strip_nav_notification_images(const uint8_t *in, size_t in_len, PbBuf *out)
{
	if (!in || !out) return -1;
	size_t pos = 0;
	PbField top;
	int rc;
	unsigned step_cnt = 0;
	while ((rc = pb_next(in, in_len, &pos, &top)) > 0) {
		if (top.field == 1 && top.wt == 2) {
			if (step_cnt >= 8) continue;
			step_cnt++;
			PbBuf step_out;
			pb_buf_init(&step_out);
			size_t spos = 0;
			PbField sf;
			int src;
			while ((src = pb_next(top.bytes, top.blen, &spos, &sf)) > 0) {
				if ((sf.field == 1 || sf.field == 2 || sf.field == 4) && sf.wt == 2) {
					pb_buf_bytes(&step_out, sf.field, sf.bytes, sf.blen);
				} else if (sf.field == 3 && sf.wt == 2) {
					PbBuf lane_out;
					pb_buf_init(&lane_out);
					size_t lpos = 0;
					PbField lf;
					int lrc;
					while ((lrc = pb_next(sf.bytes, sf.blen, &lpos, &lf)) > 0) {
						if (lf.field == 1 && lf.wt == 2) {
							pb_buf_bytes(&lane_out, 1, lf.bytes, lf.blen);
						}
					}
					if (lrc < 0 || lane_out.oom) {
						pb_buf_free(&lane_out);
						pb_buf_free(&step_out);
						return -1;
					}
					if (lane_out.len > 0) {
						pb_buf_bytes(&step_out, 3, lane_out.data, lane_out.len);
					}
					pb_buf_free(&lane_out);
				}
				/* Field 5 (cue_icon PNG) and any unknown > 4 fields are stripped. */
			}
			if (src < 0 || step_out.oom) {
				pb_buf_free(&step_out);
				return -1;
			}
			pb_buf_bytes(out, 1, step_out.data, step_out.len);
			pb_buf_free(&step_out);
		} else if (top.field == 2 && top.wt == 2) {
			PbBuf dst_out;
			pb_buf_init(&dst_out);
			size_t dpos = 0;
			PbField df;
			int drc;
			while ((drc = pb_next(top.bytes, top.blen, &dpos, &df)) > 0) {
				if ((df.field == 1 || df.field == 2) && df.wt == 2) {
					pb_buf_bytes(&dst_out, df.field, df.bytes, df.blen);
				}
			}
			if (drc < 0 || dst_out.oom) {
				pb_buf_free(&dst_out);
				return -1;
			}
			if (dst_out.len > 0) {
				pb_buf_bytes(out, 2, dst_out.data, dst_out.len);
			}
			pb_buf_free(&dst_out);
		}
	}
	if (rc < 0 || out->oom) return -1;
	return 0;
}

static void aaw_nav_emit_hex(uint16_t msg_id, const uint8_t *proto, size_t plen)
{
	if (plen > AAW_NAV_RAW_MAX) {
		cpaac_log_ext("aaw-nav: 0x%04x raw payload too large (%zu B > %u B) - dropped",
			      (unsigned)msg_id, plen, (unsigned)AAW_NAV_RAW_MAX);
		return;
	}
	PbBuf stripped;
	pb_buf_init(&stripped);
	const uint8_t *send_buf = proto;
	size_t send_len = plen;
	if (msg_id == 0x8006 && plen > 0) {
		if (aaw_strip_nav_notification_images(proto, plen, &stripped) == 0 && !stripped.oom) {
			send_buf = stripped.data ? stripped.data : proto;
			send_len = stripped.len;
			if (plen > 4096) {
				static unsigned long strip_log_cnt = 0;
				if (__atomic_add_fetch(&strip_log_cnt, 1ul, __ATOMIC_RELAXED) <= 5) {
					cpaac_log_ext("aaw-nav: stripped 0x8006 images (%zu B -> %zu B)",
						      plen, send_len);
				}
			}
		}
	}
	if (send_len > AAW_NAV_OUT_MAX) {
		cpaac_log_ext("aaw-nav: 0x%04x payload too large after strip (%zu B -> %zu B > %u B) - dropped",
			      (unsigned)msg_id, plen, send_len, (unsigned)AAW_NAV_OUT_MAX);
		pb_buf_free(&stripped);
		return;
	}
	static const char hex_lut[] = "0123456789abcdef";
	char *pkt = (char *)malloc(4 + send_len * 2 + 2);
	if (pkt != NULL) {
		pkt[0] = 'N';
		pkt[1] = (msg_id == 0x8006) ? '6' : '7';
		pkt[2] = '\t';
		size_t o = 3;
		for (size_t i = 0; i < send_len; i++) {
			uint8_t b = send_buf[i];
			pkt[o++] = hex_lut[b >> 4];
			pkt[o++] = hex_lut[b & 0x0Fu];
		}
		pkt[o++] = '\n';
		pkt[o] = '\0';
		aaw_nav_send(pkt, o);
		free(pkt);
	}
	pb_buf_free(&stripped);
	static unsigned long n6_cnt = 0, n7_cnt = 0;
	unsigned long c = (msg_id == 0x8006)
		? __atomic_add_fetch(&n6_cnt, 1ul, __ATOMIC_RELAXED)
		: __atomic_add_fetch(&n7_cnt, 1ul, __ATOMIC_RELAXED);
	if (c <= 3) {
		cpaac_log_ext("aaw-nav: rx 0x%04x #%lu (%zu B -> %zu B)",
			      (unsigned)msg_id, c, plen, send_len);
	}
}

__attribute__((visibility("default")))
int _ZN24NavigationStatusEndpoint12routeMessageEhtRK10shared_ptrI8IoBufferE(
	void *self, uint8_t ch, uint16_t msg_id, const void *io_sp)
{
	static NavRouteMsgFn real = NULL;
	NavRouteMsgFn fn = __atomic_load_n(&real, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (NavRouteMsgFn)dlsym(RTLD_NEXT,
			"_ZN24NavigationStatusEndpoint12routeMessageEhtRK10shared_ptrI8IoBufferE");
		if (fn) __atomic_store_n(&real, fn, __ATOMIC_RELEASE);
	}
	if (!fn) return -1;

	if (io_sp != NULL && __atomic_load_n(&g_aa_ev_exe_ok, __ATOMIC_ACQUIRE) &&
	    !(aaw_flags_get() & AAW_F_OFF)) {
		const void *iob = *(void * const *)((const char *)io_sp + 0x08);
		if (iob != NULL) {
			const uint8_t *base = *(const uint8_t * const *)iob;
			size_t start = *(const size_t *)((const char *)iob + 0x10);
			size_t end   = *(const size_t *)((const char *)iob + 0x18);
			if (base != NULL && end >= start + 2 && (end - start) <= 65536) {
				const uint8_t *proto = base + start + 2;
				size_t plen = (end - start) - 2;

				if (msg_id == 0x8003) {
					size_t pos = 0;
					PbField f;
					int rc = 0;
					uint64_t st = 0;
					int got_st = 0;
					if (plen == 0) {
						/* Proto3 / newer Gearhead omits default enum value 0 (UNAVAILABLE),
						 * which stock proto2 NavigationStatus::ParseFromArray rejects because
						 * field 1 (status) is required. */
						st = 0;
						got_st = 1;
					} else {
						while ((rc = pb_next(proto, plen, &pos, &f)) > 0) {
							if (f.field == 1 && f.wt == 0) {
								st = f.varint;
								got_st = 1;
							}
						}
					}
					/* Stock NavigationStatusEnum_IsValid only accepts 0..2 (drops 3=REROUTING),
					 * and ParseFromArray rejects plen==0 (status=0 UNAVAILABLE). Also handle
					 * directly if NavigationStatusCallback vtable hook wasn't installed. */
					if (rc >= 0 && got_st &&
					    (st == 3 || plen == 0 || st > 3 ||
					     __atomic_load_n(&g_orig_nav_status, __ATOMIC_ACQUIRE) == NULL)) {
						char pkt[32];
						int n = snprintf(pkt, sizeof(pkt), "S\t%llu\n", (unsigned long long)st);
						if (n > 0) aaw_nav_send(pkt, (size_t)n);
						cpaac_log_ext("aaw-nav: status=%llu%s", (unsigned long long)st,
							      st == 3 ? " (rerouting)"
								      : (plen == 0 ? " (empty 0x8003 -> unavailable)" : ""));
						return 0;
					}
				} else if (msg_id == 0x8006 || msg_id == 0x8007) {
					aaw_nav_emit_hex(msg_id, proto, plen);
					return 0;
				} else if (msg_id == 0x8008) {
					return 0;
				}
			}
		}
	}

	return fn(self, ch, msg_id, io_sp);
}

/* ---- Qt5 QTimer::QTimer(QObject *parent) interposer ---- */
__attribute__((visibility("default")))
void _ZN6QTimerC1EP7QObject(void *timer_this, void *parent)
{
	typedef void (*QTimerCtorFn)(void *, void *);
	static QTimerCtorFn real = NULL;
	QTimerCtorFn fn = __atomic_load_n(&real, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (QTimerCtorFn)dlsym(RTLD_NEXT, "_ZN6QTimerC1EP7QObject");
		if (fn) __atomic_store_n(&real, fn, __ATOMIC_RELEASE);
	}
	if (!fn) return;

	fn(timer_this, parent);

	if (__atomic_load_n(&g_aaw_want_capture, __ATOMIC_RELAXED) &&
	    parent != NULL &&
	    (__atomic_load_n(&g_caap_ctrl, __ATOMIC_ACQUIRE) == NULL ||
	     __atomic_load_n(&g_engine_main, __ATOMIC_ACQUIRE) == NULL)) {
		typedef const char *(*QMetaClassNameFn)(const void *);
		static QMetaClassNameFn qmeta_class_name = NULL;
		QMetaClassNameFn cls_fn = __atomic_load_n(&qmeta_class_name, __ATOMIC_ACQUIRE);
		if (!cls_fn) {
			cls_fn = (QMetaClassNameFn)dlsym(RTLD_DEFAULT, "_ZNK11QMetaObject9classNameEv");
			if (cls_fn) __atomic_store_n(&qmeta_class_name, cls_fn, __ATOMIC_RELEASE);
		}
		void *const *vtable = *(void *const **)parent;
		if (vtable && vtable[0] && cls_fn) {
			const void *(*meta_fn)(const void *) = (const void *(*)(const void *))vtable[0];
			const void *mo = meta_fn(parent);
			const char *cls = mo ? cls_fn(mo) : NULL;
			if (cls) {
				if (strcmp(cls, "CAAPCtrl") == 0 &&
				    __atomic_load_n(&g_caap_ctrl, __ATOMIC_ACQUIRE) == NULL) {
					__atomic_store_n(&g_caap_captured_ms, (uint64_t)aaw_mono_ms(), __ATOMIC_RELEASE);
					__atomic_store_n(&g_caap_ctrl, parent, __ATOMIC_RELEASE);
					cpaac_log_ext("aaw: captured CAAPCtrl=%p via QTimer ctor", parent);
				} else if (strcmp(cls, "CEngineMain") == 0 &&
					   __atomic_load_n(&g_engine_main, __ATOMIC_ACQUIRE) == NULL) {
					__atomic_store_n(&g_engine_main, parent, __ATOMIC_RELEASE);
					cpaac_log_ext("aaw: captured CEngineMain=%p via QTimer ctor", parent);
				}
			}
		}
	}
}

static double aaw_uptime_sec(void)
{
	char buf[64] = "";
	if (read_small_file("/proc/uptime", buf, sizeof(buf)) != 0) return 999.0;
	return strtod(buf, NULL);
}

static void *resolve_engine_main(void *caap)
{
	void *eng = __atomic_load_n(&g_engine_main, __ATOMIC_ACQUIRE);
	if (eng) return eng;
	if (!caap) return NULL;

	typedef void *(*QObjParentFn)(const void *);
	typedef const char *(*QMetaClassNameFn)(const void *);
	QObjParentFn parent_fn = (QObjParentFn)dlsym(RTLD_DEFAULT, "_ZNK7QObject6parentEv");
	QMetaClassNameFn cls_fn = (QMetaClassNameFn)dlsym(RTLD_DEFAULT, "_ZNK11QMetaObject9classNameEv");
	if (!parent_fn || !cls_fn) return NULL;

	void *cur = caap;
	for (int hop = 0; hop < 4 && cur != NULL; hop++) {
		cur = parent_fn(cur);
		if (!cur) break;
		void *const *vt = *(void *const **)cur;
		if (!vt || !vt[0]) break;
		const void *(*meta_fn)(const void *) = (const void *(*)(const void *))vt[0];
		const void *mo = meta_fn(cur);
		const char *cls = mo ? cls_fn(mo) : NULL;
		if (cls && strcmp(cls, "CEngineMain") == 0) {
			__atomic_store_n(&g_engine_main, cur, __ATOMIC_RELEASE);
			cpaac_log_ext("aaw: resolved CEngineMain=%p via CAAPCtrl QObject::parent", cur);
			return cur;
		}
	}
	return NULL;
}

/* Request foreground transition via CEngineMain::goToPPScreen() once Wireless AA is ESTABLISHED
 * past the 45 s cold-boot disclaimer/splash window. Recovers automatically when AppProjection
 * respawns after the one-shot boot agreement signal (leaving CAAPCtrl's IsAgreed byte 0 on
 * onCBVideoChange(true)), while respecting CEngineMain's built-in reverse-camera / call / OSD guards. */
static void request_aa_foreground_if_ready(const AawSyms *syms, const char *tag)
{
	if (!syms || !syms->invoke_method) return;
	if (access(AAW_NO_AUTOFG_FLAG, F_OK) == 0) return;
	uint64_t deinit_ms = __atomic_load_n(&g_aam_deinit_ms, __ATOMIC_ACQUIRE);
	if (deinit_ms > 0 && (aaw_mono_ms() - (double)deinit_ms) < 5000.0) {
		return;
	}
	double up_s = aaw_uptime_sec();
	if (up_s < 45.0) return;

	void *caap = __atomic_load_n(&g_caap_ctrl, __ATOMIC_ACQUIRE);
	void *eng = resolve_engine_main(caap);
	if (!eng) return;

	QGenArg z = { NULL, NULL };
	unsigned char ok = syms->invoke_method(
		eng, "goToPPScreen", 2 /* Qt::QueuedConnection */,
		z, z, z, z, z, z, z, z, z, z, z);
	cpaac_log_ext("aaw: foreground sync (%s, up=%.1fs) QMetaObject::invokeMethod(CEngineMain=%p, goToPPScreen) -> %u",
		      tag, up_s, eng, (unsigned)ok);
}

static void aaw_abort_thread(const char *reason)
{
	__atomic_store_n(&g_aaw_hooks_active, 0, __ATOMIC_RELEASE);
	__atomic_store_n(&g_aaw_want_capture, 0, __ATOMIC_RELEASE);
	__atomic_store_n(&g_aa_ev_exe_ok, 0, __ATOMIC_RELEASE);
	write_status_file(AAW_FAILED_FILE, reason);
}

static void *aaw_thread(void *arg)
{
	(void)arg;
	AawSyms syms;
	memset(&syms, 0, sizeof(syms));

	syms.p_aa_main       = (void **)dlsym(RTLD_DEFAULT, "_ZN5Timer7mAAMainE");
	syms.p_dm_cb         = (void **)dlsym(RTLD_DEFAULT, "_ZN13RfcommManager22mDeviceManagerCallbackE");
	syms.set_aa_setting  = (SetAaSettingFn)dlsym(RTLD_DEFAULT, "_ZN16CAndroidAutoMain18setAASettingStatusEb");
	syms.set_wifi_info   = (SetWifiInfoFn)dlsym(RTLD_DEFAULT, "_ZN16CAndroidAutoMain21setWifiConnectionInfoERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERK8WifiInfo");
	syms.close_bt_conn   = (CloseBtConnFn)dlsym(RTLD_DEFAULT, "_ZN16CAndroidAutoMain28sendCloseBluetoothConnectionERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE");
	syms.is_aap_est      = (IsAapEstFn)dlsym(RTLD_DEFAULT, "_ZN16CAndroidAutoMain16isAAPEstablishedEv");
	syms.set_wifi_svc    = (SetWifiSvcFn)dlsym(RTLD_DEFAULT, "_ZN13DeviceManager14setWifiServiceEb");
	syms.close_tcp_conn  = (CloseTcpConnFn)dlsym(RTLD_DEFAULT, "_ZN13DeviceManager18closeTcpConnectionEb");
	syms.get_dev_type    = (GetDevTypeFn)dlsym(RTLD_DEFAULT, "_ZN13DeviceManager13getDeviceTypeEv");
	syms.set_dev_type    = (SetDevTypeFn)dlsym(RTLD_DEFAULT, "_ZN13DeviceManager13setDeviceTypeE10DeviceType");
	syms.clear_dlm       = (ClearDlmFn)dlsym(RTLD_DEFAULT, "_ZN13DeviceManager22clearDeviceListManagerERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEb");
	syms.get_conn_dev_id   = (GetConnDevIdFn)dlsym(RTLD_DEFAULT, "_ZN17DeviceListManager20getConnectedDeviceIdB5cxx11Ev");
	syms.remove_dev_id     = (RemoveDevFn)dlsym(RTLD_DEFAULT, "_ZN17DeviceListManager28removeDeviceInfoWithDeviceIdERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE");
	syms.remove_dev_rfcomm = (RemoveDevFn)dlsym(RTLD_DEFAULT, "_ZN17DeviceListManager36removeDeviceInfoWithRfcommSocketPathERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE");
	syms.req_byebye      = (ReqByeByeFn)dlsym(RTLD_DEFAULT, "_ZN16CAndroidAutoMain20requestByeByeMessageEi");
	syms.invoke_method   = (InvokeMethodFn)dlsym(RTLD_DEFAULT, "_ZN11QMetaObject12invokeMethodEP7QObjectPKcN2Qt14ConnectionTypeE22QGenericReturnArgument16QGenericArgumentS7_S7_S7_S7_S7_S7_S7_S7_S7_");
	syms.cxx_str_replace = (CxxStrReplaceFn)dlsym(RTLD_DEFAULT, "_ZNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEE10_M_replaceEmmPKcm");
	syms.cxx_delete      = (CxxDeleteFn)dlsym(RTLD_DEFAULT, "_ZdlPv");

	if (!syms.p_aa_main || !syms.set_wifi_info || !syms.cxx_str_replace || !syms.cxx_delete) {
		cpaac_log_ext("aaw: missing critical symbols (mAAMain=%p setWifiInfo=%p strReplace=%p delete=%p) - exiting",
			      (void *)syms.p_aa_main, (void *)syms.set_wifi_info,
			      (void *)syms.cxx_str_replace, (void *)syms.cxx_delete);
		aaw_abort_thread("missing_symbols\n");
		return NULL;
	}

	install_nav_vtable_hooks();
	if (access(CPAAC_RUNDIR "/aa.no_np", F_OK) != 0) {
		install_media_vtable_hooks();
	}

	/* Wait up to 30 s for CAndroidAutoMain* to be initialized.
	 * On cold boot (uptime < 75 s), give CEngineMain::CEngineMain() ~1.8 s after CAAPCtrl's
	 * QTimer ctor (and >= 3.5 s process age) to finish its blocking D-Bus queries and call
	 * CEngineMain::sendLaunched() before queuing onStartAAPInterface(), preventing GAL startup
	 * from pushing AppProjection past AppLauncher's 10.0 s appLoadTimeoutSlot SIGTERM deadline. */
	void *aa_main = NULL;
	int invoke_count = 0;
	double first_invoke_ms = 0.0;
	for (int i = 0; i < 1200; i++) {
		aa_main = *syms.p_aa_main;
		if (aa_main) break;

		void *caap = __atomic_load_n(&g_caap_ctrl, __ATOMIC_ACQUIRE);
		if (caap && syms.invoke_method) {
			(void)resolve_engine_main(caap);
			double now = aaw_mono_ms();
			uint64_t cap_ms = __atomic_load_n(&g_caap_captured_ms, __ATOMIC_ACQUIRE);
			double since_cap = cap_ms > 0 ? (now - (double)cap_ms) : 0.0;
			double proc_age = g_aaw_proc_start_ms > 0.0 ? (now - g_aaw_proc_start_ms) : 9999.0;
			int cold_boot = (aaw_uptime_sec() < 75.0);
			double min_cap_wait = cold_boot ? 1800.0 : 300.0;
			double min_proc_age = cold_boot ? 3500.0 : 300.0;
			if ((invoke_count == 0 && since_cap >= min_cap_wait && proc_age >= min_proc_age) ||
			    (invoke_count == 1 && (now - first_invoke_ms) >= 3000.0)) {
				QGenArg z = { NULL, NULL };
				if (invoke_count == 0 &&
				    access(AAW_CPAAC_OFF_FLAG, F_OK) != 0 &&
				    access(AAW_NOSPLIT_RECONN_FLAG, F_OK) != 0) {
					int st_off = 11; /* STANDBY_OFF: loads OEM ANDROID_AUTO_SS + AW_ENABLE from PCL before initProjection() */
					QGenArg a0 = { &st_off, "int" };
					unsigned char ok_sb = syms.invoke_method(
						caap, "onStandbyStatus", 2 /* Qt::QueuedConnection */,
						z, a0, z, z, z, z, z, z, z, z, z);
					cpaac_log_ext("aaw: QMetaObject::invokeMethod(CAAPCtrl=%p, onStandbyStatus(11), Queued, age=%.0fms) -> %u",
						      caap, proc_age, (unsigned)ok_sb);
				}
				unsigned char ok = syms.invoke_method(
					caap, "onStartAAPInterface", 2 /* Qt::QueuedConnection */,
					z, z, z, z, z, z, z, z, z, z, z);
				cpaac_log_ext("aaw: QMetaObject::invokeMethod(CAAPCtrl=%p, onStartAAPInterface, Queued, age=%.0fms) -> %u",
					      caap, proc_age, (unsigned)ok);
				if (invoke_count == 0) first_invoke_ms = aaw_mono_ms();
				invoke_count++;
			}
		}
		usleep(25000);
	}

	if (!aa_main) {
		cpaac_log_ext("aaw: timed out waiting for CAndroidAutoMain (30 s) - exiting");
		aaw_abort_thread("timeout_aa_main\n");
		return NULL;
	}

	if (aaw_uptime_sec() < 65.0 && g_aaw_proc_start_ms > 0.0) {
		while ((aaw_mono_ms() - g_aaw_proc_start_ms) < 4500.0) {
			usleep(50000);
		}
	}

	if (syms.set_aa_setting) syms.set_aa_setting(aa_main, 1);
	if (access(CPAAC_RUNDIR "/aa.no_tbt", F_OK) != 0) {
		enable_nav_status_service(aa_main);
	}
	void *dm = get_device_manager(aa_main, syms.p_dm_cb);
	if (dm && syms.set_wifi_svc) syms.set_wifi_svc(dm, 1);
	__atomic_store_n(&g_aam_invalidated, 0, __ATOMIC_RELEASE);
	uint64_t seen_deinit_gen = __atomic_load_n(&g_aam_deinit_gen, __ATOMIC_ACQUIRE);
	void *last_freed_aa_main = NULL;
	int saw_null_after_deinit = 0;
	double reinit_invoke_ms = 0.0;
	int reinit_invoke_cnt = 0;
	cpaac_log_ext("aaw: CAndroidAutoMain=%p DeviceManager=%p initialized", aa_main, dm);

	unlink(AAW_SOCK_PATH);
	int srv_fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
	if (srv_fd < 0) {
		cpaac_log_ext("aaw: socket(AF_UNIX) failed: errno=%d", errno);
		aaw_abort_thread("socket_failed\n");
		return NULL;
	}
	struct sockaddr_un sa;
	memset(&sa, 0, sizeof(sa));
	sa.sun_family = AF_UNIX;
	snprintf(sa.sun_path, sizeof(sa.sun_path), "%s", AAW_SOCK_PATH);
	if (bind(srv_fd, (struct sockaddr *)&sa, sizeof(sa)) != 0) {
		cpaac_log_ext("aaw: bind(%s) failed: errno=%d", AAW_SOCK_PATH, errno);
		close(srv_fd);
		aaw_abort_thread("bind_failed\n");
		return NULL;
	}
	(void)chmod(AAW_SOCK_PATH, 0660);
	(void)setxattr(AAW_SOCK_PATH, "security.SMACK64", "*", 1, 0);
	(void)fsetxattr(srv_fd, "security.SMACK64IPIN", "*", 1, 0);
	(void)fsetxattr(srv_fd, "security.SMACK64IPOUT", "@", 1, 0);
	if (listen(srv_fd, 4) != 0) {
		cpaac_log_ext("aaw: listen(%s) failed: errno=%d", AAW_SOCK_PATH, errno);
		close(srv_fd);
		aaw_abort_thread("listen_failed\n");
		return NULL;
	}

	unlink(AAW_CTRL_SOCK);
	int ctrl_fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
	if (ctrl_fd >= 0) {
		struct sockaddr_un csa;
		memset(&csa, 0, sizeof(csa));
		csa.sun_family = AF_UNIX;
		snprintf(csa.sun_path, sizeof(csa.sun_path), "%s", AAW_CTRL_SOCK);
		if (bind(ctrl_fd, (struct sockaddr *)&csa, sizeof(csa)) == 0 && listen(ctrl_fd, 4) == 0) {
			(void)chmod(AAW_CTRL_SOCK, 0660);
			(void)setxattr(AAW_CTRL_SOCK, "security.SMACK64", "*", 1, 0);
			(void)fsetxattr(ctrl_fd, "security.SMACK64IPIN", "*", 1, 0);
			(void)fsetxattr(ctrl_fd, "security.SMACK64IPOUT", "@", 1, 0);
		} else {
			cpaac_log_ext("aaw: ctrl socket %s setup failed: errno=%d", AAW_CTRL_SOCK, errno);
			close(ctrl_fd);
			ctrl_fd = -1;
		}
	}

	unlink(AAW_FAILED_FILE);
	char ready_buf[64];
	snprintf(ready_buf, sizeof(ready_buf), "pid=%d\n", (int)getpid());
	write_status_file(AAW_READY_FILE, ready_buf);

	int rfcomm_fd = -1;
	int pty_m = -1;
	int pty_hup = 0;
	int rx_seq_fd = -1;
	int wired_seen = 0, wired_gone = 0;
	uint64_t rx_seq = 0;
	double last_rx_seq_ms = 0.0;
	char pty_path[128] = "";
	int was_established = 0;
	int fg_retry_done = 0;
	double established_at_ms = 0.0;
	double handover_deadline_ms = 0.0;
	double session_start_ms = 0.0;
	double reconn_first_ms = 0.0;
	int reconn_seen_dpi = -1;
	char reconn_seen_tok[64] = "";
	double last_split_chk_ms = 0.0;
	int split_last_want = -1;
	int split_bounced_for = -1;
	uint64_t session_accept_gen = 0;
	FwdBuf pty_to_bt = { {0}, 0, 0 };
	FwdBuf bt_to_pty = { {0}, 0, 0 };

	for (;;) {
		struct pollfd pfds[4];
		int nfds = 0;
		int idx_srv = -1, idx_ctrl = -1, idx_rf = -1, idx_pty = -1;

		idx_srv = nfds++;
		pfds[idx_srv].fd = srv_fd;
		pfds[idx_srv].events = POLLIN;
		pfds[idx_srv].revents = 0;

		if (ctrl_fd >= 0) {
			idx_ctrl = nfds++;
			pfds[idx_ctrl].fd = ctrl_fd;
			pfds[idx_ctrl].events = POLLIN;
			pfds[idx_ctrl].revents = 0;
		}
		if (rfcomm_fd >= 0) {
			idx_rf = nfds++;
			pfds[idx_rf].fd = rfcomm_fd;
			pfds[idx_rf].events = (bt_to_pty.off == bt_to_pty.len ? POLLIN : 0) |
					      (pty_to_bt.off < pty_to_bt.len ? POLLOUT : 0);
			pfds[idx_rf].revents = 0;
		}
		if (pty_m >= 0 && !pty_hup) {
			idx_pty = nfds++;
			pfds[idx_pty].fd = pty_m;
			short pe = 0;
			if (rfcomm_fd < 0 || pty_to_bt.off == pty_to_bt.len) pe |= POLLIN;
			if (bt_to_pty.off < bt_to_pty.len) pe |= POLLOUT;
			pfds[idx_pty].events = pe;
			pfds[idx_pty].revents = 0;
		}

		int pr = poll(pfds, (nfds_t)nfds, (aa_main == NULL || pty_m >= 0 || reconn_first_ms > 0.0) ? 100 : 500);
		if (pr < 0 && errno == EINTR) continue;

		/* -1. Profile-switch / CAndroidAutoMain::deinit() lifecycle guard:
		 * Check BEFORE touching aa_main or dm (zero Use-After-Free!). If deinit ran or
		 * *syms.p_aa_main became NULL / changed, drop stale fds without calling into freed
		 * CAndroidAutoMain memory, then cleanly re-bootstrap the new profile's aa_main. */
		{
			uint64_t cur_gen = __atomic_load_n(&g_aam_deinit_gen, __ATOMIC_ACQUIRE);
			int inv = __atomic_load_n(&g_aam_invalidated, __ATOMIC_ACQUIRE);
			void *live_aam = *syms.p_aa_main;
			if (aa_main != NULL && live_aam == aa_main && cur_gen != seen_deinit_gen &&
			    aaw_own_deinit_done(cur_gen)) {
				cpaac_log_ext("aaw: CAndroidAutoMain=%p stays after our own teardown", aa_main);
				seen_deinit_gen = cur_gen;
				__atomic_store_n(&g_aam_invalidated, 0, __ATOMIC_RELEASE);
				inv = 0;
			}
			if (aa_main != NULL && (inv || cur_gen != seen_deinit_gen || live_aam != aa_main)) {
				cpaac_log_ext("aaw: CAndroidAutoMain invalidated (old=%p live=%p gen=%llu->%llu) - dropping local state without UAF",
					      aa_main, live_aam,
					      (unsigned long long)seen_deinit_gen,
					      (unsigned long long)cur_gen);
				last_freed_aa_main = aa_main;
				saw_null_after_deinit = (live_aam == NULL);
				aa_main = NULL;
				dm = NULL;
				seen_deinit_gen = cur_gen;
				reinit_invoke_ms = aaw_mono_ms();
				reinit_invoke_cnt = 0;
				if (rfcomm_fd >= 0) { close(rfcomm_fd); rfcomm_fd = -1; }
				if (pty_m >= 0) { close(pty_m); pty_m = -1; }
				close_aa_rx_seq(&rx_seq_fd);
				pty_hup = 0;
				pty_path[0] = '\0';
				was_established = 0;
				fg_retry_done = 0;
				established_at_ms = 0.0;
				handover_deadline_ms = 0.0;
				last_split_chk_ms = 0.0;
				split_last_want = -1;
				split_bounced_for = -1;
				wired_seen = 0;
				wired_gone = 0;
				__atomic_store_n(&g_aa_sdr_has_1080p, -1, __ATOMIC_RELEASE);
				pty_to_bt.off = pty_to_bt.len = 0;
				bt_to_pty.off = bt_to_pty.len = 0;
				unlink(AAW_ACTIVE_FILE);
				unlink(AAW_RX_SEQ_FILE);
				unlink(AAW_HANDOVER_FILE);
			}
			if (aa_main == NULL) {
				double now_re = aaw_mono_ms();
				if (live_aam == NULL) saw_null_after_deinit = 1;
				uint64_t done_gen = __atomic_load_n(&g_aam_deinit_done_gen, __ATOMIC_ACQUIRE);
				/* Wait for deinit() to finish and a fresh non-NULL CAndroidAutoMain to appear
				 * (handles allocator address reuse via saw_null_after_deinit). */
				if (live_aam != NULL && done_gen == seen_deinit_gen &&
				    (!inv || saw_null_after_deinit || live_aam != last_freed_aa_main ||
				     aaw_own_deinit_done(done_gen))) {
					aa_main = live_aam;
					seen_deinit_gen = __atomic_load_n(&g_aam_deinit_gen, __ATOMIC_ACQUIRE);
					__atomic_store_n(&g_aam_invalidated, 0, __ATOMIC_RELEASE);
					if (syms.set_aa_setting) syms.set_aa_setting(aa_main, 1);
					if (access(CPAAC_RUNDIR "/aa.no_tbt", F_OK) != 0) {
						enable_nav_status_service(aa_main);
					}
					dm = get_device_manager(aa_main, syms.p_dm_cb);
					if (dm && syms.set_wifi_svc) syms.set_wifi_svc(dm, 1);
					cpaac_log_ext("aaw: re-bootstrapped CAndroidAutoMain=%p DeviceManager=%p after profile switch",
						      aa_main, dm);
				} else if (reinit_invoke_cnt < 3 && (now_re - reinit_invoke_ms) >= (reinit_invoke_cnt == 0 ? 600.0 : 2000.0)) {
					void *caap = __atomic_load_n(&g_caap_ctrl, __ATOMIC_ACQUIRE);
					if (caap && syms.invoke_method) {
						QGenArg z = { NULL, NULL };
						if (access(AAW_CPAAC_OFF_FLAG, F_OK) != 0 &&
						    access(AAW_NOSPLIT_RECONN_FLAG, F_OK) != 0) {
							int st_off = 11;
							QGenArg a0 = { &st_off, "int" };
							(void)syms.invoke_method(caap, "onStandbyStatus", 2,
										 z, a0, z, z, z, z, z, z, z, z, z);
						}
						unsigned char ok = syms.invoke_method(caap, "onStartAAPInterface", 2,
										      z, z, z, z, z, z, z, z, z, z, z);
						cpaac_log_ext("aaw: post-deinit re-bootstrap invokeMethod(CAAPCtrl=%p, onStartAAPInterface) -> %u",
							      caap, (unsigned)ok);
					}
					reinit_invoke_ms = now_re;
					reinit_invoke_cnt++;
				}
				/* Still drain ctrl/srv sockets cleanly while waiting for the new profile. */
				if (pr > 0 && idx_ctrl >= 0 && (pfds[idx_ctrl].revents & POLLIN)) {
					int cfd = accept4(ctrl_fd, NULL, NULL, SOCK_CLOEXEC);
					if (cfd >= 0) {
						char cmd[64] = "";
						struct pollfd cp = { cfd, POLLIN, 0 };
						if (poll(&cp, 1, 100) > 0) {
							ssize_t n = read(cfd, cmd, sizeof(cmd) - 1);
							if (n > 0) cmd[n] = '\0';
						}
						if (strncmp(cmd, "DISCONNECT", 10) == 0) (void)send(cfd, "OK\n", 3, MSG_NOSIGNAL);
						else (void)send(cfd, "DEAD\n", 5, MSG_NOSIGNAL);
						close(cfd);
					}
				}
				if (pr > 0 && idx_srv >= 0 && (pfds[idx_srv].revents & POLLIN)) {
					int cfd = accept4(srv_fd, NULL, NULL, SOCK_NONBLOCK | SOCK_CLOEXEC);
					if (cfd >= 0) close(cfd);
				}
				continue;
			}
		}

		/* 0a. Debounced live Wireless AA reconnect trigger (/run/iap2bt/aa.reconn, Issue #148):
		 * wait ~1.2 s after the last DPI change/write so rapid +/- taps coalesce into one bounce. */
		if (access(AAW_RECONN_FILE, F_OK) == 0) {
			double now_rc = aaw_mono_ms();
			int cur_dpi = aaw_get_custom_dpi_ex(1);
			char tok[64] = "";
			(void)read_small_file(AAW_RECONN_FILE, tok, sizeof(tok));
			if (reconn_first_ms == 0.0 || cur_dpi != reconn_seen_dpi || strcmp(tok, reconn_seen_tok) != 0) {
				reconn_first_ms = now_rc;
				reconn_seen_dpi = cur_dpi;
				snprintf(reconn_seen_tok, sizeof(reconn_seen_tok), "%s", tok);
			} else if ((now_rc - reconn_first_ms) >= 1200.0) {
				unlink(AAW_RECONN_FILE);
				reconn_first_ms = 0.0;
				reconn_seen_dpi = -1;
				reconn_seen_tok[0] = '\0';
				(void)aaw_flags_get();
				int eff_dpi = aaw_get_custom_dpi_ex(1);
				int est_now = (syms.is_aap_est && syms.is_aap_est(aa_main) != 0);
				int tcp_now = (__atomic_load_n(&g_aa_tcp_fd, __ATOMIC_ACQUIRE) >= 0);
				if (est_now || was_established || pty_m >= 0 || tcp_now) {
					cpaac_log_ext("aaw-dpi: applying live DPI=%d via clean wireless AA reconnect", eff_dpi);
					(void)force_teardown_aa(&syms, aa_main, &rfcomm_fd, &pty_m, pty_path, sizeof(pty_path),
								&was_established, &handover_deadline_ms, &pty_to_bt, &bt_to_pty);
					pty_hup = 0;
				} else {
					cpaac_log_ext("aaw-dpi: DPI=%d staged (no active wireless AA session; applies on next connect)", eff_dpi);
				}
			}
		} else if (reconn_first_ms > 0.0) {
			reconn_first_ms = 0.0;
			reconn_seen_dpi = -1;
			reconn_seen_tok[0] = '\0';
		}

		/* 0. Handle control socket (AAW_CTRL_SOCK) commands */
		if (pr > 0 && idx_ctrl >= 0 && (pfds[idx_ctrl].revents & POLLIN)) {
			int cfd = accept4(ctrl_fd, NULL, NULL, SOCK_CLOEXEC);
			if (cfd >= 0) {
				char cmd[64] = "";
				struct pollfd cp = { cfd, POLLIN, 0 };
				if (poll(&cp, 1, 200) > 0) {
					ssize_t n = read(cfd, cmd, sizeof(cmd) - 1);
					if (n > 0) cmd[n] = '\0';
				}
				if (strncmp(cmd, "PROBE", 5) == 0 &&
				    (cmd[5] == '\0' || cmd[5] == '\n' || cmd[5] == '\r')) {
					if (probe_aa_tcp_alive(&syms, aa_main)) {
						(void)send(cfd, "ALIVE\n", 6, MSG_NOSIGNAL);
					} else {
						(void)force_teardown_aa(&syms, aa_main, &rfcomm_fd, &pty_m, pty_path, sizeof(pty_path),
									&was_established, &handover_deadline_ms, &pty_to_bt, &bt_to_pty);
						pty_hup = 0;
						(void)send(cfd, "DEAD\n", 5, MSG_NOSIGNAL);
					}
				} else if (strncmp(cmd, "DISCONNECT", 10) == 0 &&
					   (cmd[10] == '\0' || cmd[10] == '\n' || cmd[10] == '\r')) {
					(void)force_teardown_aa(&syms, aa_main, &rfcomm_fd, &pty_m, pty_path, sizeof(pty_path),
								&was_established, &handover_deadline_ms, &pty_to_bt, &bt_to_pty);
					pty_hup = 0;
					(void)send(cfd, "OK\n", 3, MSG_NOSIGNAL);
				} else {
					(void)send(cfd, "ERR\n", 4, MSG_NOSIGNAL);
				}
				close(cfd);
			}
			continue;
		}

		/* 1. Accept new RFCOMM bridge connection from iap2bt */
		if (pr > 0 && idx_srv >= 0 && (pfds[idx_srv].revents & POLLIN)) {
			int cfd = accept4(srv_fd, NULL, NULL, SOCK_NONBLOCK | SOCK_CLOEXEC);
			if (cfd >= 0 && pty_m < 0 && wired_aa_active(&syms, aa_main)) {
				/* The start of a wireless session would clear the device of the cable and take its
				 * session for the wireless one; the next RFCOMM connection would then end it. */
				cpaac_log_ext("aaw: Android Auto runs over the cable - no wireless session beside it");
				close(cfd);
			} else if (cfd >= 0) {
				/* Tear down any active Wireless CarPlay session before starting AA */
				(void)cpaac_teardown_wireless_session();

				/* Open the new PTY before tearing down the old one so devpts allocates
				 * a distinct /dev/pts/N and never collides with an old deviceId entry. */
				char new_path[128] = "";
				int new_pty = open_raw_pty(new_path, sizeof(new_path));
				if (new_pty < 0) {
					close(cfd);
				} else {
					if (pty_m >= 0 || rfcomm_fd >= 0 ||
					    (syms.is_aap_est && syms.is_aap_est(aa_main) != 0)) {
						cpaac_log_ext("aaw: new RFCOMM connection - tearing down previous AA session");
						(void)force_teardown_aa(&syms, aa_main, &rfcomm_fd, &pty_m, pty_path, sizeof(pty_path),
									&was_established, &handover_deadline_ms, &pty_to_bt, &bt_to_pty);
					}

					/* A teardown above or by PROBE / DISCONNECT has unlinked the file: the next
					 * session needs a new one, not the open descriptor of the old one. */
					close_aa_rx_seq(&rx_seq_fd);
					rfcomm_fd = cfd;
					pty_m = new_pty;
					pty_hup = 0;
					snprintf(pty_path, sizeof(pty_path), "%s", new_path);
					was_established = 0;
					fg_retry_done = 0;
					established_at_ms = 0.0;
					last_split_chk_ms = 0.0;
					handover_deadline_ms = 0.0;
					__atomic_store_n(&g_aa_sdr_has_1080p, -1, __ATOMIC_RELEASE);
					pty_to_bt.off = pty_to_bt.len = 0;
					bt_to_pty.off = bt_to_pty.len = 0;
					write_status_file(AAW_HANDOVER_FILE, "1\n");

					AaEnv env;
					read_aa_env(&env);
					if (!env.ssid[0] || !env.psk[0] || !env.bssid[0]) {
						for (int w = 0; w < 375; w++) {
							usleep(40000);
							read_aa_env(&env);
							if (env.ssid[0] && env.psk[0] && env.bssid[0]) break;
						}
					}
					if (!env.ssid[0] || !env.psk[0]) {
						cpaac_log_ext("aaw: " AAW_ENV_FILE " missing ssid/psk after wait - rejecting connection");
						close(rfcomm_fd);
						close(pty_m);
						rfcomm_fd = -1;
						pty_m = -1;
						pty_path[0] = '\0';
						unlink(AAW_HANDOVER_FILE);
						continue;
					}

					if (*syms.p_aa_main) aa_main = *syms.p_aa_main;
					if (syms.set_aa_setting) syms.set_aa_setting(aa_main, 1);
					if (access(CPAAC_RUNDIR "/aa.no_tbt", F_OK) != 0) {
						enable_nav_status_service(aa_main);
					}
					dm = get_device_manager(aa_main, syms.p_dm_cb);
					if (dm && syms.set_wifi_svc) syms.set_wifi_svc(dm, 1);

					if (dm && syms.get_dev_type && syms.is_aap_est) {
						for (int w = 0; w < 50 && syms.get_dev_type(dm) == AA_DEV_TYPE_WIFI && !syms.is_aap_est(aa_main); w++) {
							usleep(20000);
						}
					}
					/* Ensure no stale mDeviceId / TCP / mDeviceType=WIFI(1) state lingers before setWifiConnectionInfo */
					if (dm) {
						void *dlm = *(void **)((char *)dm + 0x40);
						const CxxString *cid = (dlm && syms.get_conn_dev_id) ? syms.get_conn_dev_id(dlm) : NULL;
						if (cid && cid->ptr && cid->len > 0 && cid->len < 128) {
							char stale_id[128];
							memcpy(stale_id, cid->ptr, cid->len);
							stale_id[cid->len] = '\0';
							cpaac_log_ext("aaw: clearing stale DeviceListManager connectedDeviceId='%s' before WPP start", stale_id);
							if (syms.close_tcp_conn && *(void **)((char *)dm + 0x30) != NULL) {
								syms.close_tcp_conn(dm, 1);
							}
							CxxString id_cxx;
							cxx_str_init(&syms, &id_cxx, stale_id);
							if (syms.clear_dlm) syms.clear_dlm(dm, &id_cxx, 0);
							if (syms.remove_dev_id) syms.remove_dev_id(dlm, &id_cxx);
							cxx_str_destroy(&syms, &id_cxx);
						}
						if (syms.get_dev_type && syms.set_dev_type &&
						    (!syms.is_aap_est || !syms.is_aap_est(aa_main)) &&
						    syms.get_dev_type(dm) == AA_DEV_TYPE_WIFI) {
							cpaac_log_ext("aaw: clearing stale DeviceManager mDeviceType WIFI(1) -> NONE(2) before WPP start");
							syms.set_dev_type(dm, AA_DEV_TYPE_NONE);
						}
					}

					session_start_ms = aaw_mono_ms();
					session_accept_gen = __atomic_load_n(&g_aa_tcp_accept_gen, __ATOMIC_ACQUIRE);

					int32_t freq_mhz = env.freq;
					AaWifiInfo winfo;
					memset(&winfo, 0, sizeof(winfo));
					cxx_str_init(&syms, &winfo.bssid, env.bssid);
					winfo.channel_type = aaw_wifi_channel_type(freq_mhz);
					cxx_str_init(&syms, &winfo.ip_address, env.ip);
					winfo.port = env.port;
					cxx_str_init(&syms, &winfo.ssid, env.ssid);
					cxx_str_init(&syms, &winfo.password, env.psk);
					winfo.security_mode = 5;
					winfo.chan_begin = &freq_mhz;
					winfo.chan_end = &freq_mhz + 1;
					winfo.chan_cap = &freq_mhz + 1;

					CxxString path_cxx;
					cxx_str_init(&syms, &path_cxx, pty_path);

					cpaac_log_ext("aaw: starting WPP on %s (ssid=%s bssid=%s ip=%s:%d freq=%d ch_type=%d)",
						      pty_path, env.ssid, env.bssid, env.ip, env.port, freq_mhz, winfo.channel_type);
					syms.set_wifi_info(aa_main, &path_cxx, &winfo);

					cxx_str_destroy(&syms, &path_cxx);
					cxx_str_destroy(&syms, &winfo.bssid);
					cxx_str_destroy(&syms, &winfo.ip_address);
					cxx_str_destroy(&syms, &winfo.ssid);
					cxx_str_destroy(&syms, &winfo.password);
				}
			}
			/* Skip processing stale revents from old fds on this iteration */
			continue;
		}

		/* 2. Flush pending writes */
		int rf_closed = 0;
		if (pr > 0 && idx_rf >= 0 && (pfds[idx_rf].revents & POLLOUT)) {
			if (flush_buf(rfcomm_fd, &pty_to_bt) < 0) rf_closed = 1;
		}
		if (pr > 0 && idx_pty >= 0 && (pfds[idx_pty].revents & POLLOUT)) {
			if (flush_buf(pty_m, &bt_to_pty) < 0) {
				cpaac_log_ext("aaw: pty write error (errno=%d) - resetting PTY", errno);
				teardown_pty(&syms, aa_main, &rfcomm_fd, &pty_m, pty_path, sizeof(pty_path),
					     &was_established, &handover_deadline_ms, &pty_to_bt, &bt_to_pty);
				continue;
			}
		}

		/* 3. Read from RFCOMM -> PTY */
		if (pr > 0 && idx_rf >= 0 && !rf_closed && (pfds[idx_rf].revents & (POLLIN | POLLHUP | POLLERR))) {
			if (bt_to_pty.off == bt_to_pty.len) {
				ssize_t r = read(rfcomm_fd, bt_to_pty.data, sizeof(bt_to_pty.data));
				if (r > 0) {
					bt_to_pty.off = 0;
					bt_to_pty.len = (size_t)r;
					log_wpp_frame("bt->pty", bt_to_pty.data, bt_to_pty.len);
					if (pty_m >= 0 && flush_buf(pty_m, &bt_to_pty) < 0) {
						cpaac_log_ext("aaw: pty write error (errno=%d) - resetting PTY", errno);
						teardown_pty(&syms, aa_main, &rfcomm_fd, &pty_m, pty_path, sizeof(pty_path),
							     &was_established, &handover_deadline_ms, &pty_to_bt, &bt_to_pty);
						continue;
					}
				} else if (r == 0 || (errno != EAGAIN && errno != EWOULDBLOCK && errno != EINTR)) {
					rf_closed = 1;
				}
			} else if (pfds[idx_rf].revents & (POLLHUP | POLLERR)) {
				rf_closed = 1;
			}
		}

		if (rf_closed && rfcomm_fd >= 0) {
			close(rfcomm_fd);
			rfcomm_fd = -1;
			pty_to_bt.off = pty_to_bt.len = 0;
			if (!was_established) {
				handover_deadline_ms = aaw_mono_ms() + 45000.0;
				cpaac_log_ext("aaw: RFCOMM closed - keeping PTY open for TCP :5288 handover (45 s)");
			} else {
				cpaac_log_ext("aaw: RFCOMM closed (session already established)");
			}
		}

		/* 4. Read from PTY -> RFCOMM (or drain if RFCOMM is closed) */
		if (pr > 0 && idx_pty >= 0 && pty_m >= 0 && (pfds[idx_pty].revents & (POLLIN | POLLHUP | POLLERR))) {
			if (pfds[idx_pty].revents & POLLIN) {
				if (rfcomm_fd < 0) {
					unsigned char drain[512];
					ssize_t r = read(pty_m, drain, sizeof(drain));
					if (r == 0 || (r < 0 && errno != EAGAIN && errno != EWOULDBLOCK && errno != EINTR)) {
						pty_hup = 1;
					}
				} else if (pty_to_bt.off == pty_to_bt.len) {
					ssize_t r = read(pty_m, pty_to_bt.data, sizeof(pty_to_bt.data));
					if (r > 0) {
						pty_to_bt.off = 0;
						pty_to_bt.len = (size_t)r;
						log_wpp_frame("pty->bt", pty_to_bt.data, pty_to_bt.len);
						if (flush_buf(rfcomm_fd, &pty_to_bt) < 0) {
							close(rfcomm_fd);
							rfcomm_fd = -1;
							pty_to_bt.off = pty_to_bt.len = 0;
							if (!was_established) {
								handover_deadline_ms = aaw_mono_ms() + 45000.0;
								cpaac_log_ext("aaw: RFCOMM write closed - keeping PTY open for TCP :5288 handover (45 s)");
							}
						}
					} else if (r == 0 || (r < 0 && errno != EAGAIN && errno != EWOULDBLOCK && errno != EINTR)) {
						pty_hup = 1;
					}
				}
			} else if (pfds[idx_pty].revents & (POLLHUP | POLLERR)) {
				pty_hup = 1;
			}
		}

		/* 5. Periodic session state check (re-verify aa_main before any C++ call) */
		aaw_np_poll_refresh(aaw_mono_ms());
		if (aa_main == NULL ||
		    __atomic_load_n(&g_aam_invalidated, __ATOMIC_ACQUIRE) ||
		    __atomic_load_n(&g_aam_deinit_gen, __ATOMIC_ACQUIRE) != seen_deinit_gen ||
		    *syms.p_aa_main != aa_main) {
			continue;
		}
		wired_aa_watch(&syms, aa_main, &wired_seen, &wired_gone);
		if (pty_m < 0) {
			pty_hup = 0;
			if (rx_seq_fd >= 0) close_aa_rx_seq(&rx_seq_fd);
		}
		if (pty_m >= 0) {
			int est = syms.is_aap_est ? (syms.is_aap_est(aa_main) != 0) : 0;
			double now_ms = aaw_mono_ms();
			uint64_t cur_accept_gen = __atomic_load_n(&g_aa_tcp_accept_gen, __ATOMIC_ACQUIRE);
			uint64_t cur_accept_ms = __atomic_load_n(&g_aa_tcp_accept_ms, __ATOMIC_ACQUIRE);
			if (est && !was_established &&
			    (cur_accept_gen != session_accept_gen || (now_ms - session_start_ms) >= 1200.0)) {
				was_established = 1;
				fg_retry_done = 0;
				established_at_ms = now_ms;
				last_split_chk_ms = 0.0;
				handover_deadline_ms = 0.0;
				unlink(AAW_HANDOVER_FILE);
				write_status_file(AAW_ACTIVE_FILE, "1\n");
				write_aa_rx_seq(&rx_seq_fd, &rx_seq);
				last_rx_seq_ms = now_ms;
				cpaac_log_ext("aaw: wireless Android Auto session ESTABLISHED (:5288)");
				request_aa_foreground_if_ready(&syms, "established");
			} else if (est && was_established) {
				if ((now_ms - last_rx_seq_ms) >= 1000.0) {
					last_rx_seq_ms = now_ms;
					poll_aa_rx_heartbeat(&rx_seq_fd, &rx_seq);
				}
				if (!fg_retry_done && established_at_ms > 0.0 &&
				    (now_ms - established_at_ms) >= 1800.0) {
					fg_retry_done = 1;
					request_aa_foreground_if_ready(&syms, "video-settle");
				}
				if (established_at_ms > 0.0 && (now_ms - established_at_ms) >= 500.0 &&
				    (last_split_chk_ms == 0.0 || (now_ms - last_split_chk_ms) >= 2000.0)) {
					last_split_chk_ms = now_ms;
					int sdr_1080p = __atomic_load_n(&g_aa_sdr_has_1080p, __ATOMIC_ACQUIRE);
					if (sdr_1080p >= 0 &&
					    access(AAW_CPAAC_OFF_FLAG, F_OK) != 0 &&
					    access(AAW_NOSPLIT_RECONN_FLAG, F_OK) != 0) {
						int want_split = pcl_aa_split_wanted();
						if (aaw_split_mismatch_should_bounce(sdr_1080p, want_split,
										     &split_last_want, &split_bounced_for)) {
							cpaac_log_ext("aaw-split: PCL split=%d mismatches active SDR 1080p=%d -> bouncing wireless AA to reload OEM Split-Screen",
								      want_split, sdr_1080p);
							close_aa_rx_seq(&rx_seq_fd);
							(void)force_teardown_aa(&syms, aa_main, &rfcomm_fd, &pty_m, pty_path, sizeof(pty_path),
										&was_established, &handover_deadline_ms, &pty_to_bt, &bt_to_pty);
							pty_hup = 0;
							continue;
						}
					}
				}
			} else if (!est && was_established) {
				cpaac_log_ext("aaw: wireless Android Auto session ENDED - resetting PTY");
				close_aa_rx_seq(&rx_seq_fd);
				teardown_pty(&syms, aa_main, &rfcomm_fd, &pty_m, pty_path, sizeof(pty_path),
					     &was_established, &handover_deadline_ms, &pty_to_bt, &bt_to_pty);
			} else if (!est && !was_established && cur_accept_gen != session_accept_gen &&
				   cur_accept_ms > 0 && (now_ms - (double)cur_accept_ms) > 8000.0) {
				cpaac_log_ext("aaw: :5288 client accepted but AAP not established after 8 s - resetting wedged DeviceManager state");
				close_aa_rx_seq(&rx_seq_fd);
				teardown_pty(&syms, aa_main, &rfcomm_fd, &pty_m, pty_path, sizeof(pty_path),
					     &was_established, &handover_deadline_ms, &pty_to_bt, &bt_to_pty);
			} else if (!est && rfcomm_fd < 0 && handover_deadline_ms > 0.0 &&
				   now_ms > handover_deadline_ms) {
				cpaac_log_ext("aaw: TCP :5288 handover timed out (45 s) - resetting PTY");
				close_aa_rx_seq(&rx_seq_fd);
				teardown_pty(&syms, aa_main, &rfcomm_fd, &pty_m, pty_path, sizeof(pty_path),
					     &was_established, &handover_deadline_ms, &pty_to_bt, &bt_to_pty);
			}
		}
	}

	return NULL;
}

int aaw_force_disconnect(void)
{
	if (!__atomic_load_n(&g_aaw_hooks_active, __ATOMIC_ACQUIRE)) return 0;
	if (__atomic_load_n(&g_aaw_tid_valid, __ATOMIC_ACQUIRE) &&
	    pthread_equal(pthread_self(), g_aaw_tid)) {
		return 0;
	}
	int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
	if (fd < 0) return 0;
	struct sockaddr_un sa;
	memset(&sa, 0, sizeof(sa));
	sa.sun_family = AF_UNIX;
	snprintf(sa.sun_path, sizeof(sa.sun_path), "%s", AAW_CTRL_SOCK);
	if (connect(fd, (struct sockaddr *)&sa, sizeof(sa)) != 0) {
		close(fd);
		return 0;
	}
	(void)send(fd, "DISCONNECT\n", 11, MSG_NOSIGNAL);
	struct pollfd pf = { fd, POLLIN, 0 };
	int ok = 0;
	if (poll(&pf, 1, 600) > 0) {
		char reply[16] = "";
		ssize_t n = read(fd, reply, sizeof(reply) - 1);
		if (n > 0 && strncmp(reply, "OK", 2) == 0) ok = 1;
	}
	close(fd);
	return ok;
}

void aaw_init(const char *exe)
{
	if (!exe) return;
	size_t elen = strlen(exe);
	static const char suffix[] = "/AppProjection";
	size_t slen = sizeof(suffix) - 1;
	if (elen < slen || strcmp(exe + elen - slen, suffix) != 0) return;

	/* Left by an AppProjection that was killed during a session: the AP keeper would believe that Android Auto
	 * streams, and not restart an AP that is down. */
	unlink(AAW_ACTIVE_FILE);
	unlink(AAW_RX_SEQ_FILE);
	unlink(AAW_HANDOVER_FILE);

	if (access(AAW_CPAAC_OFF_FLAG, F_OK) == 0) {
		cpaac_log_ext("aaw: disabled by cpaac.off");
		return;
	}

	/* Arm Dual Navigation GOT hooks unconditionally in AppProjection (works for wired + wireless
	 * AA in mode=carplay/aa/both, zero-cost pass-through while dual_nav flag is absent). */
	install_dual_nav_got_hooks();

	if (access(AAW_OFF_FLAG, F_OK) == 0) {
		cpaac_log_ext("aaw: disabled by aa.off");
		return;
	}

	__atomic_store_n(&g_aa_ev_exe_ok, 1, __ATOMIC_RELEASE);

	char mode[32] = "";
	if (read_small_file(AAW_MODE_FILE, mode, sizeof(mode)) != 0) return;
	if (strcmp(mode, "aa") != 0 && strcmp(mode, "both") != 0) return;

	g_aaw_proc_start_ms = aaw_mono_ms();
	__atomic_store_n(&g_aaw_hooks_active, 1, __ATOMIC_RELEASE);
	__atomic_store_n(&g_aaw_want_capture, 1, __ATOMIC_RELEASE);
	cpaac_log_ext("aaw: mode=%s - armed CAAPCtrl capture, TCP/VideoSink hooks, and starting controller thread", mode);
	install_lhu_got_hooks();

	pthread_t tid;
	pthread_attr_t attr;
	pthread_attr_init(&attr);
	pthread_attr_setdetachstate(&attr, PTHREAD_CREATE_DETACHED);
	if (pthread_create(&tid, &attr, aaw_thread, NULL) == 0) {
		g_aaw_tid = tid;
		__atomic_store_n(&g_aaw_tid_valid, 1, __ATOMIC_RELEASE);
	} else {
		cpaac_log_ext("aaw: pthread_create failed: errno=%d", errno);
		aaw_abort_thread("pthread_create_failed\n");
	}
	pthread_attr_destroy(&attr);
}
