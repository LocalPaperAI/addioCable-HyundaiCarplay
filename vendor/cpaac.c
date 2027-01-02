/* cpaac.c - wireless CarPlay media audio & session shim for Hyundai/Kia Gen5W_L (AppProjection).
 *
 * Over Wi-Fi the iPhone sends media audio on AirPlay stream type 102 ("MainHigh") as AAC-LC, and
 * only if the receiver advertises it in /info audioFormats. This wired-only SKU lacks both:
 *   1. libCarPlayAppFramework's getAudioFormats emits 8 fixed PCM entries (types 100/101), no 102;
 *   2. libCarPlayMediaFramework's AudioConverter is a stub ('aac ' -> 'lpcm' returns silence).
 *
 * Loaded into AppProjection by bind-mounting over /app/lib/libCarPlayAppFramework.so (which the
 * loader reaches via the trusted /usr/lib symlink even under AT_SECURE=1). AppProjection itself
 * remains the unmodified, signature-checked binary, while this shim links the genuine framework
 * copy by absolute path.
 *
 * Responsibilities:
 *   - Format/latency advertisement: adds type 102 AAC-LC 48 kHz + Opus (16/24 kHz for mic streams
 *     to match the car's echo canceller, 16/24/48 kHz for output-only).
 *   - Audio codecs: decodes AAC-LC / Opus via the unit's GStreamer (avdec_aac / avdec_opus);
 *     encodes microphone PCM -> Opus via statically linked libopus.
 *   - Main-audio routing: maps stream type 102 -> 100 in _AudioStreamSetProperty so media plays
 *     through plug:main_mixer instead of alt-audio.
 *   - Identity & features: sets AirPlay feature bits (8, 20, 22, 30), fills /info deviceID,
 *     bluetoothIDs, sourceVersion, extendedFeatures, and fixes Bonjour TXT records.
 *   - In-session iAP2: bridges iAPSendMessage and the encrypted type-130 data stream to iap2bt.
 *   - Playout fix (2026-12-06): exact-frame timeline (frames=1) + per-handle smoothed snd_pcm_delay
 *     EMA (ema_ms=500) to eliminate 1 ms quantisation and 18 ms burst swings.
 *   - Display corners (opt-in, cpaac.corners): tells the phone the car handles CarPlay's rounded
 *     corners ("cornerMasks" in the /info display entry), so the picture arrives square with no
 *     black corner triangles.
 *
 * Kill switch: /run/iap2bt/cpaac.off disables all hooks cleanly.
 * Diagnostics: /run/iap2bt/cpaac.diag enables optional PCM spectral checks and WAV capture.
 *
 * Compile-time options:
 *   -DCPAAC_ALSA_WRITE_HOOKS=1   Enable ALSA write/hw_params diagnostic hooks (off by default).
 *   -DCPAAC_IAP2_LOG_MAX=N       Max /tmp/iAp2Socket frames to hex-log (default 2000).
 */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <dirent.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <link.h>
#include <math.h>
#include <net/if.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <pthread.h>
#include <stdarg.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/un.h>
#include <sys/xattr.h>
#include <time.h>
#include <unistd.h>
#include <opus.h>

#ifndef CPAAC_ALSA_WRITE_HOOKS
#define CPAAC_ALSA_WRITE_HOOKS 0
#endif
#ifndef CPAAC_IAP2_LOG_MAX
#define CPAAC_IAP2_LOG_MAX 2000
#endif

#define EXPORT __attribute__((visibility("default")))
#define FOURCC(a, b, c, d) (((uint32_t)(a) << 24) | ((uint32_t)(b) << 16) | ((uint32_t)(c) << 8) | (uint32_t)(d))
#define FMT_AAC FOURCC('a', 'a', 'c', ' ')
#define FMT_OPUS FOURCC('o', 'p', 'u', 's')
#define FMT_LPCM FOURCC('l', 'p', 'c', 'm')
#define PROP_MAGIC_COOKIE FOURCC('d', 'm', 'g', 'c')
#define AAC_LC_44K_STEREO (1ULL << 22)
#define AAC_LC_48K_STEREO (1ULL << 23)
#define OPUS_MONO_16K_24K ((1ULL << 28) | (1ULL << 29))
#define OPUS_MONO_48K (1ULL << 30)
#define OPUS_MONO_ALL (OPUS_MONO_16K_24K | OPUS_MONO_48K)
#define ERR_PARAM ((int32_t)0xffffe5a9)
#define ERR_FORMAT ((int32_t)0xffffe5b1)
#define CONV_MAGIC 0x63706161u
#define FRAMES_PER_PACKET 1024

#ifndef CPAAC_RUNDIR
#define CPAAC_RUNDIR "/run/iap2bt"
#endif
#include "aawireless.h"
#define MODE_FILE CPAAC_RUNDIR "/mode"
#define OFF_FLAG CPAAC_RUNDIR "/cpaac.off"
#define DIAG_FLAG CPAAC_RUNDIR "/cpaac.diag"
#define MIC_TRACE_FLAG CPAAC_RUNDIR "/cpaac.mic-trace"
#define LOG_FILE CPAAC_RUNDIR "/cpaac.log"
#define PREV_LOG_FILE CPAAC_RUNDIR "/cpaac-prev.log"
#define LOG_MAX_BYTES (4u * 1024u * 1024u)
#define OPUS48_FLAG CPAAC_RUNDIR "/cpaac.opus48"
#define ALERTPCM_FLAG CPAAC_RUNDIR "/cpaac.alertpcm"
#define ALTOPUS48_FLAG CPAAC_RUNDIR "/cpaac.altopus48"
#define ALTOPUSALL_FLAG CPAAC_RUNDIR "/cpaac.altopusall"
#define NOUPMIX_FLAG CPAAC_RUNDIR "/cpaac.noupmix"
#define SIRI_TEL_FLAG CPAAC_RUNDIR "/cpaac.siri_tel"
#define NOALTKA_FLAG CPAAC_RUNDIR "/cpaac.noaltka"
#define ULTRA_LOG CPAAC_RUNDIR "/cpaac-ultra.log"
#define THEME_CONF CPAAC_RUNDIR "/cpaac.theme"
#define DISPLAY_CONF CPAAC_RUNDIR "/cpaac.display"
#define SCALE_CONF CPAAC_RUNDIR "/cpaac.scale"
#define CORNERS_CONF CPAAC_RUNDIR "/cpaac.corners"
#define DOCK_CONF CPAAC_RUNDIR "/cpaac.dock"
#define MARGIN_CONF CPAAC_RUNDIR "/cpaac.margin"
#define SMOOTH_CONF CPAAC_RUNDIR "/cpaac.smooth"
#define DELAY_CONF CPAAC_RUNDIR "/cpaac.delay"
#define NP_DOWN CPAAC_RUNDIR "/cpnp.down"
#define NP_MAX (2u * 1024u * 1024u + 1024u)
#define FRAMES_DEFAULT 1
#define DELAY_DEFAULT_MS 500
#define WAV_DIR CPAAC_RUNDIR
#define WAV_SECONDS 15
#define WAV_FILES 4

/* AirPlay SDK (POSIX) audio types, layouts confirmed in libAirPlay AirPlayAudioFormatToASBD and at
 * the FillComplexBuffer call site (AirPlayReceiverSession, 0x16a5b). */
typedef struct {
	uint32_t rate, fmt, flags, bytes_per_packet, frames_per_packet, bytes_per_frame, channels, bits, reserved;
} ASBD;
typedef struct { uint32_t channels, size; void *data; } ABuf;
typedef struct { uint32_t n; ABuf b[1]; } ABL;
typedef struct { int64_t start; uint32_t var_frames, size; } APD;
typedef int32_t (*InProc)(void *conv, uint32_t *io_packets, ABL *io_data, APD **out_desc, void *user);

/* ---- logging & cached hot-path config ---- */
static pthread_mutex_t g_log_mu = PTHREAD_MUTEX_INITIALIZER;
static int g_log_capped;
static int g_log_rotated;

static double mono_ms(void)
{
	struct timespec t;
	clock_gettime(CLOCK_MONOTONIC, &t);
	return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

static int open_log_locked(void)
{
	int fd = open(LOG_FILE, O_WRONLY | O_APPEND | O_CLOEXEC | O_NOFOLLOW);
	if (fd < 0) return -1;
	off_t sz = lseek(fd, 0, SEEK_END);
	if (sz >= (off_t)LOG_MAX_BYTES) {
		if (!g_log_rotated) {
			close(fd);
			if (rename(LOG_FILE, PREV_LOG_FILE) == 0) {
				g_log_rotated = 1;
				g_log_capped = 0;
				fd = open(LOG_FILE, O_WRONLY | O_CREAT | O_APPEND | O_CLOEXEC | O_NOFOLLOW, 0644);
				if (fd >= 0) {
					static const char rot_msg[] = "[cpaac] rotated log at 4 MB cap -> cpaac-prev.log\n";
					(void)!write(fd, rot_msg, sizeof rot_msg - 1);
				}
				return fd;
			}
			fd = open(LOG_FILE, O_WRONLY | O_APPEND | O_CLOEXEC | O_NOFOLLOW);
			if (fd < 0) return -1;
		}
		if (!g_log_capped) {
			static const char cap_msg[] = "[cpaac] log size cap reached (4 MB, post-rotation) - further logging paused\n";
			(void)!write(fd, cap_msg, sizeof cap_msg - 1);
			g_log_capped = 1;
		}
		close(fd);
		return -1;
	}
	g_log_capped = 0;
	return fd;
}

static void Lv(const char *f, va_list ap)
{
	char b[512];
	struct timespec ts;
	clock_gettime(CLOCK_MONOTONIC, &ts);
	int n = snprintf(b, sizeof b, "[%5ld.%03ld] ", (long)ts.tv_sec, ts.tv_nsec / 1000000);
	n += vsnprintf(b + n, sizeof b - n - 1, f, ap);
	if (n > (int)sizeof b - 2) n = sizeof b - 2;
	b[n++] = '\n';
	pthread_mutex_lock(&g_log_mu);
	int fd = open_log_locked();
	if (fd >= 0) {
		(void)!write(fd, b, (size_t)n);
		close(fd);
	}
	pthread_mutex_unlock(&g_log_mu);
}

static void L(const char *f, ...)
{
	va_list ap;
	va_start(ap, f);
	Lv(f, ap);
	va_end(ap);
}

void cpaac_log_ext(const char *fmt, ...)
{
	va_list ap;
	va_start(ap, fmt);
	Lv(fmt, ap);
	va_end(ap);
}

static int is_aa_only_mode(void)
{
	int fd = open(MODE_FILE, O_RDONLY | O_CLOEXEC);
	if (fd < 0) return 0;
	char buf[32];
	ssize_t n = read(fd, buf, sizeof buf - 1);
	close(fd);
	if (n <= 0) return 0;
	buf[n] = '\0';
	while (n > 0 && (buf[n - 1] == '\r' || buf[n - 1] == '\n' || buf[n - 1] == ' ' || buf[n - 1] == '\t'))
		buf[--n] = '\0';
	return strcmp(buf, "aa") == 0;
}

static int disabled(void) { return access(OFF_FLAG, F_OK) == 0 || is_aa_only_mode(); }
/* The audio of a session that runs. IONIQ Tools writes the mode for the next start at once: "Android Auto" there must not
 * send the next Siri or call of this CarPlay session to the OEM stubs, which have no Opus encoder and no AAC decoder. */
static int audio_disabled(void)
{
	return access(OFF_FLAG, F_OK) == 0 || (!cpaac_carplay_session_active() && is_aa_only_mode());
}
static int diag_enabled(void) { return access(DIAG_FLAG, F_OK) == 0; }

/* Wired USB CarPlay isolation:
 *   - `g_in_wired_info` is set around libAirPlay's real AirPlayCopyServerInfo() when the incoming
 *     session is wired (transportType != WiFi/BTLE/WiFiDirect), so synchronous sub-calls on the
 *     same thread (AirPlayGetFeatures, AirPlayInfoArrayAddAudioFormat, AirPlayInfoArrayAddAudioLatency,
 *     AirPlayInfoArrayAddScreenDisplay) return 100% untouched stock OEM receiver data.
 *   - `WIRED_ACTIVE_FLAG` (/run/iap2bt/wired.active) + `g_wired_active` track an active wired
 *     session so HTTPHeader_AddFieldF keeps stock AirTunes/320.17.6 and iap2bt stands down on
 *     Bluetooth instead of colliding with wired USB CarPlay. */
#define WIRED_ACTIVE_FLAG CPAAC_RUNDIR "/wired.active"
#ifndef WIRED_NCM0_CARRIER_PATH
#define WIRED_NCM0_CARRIER_PATH "/sys/class/net/ncm0/carrier"
#endif
static uintptr_t g_wired_info_tid;
static int g_wired_active;
static int g_session_wireless;
static int session_is_wireless(void *session);
static void mark_wired_session(void *session, int write_flag);
static void clear_wired_session(void *session, const char *why);
static int wired_ncm0_up(void)
{
	int fd = open(WIRED_NCM0_CARRIER_PATH, O_RDONLY | O_CLOEXEC);
	if (fd < 0) return 0;
	char c = 0;
	ssize_t n = read(fd, &c, 1);
	close(fd);
	return n == 1 && c == '1';
}
static int wired_active_now(void)
{
	if (__atomic_load_n(&g_wired_active, __ATOMIC_ACQUIRE)) return 1;
	return wired_ncm0_up();
}
static int wired_passthrough_now(void)
{
	return wired_active_now() && !__atomic_load_n(&g_session_wireless, __ATOMIC_ACQUIRE);
}
static int in_wired_info(void)
{
	uintptr_t tid = __atomic_load_n(&g_wired_info_tid, __ATOMIC_ACQUIRE);
	return tid != 0 && tid == (uintptr_t)pthread_self();
}

/* key=value lines in a run-dir config file (space/tab/CR trimmed); 1 and *out when found */
static int conf_get(const char *path, const char *key, long *out)
{
	FILE *f = fopen(path, "r");
	if (!f) return 0;
	char line[160];
	int found = 0;
	while (fgets(line, sizeof line, f)) {
		char *eq = strchr(line, '=');
		if (!eq) continue;
		*eq = 0;
		char *k = line, *e;
		while (*k == ' ' || *k == '\t') k++;
		e = k + strlen(k);
		while (e > k && (e[-1] == ' ' || e[-1] == '\t' || e[-1] == '\r' || e[-1] == '\n')) *--e = 0;
		if (strcmp(k, key)) continue;
		char *v = eq + 1;
		while (*v == ' ' || *v == '\t') v++;
		if (*v == '\0' || *v == '\r' || *v == '\n') continue;
		char *endp = NULL;
		errno = 0;
		long val = strtol(v, &endp, 0);
		if (endp == v || errno == ERANGE) continue;
		while (*endp == ' ' || *endp == '\t' || *endp == '\r' || *endp == '\n') endp++;
		if (*endp != '\0') continue;
		*out = val;
		found = 1;
		break;
	}
	fclose(f);
	return found;
}

/* Cached view of hot-path flags/configs, refreshed about once a second by cp_ctrl_thread. The audio
 * threads read it on every period, so the files are read outside the lock, and an audio thread reads
 * them itself only when cp_ctrl_thread is not running: its poll() alone takes the full second, so with
 * a 1 s limit here the audio threads found the cache stale, and did the file reads, every second. */
#define HOT_CFG_STALE_MS 3000.0
typedef struct {
	pthread_mutex_t mu;
	double last_ms;
	int init;
	int off;
	int diag;
	int noupmix;
	int siri_tel;
	long frames;
	long smooth_ms;
	long delay_ema_ms;
} HotCfg;

static HotCfg g_cfg = {PTHREAD_MUTEX_INITIALIZER, 0, 0, 0, 0, 0, 0, FRAMES_DEFAULT, 0, DELAY_DEFAULT_MS};

static void hot_cfg_refresh(void)
{
	int off = audio_disabled();
	int diag = (access(DIAG_FLAG, F_OK) == 0);
	int noupmix = (access(NOUPMIX_FLAG, F_OK) == 0);
#ifdef SIRI_TEL_FLAG
	int siri_tel = (access(SIRI_TEL_FLAG, F_OK) == 0);
#else
	int siri_tel = 0;
#endif
	long fm = FRAMES_DEFAULT;
	if (!conf_get(SMOOTH_CONF, "frames", &fm)) fm = FRAMES_DEFAULT;
	long sm = 0;
	if (conf_get(SMOOTH_CONF, "max_ms", &sm) && sm < 0) sm = 0;
	long ema = DELAY_DEFAULT_MS;
	if (conf_get(DELAY_CONF, "ema_ms", &ema) && ema < 0) ema = 0;
	double now = mono_ms();
	pthread_mutex_lock(&g_cfg.mu);
	g_cfg.off = off;
	g_cfg.diag = diag;
	g_cfg.noupmix = noupmix;
	g_cfg.siri_tel = siri_tel;
	g_cfg.frames = fm ? 1 : 0;
	g_cfg.smooth_ms = sm;
	g_cfg.delay_ema_ms = ema;
	g_cfg.last_ms = now;
	g_cfg.init = 1;
	pthread_mutex_unlock(&g_cfg.mu);
}

static void hot_cfg_get(int *off, int *diag, int *noupmix, long *frames, long *smooth_ms, long *delay_ema_ms)
{
	double now = mono_ms();
	pthread_mutex_lock(&g_cfg.mu);
	if (!g_cfg.init || (now - g_cfg.last_ms) >= HOT_CFG_STALE_MS) {
		g_cfg.last_ms = now;	/* one thread reads the files, the others go on with what is there */
		pthread_mutex_unlock(&g_cfg.mu);
		hot_cfg_refresh();
		pthread_mutex_lock(&g_cfg.mu);
	}
	if (off) *off = g_cfg.off;
	if (diag) *diag = g_cfg.diag;
	if (noupmix) *noupmix = g_cfg.noupmix;
	if (frames) *frames = g_cfg.frames;
	if (smooth_ms) *smooth_ms = g_cfg.smooth_ms;
	if (delay_ema_ms) *delay_ema_ms = g_cfg.delay_ema_ms;
	pthread_mutex_unlock(&g_cfg.mu);
}

/* ---- the originals ---- */
static void *next(const char *name)
{
	void *p = dlsym(RTLD_NEXT, name);
	if (!p) L("no original %s", name);
	return p;
}

/* glibc 2.25 do_sym(RTLD_NEXT, name) drops DL_LOOKUP_RETURN_NEWEST, resolving multi-versioned
 * ALSA *_near functions to their pre-0.9.0rc4 @ALSA_0.9 pass-by-value compat symbols
 * (unsigned int val in %edx) instead of @@ALSA_0.9.0rc4 pass-by-pointer (unsigned int *val in %rdx).
 * Resolve ALSA_0.9.0rc4 explicitly via dlvsym, falling back only to libasound's single-versioned
 * __snd_pcm_* internal alias (never unversioned dlsym). */
static void *next_alsa_rc4(const char *name, const char *internal_name)
{
	void *p = dlvsym(RTLD_NEXT, name, "ALSA_0.9.0rc4");
	if (!p && internal_name) p = dlsym(RTLD_NEXT, internal_name);
	if (!p) L("no original %s@ALSA_0.9.0rc4", name);
	return p;
}

/* ---- format advertisement ---- */
typedef int32_t (*AddFmtFn)(void **arr, uint32_t type, const void *audio_type, uint64_t in, uint64_t out);
typedef int32_t (*AddLatFn)(void **arr, uint32_t type, const void *audio_type, uint32_t rate, uint32_t size,
			    uint32_t channels, uint32_t in_us, uint32_t out_us);
typedef const char *(*CFCStrFn)(const void *s, uint32_t enc);

static int is_type(const void *cfstr, const char *want)
{
	static CFCStrFn cstr;
	if (!cstr) cstr = (CFCStrFn)dlsym(RTLD_DEFAULT, "CFStringGetCStringPtr");
	const char *s = (cfstr && cstr) ? cstr(cfstr, 0x08000100 /* kCFStringEncodingUTF8 */) : NULL;
	return s && strcmp(s, want) == 0;
}

EXPORT int32_t AirPlayInfoArrayAddAudioFormat(void **arr, uint32_t type, const void *audio_type, uint64_t in, uint64_t out)
{
	static AddFmtFn real;
	if (!real) real = (AddFmtFn)next("AirPlayInfoArrayAddAudioFormat");
	if (!real) return ERR_PARAM;
	if (in_wired_info()) return real(arr, type, audio_type, in, out);
	/* as LIVI's receiver: Opus (mono) next to the PCM of the default/alert/telephony/speechRecognition
	 * and 101/default entries, on BOTH sides of the in/out ones. Over Wi-Fi the phone fails the whole
	 * table without it - "Error in creating formats for type 100 / telephony", kParamErr, "Buffered
	 * audio is not supported", no audio SETUP - with Opus out only (run 27) and with stock PCM both
	 * ways (run 29) alike. Opus out is decoded here, Opus in encoded (libopus). The entries with a
	 * microphone get 16/24 kHz only: the car's echo canceller (TseECNR) has tuning files up to 24 kHz
	 * (/etc/ecnr/.../CarPlay_{8000,16000,24000}hz.tsf), and the phone picks the highest rate, so a
	 * 48 kHz call ran with "LGTSE_FilterInit Error", ECNR off: the far end heard itself (run 32).
	 * cpaac.opus48 (stick iap2_opus48) offers 48 kHz there too. Output-only entries keep all three. */
	int both = type == 100 && in && (is_type(audio_type, "default") || is_type(audio_type, "telephony") ||
					 is_type(audio_type, "speechRecognition"));
	int out_only = (type == 100 && is_type(audio_type, "alert")) || (type == 101 && is_type(audio_type, "default"));
	if (!disabled() && out_only && !both && access(ALERTPCM_FLAG, F_OK) == 0) {
		L("audioFormats: %u/%s out 0x%llx - PCM only, no Opus (cpaac.alertpcm)", type,
		  type == 101 ? "default" : "alert", (unsigned long long)out);
		out_only = 0;
	}
	if (!disabled() && (both || out_only)) {
		/* libCarPlayMediaFramework's GetAudioALSA pool only allocates mainAlert48k (100/alert) and
		 * alt48k (101/default) at 48 kHz (no 16/24 kHz devices exist for Alert/AltAudio), so default
		 * output-only Opus entries to 48 kHz unless cpaac.altopusall explicitly opts out. */
		uint64_t opus = both
			? (access(OPUS48_FLAG, F_OK) != 0 ? OPUS_MONO_16K_24K : OPUS_MONO_ALL)
			: (access(ALTOPUSALL_FLAG, F_OK) != 0 ? OPUS_MONO_48K : OPUS_MONO_ALL);
		L("audioFormats: %u/%s in 0x%llx -> 0x%llx, out 0x%llx -> 0x%llx (+Opus%s)", type,
		  is_type(audio_type, "default") ? "default" : is_type(audio_type, "alert") ? "alert" :
		  is_type(audio_type, "telephony") ? "telephony" : "speechRecognition",
		  (unsigned long long)in, (unsigned long long)(both ? in | opus : in),
		  (unsigned long long)out, (unsigned long long)(out | opus),
		  (!both && opus == OPUS_MONO_48K) ? " 48k-only" : "");
		if (both) in |= opus;
		out |= opus;
	}
	int32_t st = real(arr, type, audio_type, in, out);
	if (st == 0 && type == 100 && is_type(audio_type, "media") && !disabled()) {
		int32_t s2 = real(arr, 102, audio_type, 0, AAC_LC_48K_STEREO);
		L("audioFormats: added type 102 media AAC-LC 48k (status %d; 100/media out=0x%llx)", s2,
		  (unsigned long long)out);
	}
	return st;
}

EXPORT int32_t AirPlayInfoArrayAddAudioLatency(void **arr, uint32_t type, const void *audio_type, uint32_t rate,
					       uint32_t size, uint32_t channels, uint32_t in_us, uint32_t out_us)
{
	static AddLatFn real;
	if (!real) real = (AddLatFn)next("AirPlayInfoArrayAddAudioLatency");
	if (!real) return ERR_PARAM;
	if (in_wired_info()) return real(arr, type, audio_type, rate, size, channels, in_us, out_us);
	int32_t st = real(arr, type, audio_type, rate, size, channels, in_us, out_us);
	if (st == 0 && type == 100 && (is_type(audio_type, "media") || is_type(audio_type, "default")) && !disabled()) {
		int32_t s2 = real(arr, 102, audio_type, rate, size, channels, in_us, out_us);
		L("audioLatencies: mirrored 100/%s (out %u us) to 102 (status %d)",
		  is_type(audio_type, "media") ? "media" : "default", out_us, s2);
	}
	return st;
}

static int g_corners_backoff;
static int g_corners_rapid_fails;
static int g_vs_backoff;
static int g_vs_rapid_fails;

static int dock_edge(void)
{
	if (__atomic_load_n(&g_vs_backoff, __ATOMIC_ACQUIRE)) return -1;
	char b[8] = {0};
	int fd = open(DOCK_CONF, O_RDONLY | O_CLOEXEC);
	if (fd < 0) return -1;
	ssize_t n = read(fd, b, sizeof b - 1);
	close(fd);
	return n > 0 && b[0] >= '0' && b[0] <= '2' ? b[0] - '0' : -1;
}

/* ---- CarPlay's rounded display corners ----
 * iOS rounds the corners of the CarPlay picture and fills what is outside them with black; on a
 * rectangular panel that shows as four black triangles (plain to see with a light UI or bezel).
 * Apple's answer (WWDC23 session 10150, "corner clipping masks") is for the car to say it handles
 * the corners itself: the display entry in /info carries "cornerMasks" = true and the phone then
 * sends the picture unclipped, edge to edge. On a rectangular screen nothing is blended: the square
 * picture is the result wanted. The CarPlay plug-in in this unit (320.17.6) predates the key, so
 * AirPlayInfoArrayAddScreenDisplay never sets it; we add it to the entry the SDK has just appended.
 *
 * Opt-in, CORNERS_CONF (read at every /info and session SETUP, so a change applies at the next
 * CarPlay connection, without a reboot):
 *   masks=1     "cornerMasks" = true on the display entry
 *   viewarea=1  also describe the whole display as one view area with NO safeArea ("viewAreas",
 *               "initialViewArea") and accept the phone's "viewAreas" feature in the SETUP reply
 *               (matching DiPlay PR #596 legacy /info square-corner mode; when DOCK_CONF or Ultra is
 *               active, dock_info adds the dock-aware view area while omitting safeArea so it never
 *               conflicts with cornerMasks = true). Only with masks=1.
 *   feature=1   experimental only: also accept "cornerMasks" in SETUP enabledFeatures. Off by
 *               default because echoing "cornerMasks" in SETUP causes iOS to POST /corner-masks PNGs
 *               right after startSession, which stock libAirPlay.so 320.17.6 rejects with HTTP 404
 *               and triggers rapid session teardowns (#74). */
static void corners_cfg(long *masks, long *viewarea, long *feature)
{
	long m = 0, v = 0, f = 0;
	if (!disabled() && conf_get(CORNERS_CONF, "masks", &m) && m == 1) {
		if (__atomic_load_n(&g_corners_backoff, __ATOMIC_ACQUIRE)) {
			m = 0;
		} else {
			if (!conf_get(CORNERS_CONF, "viewarea", &v) || v != 1) v = 0;
			if (!conf_get(CORNERS_CONF, "feature", &f) || f != 1) f = 0;
		}
	} else {
		m = 0;
		if (__atomic_load_n(&g_corners_backoff, __ATOMIC_ACQUIRE)) {
			__atomic_store_n(&g_corners_backoff, 0, __ATOMIC_RELEASE);
			g_corners_rapid_fails = 0;
		}
	}
	if (masks) *masks = m;
	if (viewarea) *viewarea = v;
	if (feature) *feature = f;
}

/* [{widthPixels, heightPixels, originXPixels: 0, originYPixels: 0}]: the whole display, no safeArea */
static void *corners_view_areas(uint32_t w, uint32_t h)
{
	void *(*str)(void *, const char *, uint32_t) = (void *(*)(void *, const char *, uint32_t))dlsym(RTLD_DEFAULT, "CFStringCreateWithCString");
	void *(*mdict)(void *, long, const void *, const void *) = (void *(*)(void *, long, const void *, const void *))dlsym(RTLD_DEFAULT, "CFDictionaryCreateMutable");
	void *(*marr)(void *, long, const void *) = (void *(*)(void *, long, const void *))dlsym(RTLD_DEFAULT, "CFArrayCreateMutable");
	void (*add)(void *, const void *) = (void (*)(void *, const void *))dlsym(RTLD_DEFAULT, "CFArrayAppendValue");
	void *(*mnum)(void *, long, const void *) = (void *(*)(void *, long, const void *))dlsym(RTLD_DEFAULT, "CFNumberCreate");
	void (*set)(void *, const void *, const void *) = (void (*)(void *, const void *, const void *))dlsym(RTLD_DEFAULT, "CFDictionarySetValue");
	void (*rel)(const void *) = (void (*)(const void *))dlsym(RTLD_DEFAULT, "CFRelease");
	const void *kcb = dlsym(RTLD_DEFAULT, "kCFLDictionaryKeyCallBacksCFLTypes"),
		   *vcb = dlsym(RTLD_DEFAULT, "kCFLDictionaryValueCallBacksCFLTypes"),
		   *acb = dlsym(RTLD_DEFAULT, "kCFLArrayCallBacksCFLTypes");
	if (!str || !mdict || !marr || !add || !mnum || !set || !rel || !kcb || !vcb || !acb) return NULL;
	void *arr = marr(NULL, 0, acb), *area = mdict(NULL, 0, kcb, vcb);
	const char *keys[4] = {"widthPixels", "heightPixels", "originXPixels", "originYPixels"};
	int64_t vals[4] = {w, h, 0, 0};
	int ok = arr && area;
	for (int i = 0; ok && i < 4; i++) {
		void *k = str(NULL, keys[i], 0x08000100), *n = mnum(NULL, 4 /* kCFNumberSInt64Type */, &vals[i]);
		if (k && n) set(area, k, n);
		else ok = 0;
		if (k) rel(k);
		if (n) rel(n);
	}
	if (ok) add(arr, area);
	if (area) rel(area);
	if (!ok && arr) rel(arr), arr = NULL;
	return arr;
}

static int vs_effective(void);
static int ultra_effective(void);
static int apps_effective(void);
static uint32_t g_cp_cfg_width; /* CarPlayAppFrameworkConfig::inWidthPixels (1920 full-screen, 1280 split-screen) */
static uint32_t g_sess_display_width; /* Negotiated display width of active/starting AirPlay session (#78) */
static void *g_cp_priv;
static void *g_resize_sess;
static int g_resize_reconnect;
static int g_cp_started;
static int g_pcl_split_reconn_done;
static void sync_split_flag(uint32_t w);
static void maybe_schedule_resize_reconnect(void *priv, void *sess_hint, const char *where, int allow_pcl);

/* `displays` is the array AirPlayInfoArrayAddScreenDisplay has just appended a w x h entry to.
 * Note (#75): Square-corner `cornerMasks: true` + omitted `safeArea` applies strictly to single-display
 * non-Ultra CarPlay. Apple's `44C9FA31EC` CarPlay Ultra theme requires `cornerMasks: false` and a full
 * `safeArea` dictionary on both `Center_Display` and `Cluster_Display` (matching LIVI `livi-cp/src/info.rs`). */
static void corners_apply(const void *displays, uint32_t w, uint32_t h)
{
	long masks, viewarea;
	static int said = -1;
	corners_cfg(&masks, &viewarea, NULL);
	int ultra = ultra_effective();
	int themed = ultra || apps_effective();
	if (!masks || themed) {
		if (said > 0)
			L("corners: off%s - the display entry is the SDK's again",
			  ultra ? " (Ultra active)" : (themed ? " (Apps theme active)" : "")),
			said = 0;
		return;
	}
	void *(*str)(void *, const char *, uint32_t) = (void *(*)(void *, const char *, uint32_t))dlsym(RTLD_DEFAULT, "CFStringCreateWithCString");
	void (*set)(void *, const void *, const void *) = (void (*)(void *, const void *, const void *))dlsym(RTLD_DEFAULT, "CFDictionarySetValue");
	long (*count)(const void *) = (long (*)(const void *))dlsym(RTLD_DEFAULT, "CFArrayGetCount");
	const void *(*at)(const void *, long) = (const void *(*)(const void *, long))dlsym(RTLD_DEFAULT, "CFArrayGetValueAtIndex");
	unsigned long (*tid)(const void *) = (unsigned long (*)(const void *))dlsym(RTLD_DEFAULT, "CFGetTypeID");
	unsigned long (*atid)(void) = (unsigned long (*)(void))dlsym(RTLD_DEFAULT, "CFArrayGetTypeID");
	unsigned long (*dtid)(void) = (unsigned long (*)(void))dlsym(RTLD_DEFAULT, "CFDictionaryGetTypeID");
	unsigned long (*btid)(void) = (unsigned long (*)(void))dlsym(RTLD_DEFAULT, "CFBooleanGetTypeID");
	void *(*mnum)(void *, long, const void *) = (void *(*)(void *, long, const void *))dlsym(RTLD_DEFAULT, "CFNumberCreate");
	void (*rel)(const void *) = (void (*)(const void *))dlsym(RTLD_DEFAULT, "CFRelease");
	/* CF-lite's true: a global that HOLDS the object (CFLBooleanRef kCFLBooleanTrue), so one more
	 * dereference than the callback structs above */
	const void **ptrue = (const void **)dlsym(RTLD_DEFAULT, "kCFLBooleanTrue");
	if (!ptrue) ptrue = (const void **)dlsym(RTLD_DEFAULT, "kCFBooleanTrue");
	const void *yes = ptrue ? *ptrue : NULL;
	if (!str || !set || !count || !at || !tid || !atid || !dtid || !btid || !rel || !yes) {
		if (said != -2) L("corners: CoreUtils functions missing - the display entry is left as is"), said = -2;
		return;
	}
	/* nothing is written unless every object is what the SDK source says it is */
	long n = tid(displays) == atid() ? count(displays) : 0;
	const void *entry = n > 0 ? at(displays, n - 1) : NULL;
	if (!entry || tid(entry) != dtid() || tid(yes) != btid()) {
		if (said != -2) L("corners: unexpected display entry or boolean type - left as is"), said = -2;
		return;
	}
	void *k = str(NULL, "cornerMasks", 0x08000100);
	if (!k) return;
	set((void *)entry, k, yes);
	rel(k);
	int va = 0, has_dock = dock_edge() >= 0 || vs_effective() || ultra_effective() || apps_effective();
	if (viewarea && !has_dock && mnum) {
		int64_t zero = 0;
		void *areas = corners_view_areas(w, h), *ka = str(NULL, "viewAreas", 0x08000100),
		     *ki = str(NULL, "initialViewArea", 0x08000100), *first = mnum(NULL, 4, &zero);
		if (areas && ka && ki && first) set((void *)entry, ka, areas), set((void *)entry, ki, first), va = 1;
		if (areas) rel(areas);
		if (ka) rel(ka);
		if (ki) rel(ki);
		if (first) rel(first);
	}
	int state = 1 + va + (has_dock ? 2 : 0) + (int)(w & 0xfff) * 8;	/* log once per setting and per display width */
	if (said != state) {
		L("corners: cornerMasks=true on the %ux%u display entry%s%s", w, h,
		  va ? " + one full-display view area (no safe area)" :
		  (viewarea && has_dock) ? " (view area delegated to dock_info)" : "",
		  (viewarea && !has_dock && !va) ? " (view area could not be built)" : "");
		said = state;
	}
}

/* The size of CarPlay's text and buttons in percent, from SCALE_CONF: ultra=N for a full-screen Ultra session, classic=N
 * for all others (Split Screen steps Ultra down to one of those). The phone gets a panel that many times smaller, so it
 * draws bigger; pixels, view areas and touch stay as they are. No file, 100 or a value out of range: the real size.
 * ultra_info() and vs_panels() copy the size from this display entry. */
static void scale_panel(uint32_t *mm_w, uint32_t *mm_h)
{
	long pct;
	int ultra = ultra_effective();
	if (disabled() || !conf_get(SCALE_CONF, ultra ? "ultra" : "classic", &pct) || pct < 60 || pct > 200 || pct == 100) return;
	if (*mm_w == 0 || *mm_w > 5000 || *mm_h == 0 || *mm_h > 5000) return;
	uint32_t w = *mm_w, h = *mm_h, p = (uint32_t)pct;
	*mm_w = (w * 100 + p / 2) / p;
	*mm_h = (h * 100 + p / 2) / p;
	L("scale: %ld %% (%s) - panel %ux%u mm sent as %ux%u mm", pct, ultra ? "ultra" : "classic", w, h, *mm_w, *mm_h);
}

/* Diagnostics only: the framework's /info screen entry. The call site in
 * libCarPlayAppFramework (getScreenDisplays) fills 9 arguments: the info array, a display id
 * (CFString built from a UUID), a flags word assembled from CarPlayAppFrameworkPrivate fields
 * (0x2/0x4/0x8/0x10), and six numbers taken from the display struct (offsets 0x48, 0x44, 0x8,
 * 0x14, 0x10, 0xc). Logging them shows the resolution/DPI the phone is offered over AirPlay,
 * to compare with the iAP2 DisplayInfo the wired path gets. Behaviour is unchanged. */
typedef int32_t (*AddScreenFn)(void **, const void *, uint32_t, uint32_t, uint32_t, uint32_t,
                               uint32_t, uint32_t, uint32_t);
EXPORT int32_t AirPlayInfoArrayAddScreenDisplay(void **arr, const void *id, uint32_t a, uint32_t b,
                                                uint32_t c, uint32_t d, uint32_t e, uint32_t f, uint32_t g)
{
	static AddScreenFn real;
	if (!real) real = (AddScreenFn)next("AirPlayInfoArrayAddScreenDisplay");
	if (!real) return ERR_PARAM;
	if (in_wired_info()) return real(arr, id, a, b, c, d, e, f, g);
	CFCStrFn cstr = (CFCStrFn)dlsym(RTLD_DEFAULT, "CFStringGetCStringPtr");
	const char *s = (id && cstr) ? cstr(id, 0x08000100 /* kCFStringEncodingUTF8 */) : NULL;
	long v;
	int ov = 0, has_n3 = 0;
	if (!disabled()) {
		/* flags = the word built from CarPlayAppFrameworkPrivate (0x2/0x4/0x8/0x10). A wired iAP2
		 * session seeds the display struct with the real panel values and it persists in the process,
		 * which is why the scale comes out right after plugging the cable once; with the wired
		 * reference captured we can seed the same word here and have it right from boot. */
		if (conf_get(DISPLAY_CONF, "flags", &v)) { a = (uint32_t)v; ov = 1; }
		/* n1..n6 are the six numbers AS LOGGED: the flags word is `a`, so n1 -> b ... n6 -> g. The
		 * old build wrote n1 into `a` (the flags) and shifted the rest, so n5=292 n6=110 landed on
		 * the height and the physical width (720 -> 292, 243 -> 110) and mangled the geometry
		 * instead of setting the panel: that is the "smaller screen" the override was blamed for. */
		if (conf_get(DISPLAY_CONF, "n1", &v)) { b = (uint32_t)v; ov = 1; }
		if (conf_get(DISPLAY_CONF, "n2", &v)) { c = (uint32_t)v; ov = 1; }
		if (conf_get(DISPLAY_CONF, "n3", &v)) { d = (uint32_t)v; has_n3 = 1; ov = 1; }
		if (conf_get(DISPLAY_CONF, "n4", &v)) { e = (uint32_t)v; ov = 1; }
		if (conf_get(DISPLAY_CONF, "n5", &v)) {
			uint32_t pw = (uint32_t)v;
			/* In Hyundai split-screen mode AppProjection shrinks width from 1920 to 1280 while
			 * keeping height 720 and scales 12.3" physW 292 -> 195 mm so pixels stay 1:1 square. */
			if (!has_n3 && d > 0 && d < 1920 && e == 720)
				pw = (uint32_t)(((uint64_t)pw * d + 960) / 1920);
			f = pw;
			ov = 1;
		}
		if (conf_get(DISPLAY_CONF, "n6", &v)) { g = (uint32_t)v; ov = 1; }
	}
	L("screenDisplay: id='%s' flags=0x%x n1=%u n2=%u n3=%u n4=%u n5=%u n6=%u%s",
	  s ? s : "?", a, b, c, d, e, f, g, ov ? " (cpaac.display)" : "");
	if (!disabled() && d >= 320 && d <= 7680) {
		__atomic_store_n(&g_cp_cfg_width, d, __ATOMIC_RELEASE);
		__atomic_store_n(&g_sess_display_width, d, __ATOMIC_RELEASE);
		sync_split_flag(d);
	}
	scale_panel(&f, &g);
	int32_t st = real(arr, id, a, b, c, d, e, f, g);
	if (st == 0 && arr && *arr) corners_apply(*arr, d, e);
	return st;
}

/* Stock AppProjection Consumer Button HID descriptor (0x436080, 33 bytes):
 * Usage Page (Consumer 0x0C), Usage (Consumer Control 0x01):
 *   bit 0 (0x01) = Play (0xB0), bit 1 (0x02) = Scan Next (0xB5),
 *   bit 2 (0x04) = Scan Prev (0xB6), bit 3 (0x08) = Play/Pause (0xCD),
 *   bits 4..7 = 4 padding bits (1-byte report).
 * Appending Usage (AC Home = 0x0223) as bit 4 (0x10) with 3 padding bits keeps the exact
 * 1-byte report format so stock CarPlayAppFrameworkPostButton(0x01..0x08) calls work unchanged
 * while enabling real CarPlay Dashboard <-> App Grid toggling via HID AC Home (ioniqApp#81). */
static const uint8_t k_hid_btn_stock[33] = {
	0x05, 0x0c, 0x09, 0x01, 0xa1, 0x01, 0x05, 0x0c,
	0x09, 0xb0, 0x09, 0xb5, 0x09, 0xb6, 0x09, 0xcd,
	0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x04,
	0x81, 0x02, 0x75, 0x04, 0x95, 0x01, 0x81, 0x01,
	0xc0
};
static const uint8_t k_hid_btn_with_home[36] = {
	0x05, 0x0c, 0x09, 0x01, 0xa1, 0x01, 0x05, 0x0c,
	0x09, 0xb0, 0x09, 0xb5, 0x09, 0xb6, 0x09, 0xcd,
	0x0a, 0x23, 0x02,
	0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x05,
	0x81, 0x02, 0x75, 0x03, 0x95, 0x01, 0x81, 0x01,
	0xc0
};
/* With "pause on mute" switched on also Pause (0xB1), bit 5: the stock keys only have Play and the toggle, and a
 * toggle could start the music (ioniqApp#58). Only when it is on, so nobody else gets another descriptor. */
#define MUTE_PAUSE_FLAG "/rw_data/om/iap2/mute_pause"
static const uint8_t k_hid_btn_with_pause[38] = {
	0x05, 0x0c, 0x09, 0x01, 0xa1, 0x01, 0x05, 0x0c,
	0x09, 0xb0, 0x09, 0xb5, 0x09, 0xb6, 0x09, 0xcd,
	0x0a, 0x23, 0x02, 0x09, 0xb1,
	0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x06,
	0x81, 0x02, 0x75, 0x02, 0x95, 0x01, 0x81, 0x01,
	0xc0
};
static uint32_t g_hid_btn_id;
static int g_hid_btn_ready;
static int g_hid_has_pause;
static int64_t g_mic_ms;	/* when the phone last got sound from the microphone, 0 = never */

static size_t mt_offer(uint32_t dev, const uint8_t *desc, size_t len, int wireless, const void *caller, uint8_t *out);
typedef int32_t (*AddHidFn)(void **, uint32_t, const char *, uint16_t, uint32_t, uint16_t,
                            const void *, size_t, void *);
EXPORT int32_t AirPlayInfoArrayAddHIDDevice(void **arr, uint32_t in_id, const char *name,
                                            uint16_t vid, uint32_t cc, uint16_t pid,
                                            const void *desc, size_t desc_len, void *disp_uuid)
{
	static AddHidFn real;
	if (!real) real = (AddHidFn)next("AirPlayInfoArrayAddHIDDevice");
	if (!real) return ERR_PARAM;
	if (!disabled() && !in_wired_info() && desc && desc_len == sizeof k_hid_btn_stock &&
	    memcmp(desc, k_hid_btn_stock, sizeof k_hid_btn_stock) == 0) {
		static int logged;
		int pause = access(MUTE_PAUSE_FLAG, F_OK) == 0;
		__atomic_store_n(&g_hid_has_pause, pause, __ATOMIC_RELEASE);
		__atomic_store_n(&g_hid_btn_id, in_id, __ATOMIC_RELEASE);
		__atomic_store_n(&g_hid_btn_ready, 1, __ATOMIC_RELEASE);
		if (!logged) {
			L("hid: added AC Home (0x0223, bit 4) to Consumer HID device id=%u (%s)",
			  (unsigned)in_id, name ? name : "");
			logged = 1;
		}
		return real(arr, in_id, name, vid, cc, pid,
		            pause ? k_hid_btn_with_pause : k_hid_btn_with_home,
		            pause ? sizeof k_hid_btn_with_pause : sizeof k_hid_btn_with_home, disp_uuid);
	}
	uint8_t two[128];
	size_t n = mt_offer(in_id, desc, desc_len, !disabled() && !in_wired_info(), __builtin_return_address(0), two);
	return real(arr, in_id, name, vid, cc, pid, n ? two : desc, n ? n : desc_len, disp_uuid);
}

/* ---- diagnostics: what the phone is actually told ----
 * libAirPlay calls both through its PLT, so we see every /info reply (the audioFormats and
 * audioLatencies as finally serialised, the features word, ...). The first few replies go to the
 * log as a hex binary plist (the unit's CoreUtils CF-lite cannot write XML); the result is passed
 * back untouched. */
typedef void *(*CopyInfoFn)(void *, void *, void *, void *, void *, void *);
typedef uint64_t (*GetFeaturesFn)(void *, void *, void *, void *, void *, void *);
typedef void *(*PlistDataFn)(void *alloc, const void *plist, long format, unsigned long opts, void **err);
#define INFO_DUMPS 10
/* AirPlay feature bits this libAirPlay (built without AAC) leaves out but LIVI's working wireless
 * receiver sets: 8 = screen rotate, 20 = audio format 3 (AAC-LC), 22 = unencrypted audio, 30 = RAOP.
 * Without bit 20 the phone may well ignore our 102/AAC-LC audioFormats entry. */
#define FEATURES_ADD ((1ULL << 8) | (1ULL << 20) | (1ULL << 22) | (1ULL << 30))

static void log_raw(const char *p, long n)
{
	pthread_mutex_lock(&g_log_mu);
	int fd = open_log_locked();
	if (fd >= 0) {
		while (n > 0) {
			ssize_t w = write(fd, p, (size_t)n);
			if (w <= 0) break;
			p += w, n -= w;
		}
		(void)!write(fd, "\n", 1);
		close(fd);
	}
	pthread_mutex_unlock(&g_log_mu);
}

/* one plist into the log as a "bplist-hex:" line (decode with plistlib) */
static void dump_plist(const char *what, int n_, const void *plist)
{
	PlistDataFn mk = (PlistDataFn)dlsym(RTLD_DEFAULT, "CFPropertyListCreateData");
	long (*len)(const void *) = (long (*)(const void *))dlsym(RTLD_DEFAULT, "CFDataGetLength");
	const char *(*ptr)(const void *) = (const char *(*)(const void *))dlsym(RTLD_DEFAULT, "CFDataGetBytePtr");
	void (*rel)(const void *) = (void (*)(const void *))dlsym(RTLD_DEFAULT, "CFRelease");
	void *bp = (plist && mk && len && ptr && rel) ? mk(NULL, plist, 200 /* kCFPropertyListBinaryFormat_v1_0 */, 0, NULL) : NULL;
	if (!bp) {
		L("%s #%d: %s", what, n_, plist ? "could not serialise" : "(none)");
		return;
	}
	long n = len(bp);
	const unsigned char *p = (const unsigned char *)ptr(bp);
	char *hex = malloc(2 * n + 16);
	if (hex) {
		static const char dig[] = "0123456789abcdef";
		long k = 0;
		memcpy(hex, "bplist-hex: ", 12), k = 12;
		for (long i = 0; i < n; i++) hex[k++] = dig[p[i] >> 4], hex[k++] = dig[p[i] & 15];
		L("%s #%d (%ld bytes binary plist):", what, n_, n);
		log_raw(hex, k);
		free(hex);
	}
	rel(bp);
}

/* ---- receiver identity in /info ----
 * AppProjection hands the framework no HU Bluetooth address and an all-zero device ID, so /info says
 * deviceID "00:00:00:00:00:00" and has no bluetoothIDs, while the bridge's iAP2 CarPlayStartSession
 * names the receiver by its wlan0 MAC (as LIVI does, whose /info carries the same deviceID plus the
 * accessory's Bluetooth MAC). The bridge script writes both into IDS_FILE; we fill them in (only a
 * zero/missing deviceID and a missing bluetoothIDs are touched). */
#define IDS_FILE CPAAC_RUNDIR "/cpaac.ids"

static int mac_ok(const char *m)
{
	for (int i = 0; i < 17; i++)
		if (i % 3 == 2 ? m[i] != ':' : !((m[i] >= '0' && m[i] <= '9') || (m[i] >= 'A' && m[i] <= 'F') || (m[i] >= 'a' && m[i] <= 'f')))
			return 0;
	return m[17] == 0 && strcmp(m, "00:00:00:00:00:00") != 0;
}

static void ids_value(const char *buf, const char *key, char out[18])
{
	out[0] = 0;
	const char *p = strstr(buf, key);
	if (!p) return;
	p += strlen(key);
	size_t n = strcspn(p, "\r\n \t");
	if (n != 17) return;
	memcpy(out, p, 17), out[17] = 0;
	if (!mac_ok(out)) out[0] = 0;
}

/* "sourceVersion=950.7.1" from IDS_FILE: digits and dots only, empty = keep the car's */
static char g_srcvers[16];
static void load_srcvers(void)
{
	char buf[256] = {0};
	int fd = open(IDS_FILE, O_RDONLY | O_CLOEXEC);
	if (fd < 0) return;
	(void)!read(fd, buf, sizeof buf - 1);
	close(fd);
	const char *p = strstr(buf, "sourceVersion=");
	if (!p) return;
	p += 14;
	size_t n = strspn(p, "0123456789.");
	if (n == 0 || n >= sizeof g_srcvers || (p[n] && p[n] != '\n' && p[n] != '\r')) return;
	memcpy(g_srcvers, p, n), g_srcvers[n] = 0;
}

static void fix_ids(void *info)
{
	char buf[384] = {0}, dev[18], bt[18];
	int fd = open(IDS_FILE, O_RDONLY | O_CLOEXEC);
	if (fd < 0) return;
	(void)!read(fd, buf, sizeof buf - 1);
	close(fd);
	ids_value(buf, "deviceID=", dev);
	ids_value(buf, "bluetoothID=", bt);
	void *(*str)(void *, const char *, uint32_t) = (void *(*)(void *, const char *, uint32_t))dlsym(RTLD_DEFAULT, "CFStringCreateWithCString");
	const void *(*get)(const void *, const void *) = (const void *(*)(const void *, const void *))dlsym(RTLD_DEFAULT, "CFDictionaryGetValue");
	void (*set)(void *, const void *, const void *) = (void (*)(void *, const void *, const void *))dlsym(RTLD_DEFAULT, "CFDictionarySetValue");
	int32_t (*append)(void **, const char *, size_t) = (int32_t (*)(void **, const char *, size_t))dlsym(RTLD_DEFAULT, "CFArrayEnsureCreatedAndAppendCString");
	void (*rel)(const void *) = (void (*)(const void *))dlsym(RTLD_DEFAULT, "CFRelease");
	if (!str || !get || !set || !append || !rel) {
		L("ids: CoreUtils functions missing - /info left as is");
		return;
	}
	if (dev[0]) {
		void *k = str(NULL, "deviceID", 0x08000100), *v = str(NULL, dev, 0x08000100);
		const void *cur = k ? get(info, k) : NULL;
		if (k && v && (!cur || is_type(cur, "00:00:00:00:00:00"))) {
			set(info, k, v);
			L("ids: deviceID %s -> %s", cur ? "00:00:00:00:00:00" : "(none)", dev);
		}
		if (k) rel(k);
		if (v) rel(v);
	}
	if (g_srcvers[0]) {
		void *k = str(NULL, "sourceVersion", 0x08000100), *v = str(NULL, g_srcvers, 0x08000100);
		if (k && v) {
			set(info, k, v);
			static int said;
			if (!said++) L("ids: sourceVersion -> %s", g_srcvers);
		}
		if (k) rel(k);
		if (v) rel(v);
	}
	if (bt[0]) {
		void *k = str(NULL, "bluetoothIDs", 0x08000100), *arr = NULL;
		if (k && !get(info, k) && append(&arr, bt, (size_t)-1) == 0 && arr) {
			set(info, k, arr);
			L("ids: bluetoothIDs (none) -> [%s]", bt);
		}
		if (arr) rel(arr);
		if (k) rel(k);
	}
	const char *nm = strstr(buf, "\nname=");
	if (nm) nm += 6;
	else if (strncmp(buf, "name=", 5) == 0) nm = buf + 5;
	size_t nmn = nm ? strcspn(nm, "\r\n") : 0;
	if (nmn > 0 && nmn < 64) {
		char vname[64];
		memcpy(vname, nm, nmn), vname[nmn] = 0;
		void *k = str(NULL, "name", 0x08000100), *v = str(NULL, vname, 0x08000100);
		if (k && v) {
			set(info, k, v);
			static char said_name[64];
			if (strcmp(said_name, vname) != 0) {
				snprintf(said_name, sizeof said_name, "%s", vname);
				L("ids: name -> %s", vname);
			}
		}
		if (k) rel(k);
		if (v) rel(v);
	}
	/* extendedFeatures: LIVI's /info always has [vocoderInfo, enhancedRequestCarUI], this SDK none;
	 * "extendedFeatures=a,b" in IDS_FILE (the script's default; stick iap2_noextfeat = empty) */
	const char *x = strstr(buf, "extendedFeatures=");
	char want[96];
	size_t xn = x ? strcspn(x + 17, "\r\n") : 0;
	if (xn > 0 && xn < sizeof want) {
		memcpy(want, x + 17, xn), want[xn] = 0;
		void *k = str(NULL, "extendedFeatures", 0x08000100), *arr = NULL;
		int ok = k && !get(info, k);
		char *saveptr = NULL;
		for (char *tok = strtok_r(want, ",", &saveptr); ok && tok; tok = strtok_r(NULL, ",", &saveptr))
			ok = append(&arr, tok, (size_t)-1) == 0;
		if (ok && arr) {
			set(info, k, arr);
			static int said;
			if (!said++) L("ids: extendedFeatures (none) -> [%.*s]", (int)xn, x + 17);
		}
		if (arr) rel(arr);
		if (k) rel(k);
	}
}

/* ---- the receiver's identity: public key for the bridge, Bonjour TXT in line with /info ----
 * LIVI hands the phone its receiver's Ed25519 public key twice: in iAP2 CarPlayStartSession
 * (publicKey) and in the _airplay._tcp TXT record (pk). This SDK advertises no pk (TXT keys
 * deviceid, features, fv, flags, model, pi, srcvers) and its deviceid there is 00:00:00:00:00:00
 * while the shim's /info says the wlan0 MAC; the bridge could not learn the key (run 26:
 * CarPlayStartSession pk_len=0). libAirPlay gets "pi" through AirPlayCopyHomeKitPairingIdentity
 * (outIdentifier, outPK[32]) via the PLT; the shim asks the same function for the key and writes
 * "pk=<hex>\npi=<id>" to PK_FILE for the bridge, then fixes the TXT values as they are set. */
#define PK_FILE CPAAC_RUNDIR "/cpaac.pk"
typedef int32_t (*CopyIdentFn)(char **out_id, uint8_t *out_pk);
static pthread_mutex_t g_pk_mu = PTHREAD_MUTEX_INITIALIZER;
static char g_pk_hex[65];
static int g_pk_ready;

EXPORT int32_t AirPlayCopyHomeKitPairingIdentity(char **out_id, uint8_t *out_pk)
{
	static CopyIdentFn real;
	if (!real) real = (CopyIdentFn)next("AirPlayCopyHomeKitPairingIdentity");
	if (!real) return ERR_PARAM;
	int32_t st = real(out_id, out_pk);
	if (st == 0 && !__atomic_load_n(&g_pk_ready, __ATOMIC_ACQUIRE)) {
		uint8_t pk_local[32];
		uint8_t *pk_src = out_pk;
		char *id_local = NULL;
		const char *id_src = (out_id && *out_id) ? *out_id : NULL;
		int ok = (pk_src != NULL);
		if (!ok) {
			if (real(&id_local, pk_local) == 0) {
				pk_src = pk_local;
				if (!id_src) id_src = id_local;
				ok = 1;
			}
		}
		if (ok) {
			char pk_tmp[65];
			for (int i = 0; i < 32; i++) snprintf(pk_tmp + 2 * i, 3, "%02x", pk_src[i]);
			pk_tmp[64] = '\0';
			int published = 0;
			pthread_mutex_lock(&g_pk_mu);
			if (!__atomic_load_n(&g_pk_ready, __ATOMIC_RELAXED)) {
				memcpy(g_pk_hex, pk_tmp, sizeof g_pk_hex);
				__atomic_store_n(&g_pk_ready, 1, __ATOMIC_RELEASE);
				published = 1;
			}
			pthread_mutex_unlock(&g_pk_mu);
			if (published) {
				char buf[256];
				int n = snprintf(buf, sizeof buf, "pk=%s\npi=%s\n", pk_tmp, id_src ? id_src : "");
				int fd = open(PK_FILE ".tmp", O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC | O_NOFOLLOW, 0644);
				if (fd >= 0) {
					(void)!write(fd, buf, (size_t)n);
					close(fd);
					rename(PK_FILE ".tmp", PK_FILE);
				}
				L("identity: receiver pi %s, public key %.16s... -> %s", id_src ? id_src : "?", pk_tmp, fd >= 0 ? PK_FILE : "(not written)");
			}
		}
		free(id_local);
	}
	return st;
}

typedef int32_t (*TxtSetFn)(void *txt, const char *key, uint8_t len, const void *value);
EXPORT int32_t TXTRecordSetValue(void *txt, const char *key, uint8_t len, const void *value)
{
	static TxtSetFn real;
	if (!real) real = (TxtSetFn)next("TXTRecordSetValue");
	if (!real) return -65540;	/* kDNSServiceErr_BadParam */
	if (!key || disabled() || wired_passthrough_now()) return real(txt, key, len, value);
	if (strcmp(key, "deviceid") == 0 && len == 17 && value && memcmp(value, "00:00:00:00:00:00", 17) == 0) {
		char buf[256] = {0}, dev[18];
		int fd = open(IDS_FILE, O_RDONLY | O_CLOEXEC);
		if (fd >= 0) (void)!read(fd, buf, sizeof buf - 1), close(fd);
		ids_value(buf, "deviceID=", dev);
		if (dev[0]) {
			L("Bonjour TXT: deviceid 00:00:00:00:00:00 -> %s (as in /info)", dev);
			return real(txt, key, 17, dev);
		}
	}
	if (strcmp(key, "srcvers") == 0 && g_srcvers[0]) {
		L("Bonjour TXT: srcvers %.*s -> %s", (int)len, value ? (const char *)value : "", g_srcvers);
		return real(txt, key, (uint8_t)strlen(g_srcvers), g_srcvers);
	}
	int32_t st = real(txt, key, len, value);
	if (st == 0 && strcmp(key, "pi") == 0 && __atomic_load_n(&g_pk_ready, __ATOMIC_ACQUIRE)) {
		int32_t s2 = real(txt, "pk", 64, g_pk_hex);
		L("Bonjour TXT: pk %.16s... added (%d)", g_pk_hex, s2);
	}
	return st;
}

/* ---- vehicle state (climate in CarPlay, experimental) ----
 * iOS 26+ offers "vehicleStateProtocol" in the session SETUP (seen on this car: iOS 27.3). A receiver
 * that describes the car in /info (vehicleStateProtocolInfo: climate, seats, ...; LIVI's description,
 * build/iap2-bridge/gen_vspi.sh) and accepts the feature gets the phone's vehicle-state data streams
 * (type 130, the two clientTypeUUIDs below), where it reads and writes the car's values. The shim logs
 * what the phone sends and passes it to iap2vs (build/iap2-bridge/iap2vs.rs), which answers with fixed
 * values; without its FIFOs the shim only listens. Nothing goes to the car either way. On while the
 * bridge script has put VS_INFO in place (stick marker vs-on, docs); the bridge also adds
 * vehicleStateProtocol to enabledFeatures then. Removing VS_INFO turns it off live. */
#define VS_INFO CPAAC_RUNDIR "/cpaac.vspi"
#define ULTRA_FLAG CPAAC_RUNDIR "/cpaac.ultra"
#define APPS_FLAG CPAAC_RUNDIR "/cpaac.apps"
#define ULTRA_BACKOFF_FLAG CPAAC_RUNDIR "/cpaac.ultra.backoff"
#define ULTRA_REPAIR_FLAG CPAAC_RUNDIR "/cpaac.ultra.repair"
#define ULTRA_SPLIT_FORCE_FLAG CPAAC_RUNDIR "/cpaac.ultra.split_force"
#define RHD_FLAG CPAAC_RUNDIR "/cpaac.rhd"
#ifndef RHD_PERSIST_CACHE
#define RHD_PERSIST_CACHE "/rw_data/om/iap2/rhd.cache"
#endif
#ifndef RHD_CONF_FILE
#define RHD_CONF_FILE "/rw_data/om/iap2/rhd.conf"
#endif
#define SPLIT_FLAG CPAAC_RUNDIR "/cpaac.split"
#define VS_DUMP CPAAC_RUNDIR "/vs-%d.bin"
#define VS_DUMP_MAX (1u << 20)
#define VS_LOG_PKGS 80
#define VS_UUID_NORMAL "3E2F3C61-AAD0-42CB-A8AA-BF22186DA62E"
#define VS_UUID_HIGH "FF4A6720-F2BE-4F56-A3E1-DB3B4E37D634"
#define UISYNC_UUID "07D9F906-8D64-4B54-A808-A20BCA2C51C2"
#define LIVI_ALL_FEATURES 0x2052510e22ULL
#define STREAM_TYPE_ALT_SCREEN 111
#define VS_INFO_MAX (512 * 1024)
static int g_phone_uisync = -1; /* -1 unknown, 0 phone SETUP lacked uiSync, 1 phone SETUP offered uiSync */
static int g_ultra_backoff;     /* 1 after >=2 rapid (<8 s) Ultra teardowns -> auto-fallback to Classic */
static int g_ultra_backoff_file_written;
static int g_ultra_rapid_fails;
static void *g_setup_session;
static void *g_setup_pairing;	/* the pair-verify session it was set up with, only to compare; under g_sess_mu */
static double g_setup_start_ms;
static int g_setup_was_ultra;
static int g_setup_was_corners;
static int g_setup_was_vs_dock;

static int vs_on(void)
{
	if (access(VS_INFO, R_OK) != 0) {
		if (__atomic_load_n(&g_vs_backoff, __ATOMIC_ACQUIRE) ||
		    __atomic_load_n(&g_ultra_backoff, __ATOMIC_ACQUIRE)) {
			__atomic_store_n(&g_vs_backoff, 0, __ATOMIC_RELEASE);
			__atomic_store_n(&g_ultra_backoff, 0, __ATOMIC_RELEASE);
			__atomic_store_n(&g_ultra_backoff_file_written, 0, __ATOMIC_RELEASE);
			g_vs_rapid_fails = 0;
			g_ultra_rapid_fails = 0;
			(void)unlink(ULTRA_BACKOFF_FLAG);
		}
		return 0;
	}
	return 1;
}
static int vs_effective(void)
{
	return !disabled() && vs_on() && !__atomic_load_n(&g_vs_backoff, __ATOMIC_ACQUIRE);
}
static int ultra_on(void)
{
	if (!vs_effective() || access(ULTRA_FLAG, R_OK) != 0) {
		if ((!vs_effective() || access(APPS_FLAG, R_OK) != 0) &&
		    __atomic_load_n(&g_ultra_backoff, __ATOMIC_ACQUIRE)) {
			__atomic_store_n(&g_ultra_backoff, 0, __ATOMIC_RELEASE);
			__atomic_store_n(&g_ultra_backoff_file_written, 0, __ATOMIC_RELEASE);
			g_ultra_rapid_fails = 0;
			(void)unlink(ULTRA_BACKOFF_FLAG);
		}
		return 0;
	}
	return 1;
}
/* Keep AppProjection's in-memory g_ultra_backoff synchronized with ULTRA_BACKOFF_FLAG (#75):
 * when iap2_bridge.sh or IONIQ Control removes /run/iap2bt/cpaac.ultra.backoff on a live restart
 * or mode switch, clear g_ultra_backoff so libcpaac.so, iap2bt, and iap2vs never split-brain. */
static int ultra_backoff_active(void)
{
	if (access(ULTRA_BACKOFF_FLAG, F_OK) == 0) return 1;
	if (__atomic_load_n(&g_ultra_backoff, __ATOMIC_ACQUIRE)) {
		if (__atomic_load_n(&g_ultra_backoff_file_written, __ATOMIC_ACQUIRE)) {
			__atomic_store_n(&g_ultra_backoff, 0, __ATOMIC_RELEASE);
			__atomic_store_n(&g_ultra_backoff_file_written, 0, __ATOMIC_RELEASE);
			g_ultra_rapid_fails = 0;
			L("ultra: %s cleared externally - re-enabling CarPlay Ultra", ULTRA_BACKOFF_FLAG);
			return 0;
		}
		return 1;
	}
	return 0;
}
static uint32_t effective_display_width(void)
{
	long v = 0;
	if (!disabled() && conf_get(DISPLAY_CONF, "n3", &v) && v >= 320 && v <= 7680)
		return (uint32_t)v;
	return __atomic_load_n(&g_cp_cfg_width, __ATOMIC_ACQUIRE);
}
/* Apple's 44C9FA31EC CarPlay Ultra theme asset hardcodes Center_Display as size [1920, 720] with
 * primaryContentArea [[0, 0], [1920, 720]] and hasDualStatusBar = true, so iOS does not adapt
 * Center_Display chrome to Hyundai's 1280x720 Split-Screen viewport (#74). Whenever Split-Screen
 * (w <= 1360) is active (unless cpaac.ultra.split_force is explicitly set), step down from
 * dual-display Center_Display/uiSync Ultra chrome to single-display Apps mode (1280x720 + Side dock)
 * while iap2bt keeps the 44C9FA31EC pairing active so Climate & Vehicle apps stay unlocked with zero
 * Bluetooth re-pairing across Split-Screen toggles. */
static int ultra_split_stepdown(void)
{
	uint32_t w = effective_display_width();
	return w > 0 && w <= 1360 && access(ULTRA_SPLIT_FORCE_FLAG, F_OK) != 0;
}
static int ultra_effective(void)
{
	return ultra_on() &&
	       !ultra_split_stepdown() &&
	       !ultra_backoff_active() &&
	       __atomic_load_n(&g_phone_uisync, __ATOMIC_ACQUIRE) != 0;
}
static const char *ultra_off_reason(void)
{
	if (disabled()) return "the shim is disabled";
	if (!vs_effective()) return "the vehicle state is off";
	if (access(ULTRA_FLAG, R_OK) != 0) return "another style is chosen";
	if (ultra_backoff_active()) return "it fell back after rapid teardowns";
	if (ultra_split_stepdown()) return "Split Screen is on";
	if (__atomic_load_n(&g_phone_uisync, __ATOMIC_ACQUIRE) == 0) return "the phone did not offer uiSync";
	return "it was not accepted for this session";
}
/* iap2_bridge.sh tells the driver to pair the iPhone again while this file exists */
static void ultra_repair_flag(int on)
{
	if (!on) {
		(void)unlink(ULTRA_REPAIR_FLAG);
		return;
	}
	int fd = open(ULTRA_REPAIR_FLAG, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0644);
	if (fd < 0) return;
	(void)fchmod(fd, 0644);
	(void)fsetxattr(fd, "security.SMACK64", "*", 1, 0);
	close(fd);
}

/* True whenever the session runs under Apple's 44C9FA31EC Automaker theme in single-display
 * "Apps" ("Ultra Light") mode — either explicitly via /run/iap2bt/cpaac.apps or via Split-Screen
 * step-down from Ultra (#90). Like full dual-display Ultra (#75), 44C9FA31EC requires
 * cornerMasks = false and a full safeArea dictionary on the primary display. */
static int apps_effective(void)
{
	return vs_effective() &&
	       !ultra_backoff_active() &&
	       (access(APPS_FLAG, R_OK) == 0 || (ultra_on() && ultra_split_stepdown()));
}

/* Vehicle GUI Light/Dark theme resolver (#27, #166):
 * Gen5W_L HMI tracks the car's actual Day/Night UI theme via /tmp/GUI_THEME_DAY and /tmp/GUI_THEME_NIGHT,
 * whereas AppProjection's stock Auto mode follows the raw LCD ambient sensor (flipping to dark mode early
 * at dusk while the car UI is still light). THEME_CONF (/run/iap2bt/cpaac.theme):
 *   "vehicle" (default) -> follow /tmp/GUI_THEME_NIGHT (1) / /tmp/GUI_THEME_DAY (0), else sensor_night
 *   "sensor"            -> LIGHT_FILE from iap2bt (two brightness limits against flips at dusk), else sensor_night
 *   "stock"             -> stock AppProjection ambient sensor value (sensor_night)
 *   "either"            -> dark (1) when EITHER /tmp/GUI_THEME_NIGHT or sensor_night==1, else light (0)
 *   "dark" / "night"    -> always dark (1)
 *   "light" / "day"     -> always light (0) */
#ifndef GUI_THEME_NIGHT_PATH
#define GUI_THEME_NIGHT_PATH "/tmp/GUI_THEME_NIGHT"
#endif
#ifndef GUI_THEME_DAY_PATH
#define GUI_THEME_DAY_PATH "/tmp/GUI_THEME_DAY"
#endif

static int g_cp_raw_night;
static int g_cp_raw_night_seen;
static int g_cp_applied_night = -1;

#define LIGHT_FILE CPAAC_RUNDIR "/light-night"
static int light_level_night(int sensor_night)
{
	char c = 0;
	int fd = open(LIGHT_FILE, O_RDONLY | O_CLOEXEC);
	if (fd >= 0) {
		if (read(fd, &c, 1) != 1) c = 0;
		close(fd);
	}
	return c == '1' ? 1 : c == '0' ? 0 : sensor_night;
}

int cpaac_resolve_night_mode(int sensor_night)
{
	char b[32] = {0};
	int fd = open(THEME_CONF, O_RDONLY | O_CLOEXEC);
	if (fd >= 0) {
		ssize_t n = read(fd, b, sizeof b - 1);
		close(fd);
		if (n > 0) {
			b[n] = '\0';
			for (ssize_t i = 0; i < n; i++) {
				if (b[i] == '\r' || b[i] == '\n' || b[i] == ' ' || b[i] == '\t') { b[i] = '\0'; break; }
				if (b[i] >= 'A' && b[i] <= 'Z') b[i] = (char)(b[i] - 'A' + 'a');
			}
		}
	}
	const char *m = b;
	if (strncmp(m, "theme=", 6) == 0) m += 6;
	if (strcmp(m, "sensor") == 0) return light_level_night(sensor_night);
	if (strcmp(m, "stock") == 0) return sensor_night;
	if (strcmp(m, "dark") == 0 || strcmp(m, "night") == 0) return 1;
	if (strcmp(m, "light") == 0 || strcmp(m, "day") == 0) return 0;
	int gui = -1;
	if (access(GUI_THEME_NIGHT_PATH, F_OK) == 0) gui = 1;
	else if (access(GUI_THEME_DAY_PATH, F_OK) == 0) gui = 0;
	if (strcmp(m, "either") == 0) {
		if (gui == 1 || sensor_night == 1) return 1;
		if (gui == 0 || sensor_night == 0) return 0;
		return -1;
	}
	if (gui >= 0) return gui;
	return sensor_night;
}

/* Mirror AppProjection's rightHandDrive flag into /run/iap2bt/cpaac.rhd ("1\n" or "0\n") so iap2vs
 * assigns driver* climate/seat zones to "seat_front_right" and passenger* to "seat_front_left" on
 * UK/AU/JP right-hand-drive vehicles (matching /info["rightHandDrive"] = true). */
static void sync_rhd_flag(int rhd)
{
	static int last = -1;
	int v = rhd ? 1 : 0;
	if (v == last && access(RHD_FLAG, R_OK) == 0) return;
	int fd = open(RHD_FLAG ".tmp", O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0644);
	if (fd >= 0) {
		const char *s = v ? "1\n" : "0\n";
		(void)!write(fd, s, 2);
		(void)fchmod(fd, 0644);
		(void)fsetxattr(fd, "security.SMACK64", "*", 1, 0);
		close(fd);
		if (rename(RHD_FLAG ".tmp", RHD_FLAG) == 0) {
			if (v != last) L("rhd: rightHandDrive = %d -> %s", v, RHD_FLAG);
			last = v;
		}
	}
}

/* ---- rhd persistence (#194) ----
 * On cold boot AppProjection initializes isRHD (+0x1ff) = 0 and calls CarPlayAppFrameworkSetConfig
 * with inRightHandDrive = 0 before CAN GW_HU_PE_01 / DB arrives. Wireless CarPlay can serve /info
 * with rightHandDrive=false before AppProjection learns RHD=1. Persist confirmed RHD=1 once to
 * RHD_PERSIST_CACHE (zero ongoing flash wear) and allow an optional manual override in RHD_CONF_FILE. */
static double g_rhd_proc_start_ms;
static int g_last_served_info_rhd = -1;
static int g_rhd_reconn_done;
static pthread_mutex_t g_rhd_cache_mu = PTHREAD_MUTEX_INITIALIZER;

static double rhd_proc_age_ms(void)
{
	double now = mono_ms();
	if (g_rhd_proc_start_ms <= 0.0) g_rhd_proc_start_ms = now;
	return now - g_rhd_proc_start_ms;
}

static int rhd_read_conf(void)
{
	int fd = open(RHD_CONF_FILE, O_RDONLY | O_CLOEXEC);
	if (fd < 0) return -1;
	char buf[64];
	ssize_t n = read(fd, buf, sizeof buf - 1);
	close(fd);
	if (n <= 0) return -1;
	buf[n] = '\0';
	char *p = buf;
	while (*p == ' ' || *p == '\t' || *p == '\r' || *p == '\n') p++;
	char *e = p + strlen(p);
	while (e > p && (e[-1] == ' ' || e[-1] == '\t' || e[-1] == '\r' || e[-1] == '\n')) *--e = '\0';
	if (strncasecmp(p, "rhd=", 4) == 0) p += 4;
	while (*p == ' ' || *p == '\t') p++;
	if (strcmp(p, "1") == 0 || strcasecmp(p, "right") == 0 || strcasecmp(p, "rhd") == 0 ||
	    strcasecmp(p, "true") == 0 || strcasecmp(p, "on") == 0)
		return 1;
	if (strcmp(p, "0") == 0 || strcasecmp(p, "left") == 0 || strcasecmp(p, "lhd") == 0 ||
	    strcasecmp(p, "false") == 0 || strcasecmp(p, "off") == 0)
		return 0;
	return -1;
}

static int rhd_read_cache(void)
{
	int fd = open(RHD_PERSIST_CACHE, O_RDONLY | O_CLOEXEC);
	if (fd < 0) return -1;
	char buf[16];
	ssize_t n = read(fd, buf, sizeof buf - 1);
	close(fd);
	if (n <= 0) return -1;
	buf[n] = '\0';
	char *p = buf;
	while (*p == ' ' || *p == '\t' || *p == '\r' || *p == '\n') p++;
	if (*p == '1') return 1;
	if (*p == '0') return 0;
	return -1;
}

static void rhd_write_cache(int val)
{
	int v = val ? 1 : 0;
	pthread_mutex_lock(&g_rhd_cache_mu);
	if (rhd_read_cache() == v) {
		pthread_mutex_unlock(&g_rhd_cache_mu);
		return;
	}
	int fd = open(RHD_PERSIST_CACHE ".tmp", O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0644);
	if (fd >= 0) {
		const char *s = v ? "1\n" : "0\n";
		ssize_t nw = write(fd, s, 2);
		(void)fchmod(fd, 0644);
		(void)fsetxattr(fd, "security.SMACK64", "*", 1, 0);
		close(fd);
		if (nw == 2 && rename(RHD_PERSIST_CACHE ".tmp", RHD_PERSIST_CACHE) == 0)
			L("rhd: persisted %d -> %s", v, RHD_PERSIST_CACHE);
		else
			(void)unlink(RHD_PERSIST_CACHE ".tmp");
	}
	pthread_mutex_unlock(&g_rhd_cache_mu);
}

static int resolve_effective_rhd(int live_rhd)
{
	int conf = rhd_read_conf();
	if (conf >= 0) return conf;
	if (live_rhd == 1) {
		rhd_write_cache(1);
		return 1;
	}
	if (rhd_read_cache() == 1) {
		if (live_rhd == 0 && rhd_proc_age_ms() >= 90000.0) {
			rhd_write_cache(0);
			return 0;
		}
		return 1;
	}
	return live_rhd;
}
/* ---- end of rhd persistence ---- */

/* Mirror AppProjection's Split-Screen display state (1 when widthPixels <= 1360, e.g. 1280x720;
 * 0 when full-screen 1920x720) into /run/iap2bt/cpaac.split ("1\n" or "0\n") so iap2vs automatically
 * steps Ultra down to single-display Climate/Vehicle Apps mode whenever Hyundai Split-Screen is open (#74). */
static void sync_split_flag(uint32_t w)
{
	static int last = -1;
	if (w < 320 || w > 7680) return;
	int v = (w <= 1360) ? 1 : 0;
	if (v == last && access(SPLIT_FLAG, R_OK) == 0) return;
	int fd = open(SPLIT_FLAG ".tmp", O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0644);
	if (fd >= 0) {
		const char *s = v ? "1\n" : "0\n";
		(void)!write(fd, s, 2);
		(void)fchmod(fd, 0644);
		(void)fsetxattr(fd, "security.SMACK64", "*", 1, 0);
		close(fd);
		if (rename(SPLIT_FLAG ".tmp", SPLIT_FLAG) == 0) {
			if (v != last)
				L("split: display width %u px (%s) -> %s", w, v ? "Split-Screen" : "Full-Screen", SPLIT_FLAG);
			last = v;
		}
	}
}

/* ---- the /info reply as a binary plist, without CF-lite's quadratic step ----
 * CF-lite keeps every object of a plist in one dictionary while it writes, and hashes a dictionary by
 * its number of entries only. The ~370 dictionaries of the vehicle description fall into a handful of
 * buckets and are compared with each other in full: 1.3 s on the unit for each /info, with the phone
 * waiting. So the one plist that has the description in it (g_vs_info) is written here: same values,
 * dictionaries and arrays never compared, leaves de-duplicated by their encoded bytes. Anything not
 * expected (an unknown type, a missing CoreUtils function, no memory) goes to the original. */
static const void *volatile g_vs_info;
struct fp_obj { uint32_t at, n; uint8_t kind; };	/* kind 0: n encoded bytes at leaf[at]; 0xA0 / 0xD0: n refs at ref[at] */
struct fp_cf {
	unsigned long (*tid)(const void *), (*strid)(void), (*numid)(void), (*boolid)(void), (*dataid)(void), (*arrid)(void), (*dictid)(void);
	const char *(*cstr)(const void *, uint32_t);
	unsigned char (*isfloat)(const void *);
	long (*numsize)(const void *);
	uint8_t (*num)(const void *, long, void *);
	long (*datalen)(const void *);
	const uint8_t *(*dataptr)(const void *);
	long (*arrn)(const void *);
	const void *(*arrat)(const void *, long);
	long (*dictn)(const void *);
	void (*dictkv)(const void *, const void **, const void **);
	const void *const *yes;
	unsigned long t_str, t_num, t_bool, t_data, t_arr, t_dict;
};
struct fp {
	const struct fp_cf *cf;
	struct fp_obj *obj; uint32_t nobj, cobj;
	uint8_t *leaf; uint32_t nleaf, cleaf;
	uint32_t *ref; uint32_t nref, cref;
	uint32_t *slot, nslot, used;	/* open addressing over the leaves: object index + 1 */
};
#define FP_BAD UINT32_MAX
#define FP_MAX (1u << 24)	/* bytes / objects; an /info is ~0.1 MB */

static int fp_cf_load(struct fp_cf *c)
{
#define FP(f, name) (*(void **)&c->f = dlsym(RTLD_DEFAULT, name))
	if (!(FP(tid, "CFGetTypeID") && FP(strid, "CFStringGetTypeID") && FP(numid, "CFNumberGetTypeID") &&
	      FP(boolid, "CFBooleanGetTypeID") && FP(dataid, "CFDataGetTypeID") && FP(arrid, "CFArrayGetTypeID") &&
	      FP(dictid, "CFDictionaryGetTypeID") && FP(cstr, "CFStringGetCStringPtr") &&
	      /* these two are macros for the CFL names in CF-lite's header */
	      (FP(isfloat, "CFLNumberIsFloatType") || FP(isfloat, "CFNumberIsFloatType")) &&
	      (FP(numsize, "CFLNumberGetByteSize") || FP(numsize, "CFNumberGetByteSize")) && FP(num, "CFNumberGetValue") && FP(datalen, "CFDataGetLength") &&
	      FP(dataptr, "CFDataGetBytePtr") && FP(arrn, "CFArrayGetCount") && FP(arrat, "CFArrayGetValueAtIndex") &&
	      FP(dictn, "CFDictionaryGetCount") && FP(dictkv, "CFDictionaryGetKeysAndValues") && FP(yes, "kCFLBooleanTrue")))
		return 0;
#undef FP
	c->t_str = c->strid(), c->t_num = c->numid(), c->t_bool = c->boolid();
	c->t_data = c->dataid(), c->t_arr = c->arrid(), c->t_dict = c->dictid();
	return 1;
}
/* room for add more elements behind n; 0 = no memory or too big */
static int fp_room(void *pp, uint32_t *cap, uint32_t n, uint64_t add, size_t size)
{
	uint64_t want = (uint64_t)n + add;
	if (want <= *cap) return 1;
	if (want > FP_MAX) return 0;
	want += want / 2 + 256;
	void *p;
	memcpy(&p, pp, sizeof p);
	if (!(p = realloc(p, (size_t)want * size))) return 0;
	memcpy(pp, &p, sizeof p);
	*cap = (uint32_t)want;
	return 1;
}
static uint8_t *fp_be(uint8_t *p, uint64_t v, int bytes)
{
	for (int i = bytes - 1; i >= 0; i--) *p++ = (uint8_t)(v >> (8 * i));
	return p;
}
static int fp_width(uint64_t v) { return v <= 0xff ? 1 : v <= 0xffff ? 2 : v <= 0xffffffffu ? 4 : 8; }
static uint8_t *fp_int(uint8_t *p, uint64_t v)
{
	int w = fp_width(v);
	*p++ = (uint8_t)(0x10 | (w == 1 ? 0 : w == 2 ? 1 : w == 4 ? 2 : 3));
	return fp_be(p, v, w);
}
static uint8_t *fp_head(uint8_t *p, int kind, uint64_t n)
{
	*p++ = (uint8_t)(kind | (n < 15 ? n : 15));
	return n < 15 ? p : fp_int(p, n);
}
/* UTF-8 -> UTF-16BE; the number of units, -1 for bad UTF-8. out may be NULL to count only. */
static long fp_utf16(const uint8_t *s, uint8_t *out)
{
	long n = 0;
	while (*s) {
		uint32_t c = *s++;
		int more = c < 0x80 ? 0 : (c >> 5) == 6 ? 1 : (c >> 4) == 14 ? 2 : (c >> 3) == 30 ? 3 : -1;
		if (more < 0) return -1;
		if (more) c &= 0x3fu >> more;
		for (int i = 0; i < more; i++, s++) {
			if ((*s & 0xc0) != 0x80) return -1;
			c = c << 6 | (*s & 0x3f);
		}
		if (c > 0x10ffff || (c >= 0xd800 && c < 0xe000)) return -1;
		if (c >= 0x10000) {
			if (out) out = fp_be(fp_be(out, 0xd800 + ((c - 0x10000) >> 10), 2), 0xdc00 + ((c - 0x10000) & 0x3ff), 2);
			n += 2;
		} else {
			if (out) out = fp_be(out, c, 2);
			n++;
		}
	}
	return n;
}
static uint32_t fp_hash(const uint8_t *p, uint32_t n)
{
	uint32_t h = 2166136261u;
	while (n--) h = (h ^ *p++) * 16777619u;
	return h ^ h >> 15;
}
static int fp_rehash(struct fp *f)
{
	uint32_t n = f->nslot ? f->nslot * 2 : 4096, *s = calloc(n, sizeof *s);
	if (!s) return 0;
	for (uint32_t i = 0; i < f->nslot; i++) {
		if (!f->slot[i]) continue;
		const struct fp_obj *o = &f->obj[f->slot[i] - 1];
		uint32_t h = fp_hash(f->leaf + o->at, o->n) & (n - 1);
		while (s[h]) h = (h + 1) & (n - 1);
		s[h] = f->slot[i];
	}
	free(f->slot);
	f->slot = s, f->nslot = n;
	return 1;
}
/* the leaf just encoded at leaf[nleaf .. end): its object, or that of an equal earlier one */
static uint32_t fp_leaf(struct fp *f, const uint8_t *end)
{
	uint32_t n = (uint32_t)(end - (f->leaf + f->nleaf));
	if (f->used * 2 >= f->nslot && !fp_rehash(f)) return FP_BAD;
	uint32_t h = fp_hash(f->leaf + f->nleaf, n) & (f->nslot - 1);
	for (; f->slot[h]; h = (h + 1) & (f->nslot - 1)) {
		const struct fp_obj *o = &f->obj[f->slot[h] - 1];
		if (o->n == n && memcmp(f->leaf + o->at, f->leaf + f->nleaf, n) == 0) return f->slot[h] - 1;
	}
	if (!fp_room(&f->obj, &f->cobj, f->nobj, 1, sizeof *f->obj)) return FP_BAD;
	f->obj[f->nobj] = (struct fp_obj){f->nleaf, n, 0};
	f->nleaf += n, f->used++;
	return (f->slot[h] = ++f->nobj) - 1;
}
/* adds v and everything in it; its object number or FP_BAD */
static uint32_t fp_add(struct fp *f, const void *v, int depth)
{
	const struct fp_cf *c = f->cf;
	if (!v || depth > 32 || !fp_room(&f->leaf, &f->cleaf, f->nleaf, 32, 1)) return FP_BAD;
	unsigned long t = c->tid(v);
	uint8_t *p = f->leaf + f->nleaf;
	if (t == c->t_str) {
		const char *s = c->cstr(v, 0x08000100);
		if (!s) return FP_BAD;
		size_t n = strlen(s), i = 0;
		if (n > FP_MAX / 4 || !fp_room(&f->leaf, &f->cleaf, f->nleaf, 2 * n + 16, 1)) return FP_BAD;
		p = f->leaf + f->nleaf;
		while (i < n && !(s[i] & 0x80)) i++;
		if (i == n) {
			p = fp_head(p, 0x50, n);
			memcpy(p, s, n);
			return fp_leaf(f, p + n);
		}
		long u = fp_utf16((const uint8_t *)s, NULL);
		if (u < 0) return FP_BAD;
		p = fp_head(p, 0x60, (uint64_t)u);
		fp_utf16((const uint8_t *)s, p);
		return fp_leaf(f, p + 2 * u);
	}
	if (t == c->t_bool) {
		*p++ = v == *c->yes ? 0x09 : 0x08;
		return fp_leaf(f, p);
	}
	if (t == c->t_num) {
		long size = c->numsize(v);
		if (size > 8) return FP_BAD;
		if (c->isfloat(v)) {
			union { float f; uint32_t u; } f4;
			union { double d; uint64_t u; } f8;
			if (size <= 4) {
				if (!c->num(v, 5 /* Float32 */, &f4)) return FP_BAD;
				*p++ = 0x22, p = fp_be(p, f4.u, 4);
			} else {
				if (!c->num(v, 6 /* Float64 */, &f8)) return FP_BAD;
				*p++ = 0x23, p = fp_be(p, f8.u, 8);
			}
			return fp_leaf(f, p);
		}
		int64_t i;
		if (!c->num(v, 4 /* SInt64 */, &i)) return FP_BAD;
		return fp_leaf(f, fp_int(p, (uint64_t)i));
	}
	if (t == c->t_data) {
		long n = c->datalen(v);
		if (n < 0 || !fp_room(&f->leaf, &f->cleaf, f->nleaf, (uint64_t)n + 16, 1)) return FP_BAD;
		p = fp_head(f->leaf + f->nleaf, 0x40, (uint64_t)n);
		if (n) memcpy(p, c->dataptr(v), (size_t)n);
		return fp_leaf(f, p + n);
	}
	int dict = t == c->t_dict;
	if (!dict && t != c->t_arr) return FP_BAD;
	long n = dict ? c->dictn(v) : c->arrn(v);
	uint64_t refs = (uint64_t)n * (dict ? 2 : 1);
	if (n < 0 || refs > FP_MAX || !fp_room(&f->ref, &f->cref, f->nref, refs, sizeof *f->ref) ||
	    !fp_room(&f->obj, &f->cobj, f->nobj, 1, sizeof *f->obj))
		return FP_BAD;
	uint32_t me = f->nobj++, at = f->nref;
	f->obj[me] = (struct fp_obj){at, (uint32_t)n, dict ? 0xD0 : 0xA0};
	f->nref += (uint32_t)refs;
	const void **kv = NULL;
	if (dict && n) {
		if (!(kv = malloc((size_t)refs * sizeof *kv))) return FP_BAD;
		c->dictkv(v, kv, kv + n);
	}
	for (uint32_t i = 0; i < refs; i++) {
		uint32_t r = fp_add(f, dict ? kv[i] : c->arrat(v, (long)i), depth + 1);
		if (r == FP_BAD) {
			free(kv);
			return FP_BAD;
		}
		f->ref[at + i] = r;
	}
	free(kv);
	return me;
}
/* the malloc'd binary plist of v, or NULL */
static uint8_t *fp_write(const struct fp_cf *cf, const void *v, size_t *size, uint32_t *objects)
{
	struct fp f = {.cf = cf};
	uint8_t *out = NULL;
	if (fp_add(&f, v, 0) == 0) {	/* a container: the root is object 0 */
		int rw = fp_width(f.nobj);
		uint64_t body = 8 + (uint64_t)f.nleaf + (uint64_t)f.nref * (unsigned)rw + (uint64_t)f.nobj * 10;	/* 10: longest head */
		uint32_t *off = malloc(f.nobj * sizeof *off);
		out = off ? malloc((size_t)(body + (uint64_t)f.nobj * 4 + 32)) : NULL;
		if (out) {
			uint8_t *p = out;
			memcpy(p, "bplist00", 8), p += 8;
			for (uint32_t i = 0; i < f.nobj; i++) {
				const struct fp_obj *o = &f.obj[i];
				off[i] = (uint32_t)(p - out);
				if (!o->kind) {
					memcpy(p, f.leaf + o->at, o->n), p += o->n;
					continue;
				}
				p = fp_head(p, o->kind, o->n);
				for (uint32_t k = 0, n = o->n * (o->kind == 0xD0 ? 2 : 1); k < n; k++) p = fp_be(p, f.ref[o->at + k], rw);
			}
			uint64_t table = (uint64_t)(p - out);
			int ow = fp_width(table);
			for (uint32_t i = 0; i < f.nobj; i++) p = fp_be(p, off[i], ow);
			memset(p, 0, 6), p += 6;
			*p++ = (uint8_t)ow, *p++ = (uint8_t)rw;
			p = fp_be(fp_be(fp_be(p, f.nobj, 8), 0, 8), table, 8);
			*size = (size_t)(p - out), *objects = f.nobj;
		}
		free(off);
	}
	free(f.obj), free(f.leaf), free(f.ref), free(f.slot);
	return out;
}
/* Safety net: the hooks below follow CF-lite's public signatures, the unit's CoreUtils may differ. Every
 * reply written here is counted in FAST_FLAG until the phone goes on to startSession. After two in a row
 * without that (session gave up, or AppProjection crashed: the file outlives it) the original writer is
 * used until the next boot. No file, no fast writer. `echo 9 > FAST_FLAG` turns it off by hand. */
#define FAST_FLAG CPAAC_RUNDIR "/cpaac.fastinfo"
static int g_fp_pending;
static int fp_count(int put)	/* put < 0: read. -1 = could not */
{
	char c = '0';
	if (put < 0) {
		int fd = open(FAST_FLAG, O_RDONLY | O_CLOEXEC);
		if (fd < 0) return errno == ENOENT ? 0 : -1;
		ssize_t n = read(fd, &c, 1);
		close(fd);
		return n == 1 && c >= '0' && c <= '9' ? c - '0' : 9;
	}
	int fd = open(FAST_FLAG, O_WRONLY | O_CREAT | O_CLOEXEC, 0644);
	if (fd < 0) return -1;
	c = (char)('0' + put);
	ssize_t n = pwrite(fd, &c, 1, 0);
	close(fd);
	return n == 1 ? put : -1;
}
static int fp_allowed(void)
{
	static int said;
	int n = fp_count(-1);
	if (n >= 0 && n < 2 && fp_count(n + 1) == n + 1) {
		__atomic_store_n(&g_fp_pending, 1, __ATOMIC_RELEASE);
		return 1;
	}
	if (!said++) L("vehicle state: /info left to CoreUtils' plist writer (%s: %d replies without a session)", FAST_FLAG, n);
	return 0;
}
/* startSession: the phone took the reply. Says nothing about ours if the original wrote it. */
static void fp_confirmed(void)
{
	g_vs_info = NULL;
	if (__atomic_exchange_n(&g_fp_pending, 0, __ATOMIC_ACQ_REL)) fp_count(0);
}
/* Is this the marked /info? Only once: it is released after the reply, and the next plist at the same address
 * (a SETUP reply) would be counted as another /info without a session. */
static int fp_marked(const void *plist)
{
	const void *want = plist;
	return plist && __atomic_compare_exchange_n(&g_vs_info, &want, NULL, 0, __ATOMIC_ACQ_REL, __ATOMIC_RELAXED);
}
static uint8_t *fp_info(const void *plist, size_t *size)
{
	if (!fp_allowed()) return NULL;
	static int said;
	struct fp_cf cf;
	uint32_t objects = 0;
	double t = mono_ms();
	int have = fp_cf_load(&cf);
	uint8_t *p = have && cf.tid(plist) == cf.t_dict ? fp_write(&cf, plist, size, &objects) : NULL;
	if (said < 6) {
		said++;
		if (p) L("vehicle state: /info written in %.1f ms (%zu bytes, %u objects)", mono_ms() - t, *size, objects);
		else L("vehicle state: /info left to CoreUtils' plist writer (%s)", have ? "not writable here" : "functions missing");
	}
	return p;
}
/* libAirPlay's reply goes through one of these three (the public SDK: the first), all in CoreUtils.
 * d, e, f: more arguments than the public functions have, passed on in case the unit's take them. */
EXPORT const void *CFBinaryPlistV0Create(const void *plist, size_t *size, int32_t *err, void *d, void *e, void *f)
{
	static const void *(*real)(const void *, size_t *, int32_t *, void *, void *, void *);
	if (size && fp_marked(plist)) {
		uint8_t *p = fp_info(plist, size);
		if (p) {
			if (err) *err = 0;
			return p;
		}
	}
	if (!real) real = (const void *(*)(const void *, size_t *, int32_t *, void *, void *, void *))next("CFBinaryPlistV0Create");
	if (real) return real(plist, size, err, d, e, f);
	if (err) *err = ERR_PARAM;
	return NULL;
}
static void *fp_data(const void *plist)
{
	void *(*mk)(void *, const void *, long) = (void *(*)(void *, const void *, long))dlsym(RTLD_DEFAULT, "CFDataCreate");
	size_t n = 0;
	uint8_t *p = mk ? fp_info(plist, &n) : NULL;
	void *d = p ? mk(NULL, p, (long)n) : NULL;
	free(p);
	return d;
}
EXPORT void *CFBinaryPlistV0CreateData(const void *plist, int32_t *err, void *c, void *d, void *e, void *f)
{
	static void *(*real)(const void *, int32_t *, void *, void *, void *, void *);
	void *data = fp_marked(plist) ? fp_data(plist) : NULL;
	if (data) {
		if (err) *err = 0;
		return data;
	}
	if (!real) real = (void *(*)(const void *, int32_t *, void *, void *, void *, void *))next("CFBinaryPlistV0CreateData");
	if (real) return real(plist, err, c, d, e, f);
	if (err) *err = ERR_PARAM;
	return NULL;
}
EXPORT void *CFPropertyListCreateData(void *alloc, const void *plist, long format, unsigned long opts, void **err)
{
	static PlistDataFn real;
	void *d = format == 200 && fp_marked(plist) ? fp_data(plist) : NULL;
	if (d) {
		if (err) *err = NULL;
		return d;
	}
	if (!real) real = (PlistDataFn)next("CFPropertyListCreateData");
	return real ? real(alloc, plist, format, opts, err) : NULL;
}

/* /info gets VS_INFO's plist as vehicleStateProtocolInfo (left alone if the SDK ever has one).
 * When !ultra (Classic, Apps, Split-Screen Ultra step-down, or fallback for non-uiSync pairings),
 * strip "themeInfo", Cluster_Display content/notification accessories (3072/3328), and DBX variant
 * characteristics (771/772, resetting 770 interiorStyle to "5Seater") so /info never references
 * Cluster_Display on a single-display session even before iap2vs refreshes cpaac.vspi (#74).
 * When rhd >= 0 (from /info["rightHandDrive"]), rewrite the 4 driver/passenger vehicleLayoutKey
 * characteristics in-memory (IIDs 522/1028 = driver, 536/1032 = passenger) so even the very first
 * /info reply on a fresh RHD boot matches configResponse before cpaac.rhd reaches iap2vs (#26). */
struct cfl;
static void vs_patch_rhd_plist(void *plist, int rhd);
static void vs_patch_single_display_plist(void *plist);

static void vs_info(void *info, int ultra, int rhd)
{
	typedef void *(*PlistParseFn)(void *alloc, const void *data, unsigned long opts, long *format, void **err);
	PlistParseFn parse = (PlistParseFn)dlsym(RTLD_DEFAULT, "CFPropertyListCreateWithData");
	void *(*mkdata)(void *, const void *, long) = (void *(*)(void *, const void *, long))dlsym(RTLD_DEFAULT, "CFDataCreate");
	void *(*str)(void *, const char *, uint32_t) = (void *(*)(void *, const char *, uint32_t))dlsym(RTLD_DEFAULT, "CFStringCreateWithCString");
	const void *(*get)(const void *, const void *) = (const void *(*)(const void *, const void *))dlsym(RTLD_DEFAULT, "CFDictionaryGetValue");
	void (*set)(void *, const void *, const void *) = (void (*)(void *, const void *, const void *))dlsym(RTLD_DEFAULT, "CFDictionarySetValue");
	void (*rem)(void *, const void *) = (void (*)(void *, const void *))dlsym(RTLD_DEFAULT, "CFDictionaryRemoveValue");
	void (*rel)(const void *) = (void (*)(const void *))dlsym(RTLD_DEFAULT, "CFRelease");
	static int said;
	if (!parse || !mkdata || !str || !get || !set || !rel) {
		if (!said++) L("vehicle state: CoreUtils functions missing - /info left as is");
		return;
	}
	int fd = open(VS_INFO, O_RDONLY | O_CLOEXEC);
	if (fd < 0) return;
	off_t n = lseek(fd, 0, SEEK_END);
	if (n <= 8 || n > VS_INFO_MAX) {
		close(fd);
		if (!said++) L("vehicle state: %s invalid size (%ld bytes) - /info left as is", VS_INFO, (long)n);
		return;
	}
	unsigned char *buf = malloc((size_t)n);
	ssize_t got = (buf && lseek(fd, 0, SEEK_SET) == 0) ? read(fd, buf, (size_t)n) : -1;
	close(fd);
	void *data = (buf && got == n && memcmp(buf, "bplist00", 8) == 0) ? mkdata(NULL, buf, (long)n) : NULL;
	free(buf);
	/* opts=1 (kCFPropertyListMutableContainers) so we can drop themeInfo and patch RHD layout keys */
	void *plist = data ? parse(NULL, data, 1, NULL, NULL) : NULL;
	int mutable_ok = (plist != NULL);
	if (!plist && data) plist = parse(NULL, data, 0, NULL, NULL);
	if (data) rel(data);
	if (plist && mutable_ok) {
		if (!ultra) {
			if (rem) {
				void *kt = str(NULL, "themeInfo", 0x08000100);
				if (kt) {
					if (get(plist, kt)) rem(plist, kt);
					rel(kt);
				}
			}
			vs_patch_single_display_plist(plist);
		}
		if (rhd >= 0) vs_patch_rhd_plist(plist, rhd);
	}
	void *k = str(NULL, "vehicleStateProtocolInfo", 0x08000100);
	if (!plist || !k) {
		if (!said++) L("vehicle state: %s unreadable (%ld bytes) - /info left as is", VS_INFO, (long)n);
	} else if (get(info, k)) {
		if (!said++) L("vehicle state: /info already has vehicleStateProtocolInfo - left as is");
	} else {
		set(info, k, plist);
		g_vs_info = info;
		static int added;
		if (!added++) L("vehicle state: ON - vehicleStateProtocolInfo (%ld bytes, ultra=%d, rhd=%d) added to /info", (long)n, ultra, rhd);
	}
	if (plist) rel(plist);
	if (k) rel(k);
}

/* CoreUtils' CF calls for building the display entries below; all of them or nothing */
struct cfl {
	void *(*str)(void *, const char *, uint32_t);
	void *(*mdict)(void *, long, const void *, const void *);
	void *(*mdcopy)(void *, long, const void *);
	void *(*marr)(void *, long, const void *);
	void (*add)(void *, const void *);
	void *(*mnum)(void *, long, const void *);
	uint8_t (*num)(const void *, long, void *);
	const void *(*get)(const void *, const void *);
	void (*set)(void *, const void *, const void *);
	long (*count)(const void *);
	const void *(*at)(const void *, long);
	unsigned long (*tid)(const void *), (*atid)(void), (*dtid)(void);
	void (*rel)(const void *);
	const void *kcb, *vcb, *acb, *const *yes, *const *no;
};
static int cfl_load(struct cfl *c)
{
#define CFL(f, name) (*(void **)&c->f = dlsym(RTLD_DEFAULT, name))
	return CFL(str, "CFStringCreateWithCString") && CFL(mdict, "CFDictionaryCreateMutable") &&
	       CFL(mdcopy, "CFDictionaryCreateMutableCopy") && CFL(marr, "CFArrayCreateMutable") &&
	       CFL(add, "CFArrayAppendValue") && CFL(mnum, "CFNumberCreate") && CFL(num, "CFNumberGetValue") &&
	       CFL(get, "CFDictionaryGetValue") && CFL(set, "CFDictionarySetValue") && CFL(count, "CFArrayGetCount") &&
	       CFL(at, "CFArrayGetValueAtIndex") && CFL(tid, "CFGetTypeID") && CFL(atid, "CFArrayGetTypeID") &&
	       CFL(dtid, "CFDictionaryGetTypeID") && CFL(rel, "CFRelease") &&
	       CFL(kcb, "kCFLDictionaryKeyCallBacksCFLTypes") && CFL(vcb, "kCFLDictionaryValueCallBacksCFLTypes") &&
	       CFL(acb, "kCFLArrayCallBacksCFLTypes") && CFL(yes, "kCFLBooleanTrue") && CFL(no, "kCFLBooleanFalse");
#undef CFL
}
static void *cfl_dict(const struct cfl *c) { return c->mdict(NULL, 0, c->kcb, c->vcb); }
static void *cfl_arr(const struct cfl *c) { return c->marr(NULL, 0, c->acb); }
static const void *cfl_get(const struct cfl *c, const void *d, const char *key)
{
	void *k = c->str(NULL, key, 0x08000100);
	const void *v = k ? c->get(d, k) : NULL;
	if (k) c->rel(k);
	return v;
}
static void cfl_set(const struct cfl *c, void *d, const char *key, const void *v)
{
	void *k = c->str(NULL, key, 0x08000100);
	if (k && v) c->set(d, k, v);
	if (k) c->rel(k);
}
/* sets / appends v and drops our reference to it */
static void cfl_put(const struct cfl *c, void *d, const char *key, void *v)
{
	cfl_set(c, d, key, v);
	if (v) c->rel(v);
}
static void cfl_push(const struct cfl *c, void *arr, void *v)
{
	if (v) c->add(arr, v), c->rel(v);
}
static void cfl_int(const struct cfl *c, void *d, const char *key, int64_t v) { cfl_put(c, d, key, c->mnum(NULL, 4, &v)); }
static int64_t cfl_num(const struct cfl *c, const void *d, const char *key)
{
	int64_t v = 0;
	const void *n = cfl_get(c, d, key);
	return n && c->num(n, 4, &v) ? v : 0;
}
/* info's displays[] if its first entry is a dictionary */
static const void *cfl_displays(const struct cfl *c, const void *info)
{
	const void *a = cfl_get(c, info, "displays");
	return a && c->tid(a) == c->atid() && c->count(a) > 0 && c->tid(c->at(a, 0)) == c->dtid() ? a : NULL;
}

/* pluginConfigs[0] dictionary in vehicleStateProtocolInfo (or plist itself if flat) */
static void *cfl_vspi_holder(const struct cfl *c, void *plist)
{
	const void *pcs = cfl_get(c, plist, "pluginConfigs");
	if (pcs && c->tid(pcs) == c->atid() && c->count(pcs) > 0) {
		const void *p0 = c->at(pcs, 0);
		if (p0 && c->tid(p0) == c->dtid()) return (void *)p0;
	}
	return cfl_get(c, plist, "accessories") ? plist : NULL;
}

static void vs_patch_single_display_plist(void *plist)
{
	struct cfl c;
	if (!plist || !cfl_load(&c)) return;
	void *holder = cfl_vspi_holder(&c, plist);
	const void *accs = holder ? cfl_get(&c, holder, "accessories") : NULL;
	if (!accs || c.tid(accs) != c.atid()) return;
	void *out_accs = cfl_arr(&c);
	if (!out_accs) return;
	long na = c.count(accs);
	for (long i = 0; i < na; i++) {
		const void *acc = c.at(accs, i);
		if (!acc || c.tid(acc) != c.dtid()) continue;
		int64_t aiid = cfl_num(&c, acc, "iid");
		/* Drop Ultra-only Cluster_Display content (3072) & notification (3328) accessories */
		if (aiid == 3072 || aiid == 3328) continue;
		if (aiid == 768) {
			const void *svcs = cfl_get(&c, acc, "services");
			if (svcs && c.tid(svcs) == c.atid()) {
				long ns = c.count(svcs);
				for (long j = 0; j < ns; j++) {
					const void *svc = c.at(svcs, j);
					if (!svc || c.tid(svc) != c.dtid() || cfl_num(&c, svc, "iid") != 769) continue;
					const void *chs = cfl_get(&c, svc, "characteristics");
					if (!chs || c.tid(chs) != c.atid()) continue;
					void *out_chs = cfl_arr(&c);
					if (!out_chs) continue;
					long nc = c.count(chs);
					for (long m = 0; m < nc; m++) {
						const void *ch = c.at(chs, m);
						if (!ch || c.tid(ch) != c.dtid()) continue;
						int64_t ciid = cfl_num(&c, ch, "iid");
						/* Strip DBX exteriorStyle (771) / vehicleLayout (772); restore 770 -> "5Seater" */
						if (ciid == 771 || ciid == 772) continue;
						if (ciid == 770)
							cfl_put(&c, (void *)ch, "initialValue", c.str(NULL, "5Seater", 0x08000100));
						c.add(out_chs, ch);
					}
					cfl_put(&c, (void *)svc, "characteristics", out_chs);
				}
			}
		}
		c.add(out_accs, acc);
	}
	cfl_put(&c, holder, "accessories", out_accs);
}

static void vs_patch_rhd_plist(void *plist, int rhd)
{
	struct cfl c;
	if (!plist || rhd < 0 || !cfl_load(&c)) return;
	void *holder = cfl_vspi_holder(&c, plist);
	const void *accs = holder ? cfl_get(&c, holder, "accessories") : NULL;
	if (!accs || c.tid(accs) != c.atid()) return;
	const char *drv = rhd ? "seat_front_right" : "seat_front_left";
	const char *pas = rhd ? "seat_front_left" : "seat_front_right";
	long na = c.count(accs);
	for (long i = 0; i < na; i++) {
		const void *acc = c.at(accs, i);
		if (!acc || c.tid(acc) != c.dtid()) continue;
		const void *svcs = cfl_get(&c, acc, "services");
		if (!svcs || c.tid(svcs) != c.atid()) continue;
		long ns = c.count(svcs);
		for (long j = 0; j < ns; j++) {
			const void *svc = c.at(svcs, j);
			if (!svc || c.tid(svc) != c.dtid()) continue;
			const void *chs = cfl_get(&c, svc, "characteristics");
			if (!chs || c.tid(chs) != c.atid()) continue;
			long nc = c.count(chs);
			for (long m = 0; m < nc; m++) {
				const void *ch = c.at(chs, m);
				if (!ch || c.tid(ch) != c.dtid()) continue;
				int64_t iid = cfl_num(&c, ch, "iid");
				const char *want = (iid == 522 || iid == 1028) ? drv :
				                   (iid == 536 || iid == 1032) ? pas : NULL;
				if (want) cfl_put(&c, (void *)ch, "initialValue", c.str(NULL, want, 0x08000100));
			}
		}
	}
}

/* ---- the CarPlay dock's edge ----
 * DOCK_CONF (stick marker dock-bottom) holds LIVI's viewAreaStatusBarEdge: 0 automatic, 1 bottom, 2 side.
 * iOS shows the temperatures in the dock only when it is at the bottom, and this SDK sends no viewAreas at
 * all (side dock). However, in Hyundai Split-Screen mode (1280x720, w <= 1360), iOS's horizontal dual-zone
 * climate bottom bar requires > 1380 px and collides inside 1280 px (#68): when edge == 0 (Auto), resolve
 * Split-Screen (w <= 1360) with vehicleStateProtocol to edge = 2 (Side dock) and Full-Screen (w > 1360)
 * with vehicleStateProtocol to edge = 1 (Bottom climate dock). */
static void dock_info(void *info, int edge, int vs)
{
	static int said = -1;
	struct cfl c;
	const void *ds = cfl_load(&c) ? cfl_displays(&c, info) : NULL;
	const void *d = ds ? c.at(ds, 0) : NULL;
	int64_t w = d ? cfl_num(&c, d, "widthPixels") : 0, h = d ? cfl_num(&c, d, "heightPixels") : 0;
	if (w <= 0 || h <= 0 || cfl_get(&c, d, "viewAreas")) {
		if (said == -1) {
			said = -2;
			L("dock: /info display %s - left as is", d && w > 0 && h > 0 ? "already has viewAreas" : "not understood");
		}
		return;
	}
	int eff_edge = edge;
	if (eff_edge == 0 && vs) {
		eff_edge = (w <= 1360) ? 2 : 1;
	}
	void *copy = c.mdcopy(NULL, 0, d), *area = cfl_dict(&c), *safe = cfl_dict(&c), *areas = cfl_arr(&c),
	     *none = cfl_arr(&c), *out = cfl_arr(&c);
	if (copy && area && safe && areas && none && out) {
		int has_cm = (cfl_get(&c, copy, "cornerMasks") == *c.yes);
		cfl_int(&c, area, "widthPixels", w), cfl_int(&c, area, "heightPixels", h);
		cfl_int(&c, area, "originXPixels", 0), cfl_int(&c, area, "originYPixels", 0);
		/* Omit safeArea only for plain Classic non-VS Square Corners (matching DiPlay PR #596
		 * mainDisplayDisableSafeArea; #68). Whenever vehicleStateProtocol / 44C9FA31EC Apps or
		 * Ultra is active (vs != 0), iOS's CAF UI layout engine requires safeArea to be present
		 * on displays[0].viewAreas[0] or the screen stream stalls idle after SETUP (#75, #90). */
		if (!has_cm || vs) {
			cfl_int(&c, safe, "widthPixels", w), cfl_int(&c, safe, "heightPixels", h);
			cfl_int(&c, safe, "originXPixels", 0), cfl_int(&c, safe, "originYPixels", 0);
			cfl_set(&c, safe, "drawUIOutsideSafeArea", has_cm ? *c.yes : *c.no);
			cfl_set(&c, area, "safeArea", safe);
		}
		cfl_int(&c, area, "viewAreaStatusBarEdge", eff_edge);
		cfl_set(&c, area, "viewAreaTransitionControl", *c.no);
		cfl_set(&c, area, "viewAreaSupportsFocusTransfer", *c.no);
		c.add(areas, area);
		if (!cfl_get(&c, copy, "cornerMasks")) cfl_set(&c, copy, "cornerMasks", *c.no);
		cfl_set(&c, copy, "viewAreas", areas);
		cfl_int(&c, copy, "initialViewArea", 0);
		cfl_set(&c, copy, "adjacentViewAreas", none);
		c.add(out, copy);
		for (long i = 1; i < c.count(ds); i++) c.add(out, c.at(ds, i));
		cfl_set(&c, info, "displays", out);
		int state = ((int)(w & 0xfff) << 5) | ((eff_edge & 0x7) << 2) | (has_cm ? 2 : 0) | 1;
		if (said != state) {
			said = state;
			L("dock: view area %lldx%lld added to /info, edge %d (cfg %d: 0 auto, 1 bottom, 2 side; cornerMasks=%d)",
			  (long long)w, (long long)h, eff_edge, edge, has_cm);
		}
	}
	void *const all[] = {copy, area, safe, areas, none, out};
	for (unsigned i = 0; i < sizeof all / sizeof *all; i++)
		if (all[i]) c.rel(all[i]);
}

static const char *cfstr_read(const void *cf, char *buf, size_t cap)
{
	static CFCStrFn cstr_ptr;
	static int (*cstr_copy)(const void *, char *, long, uint32_t);
	if (!cf || !buf || cap == 0) return NULL;
	if (!cstr_ptr) cstr_ptr = (CFCStrFn)dlsym(RTLD_DEFAULT, "CFStringGetCStringPtr");
	if (cstr_ptr) {
		const char *p = cstr_ptr(cf, 0x08000100);
		if (p) return p;
	}
	if (!cstr_copy) cstr_copy = (int (*)(const void *, char *, long, uint32_t))dlsym(RTLD_DEFAULT, "CFStringGetCString");
	if (cstr_copy && cstr_copy(cf, buf, (long)cap, 0x08000100)) {
		buf[cap - 1] = '\0';
		return buf;
	}
	return NULL;
}

/* CarPlay Ultra theme /info rewrite (LIVI info.rs build() + add_display_panels(Some(&ThemeDisplays))):
 *   - features |= LIVI_ALL_FEATURES, uiSyncInfo = {}
 *   - displays[0].uuid -> "Center_Display", hidDevices[*].displayUUID -> "Center_Display"
 *   - displays[1] -> virtual "Cluster_Display" (type 111, 30 fps, drained by alt_screen_listen)
 *   - displayPanels -> themed "Center_Display" + "Cluster_Display" (showsInstruments + displayPlugins) */
static void ultra_info(void *info)
{
	static int said;
	struct cfl c;
	const void *ds = cfl_load(&c) ? cfl_displays(&c, info) : NULL;
	const void *d0 = ds ? c.at(ds, 0) : NULL;
	if (!d0) {
		if (!said++) L("ultra: /info displays[0] missing - left as is");
		return;
	}
	int64_t feat = cfl_num(&c, info, "features") | (int64_t)(FEATURES_ADD | LIVI_ALL_FEATURES);
	cfl_int(&c, info, "features", feat);
	if (!cfl_get(&c, info, "uiSyncInfo")) cfl_put(&c, info, "uiSyncInfo", cfl_dict(&c));

	int64_t w = cfl_num(&c, d0, "widthPixels"), h = cfl_num(&c, d0, "heightPixels");
	int64_t pw = cfl_num(&c, d0, "widthPhysical"), ph = cfl_num(&c, d0, "heightPhysical");
	int64_t dfeat = cfl_num(&c, d0, "features");
	if (w <= 0) w = 1920;
	if (h <= 0) h = 720;
	if (pw <= 0) pw = 292;
	if (ph <= 0) ph = 110;

	void *main_d = c.mdcopy(NULL, 0, d0), *clus_d = cfl_dict(&c), *out_ds = cfl_arr(&c);
	if (main_d && clus_d && out_ds) {
		int raw_s = __atomic_load_n(&g_cp_raw_night_seen, __ATOMIC_ACQUIRE)
			    ? __atomic_load_n(&g_cp_raw_night, __ATOMIC_RELAXED)
			    : 1;
		int64_t app_mode = cpaac_resolve_night_mode(raw_s) ? 1 : 0;
		cfl_put(&c, main_d, "uuid", c.str(NULL, "Center_Display", 0x08000100));
		cfl_int(&c, main_d, "features", dfeat ? (dfeat | 0x02) : 10);
		/* CarPlay Ultra (`44C9FA31EC`) always uses cornerMasks=false and canonical safeArea on both
		 * Center_Display and Cluster_Display (matching LIVI livi-cp/src/info.rs; #75). */
		cfl_set(&c, main_d, "cornerMasks", *c.no);
		const void *mvas = cfl_get(&c, main_d, "viewAreas");
		if (mvas && c.tid(mvas) == c.atid() && c.count(mvas) > 0) {
			const void *mva0 = c.at(mvas, 0);
			if (mva0 && c.tid(mva0) == c.dtid() && !cfl_get(&c, mva0, "safeArea")) {
				void *mva_cp = c.mdcopy(NULL, 0, mva0), *msafe = cfl_dict(&c), *mvas_out = cfl_arr(&c);
				if (mva_cp && msafe && mvas_out) {
					cfl_int(&c, msafe, "widthPixels", w), cfl_int(&c, msafe, "heightPixels", h);
					cfl_int(&c, msafe, "originXPixels", 0), cfl_int(&c, msafe, "originYPixels", 0);
					cfl_set(&c, msafe, "drawUIOutsideSafeArea", *c.no);
					cfl_set(&c, mva_cp, "safeArea", msafe);
					cfl_set(&c, mva_cp, "viewAreaTransitionControl", *c.no);
					cfl_set(&c, mva_cp, "viewAreaSupportsFocusTransfer", *c.no);
					c.add(mvas_out, mva_cp);
					for (long i = 1; i < c.count(mvas); i++) c.add(mvas_out, c.at(mvas, i));
					cfl_set(&c, main_d, "viewAreas", mvas_out);
				}
				if (mva_cp) c.rel(mva_cp);
				if (msafe) c.rel(msafe);
				if (mvas_out) c.rel(mvas_out);
			}
		}
		if (!cfl_get(&c, main_d, "adjacentViewAreas")) cfl_put(&c, main_d, "adjacentViewAreas", cfl_arr(&c));
		cfl_int(&c, main_d, "uiAppearanceMode", app_mode), cfl_int(&c, main_d, "uiAppearanceSetting", 0);
		cfl_int(&c, main_d, "mapAppearanceMode", app_mode), cfl_int(&c, main_d, "mapAppearanceSetting", 0);

		cfl_put(&c, clus_d, "uuid", c.str(NULL, "Cluster_Display", 0x08000100));
		cfl_int(&c, clus_d, "type", STREAM_TYPE_ALT_SCREEN);
		cfl_int(&c, clus_d, "maxFPS", 30);
		cfl_int(&c, clus_d, "widthPixels", w), cfl_int(&c, clus_d, "heightPixels", h);
		cfl_int(&c, clus_d, "widthPhysical", pw), cfl_int(&c, clus_d, "heightPhysical", ph);
		cfl_int(&c, clus_d, "features", 10);
		cfl_int(&c, clus_d, "primaryInputDevice", 3);
		cfl_set(&c, clus_d, "cornerMasks", *c.no);
		cfl_put(&c, clus_d, "adjacentViewAreas", cfl_arr(&c));
		cfl_int(&c, clus_d, "uiAppearanceMode", app_mode), cfl_int(&c, clus_d, "uiAppearanceSetting", 0);
		cfl_int(&c, clus_d, "mapAppearanceMode", app_mode), cfl_int(&c, clus_d, "mapAppearanceSetting", 0);
		void *cva = cfl_arr(&c), *carea = cfl_dict(&c), *csafe = cfl_dict(&c);
		if (cva && carea && csafe) {
			cfl_int(&c, carea, "widthPixels", w), cfl_int(&c, carea, "heightPixels", h);
			cfl_int(&c, carea, "originXPixels", 0), cfl_int(&c, carea, "originYPixels", 0);
			cfl_int(&c, csafe, "widthPixels", w), cfl_int(&c, csafe, "heightPixels", h);
			cfl_int(&c, csafe, "originXPixels", 0), cfl_int(&c, csafe, "originYPixels", 0);
			cfl_set(&c, carea, "safeArea", csafe);
			cfl_set(&c, carea, "viewAreaTransitionControl", *c.no);
			cfl_set(&c, carea, "viewAreaSupportsFocusTransfer", *c.no);
			c.add(cva, carea);
			cfl_set(&c, clus_d, "viewAreas", cva);
			cfl_int(&c, clus_d, "initialViewArea", 0);
		}
		if (csafe) c.rel(csafe);
		if (carea) c.rel(carea);
		if (cva) c.rel(cva);

		c.add(out_ds, main_d);
		c.add(out_ds, clus_d);
		cfl_set(&c, info, "displays", out_ds);
	}
	if (main_d) c.rel(main_d);
	if (clus_d) c.rel(clus_d);
	if (out_ds) c.rel(out_ds);

	long moved = 0;
	const void *hids = cfl_get(&c, info, "hidDevices");
	if (hids && c.tid(hids) == c.atid()) {
		void *out_hids = cfl_arr(&c);
		if (out_hids) {
			long hn = c.count(hids);
			for (long i = 0; i < hn; i++) {
				const void *hd = c.at(hids, i);
				if (c.tid(hd) == c.dtid()) {
					void *hc = c.mdcopy(NULL, 0, hd);
					if (hc) {
						cfl_put(&c, hc, "displayUUID", c.str(NULL, "Center_Display", 0x08000100));
						cfl_push(&c, out_hids, hc);
						moved++;
						continue;
					}
				}
				c.add(out_hids, hd);
			}
			cfl_put(&c, info, "hidDevices", out_hids);
		}
	}
	if (!said++)
		L("ultra: Center_Display + Cluster_Display (%lldx%lld type 111), %ld hidDevices -> Center_Display, uiSyncInfo={}",
		  (long long)w, (long long)h, moved);
}

/* The displayPanels LIVI sends along with the vehicle description (info.rs add_display_panels):
 * - Classic (ultra == 0): a "<uuid>-panel" per display + an unstreamed instrument panel.
 * - Ultra   (ultra != 0): themed "Center_Display" + "Cluster_Display" (with showsInstruments & displayPlugins). */
#define VS_CLUSTER_UID "b7e6c5a0-3333-4000-8000-000000000003"
static void vs_panels(void *info, int ultra)
{
	static int said;
	struct cfl c;
	const void *ds = cfl_load(&c) ? cfl_displays(&c, info) : NULL;
	void *panels = ds && !cfl_get(&c, info, "displayPanels") ? cfl_arr(&c) : NULL;
	if (!panels) {
		if (!said++) L("vehicle state: no displayPanels added to /info");
		return;
	}
	static const char *const sizes[4] = {"widthPixels", "heightPixels", "widthPhysical", "heightPhysical"};
	long n = c.count(ds), limit = ultra ? n : (n + 1);
	for (long i = 0; i < limit; i++) {	/* in classic mode the last round is the instrument panel */
		const void *d = c.at(ds, i < n ? i : 0);
		if (c.tid(d) != c.dtid()) continue;
		const void *uuid = i < n ? cfl_get(&c, d, "uuid") : NULL;
		char ubuf[96];
		const char *u = i < n ? cfstr_read(uuid, ubuf, sizeof ubuf) : NULL;
		if (i < n && !u) continue;
		int is_alt = (i < n) && (cfl_num(&c, d, "type") == STREAM_TYPE_ALT_SCREEN);
		void *p = cfl_dict(&c), *props = cfl_arr(&c), *streams = cfl_arr(&c);
		if (p && props && streams) {
			char uid[96];
			if (ultra) snprintf(uid, sizeof uid, "%s", u);
			else snprintf(uid, sizeof uid, "%s-panel", i < n ? u : VS_CLUSTER_UID);
			cfl_put(&c, p, "uid", c.str(NULL, uid, 0x08000100));
			for (int k = 0; k < 4; k++) cfl_int(&c, p, sizes[k], cfl_num(&c, d, sizes[k]));
			if (i < n) {
				void *s = cfl_dict(&c);
				if (s) {
					cfl_set(&c, s, "uuid", uuid);
					cfl_int(&c, s, "originXPixels", 0), cfl_int(&c, s, "originYPixels", 0), cfl_int(&c, s, "zIndex", 0);
				}
				cfl_push(&c, streams, s);
				if (ultra && is_alt) {
					cfl_push(&c, props, c.str(NULL, "showsInstruments", 0x08000100));
					void *pl = cfl_dict(&c), *pls = cfl_arr(&c), *vs = cfl_arr(&c);
					if (pl && pls && vs) {
						c.add(vs, uuid);
						cfl_put(&c, pl, "uid", c.str(NULL, uid, 0x08000100));
						cfl_set(&c, pl, "videoStreams", vs);
						c.add(pls, pl);
						cfl_set(&c, p, "displayPlugins", pls);
					}
					if (vs) c.rel(vs);
					if (pl) c.rel(pl);
					if (pls) c.rel(pls);
				}
			} else {
				cfl_push(&c, props, c.str(NULL, "showsInstruments", 0x08000100));
				void *pl = cfl_dict(&c), *pls = cfl_arr(&c);
				if (pl && pls) {
					cfl_put(&c, pl, "uid", c.str(NULL, VS_CLUSTER_UID "-plugin", 0x08000100));
					cfl_put(&c, pl, "videoStreams", cfl_arr(&c));
					c.add(pls, pl);
					cfl_set(&c, p, "displayPlugins", pls);
				}
				if (pl) c.rel(pl);
				if (pls) c.rel(pls);
			}
			cfl_set(&c, p, "properties", props);
			cfl_set(&c, p, "initialVideoStreams", streams);
			c.add(panels, p);
		}
		if (p) c.rel(p);
		if (props) c.rel(props);
		if (streams) c.rel(streams);
	}
	cfl_set(&c, info, "displayPanels", panels);
	if (!said++) L("vehicle state: %ld displayPanels added to /info (ultra=%d)", c.count(panels), ultra);
	c.rel(panels);
}

static int wired_info_enter(void *session)
{
	if (!session || disabled()) return 0;
	if (!session_is_wireless(session)) {
		__atomic_store_n(&g_wired_info_tid, (uintptr_t)pthread_self(), __ATOMIC_RELEASE);
		mark_wired_session(session, 1);
		return 1;
	}
	clear_wired_session(NULL, "wireless /info");
	return 0;
}

static void wired_info_leave(int is_wired)
{
	if (is_wired) __atomic_store_n(&g_wired_info_tid, 0, __ATOMIC_RELEASE);
}

EXPORT void *AirPlayCopyServerInfo(void *a, void *b, void *c, void *d, void *e, void *f)
{
	static CopyInfoFn real;
	static int dumps;
	static void *last_wired_info;
	if (!real) real = (CopyInfoFn)next("AirPlayCopyServerInfo");
	if (!real) return NULL;
	int wired = wired_info_enter(a);
	void *info = real(a, b, c, d, e, f);
	wired_info_leave(wired);
	if (wired) {
		if (__atomic_exchange_n(&last_wired_info, a, __ATOMIC_RELAXED) != a)
			L("/info: wired session %p - returning stock OEM receiver info untouched", a);
		return info;
	}
	int info_rhd = -1;
	if (info && !disabled()) {
		struct cfl rc;
		if (cfl_load(&rc)) {
			const void *rv = cfl_get(&rc, info, "rightHandDrive");
			int raw_rhd = (rv == *rc.yes) ? 1 : ((rv == *rc.no) ? 0 : -1);
			int eff_rhd = resolve_effective_rhd(raw_rhd);
			if (eff_rhd >= 0) {
				if (eff_rhd != raw_rhd) {
					cfl_set(&rc, info, "rightHandDrive", eff_rhd ? *rc.yes : *rc.no);
					L("rhd: /info rightHandDrive overridden %d -> %d", raw_rhd, eff_rhd);
				}
				info_rhd = eff_rhd;
				__atomic_store_n(&g_last_served_info_rhd, eff_rhd, __ATOMIC_RELEASE);
				sync_rhd_flag(eff_rhd);
			}
			const void *nv = cfl_get(&rc, info, "nightMode");
			int info_nm = (nv == *rc.yes) ? 1 : ((nv == *rc.no) ? 0 : -1);
			if (!__atomic_load_n(&g_cp_raw_night_seen, __ATOMIC_ACQUIRE) && info_nm >= 0) {
				__atomic_store_n(&g_cp_raw_night, info_nm, __ATOMIC_RELAXED);
				__atomic_store_n(&g_cp_raw_night_seen, 1, __ATOMIC_RELEASE);
			}
			int raw_nm = __atomic_load_n(&g_cp_raw_night_seen, __ATOMIC_ACQUIRE)
				     ? __atomic_load_n(&g_cp_raw_night, __ATOMIC_RELAXED)
				     : info_nm;
			int nm = cpaac_resolve_night_mode(raw_nm);
			if (nm >= 0) {
				cfl_set(&rc, info, "nightMode", nm ? *rc.yes : *rc.no);
				__atomic_store_n(&g_cp_applied_night, nm, __ATOMIC_RELEASE);
			} else if (info_nm >= 0) {
				__atomic_store_n(&g_cp_applied_night, info_nm, __ATOMIC_RELEASE);
			}
		}
	}
	int vs = info && vs_effective();
	int ultra = vs && ultra_effective();
	if (info && !disabled()) fix_ids(info);
	int edge = info && !disabled() ? dock_edge() : -1;
	if (edge < 0 && ultra) edge = 2; /* Side dock default so Center_Display has viewAreas when SETUP enables viewAreas (#62) */
	else if (edge < 0 && vs) edge = 0; /* Auto dock whenever vehicleStateProtocol is active so Classic+VS & Apps always get viewAreas + safeArea + Split-Screen edge=2 (#68, #90, #95) */
	if (edge >= 0) dock_info(info, edge, vs);
	if (ultra) ultra_info(info);
	if (vs) vs_panels(info, ultra);
	/* The dump goes before the vehicle description is added: the phone waits for this reply, and
	 * CF-lite took 1.27 s to serialise all of it for the log (2026-12-26). The description is VS_INFO. */
	if (info && dumps < (vs ? 1 : INFO_DUMPS)) {
		dumps++;
		if (vs) L("/info reply #%d: logged without vehicleStateProtocolInfo (that is %s)", dumps, VS_INFO);
		dump_plist("/info reply", dumps, info);
	}
	if (vs) vs_info(info, ultra, info_rhd);
	return info;
}

EXPORT uint64_t AirPlayGetFeatures(void *a, void *b, void *c, void *d, void *e, void *f)
{
	static GetFeaturesFn real;
	static uint64_t last = ~0ULL;
	if (!real) real = (GetFeaturesFn)next("AirPlayGetFeatures");
	if (!real) return 0;
	if (in_wired_info()) return real(a, b, c, d, e, f);
	uint64_t add = FEATURES_ADD | (ultra_effective() ? LIVI_ALL_FEATURES : 0ULL);
	uint64_t v = real(a, b, c, d, e, f), out = disabled() ? v : (v | add);
	if (out != last) L("features = 0x%llx -> 0x%llx", (unsigned long long)v, (unsigned long long)out);
	last = out;
	return out;
}

/* ---- iAP2 inside the CarPlay session ----
 * Once wireless CarPlay runs, the phone has the car drop Bluetooth (disableBluetooth), which closes
 * the bridge's iAP2 link; like LIVI, the accessory's iAP2 then has to go on inside the session: the
 * phone's iAP2 bytes come as "iAPSendMessage" session commands (which this framework rejects as
 * unsupported) and ours go back with AirPlayReceiverSessionSendiAPMessage. We carry them between
 * the session and the bridge's two FIFOs (iap2-bridge/src/tunnel.rs has the record format):
 *   TUN_UP   us -> bridge: [kind u8][len u32 BE][bytes]; 1 = session started, 2 = phone data, 3 = ended
 *   TUN_DOWN bridge -> us: [len u32 BE][bytes], each one sent as one iAPSendMessage
 * No FIFOs (the script makes them unless the stick says iap2_notunnel) = everything passed on. */
#define TUN_UP CPAAC_RUNDIR "/cptun.up"
#define TUN_DOWN CPAAC_RUNDIR "/cptun.down"
#define TUN_MAX (1 << 20)
typedef int32_t (*SessCtlFn)(void *session, uint32_t flags, const void *cmd, const void *qual, const void *params, void **out);
typedef void (*SessFinFn)(void *session);
typedef int32_t (*SendIapFn)(void *session, const void *data, void *completion, void *ctx);

static pthread_mutex_t g_tun_mu = PTHREAD_MUTEX_INITIALIZER;
static pthread_mutex_t g_sess_mu = PTHREAD_RECURSIVE_MUTEX_INITIALIZER_NP;
static void *g_uisync_session; /* the session whose SETUP reply accepted uiSync (g_sess_mu) */
/* The phone may ask for the uiSync and cluster streams long after the SETUP reply that accepted them
 * (95 s in one log). Whatever was chosen in the meantime counts from the next session on: refusing a
 * stream that was promised makes the phone end the session. */
static int uisync_promised(void *session)
{
	pthread_mutex_lock(&g_sess_mu);
	int r = session && session == g_uisync_session;
	pthread_mutex_unlock(&g_sess_mu);
	return r;
}
static int g_tun_up = -1;
static void *g_session;
static unsigned g_session_no;	/* counts the wireless sessions, under g_sess_mu: a new one can have the address of the last */
static int g_session_wireless;	/* set and cleared with g_session, under g_sess_mu; the audio path reads it without */
static void *g_wired_session;	/* active wired USB session, guarded by g_sess_mu */
static void *g_torn_session;
static int g_playout_reset;
static unsigned long g_tun_in, g_tun_out, g_tun_fail;
static void release_pairing_session(void);
static void *pairing_now(void);

static void write_wired_active_file(int active)
{
	if (!active) {
		(void)unlink(WIRED_ACTIVE_FLAG);
		return;
	}
	int fd = open(WIRED_ACTIVE_FLAG ".tmp", O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC | O_NOFOLLOW, 0644);
	if (fd >= 0) {
		char buf[32];
		int n = snprintf(buf, sizeof buf, "%d\n", (int)getpid());
		if (n > 0 && (size_t)n < sizeof buf) (void)!write(fd, buf, (size_t)n);
		(void)fchmod(fd, 0644);
		(void)fsetxattr(fd, "security.SMACK64", "*", 1, 0);
		close(fd);
		(void)rename(WIRED_ACTIVE_FLAG ".tmp", WIRED_ACTIVE_FLAG);
	}
}

static void mark_wired_session(void *session, int write_flag)
{
	if (!session) return;
	int changed = 0;
	pthread_mutex_lock(&g_sess_mu);
	if (g_wired_session != session) {
		g_wired_session = session;
		changed = 1;
	}
	__atomic_store_n(&g_wired_active, 1, __ATOMIC_RELEASE);
	pthread_mutex_unlock(&g_sess_mu);
	if (write_flag && changed) write_wired_active_file(1);
}

static void clear_wired_session(void *session, const char *why)
{
	int cleared = 0;
	void *prev = NULL;
	pthread_mutex_lock(&g_sess_mu);
	if (g_wired_session && (!session || g_wired_session == session)) {
		prev = g_wired_session;
		g_wired_session = NULL;
		__atomic_store_n(&g_wired_active, 0, __ATOMIC_RELEASE);
		cleared = 1;
	}
	pthread_mutex_unlock(&g_sess_mu);
	if (cleared) {
		write_wired_active_file(0);
		L("wired: session %p cleared via %s", prev, why ? why : "?");
	}
}

static const void *cfkey(const char *s)
{
	void *(*str)(void *, const char *, uint32_t) = (void *(*)(void *, const char *, uint32_t))dlsym(RTLD_DEFAULT, "CFStringCreateWithCString");
	return str ? str(NULL, s, 0x08000100) : NULL;
}

static int read_full(int fd, void *p, size_t n)
{
	while (n) {
		ssize_t r = read(fd, p, n);
		if (r <= 0) {
			if (r < 0 && errno == EINTR) continue;
			return -1;
		}
		p = (char *)p + r, n -= (size_t)r;
	}
	return 0;
}

/* How long a call that sends to the phone held g_sess_mu. Logged from 50 ms on, so that a glitch line can
 * be compared with it: the first 40, then every 50th, with the count and the longest so far. */
#define SEND_SLOW_MS 50.0
static void note_send_time(const char *what, double ms)
{
	static unsigned long slow;
	static double worst;	/* both only under slow_mu */
	static pthread_mutex_t slow_mu = PTHREAD_MUTEX_INITIALIZER;
	if (ms < SEND_SLOW_MS) return;
	pthread_mutex_lock(&slow_mu);
	unsigned long n = ++slow;
	if (ms > worst) worst = ms;
	double w = worst;
	pthread_mutex_unlock(&slow_mu);
	if (n <= 40 || n % 50 == 0) L("slow send: %s took %.0f ms (#%lu, longest %.0f ms)", what, ms, n, w);
}

/* bridge -> phone */
static void *tun_down_thread(void *arg)
{
	int fd = (int)(intptr_t)arg;
	SendIapFn send = (SendIapFn)dlsym(RTLD_DEFAULT, "AirPlayReceiverSessionSendiAPMessage");
	void *(*mk)(void *, const void *, long) = (void *(*)(void *, const void *, long))dlsym(RTLD_DEFAULT, "CFDataCreate");
	void (*rel)(const void *) = (void (*)(const void *))dlsym(RTLD_DEFAULT, "CFRelease");
	unsigned char *buf = malloc(TUN_MAX);
	if (!send || !mk || !rel || !buf) {
		L("tunnel: SendiAPMessage/CFDataCreate missing - bridge->phone direction off");
		free(buf);
		close(fd);
		return NULL;
	}
	for (;;) {
		unsigned char h[4];
		if (read_full(fd, h, 4)) { sleep(1); continue; }
		uint32_t n = (uint32_t)h[0] << 24 | (uint32_t)h[1] << 16 | (uint32_t)h[2] << 8 | h[3];
		if (n > TUN_MAX) {
			/* iap2bt died in the middle of a record: without what is in the pipe the next one starts clean */
			struct pollfd pf = {fd, POLLIN, 0};
			ssize_t r = 1;
			while (r > 0 && poll(&pf, 1, 0) > 0) r = read(fd, buf, TUN_MAX);
			L("tunnel: bad record from the bridge (%u bytes) - dropped what was in the pipe", n);
			continue;
		}
		if (read_full(fd, buf, n)) { sleep(1); continue; }
		void *d = mk(NULL, buf, n);
		int32_t st = -1;
		int had_session = 0;
		double took = 0;
		pthread_mutex_lock(&g_sess_mu);
		if (g_session) {
			had_session = 1;
			double t0 = mono_ms();
			st = d ? send(g_session, d, NULL, NULL) : -1;
			took = mono_ms() - t0;
		}
		pthread_mutex_unlock(&g_sess_mu);
		note_send_time("SendiAPMessage", took);
		if (d) rel(d);
		if (!had_session) {
			L("tunnel: %u bytes from the bridge with no session - dropped", n);
			continue;
		}
		g_tun_out++;
		if (st != 0) g_tun_fail++;
		if (g_tun_out <= 3 || (st != 0 && g_tun_fail <= 5) || g_tun_out % 500 == 0)
			L("tunnel: -> phone %u bytes (SendiAPMessage %d; %lu out, %lu failed, %lu in)", n, st, g_tun_out, g_tun_fail, g_tun_in);
	}
}

/* Under g_tun_mu. Without the FIFOs (the bridge makes them) it is tried again, at most every 2 s. */
static void tun_open(void)
{
	static double tried_ms;
	static int told;
	double now = mono_ms();
	if (tried_ms > 0 && now - tried_ms < 2000.0) return;
	tried_ms = now;
	int up = open(TUN_UP, O_RDWR | O_NONBLOCK | O_CLOEXEC), down = up >= 0 ? open(TUN_DOWN, O_RDWR | O_CLOEXEC) : -1;
	pthread_t t;
	if (up < 0 || down < 0) {
		if (up >= 0) close(up);
		if (!told++) L("tunnel: no FIFOs at %s (errno %d) - iAP2 inside the session off until they are there", TUN_UP, errno);
		return;
	}
	if (pthread_create(&t, NULL, tun_down_thread, (void *)(intptr_t)down) != 0) {
		close(up), close(down);
		L("tunnel: thread failed - off");
		return;
	}
	pthread_detach(t);
	g_tun_up = up;
	L("tunnel: FIFOs open - iAP2 inside the CarPlay session on");
}

static size_t g_tun_owed;	/* under g_tun_mu: bytes of a cut-off record that are still to come */

/* phone/session -> bridge; never blocks the AirPlay thread for long */
static int tun_send(uint8_t kind, const void *data, uint32_t n)
{
	pthread_mutex_lock(&g_tun_mu);
	if (g_tun_up < 0) {
		static const unsigned char start_rec[5] = {1, 0, 0, 0, 0};
		tun_open();
		/* opened in the middle of a session: the bridge has not seen its start */
		if (g_tun_up >= 0 && kind == 2) (void)!write(g_tun_up, start_rec, sizeof start_rec);
	}
	int have = g_tun_up >= 0;
	pthread_mutex_unlock(&g_tun_mu);
	if (!have) return -1;
	unsigned char h[5] = {kind, (unsigned char)(n >> 24), (unsigned char)(n >> 16), (unsigned char)(n >> 8), (unsigned char)n};
	const unsigned char *parts[2] = {h, data};
	size_t lens[2] = {5, n};
	int ok = 0, waited = 0;
	pthread_mutex_lock(&g_tun_mu);
	/* The end of a record that was cut off when the bridge did not read: the bridge still counts on these bytes
	 * and would take the next record for them. The iAP2 checksum rejects that packet. */
	while (g_tun_owed > 0 && waited < 1000) {
		static const unsigned char zero[512];
		ssize_t w = write(g_tun_up, zero, g_tun_owed < sizeof zero ? g_tun_owed : sizeof zero);
		if (w > 0) { g_tun_owed -= (size_t)w; continue; }
		if (w < 0 && errno != EAGAIN && errno != EINTR) { waited = 1000; break; }
		struct pollfd pf = {g_tun_up, POLLOUT, 0};
		poll(&pf, 1, 50), waited += 50;
	}
	size_t sent = 0;
	for (int i = 0; i < 2 && waited < 1000; i++) {
		size_t off = 0;
		while (off < lens[i] && waited < 1000) {
			ssize_t w = write(g_tun_up, parts[i] + off, lens[i] - off);
			if (w > 0) { off += (size_t)w; sent += (size_t)w; continue; }
			if (w < 0 && errno != EAGAIN && errno != EINTR) { waited = 1000; break; }
			struct pollfd pf = {g_tun_up, POLLOUT, 0};
			poll(&pf, 1, 50), waited += 50;
		}
		ok = off == lens[i];
	}
	if (sent > 0 && sent < lens[0] + lens[1]) g_tun_owed = lens[0] + lens[1] - sent;
	if (sent < lens[0] + lens[1]) ok = 0;
	pthread_mutex_unlock(&g_tun_mu);
	if (!ok) L("tunnel: bridge not reading - %u bytes (kind %u) lost", n, kind);
	return ok ? 0 : -1;
}

static int is_session_data(const void *params, const unsigned char **p, long *n)
{
	static const void *k_data;
	const void *(*get)(const void *, const void *) = (const void *(*)(const void *, const void *))dlsym(RTLD_DEFAULT, "CFDictionaryGetValue");
	unsigned long (*tid)(const void *) = (unsigned long (*)(const void *))dlsym(RTLD_DEFAULT, "CFGetTypeID");
	unsigned long (*dtid)(void) = (unsigned long (*)(void))dlsym(RTLD_DEFAULT, "CFDataGetTypeID");
	long (*len)(const void *) = (long (*)(const void *))dlsym(RTLD_DEFAULT, "CFDataGetLength");
	const unsigned char *(*ptr)(const void *) = (const unsigned char *(*)(const void *))dlsym(RTLD_DEFAULT, "CFDataGetBytePtr");
	if (!k_data) k_data = cfkey("data");
	if (!params || !k_data || !get || !tid || !dtid || !len || !ptr) return 0;
	const void *d = get(params, k_data);
	if (!d || tid(d) != dtid()) return 0;
	*p = ptr(d), *n = len(d);
	return *n >= 0;
}

typedef const void *(*SessCopyPropFn)(void *session, uint32_t flags, const void *prop, void *qual, int32_t *out_err);
typedef uint8_t (*CFNumValFn)(const void *num, long type, void *out);
static SessCopyPropFn g_sess_copy_prop;
static CFNumValFn g_cf_num_val;
static void (*g_cf_rel)(const void *);
static const void *g_k_tt;
static pthread_once_t g_tt_once = PTHREAD_ONCE_INIT;

static void init_sess_tt(void)
{
	g_sess_copy_prop = (SessCopyPropFn)dlsym(RTLD_DEFAULT, "AirPlayReceiverSessionCopyProperty");
	g_cf_num_val = (CFNumValFn)dlsym(RTLD_DEFAULT, "CFNumberGetValue");
	g_cf_rel = (void (*)(const void *))dlsym(RTLD_DEFAULT, "CFRelease");
	g_k_tt = cfkey("transportType");
}

/* AirPlay NetTransportType (libAirPlay AirPlayReceiverSessionSendiAPMessage): WiFi=0x02, BTLE=0x20,
 * WiFiDirect=0x40 are wireless; USB=0x08, Ethernet=0x01, Direct=0x10 are wired.
 * Fail-closed (return 0) whenever transportType cannot be verified so wired sessions are never hijacked. */
static int session_is_wireless(void *session)
{
	static int logged_fail;
	if (!session) {
		if (!__atomic_exchange_n(&logged_fail, 1, __ATOMIC_ACQ_REL))
			L("session_is_wireless: fail-closed (NULL session)");
		return 0;
	}
	pthread_once(&g_tt_once, init_sess_tt);
	if (!g_sess_copy_prop || !g_cf_num_val || !g_cf_rel || !g_k_tt) {
		if (!__atomic_exchange_n(&logged_fail, 1, __ATOMIC_ACQ_REL))
			L("session_is_wireless: fail-closed (CopyProperty/CF symbols missing)");
		return 0;
	}
	int32_t err = 0;
	const void *v = g_sess_copy_prop(session, 0, g_k_tt, NULL, &err);
	if (!v) {
		if (!__atomic_exchange_n(&logged_fail, 1, __ATOMIC_ACQ_REL))
			L("session_is_wireless: fail-closed (transportType unavailable, err=%d)", (int)err);
		return 0;
	}
	int32_t tt = 0;
	int ok = (err == 0) && g_cf_num_val(v, 3 /* kCFNumberSInt32Type */, &tt) != 0;
	g_cf_rel(v);
	if (!ok) {
		if (!__atomic_exchange_n(&logged_fail, 1, __ATOMIC_ACQ_REL))
			L("session_is_wireless: fail-closed (transportType non-integer, err=%d)", (int)err);
		return 0;
	}
	return tt == 0x02 || tt == 0x20 || tt == 0x40;
}

static void cpaac_reset_screen_take_state(void);

/* returns 1 if the command was ours (iAPSendMessage carried to the bridge) */
static int session_command(void *session, const void *cmd, const void *params, const char *via)
{
	static pthread_mutex_t seen_mu = PTHREAD_MUTEX_INITIALIZER;
	static char seen[24][32];
	static int nseen;
	char nbuf[64];
	const char *name = cfstr_read(cmd, nbuf, sizeof nbuf);
	if (!name) return 0;
	int log_cmd = 0;
	pthread_mutex_lock(&seen_mu);
	int known = 0;
	for (int i = 0; i < nseen; i++) known |= strcmp(seen[i], name) == 0;
	if (!known && nseen < 24) {
		snprintf(seen[nseen++], sizeof seen[0], "%s", name);
		log_cmd = 1;
	}
	pthread_mutex_unlock(&seen_mu);
	if (log_cmd) L("session command \"%s\" (via %s)", name, via);
	if (disabled()) return 0;
	/* #256: observe repeated requests even after the command-name log fills up.
	 * Leave the reply to the SDK. None of these names are confirmed on these receivers. */
	if (!strcmp(name, "startVoiceTrigger") || !strcmp(name, "stopVoiceTrigger") ||
	    !strcmp(name, "enhancedSiriParameters")) {
		if (access(MIC_TRACE_FLAG, F_OK) == 0 && session_is_wireless(session))
			L("mic-trace: %s via %s (passed through)", name, via);
		return 0;
	}
	if (strcmp(name, "startSession") == 0) {
		fp_confirmed();
		if (!session_is_wireless(session)) {
			mark_wired_session(session, 1);
			L("tunnel: wired session %p - leaving iAP2 to USB", session);
			return 0;
		}
		clear_wired_session(NULL, "wireless startSession");
		(void)aaw_force_disconnect();
		long cm_now = 0;
		corners_cfg(&cm_now, NULL, NULL);
		pthread_mutex_lock(&g_sess_mu);
		if (g_session != session) g_session_no++;
		g_session = session;
		__atomic_store_n(&g_session_wireless, 1, __ATOMIC_RELEASE);
		g_torn_session = NULL;
		if (g_setup_session != session || g_setup_start_ms <= 0.0) {
			g_setup_session = session;
			g_setup_pairing = pairing_now();
			g_setup_start_ms = mono_ms();
			g_setup_was_ultra = ultra_effective() || apps_effective();
			g_setup_was_corners = (!g_setup_was_ultra && cm_now != 0);
			g_setup_was_vs_dock = (vs_effective() || dock_edge() >= 0);
		}
		pthread_mutex_unlock(&g_sess_mu);
		cpaac_reset_screen_take_state();
		tun_send(1, NULL, 0);
		maybe_schedule_resize_reconnect(__atomic_load_n(&g_cp_priv, __ATOMIC_ACQUIRE), session, "startSession", 0);
		return 0;
	}
	if (strcmp(name, "iAPSendMessage") != 0) return 0;
	if (!session_is_wireless(session)) return 0;
	const unsigned char *p;
	long n;
	if (!is_session_data(params, &p, &n)) {
		L("tunnel: iAPSendMessage without a data blob - passed on");
		return 0;
	}
	int torn = 0;
	pthread_mutex_lock(&g_sess_mu);
	if (session && session == g_torn_session) {
		torn = 1;
	} else if (!g_session) {
		if (g_session != session) g_session_no++;
		g_session = session;
		__atomic_store_n(&g_session_wireless, 1, __ATOMIC_RELEASE);
	}
	pthread_mutex_unlock(&g_sess_mu);
	if (torn) return 0;
	if (tun_send(2, p, (uint32_t)n) != 0) return 0;
	if (++g_tun_in <= 3 || g_tun_in % 500 == 0) L("tunnel: <- phone %ld bytes (%lu in)", n, g_tun_in);
	return 1;
}

EXPORT int32_t AirPlayReceiverSessionControl(void *session, uint32_t flags, const void *cmd, const void *qual, const void *params, void **out)
{
	static SessCtlFn real;
	if (!real) real = (SessCtlFn)next("AirPlayReceiverSessionControl");
	if (session_command(session, cmd, params, "SessionControl")) return 0;
	return real ? real(session, flags, cmd, qual, params, out) : ERR_PARAM;
}

EXPORT int32_t AirPlayReceiverSessionPlatformControl(void *session, uint32_t flags, const void *cmd, const void *qual, const void *params, void **out)
{
	static SessCtlFn real;
	if (!real) real = (SessCtlFn)next("AirPlayReceiverSessionPlatformControl");
	if (session_command(session, cmd, params, "PlatformControl")) return 0;
	return real ? real(session, flags, cmd, qual, params, out) : ERR_PARAM;
}

typedef void (*SessTearDownFn)(void *session, const void *request, int32_t reason, uint8_t *out_done);
static int ds_shutdown_session(void *session);

static int teardown_has_streams(const void *request)
{
	if (!request) return 0;
	struct cfl c;
	if (!cfl_load(&c)) return 0;
	const void *s = cfl_get(&c, request, "streams");
	return s && c.tid(s) == c.atid() && c.count(s) > 0;
}

/* We end this session ourselves, so its end is not a failed start of Ultra or the corners. Under g_sess_mu. */
static void forget_setup(void *session)
{
	if (!session || session != g_setup_session) return;
	if (g_setup_start_ms > 0.0 && mono_ms() - g_setup_start_ms >= 8000.0)
		g_ultra_rapid_fails = g_corners_rapid_fails = g_vs_rapid_fails = 0;
	g_setup_session = NULL;
	g_setup_start_ms = 0.0;
}

static void end_tracked_session(void *session, const char *why)
{
	int ended = 0, had_setup = 0, rel_pairing = 0, never_started = 0;
	int is_finalize = (why && strcmp(why, "Finalize") == 0);
	double sstart = 0.0;
	int was_ultra = 0, was_corners = 0, was_vs_dock = 0;
	pthread_mutex_lock(&g_sess_mu);
	if (session && session == g_session) {
		g_session = NULL;
		__atomic_store_n(&g_session_wireless, 0, __ATOMIC_RELEASE);
		if (!is_finalize) g_torn_session = session;
		ended = 1;
	}
	if (is_finalize && (!session || g_torn_session == session)) {
		g_torn_session = NULL;
	}
	if (session && session == g_uisync_session) g_uisync_session = NULL;
	if (session && session == g_setup_session) {
		g_setup_session = NULL;
		sstart = g_setup_start_ms;
		g_setup_start_ms = 0.0;
		was_ultra = g_setup_was_ultra;
		was_corners = g_setup_was_corners;
		was_vs_dock = g_setup_was_vs_dock;
		had_setup = 1;
	}
	/* A phone that lost the Wi-Fi may be back before its old session ends here: what the new one has brought stays. */
	int next_setup = g_setup_session != NULL;
	if ((ended || had_setup || is_finalize) && g_session == NULL && !next_setup &&
	    (!g_setup_pairing || g_setup_pairing == pairing_now())) {
		rel_pairing = 1;
		g_setup_pairing = NULL;
	}
	if (!next_setup && (ended || had_setup || (is_finalize && g_session == NULL))) {
		__atomic_store_n(&g_sess_display_width, 0, __ATOMIC_RELEASE);
		if (!session || g_resize_sess == session || g_session == NULL)
			g_resize_sess = NULL;
	}
	never_started = had_setup && !ended && g_session == NULL;
	pthread_mutex_unlock(&g_sess_mu);
	if (session) clear_wired_session(session, why);
	int was_resize = (ended || had_setup) ? __atomic_exchange_n(&g_resize_reconnect, 0, __ATOMIC_ACQ_REL) : 0;
	if (ended || is_finalize) {
		__atomic_store_n(&g_playout_reset, 1, __ATOMIC_RELEASE);
	}
	if (rel_pairing) {
		release_pairing_session();
	}
	(void)ds_shutdown_session(session);
	if (!was_resize && had_setup && sstart > 0.0) {
		double dur = mono_ms() - sstart;
		if (dur < 8000.0) {
			/* When Ultra was active (`was_ultra == 1`), Square Corners was not applied to Ultra's displays
			 * (`was_corners == 0`), so step Ultra down in 2 rapid teardowns (~10 s) instead of wasting 2
			 * attempts on corners and exhausting iap2bt's BT_RETRY_MAX = 4 (#75). On non-Ultra sessions,
			 * opt-in Square Corners still steps down before Classic vehicleStateProtocol (#74). */
			if (was_ultra && !ultra_backoff_active()) {
				if (++g_ultra_rapid_fails >= 2) {
					__atomic_store_n(&g_ultra_backoff, 1, __ATOMIC_RELEASE);
					int bfd = open(ULTRA_BACKOFF_FLAG, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0644);
					if (bfd >= 0) {
						(void)fchmod(bfd, 0644);
						(void)fsetxattr(bfd, "security.SMACK64", "*", 1, 0);
						close(bfd);
						__atomic_store_n(&g_ultra_backoff_file_written, 1, __ATOMIC_RELEASE);
					}
					L("ultra: %d rapid teardowns (<8 s, last %.0f ms) - auto-falling back to Classic vehicleStateProtocol",
					  g_ultra_rapid_fails, dur);
				}
			} else if (was_corners && !__atomic_load_n(&g_corners_backoff, __ATOMIC_ACQUIRE)) {
				if (++g_corners_rapid_fails >= 2) {
					__atomic_store_n(&g_corners_backoff, 1, __ATOMIC_RELEASE);
					L("corners: %d rapid teardowns (<8 s, last %.0f ms) - auto-falling back to rounded corners",
					  g_corners_rapid_fails, dur);
				}
			} else if (was_vs_dock && !__atomic_load_n(&g_vs_backoff, __ATOMIC_ACQUIRE)) {
				if (++g_vs_rapid_fails >= 2) {
					__atomic_store_n(&g_vs_backoff, 1, __ATOMIC_RELEASE);
					__atomic_store_n(&g_corners_backoff, 1, __ATOMIC_RELEASE);
					L("session guard: %d rapid teardowns (<8 s, last %.0f ms) - auto-falling back to standard CarPlay display/features",
					  g_vs_rapid_fails, dur);
				}
			}
		} else {
			g_ultra_rapid_fails = 0;
			g_corners_rapid_fails = 0;
			g_vs_rapid_fails = 0;
			/* Two short sessions (a phone carried past the car, Wi-Fi flapping) must not cost the climate page
			 * and the dock until the next boot: after one that lasted, the next session has them again. Once:
			 * a phone they really break would fail again after every good session. */
			static int offered_again;
			if (dur >= 60000.0 && !offered_again && __atomic_exchange_n(&g_vs_backoff, 0, __ATOMIC_ACQ_REL)) {
				offered_again = 1;
				__atomic_store_n(&g_corners_backoff, 0, __ATOMIC_RELEASE);	/* set along with it */
				L("session guard: a session lasted %.0f s - climate and dock are offered again from the next one", dur / 1000.0);
			}
			/* The same for Ultra: a phone that was silent twice while it connected is not without Ultra until the
			 * next boot. Once; two short sessions bring Classic back as before (#75). Not when the phone is back
			 * already (its new key kept above): that connection has begun as Classic. */
			static int ultra_again;
			if (dur >= 60000.0 && !ultra_again && !was_ultra && rel_pairing && ultra_backoff_active()) {
				ultra_again = 1;
				__atomic_store_n(&g_ultra_backoff_file_written, 0, __ATOMIC_RELEASE);
				__atomic_store_n(&g_ultra_backoff, 0, __ATOMIC_RELEASE);
				(void)unlink(ULTRA_BACKOFF_FLAG);	/* last: iap2bt and iap2vs go by the file */
				L("ultra: a Classic session lasted %.0f s - Ultra is offered once more from the next one", dur / 1000.0);
			}
		}
	}
	if (ended) {
		cpaac_reset_screen_take_state();
		tun_send(3, NULL, 0);
		L("tunnel: session ended via %s (%lu in, %lu out, %lu failed)", why, g_tun_in, g_tun_out, g_tun_fail);
	} else if (never_started) {
		tun_send(4, NULL, 0);
		L("tunnel: session torn down during SETUP before startSession via %s", why);
	}
}

/* Clear g_session BEFORE libAirPlay's AirPlayReceiverSessionTearDown frees MirroredRingBuffer /
 * AirTunesClock / eventClient (e.g. on keepAlive timeout ~8 s after an abrupt Wi-Fi/stream drop),
 * preventing tun_down_thread (10 s EV 0xA101 heartbeat) from calling SendiAPMessage on a
 * half-torn-down session (signal 11). */
EXPORT void AirPlayReceiverSessionTearDown(void *session, const void *request, int32_t reason, uint8_t *out_done)
{
	static SessTearDownFn real;
	if (!real) real = (SessTearDownFn)next("AirPlayReceiverSessionTearDown");
	if (session && !teardown_has_streams(request)) {
		char why[48];
		snprintf(why, sizeof why, "TearDown (rtsp=%d, reason=%d)", request != NULL ? 1 : 0, (int)reason);
		end_tracked_session(session, why);
	}
	if (real) real(session, request, reason, out_done);
}

EXPORT void AirPlayReceiverSessionPlatformFinalize(void *session)
{
	static SessFinFn real;
	if (!real) real = (SessFinFn)next("AirPlayReceiverSessionPlatformFinalize");
	if (session) {
		end_tracked_session(session, "Finalize");
	}
	if (real) real(session);
}

/* ---- two fingers in CarPlay (ioniqApp#131), only with MULTITOUCH_FLAG ----
 * AppProjection describes the touchscreen to the phone as a pen with one tip and sends 5 bytes for it: tip, x, y.
 * With the flag the phone gets a touchscreen with two fingers instead, and what AppProjection sends goes out as
 * finger 1. Finger 2 comes from Qt's own touch events, which AppProjection gets but does not use for CarPlay.
 * Everything AppProjection does stays as it is; when anything looks different from what is expected here, the phone
 * keeps the stock description. The phone reads it when it connects, so the flag counts from the next connection. */
#define MULTITOUCH_FLAG "/rw_data/om/iap2/multitouch"
#define MT_REPORT 12	/* per finger: number, down, x, y */
#define MT_LAG 150	/* px that AppProjection may be behind Qt */
struct mt_finger { int id, down, x, y, px, py; };	/* px, py: where it went down */
static struct {
	pthread_mutex_t mu;	/* also held while sending, so that reports leave in order; after g_sess_mu */
	int on;			/* the phone was told about two fingers on device `dev` */
	uint32_t dev;
	int max_x, max_y;
	struct mt_finger first, second;	/* in Qt's coordinates of the whole screen; id -1 = none */
	int tip, x, y;		/* finger 1 as AppProjection sent it last */
	int fits, off_x, off_y;	/* from Qt's coordinates to the phone's: learned at every touch */
	int seen, missed, failed;
	int told_down;		/* finger 2 is down for the phone */
	int tx, ty;
	unsigned long gestures;
} g_mt = { .mu = PTHREAD_MUTEX_INITIALIZER, .first = { .id = -1 }, .second = { .id = -1 } };

/* The largest x and y of a stock touchscreen description whose report is 1 bit + 7 bits + 16 bits x + 16 bits y */
static int mt_stock_size(const uint8_t *d, size_t len, int *max_x, int *max_y)
{
	int page = 0, max = 0, size = 0, count = 0, bits = 0, touch = 0, tip = -1, x = -1, y = -1, usage[4], n = 0;
	for (size_t i = 0; i < len;) {
		int item = d[i] & 0xfc, bytes = (d[i] & 3) == 3 ? 4 : d[i] & 3;
		uint32_t v = 0;
		if (i + 1 + (size_t)bytes > len) return 0;
		for (int b = 0; b < bytes; b++) v |= (uint32_t)d[i + 1 + (size_t)b] << (8 * b);
		i += 1 + (size_t)bytes;
		switch (item) {
		case 0x04: page = (int)v; break;
		case 0x24: max = (int)v; break;
		case 0x74: size = (int)v; break;
		case 0x94: count = (int)v; break;
		case 0x84: return 0;		/* numbered reports: not the one we know */
		case 0x08:
			if (page == 0x0d && v == 0x04) touch = 1;
			if (n < 4) usage[n++] = page << 16 | (int)v;
			break;
		case 0x80:
			if (size <= 0 || count <= 0 || size > 32 || count > 16) return 0;
			for (int k = 0; k < count; k++, bits += size) {
				int u = k < n ? usage[k] : 0;
				if ((u == 0x0d0042 || u == 0x0d0033) && size == 1) tip = bits;
				if (u == 0x010030 && size == 16) x = bits, *max_x = max;
				if (u == 0x010031 && size == 16) y = bits, *max_y = max;
			}
			n = 0;
			break;
		case 0xa0: case 0xc0: n = 0; break;
		}
	}
	return touch && tip == 0 && x == 8 && y == 24 && bits == 40 &&
	       *max_x >= 320 && *max_x <= 8192 && *max_y >= 200 && *max_y <= 8192;
}

static size_t mt_describe(uint8_t *out, int max_x, int max_y)
{
	const uint8_t finger[] = {
		0x05, 0x0d, 0x09, 0x22, 0xa1, 0x02,			/* Digitizers, Finger, Collection (Logical) */
		0x09, 0x38, 0x15, 0x00, 0x25, 0x01, 0x75, 0x08, 0x95, 0x01, 0x81, 0x02,	/* Transducer Index, 8 bits */
		0x09, 0x33, 0x75, 0x01, 0x81, 0x02,			/* Touch, 1 bit */
		0x95, 0x07, 0x81, 0x03,					/* 7 bits padding */
		0x05, 0x01, 0x75, 0x10, 0x95, 0x01,			/* Generic Desktop, 16 bits */
		0x26, (uint8_t)max_x, (uint8_t)(max_x >> 8), 0x09, 0x30, 0x81, 0x02,	/* X */
		0x26, (uint8_t)max_y, (uint8_t)(max_y >> 8), 0x09, 0x31, 0x81, 0x02,	/* Y */
		0xc0
	};
	const uint8_t head[] = { 0x05, 0x0d, 0x09, 0x04, 0xa1, 0x01 };	/* Digitizers, Touch Screen, Collection */
	size_t n = 0;
	memcpy(out, head, sizeof head), n += sizeof head;
	for (int i = 0; i < 2; i++) memcpy(out + n, finger, sizeof finger), n += sizeof finger;
	out[n++] = 0xc0;
	return n;
}

/* Qt 5.4's QWindowSystemInterface::TouchPoint and QList (public headers, x86-64) */
struct qt_touch_point {
	int id;
	double normal[2], area[4], pressure;	/* area: x, y, width, height on the whole screen */
	int state;
	float velocity[2];
	int flags;
	void *raw;
};
_Static_assert(offsetof(struct qt_touch_point, area) == 24 && offsetof(struct qt_touch_point, state) == 64 &&
	       sizeof(struct qt_touch_point) == 88, "Qt 5.4 TouchPoint");
struct qt_list { struct { int ref, alloc, begin, end; void *item[1]; } *d; };

/* Qt's own function, not ours. Without it nothing is hooked. */
static void *mt_qt_real(const char *name)
{
	static void *gui;
	if (!gui) gui = dlopen("libQt5Gui.so.5", RTLD_LAZY | RTLD_NOLOAD);
	return gui ? dlsym(gui, name) : NULL;
}

typedef int32_t (*MtSendFn)(void *, uint32_t, const void *, size_t);
#define MT_QT "_ZN22QWindowSystemInterface16handleTouchEventEP7QWindow"
#define MT_QT_REST "P12QTouchDeviceRK5QListINS_10TouchPointEE6QFlagsIN2Qt16KeyboardModifierEE"
EXPORT void _ZN22QWindowSystemInterface16handleTouchEventEP7QWindowmP12QTouchDeviceRK5QListINS_10TouchPointEE6QFlagsIN2Qt16KeyboardModifierEE(
	void *win, unsigned long time, void *dev, const struct qt_list *points, int mods);
EXPORT void _ZN22QWindowSystemInterface16handleTouchEventEP7QWindowP12QTouchDeviceRK5QListINS_10TouchPointEE6QFlagsIN2Qt16KeyboardModifierEE(
	void *win, void *dev, const struct qt_list *points, int mods);

/* What a loaded library calls in others. Two questions:
 * - Does the library that builds the description (`at` is an address in it) also send its reports through a call that
 *   we see? Else the phone would wait for two-finger reports and get stock ones: no touch at all.
 * - Who hands touch events to Qt? AppProjection may have loaded Qt before us, then the plain name does not lead here,
 *   so that call is pointed at our functions below. */
struct mt_walk { uintptr_t at, self; int found, hooked, qt; };
static int mt_walk_cb(struct dl_phdr_info *info, size_t size, void *arg)
{
	(void)size;
	struct mt_walk *w = arg;
	const ElfW(Dyn) *dyn = NULL;
	uintptr_t ro = 0, ro_end = 0;
	int caller = 0;
	for (int i = 0; i < info->dlpi_phnum; i++) {
		const ElfW(Phdr) *p = &info->dlpi_phdr[i];
		uintptr_t from = info->dlpi_addr + p->p_vaddr, to = from + p->p_memsz;
		if (p->p_type == PT_LOAD && w->self >= from && w->self < to) return 0;
		if (p->p_type == PT_LOAD && w->at >= from && w->at < to) caller = 1;
		if (p->p_type == PT_DYNAMIC) dyn = (const ElfW(Dyn) *)from;
		if (p->p_type == PT_GNU_RELRO) ro = from, ro_end = to;
	}
	const char *name = info->dlpi_name ? info->dlpi_name : "";
	if (!dyn || strstr(name, "vdso") || strstr(name, "libQt5Gui")) return 0;
	const ElfW(Rela) *rel[2] = { NULL, NULL };
	const ElfW(Sym) *sym = NULL;
	const char *str = NULL;
	size_t len[2] = { 0, 0 };
	for (; dyn->d_tag != DT_NULL; dyn++) {
		uintptr_t p = dyn->d_un.d_ptr;
		if (p < info->dlpi_addr) p += info->dlpi_addr;
		if (dyn->d_tag == DT_JMPREL) rel[0] = (const void *)p;
		else if (dyn->d_tag == DT_PLTRELSZ) len[0] = dyn->d_un.d_val;
		else if (dyn->d_tag == DT_RELA) rel[1] = (const void *)p;
		else if (dyn->d_tag == DT_RELASZ) len[1] = dyn->d_un.d_val;
		else if (dyn->d_tag == DT_SYMTAB) sym = (const void *)p;
		else if (dyn->d_tag == DT_STRTAB) str = (const char *)p;
	}
	long page = sysconf(_SC_PAGESIZE);
	for (int t = 0; sym && str && t < 2; t++)
		for (size_t i = 0; rel[t] && i < len[t] / sizeof *rel[t]; i++) {
			unsigned type = (unsigned)ELF64_R_TYPE(rel[t][i].r_info);
			if (type != R_X86_64_JUMP_SLOT && type != R_X86_64_GLOB_DAT) continue;
			const char *s = str + sym[ELF64_R_SYM(rel[t][i].r_info)].st_name;
			if (caller && strcmp(s, "AirPlayReceiverSessionSendHIDReport") == 0) w->found = 1;
			void *ours = strcmp(s, MT_QT "m" MT_QT_REST) == 0
				? (void *)_ZN22QWindowSystemInterface16handleTouchEventEP7QWindowmP12QTouchDeviceRK5QListINS_10TouchPointEE6QFlagsIN2Qt16KeyboardModifierEE
				: strcmp(s, MT_QT MT_QT_REST) == 0
				? (void *)_ZN22QWindowSystemInterface16handleTouchEventEP7QWindowP12QTouchDeviceRK5QListINS_10TouchPointEE6QFlagsIN2Qt16KeyboardModifierEE
				: NULL;
			if (!ours || !w->qt) continue;
			void **slot = (void **)(info->dlpi_addr + rel[t][i].r_offset);
			uintptr_t from = (uintptr_t)slot & ~(uintptr_t)(page - 1);
			if (*slot != ours) {
				if (mprotect((void *)from, (size_t)page, PROT_READ | PROT_WRITE) != 0) continue;
				__atomic_store_n(slot, ours, __ATOMIC_RELEASE);
				if ((uintptr_t)slot >= ro && (uintptr_t)slot < ro_end && from + (uintptr_t)page <= ro_end)
					(void)mprotect((void *)from, (size_t)page, PROT_READ);
			}
			w->hooked++;
		}
	return 0;
}

/* Called for every HID device of /info. Returns the length of the description to use instead, 0 = the stock one. */
static size_t mt_offer(uint32_t dev, const uint8_t *desc, size_t len, int wireless, const void *caller, uint8_t *out)
{
	int mx = 0, my = 0;
	if (!desc || len < 8 || desc[0] != 0x05 || desc[1] != 0x0d) return 0;	/* not a touchscreen */
	pthread_mutex_lock(&g_mt.mu);
	int before = g_mt.on;
	g_mt.on = 0;
	if (wireless && !g_mt.failed && access(MULTITOUCH_FLAG, F_OK) == 0) {
		/* looked up before the walk: dlopen() inside dl_iterate_phdr() can lock up with another thread's */
		int qt = mt_qt_real(MT_QT MT_QT_REST) && mt_qt_real(MT_QT "m" MT_QT_REST);
		struct mt_walk w = { (uintptr_t)caller, (uintptr_t)mt_offer, 0, 0, qt };
		if (!mt_stock_size(desc, len, &mx, &my)) {
			char hex[2 * 64 + 1] = "";
			for (size_t i = 0; i < len && i < 64; i++) snprintf(hex + 2 * i, 3, "%02x", desc[i]);
			L("multitouch: unknown touchscreen description (%zu bytes: %s) - one finger as before", len, hex);
		} else if (dl_iterate_phdr(mt_walk_cb, &w), !w.found) {
			L("multitouch: the touch reports are not sent through a call that can be seen - one finger as before");
		} else if (!w.hooked) {
			L("multitouch: nobody hands touch events to Qt - one finger as before");
		} else {
			g_mt.on = 1;
			g_mt.dev = dev;
			g_mt.max_x = mx, g_mt.max_y = my;
			g_mt.fits = g_mt.tip = g_mt.told_down = g_mt.seen = g_mt.missed = 0;
			if (!before) L("multitouch: the phone is told about two fingers, %d x %d, device %u", mx, my, (unsigned)dev);
		}
	}
	size_t n = g_mt.on ? mt_describe(out, mx, my) : 0;
	pthread_mutex_unlock(&g_mt.mu);
	return n;
}

static int mt_clamp(int v, int max) { return v < 0 ? 0 : v > max ? max : v; }

/* under g_mt.mu */
static void mt_report(uint8_t r[MT_REPORT])
{
	int down = g_mt.second.down && g_mt.fits && (g_mt.tip || g_mt.told_down);
	if (down) {
		g_mt.tx = mt_clamp(g_mt.second.x + g_mt.off_x, g_mt.max_x);
		g_mt.ty = mt_clamp(g_mt.second.y + g_mt.off_y, g_mt.max_y);
		if (!g_mt.told_down && ++g_mt.gestures <= 5)
			L("multitouch: two fingers #%lu, %d,%d and %d,%d", g_mt.gestures, g_mt.x, g_mt.y, g_mt.tx, g_mt.ty);
	}
	g_mt.told_down = down;
	const int v[2][3] = { { g_mt.tip, g_mt.x, g_mt.y }, { down, g_mt.tx, g_mt.ty } };
	for (int i = 0; i < 2; i++) {
		uint8_t *f = r + 6 * i;
		f[0] = (uint8_t)i, f[1] = (uint8_t)v[i][0];
		f[2] = (uint8_t)v[i][1], f[3] = (uint8_t)(v[i][1] >> 8);
		f[4] = (uint8_t)v[i][2], f[5] = (uint8_t)(v[i][2] >> 8);
	}
}

/* A report of AppProjection for the touchscreen, under g_mt.mu */
static void mt_stock_report(const uint8_t *p, uint8_t r[MT_REPORT])
{
	int tip = p[0] & 1, x = p[1] | p[2] << 8, y = p[3] | p[4] << 8;
	g_mt.seen = 1;
	if (tip && !g_mt.tip) {	/* where is that on the screen? Split screen and the dock move the picture */
		g_mt.fits = g_mt.first.id >= 0;
		g_mt.off_x = x - g_mt.first.px, g_mt.off_y = y - g_mt.first.py;
	} else if (tip && g_mt.first.id >= 0 && (abs(x - g_mt.first.x - g_mt.off_x) > MT_LAG || abs(y - g_mt.first.y - g_mt.off_y) > MT_LAG)) {
		g_mt.fits = 0;	/* another scale than ours: finger 2 would be in the wrong place */
	}
	g_mt.tip = tip, g_mt.x = x, g_mt.y = y;
	mt_report(r);
}

EXPORT int32_t AirPlayReceiverSessionSendHIDReport(void *session, uint32_t dev, const void *report, size_t len)
{
	static MtSendFn real;
	if (!real) real = (MtSendFn)next("AirPlayReceiverSessionSendHIDReport");
	if (!real) return ERR_PARAM;
	pthread_mutex_lock(&g_mt.mu);
	if (g_mt.on && dev == g_mt.dev && report && len == 5) {
		uint8_t r[MT_REPORT];
		mt_stock_report(report, r);
		int32_t rc = real(session, dev, r, sizeof r);
		pthread_mutex_unlock(&g_mt.mu);
		return rc;
	}
	pthread_mutex_unlock(&g_mt.mu);
	return real(session, dev, report, len);
}

/* One finger of a touch event, under g_mt.mu. state: 1 = pressed, 2 = moved, 4 = still there, 8 = lifted. Qt makes
 * the mouse that AppProjection follows from the first finger that goes down while none is followed. Returns 1 when
 * finger 2 has changed. */
static int mt_finger(int id, int state, double fx, double fy)
{
	int x = (int)(fx + 0.5), y = (int)(fy + 0.5);
	if (state == 1) {
		if (g_mt.first.id == id) g_mt.first.id = -1;
		if (g_mt.first.id < 0) {
			if (g_mt.second.id == id) g_mt.second = (struct mt_finger){ .id = -1 };
			g_mt.first = (struct mt_finger){ id, 1, x, y, x, y };
			return 0;
		}
		if (g_mt.second.id >= 0 && g_mt.second.id != id) return 0;	/* a third one */
		g_mt.second = (struct mt_finger){ id, 1, x, y, x, y };
		return 1;
	}
	struct mt_finger *f = g_mt.first.id == id ? &g_mt.first : g_mt.second.id == id ? &g_mt.second : NULL;
	if (!f) return 0;
	int moved = f->x != x || f->y != y;
	if (state == 8) {
		*f = (struct mt_finger){ .id = -1 };
		return f == &g_mt.second;
	}
	if (state != 2) return 0;
	f->x = x, f->y = y;
	return moved && f == &g_mt.second;
}

static void *mt_give_up(void *arg)
{
	(void)arg;
	(void)cpaac_teardown_wireless_session();
	return NULL;
}

static void mt_qt_event(const struct qt_list *list)
{
	if (!__atomic_load_n(&g_mt.on, __ATOMIC_ACQUIRE) || !list || !list->d) return;
	int n = list->d->end - list->d->begin, changed = 0, lost = 0;
	if (list->d->begin < 0 || n <= 0 || n > 20) return;
	void *priv = __atomic_load_n(&g_cp_priv, __ATOMIC_ACQUIRE);
	int front = priv && *(const int32_t *)((const unsigned char *)priv + 0x1f0) == 1;
	pthread_mutex_lock(&g_sess_mu);
	pthread_mutex_lock(&g_mt.mu);
	/* Every event names all fingers. One that is missing was taken away without "lifted" (the car can cancel a touch). */
	int have1 = 0, have2 = 0;
	for (int i = 0; i < n; i++) {
		const struct qt_touch_point *p = list->d->item[list->d->begin + i];
		if (p && p->id == g_mt.first.id) have1 = 1;
		if (p && p->id == g_mt.second.id) have2 = 1;
	}
	if (!have1) g_mt.first = (struct mt_finger){ .id = -1 };
	if (!have2 && g_mt.second.id >= 0) g_mt.second = (struct mt_finger){ .id = -1 }, changed = 1;
	for (int i = 0; i < n; i++) {
		const struct qt_touch_point *p = list->d->item[list->d->begin + i];
		if (!p) continue;
		if (p->state == 1 && front && !g_mt.seen && ++g_mt.missed == 6) lost = 1;
		changed |= mt_finger(p->id, p->state, p->area[0] + p->area[2] / 2, p->area[1] + p->area[3] / 2);
	}
	static MtSendFn real;
	if (!real) real = (MtSendFn)next("AirPlayReceiverSessionSendHIDReport");
	if (changed && g_mt.on && g_mt.seen && real && g_session && session_is_wireless(g_session) &&
	    (g_mt.told_down || (g_mt.tip && g_mt.second.down))) {
		uint8_t r[MT_REPORT];
		mt_report(r);
		(void)real(g_session, g_mt.dev, r, sizeof r);
	}
	if (lost && g_session && session_is_wireless(g_session)) {	/* no touch at all: back to the stock description */
		pthread_t t;
		g_mt.failed = 1;
		L("multitouch: 6 touches in CarPlay and no report from AppProjection - off until the next start, connecting again");
		if (pthread_create(&t, NULL, mt_give_up, NULL) == 0) pthread_detach(t);
	}
	pthread_mutex_unlock(&g_mt.mu);
	pthread_mutex_unlock(&g_sess_mu);
}

/* QWindowSystemInterface::handleTouchEvent(QWindow *, [ulong time,] QTouchDevice *, const QList<TouchPoint> &,
 * Qt::KeyboardModifiers). The one without a time may call the other one. Use pthread_key_t instead of __thread
 * so -nostdlib -Wl,--no-undefined builds against unit/libs/ never emit an undefined __tls_get_addr reference. */
static pthread_once_t mt_qt_once = PTHREAD_ONCE_INIT;
static pthread_key_t mt_qt_key;
static int mt_qt_key_ok;
static void mt_qt_key_init(void) { mt_qt_key_ok = (pthread_key_create(&mt_qt_key, NULL) == 0); }
static uintptr_t mt_in_qt_get(void)
{
	pthread_once(&mt_qt_once, mt_qt_key_init);
	return mt_qt_key_ok ? (uintptr_t)pthread_getspecific(mt_qt_key) : 0;
}
static void mt_in_qt_set(uintptr_t v)
{
	pthread_once(&mt_qt_once, mt_qt_key_init);
	if (mt_qt_key_ok) (void)pthread_setspecific(mt_qt_key, (const void *)v);
}
EXPORT void _ZN22QWindowSystemInterface16handleTouchEventEP7QWindowmP12QTouchDeviceRK5QListINS_10TouchPointEE6QFlagsIN2Qt16KeyboardModifierEE(
	void *win, unsigned long time, void *dev, const struct qt_list *points, int mods)
{
	static void (*real)(void *, unsigned long, void *, const struct qt_list *, int);
	if (!real) real = (void (*)(void *, unsigned long, void *, const struct qt_list *, int))mt_qt_real(__func__);
	if (!mt_in_qt_get()) mt_qt_event(points);
	if (real) real(win, time, dev, points, mods);
}
EXPORT void _ZN22QWindowSystemInterface16handleTouchEventEP7QWindowP12QTouchDeviceRK5QListINS_10TouchPointEE6QFlagsIN2Qt16KeyboardModifierEE(
	void *win, void *dev, const struct qt_list *points, int mods)
{
	static void (*real)(void *, void *, const struct qt_list *, int);
	if (!real) real = (void (*)(void *, void *, const struct qt_list *, int))mt_qt_real(__func__);
	mt_qt_event(points);
	uintptr_t d = mt_in_qt_get();
	mt_in_qt_set(d + 1);
	if (real) real(win, dev, points, mods);
	mt_in_qt_set(d);
}
/* ---- end of two fingers ---- */

/* ---- CarPlay first-tap RequestUI screen-take promotion (Issue #9) ----
 * When Wireless CarPlay connects while the head unit is still on the boot Safety Disclaimer
 * (APP_STANDBY), AppProjection initializes CarPlay in screen(accessory) (priv->currentModes.screen
 * at +0x1f0 == 2).
 * On the user's FIRST tap on the Home Screen CarPlay icon (CCarPlayCtrl::showWindowFG, reason=41,
 * m_enteredOnce==0), stock AppProjection calls CCarPlayCtrl::handleEventModes(13), which has an
 * OEM bug (`if (history->screen.type == 1 || history->screen.type == 2) return;` at 0xcb0d9) that
 * skips CarPlayAppFrameworkChangeModes(Screen=Untake) and calls CarPlayAppFrameworkRequestUI("")
 * while priv->currentModes.screen (+0x1f0) is still 2 (accessory). iOS ignores RequestUI until the
 * accessory untakes (relinquishes) the screen resource to the controller (type=2, "untake"),
 * causing ApplicationManager to freeze for 10 s and abort with
 * `ResponseHandler::rollbackTransition [1][11][110]` on the first tap.
 *
 * Note on libCarPlayAppFramework.so ABI (verified at CarPlayAppFrameworkChangeModes 0xe327..0xecb0
 * and updateScreenMode 0x6fec..0x7339):
 *   - CpFrameworkModeChanges (0x78 bytes): `screen` is at +0x00..+0x2F, `main_audio` is at +0x30..+0x5F!
 *   - AirPlayTransferType is from the Head Unit (Accessory)'s perspective:
 *       0 = NotApplicable (no change)
 *       1 = Take      (Head Unit takes resource away from CarPlay -> currentModes = 2 = accessory)
 *       2 = Untake    (Head Unit relinquishes resource to CarPlay -> currentModes = 1 = controller)
 *       3 = Borrow    (Head Unit borrows resource -> ++priv->screenBorrowCount at +0x1e8)
 *       4 = Unborrow  (Head Unit unborrows resource -> --priv->screenBorrowCount at +0x1e8)
 *
 * Fix: track CarPlayAppFrameworkChangeModes(screen.type == 2 || 4 vs 1 || 3) and, if AppProjection
 * invokes CarPlayAppFrameworkRequestUI while priv->currentModes.screen (+0x1f0) != 1 (controller),
 * priv->screenBorrowCount (+0x1e8) <= 0 (so we never interfere with an active camera/popup borrow),
 * and no recent Screen=Untake/Unborrow was sent, promote automatically with `mc.screen.type = 2`
 * (`kAirPlayTransferType_Untake`) while leaving `mc.main_audio.type = 0` (`NotApplicable`) so
 * CarPlay audio playback is never interrupted or surrendered to DAB/FM radio.
 * Opt-out: /run/iap2bt/cpaac.norequi_take. */
#define NOREQUI_TAKE_FLAG CPAAC_RUNDIR "/cpaac.norequi_take"

typedef struct {
	char    *_M_p;
	uint64_t _M_string_length;
	char     _M_local_buf[16];
} Cxx11EmptySsoString; /* 32 bytes: GCC libstdc++ std::__cxx11::basic_string<char> SSO */

typedef struct {
	int32_t             type;
	int32_t             priority;
	int32_t             take_constraint;
	int32_t             borrow_constraint;
	Cxx11EmptySsoString borrow_id;
} CpFrameworkResourceChange; /* 48 bytes (0x30) */

typedef struct {
	CpFrameworkResourceChange screen;      /* +0x00..+0x2F (0xe7ab: screen.borrowOrUnborrowBorrowID) */
	CpFrameworkResourceChange main_audio;  /* +0x30..+0x5F (0xe983: mainAudio.borrowOrUnborrowBorrowID) */
	int32_t                   speech;      /* +0x60 */
	int32_t                   phone_call;  /* +0x64 */
	int32_t                   turn_by_turn;/* +0x68 */
	int32_t                   _pad;        /* +0x6C */
	const char               *reason;      /* +0x70 */
} CpFrameworkModeChanges; /* 120 bytes (0x78), passed by invisible reference in %rsi */

typedef char CpModeChangesSizeCheck[(sizeof(CpFrameworkModeChanges) == 0x78) ? 1 : -1];
typedef char CpModeChangesScreenOffCheck[(__builtin_offsetof(CpFrameworkModeChanges, screen) == 0x00) ? 1 : -1];
typedef char CpModeChangesAudioOffCheck[(__builtin_offsetof(CpFrameworkModeChanges, main_audio) == 0x30) ? 1 : -1];
typedef char CpModeChangesReasonOffCheck[(__builtin_offsetof(CpFrameworkModeChanges, reason) == 0x70) ? 1 : -1];

typedef int32_t (*CpChangeModesFn)(void *priv, void *changes);
typedef int32_t (*CpRequestUIFn)(void *priv, const char *in_url);

static pthread_mutex_t g_mode_mu = PTHREAD_MUTEX_INITIALIZER;
static unsigned g_audio_takes;	/* how often the car has taken the main audio from the phone */
static void *g_untake_promoted_priv;
static int g_saw_screen_controller;
static double g_last_untake_or_requi_ms;
static int g_requi_skip_logged;
static int g_car_borrows;	/* screen borrows of the car since the phone connected that are still open */
static int g_screen;	/* SCR_PASSING = a camera or the start screen, which goes away without the driver */
enum { SCR_UNKNOWN, SCR_NORMAL, SCR_PASSING };
static double g_untake_sent_ms;	/* when AppProjection, or RequestUI for it, last gave the phone the screen */
static int64_t g_want_seen_ms;	/* when poll_screen_wanted() last saw a request for CarPlay, 0 = never */

static void cpaac_reset_screen_take_state(void)
{
	pthread_mutex_lock(&g_mode_mu);
	g_untake_promoted_priv = NULL;
	g_saw_screen_controller = 0;
	g_last_untake_or_requi_ms = 0.0;
	g_untake_sent_ms = 0.0;
	g_requi_skip_logged = 0;
	g_car_borrows = 0;
	pthread_mutex_unlock(&g_mode_mu);
}

/* "screen:" lines: who asks for the screen, in order. collect_logs.sh puts them in line with the taps and the
 * requests of ApplicationManager ("CarPlay requests in order"), so keep their wording in step with it. */
static const char *screen_owner(int32_t mode)
{
	return mode == 1 ? "phone" : mode == 2 ? "car" : "nobody";
}

/* About once a second, from cp_ctrl_thread */
static void poll_screen_owner(void)
{
	static int32_t seen;
	void *priv = __atomic_load_n(&g_cp_priv, __ATOMIC_ACQUIRE);
	if (!priv) return;
	int32_t cur = *(const int32_t *)((const unsigned char *)priv + 0x1f0);
	if (cur == seen) return;
	seen = cur;
	L("screen: now with the %s", screen_owner(cur));
}

EXPORT int32_t _Z30CarPlayAppFrameworkChangeModesP26CarPlayAppFrameworkPrivate30CarPlayAppFrameworkModeChanges(
	void *priv, void *changes)
{
	static CpChangeModesFn real;
	if (!real)
		real = (CpChangeModesFn)next("_Z30CarPlayAppFrameworkChangeModesP26CarPlayAppFrameworkPrivate30CarPlayAppFrameworkModeChanges");
	if (!real) return ERR_PARAM;
	int is_screen_release = 0;
	if (priv && changes && cpaac_dual_nav_enabled()) {
		CpFrameworkModeChanges *mc_mut = (CpFrameworkModeChanges *)changes;
		if (mc_mut->turn_by_turn == 1) {
			/* Issue #146 Dual Navigation: keep CarPlay navigation running when onboard AppNavi starts
			 * (verified libCarPlayAppFramework.so 0xea09..0xea1a: turn_by_turn=0 is NotApplicable, 1=True). */
			L("dual_nav: cleared CarPlay ChangeModes turn_by_turn=1 so phone nav stays active");
			mc_mut->turn_by_turn = 0;
		}
	}
	if (!disabled() && priv && changes) {
		const CpFrameworkModeChanges *mc = (const CpFrameworkModeChanges *)changes;
		int32_t cur_screen = *(const int32_t *)((const unsigned char *)priv + 0x1f0);
		static const char *const what[] = {"", "takes", "gives up", "borrows", "gives back"};
		if (mc->main_audio.type >= 1 && mc->main_audio.type <= 4)
			L("sound: the car %s the main audio", what[mc->main_audio.type]);
		if (mc->main_audio.type == 1) __atomic_add_fetch(&g_audio_takes, 1, __ATOMIC_ACQ_REL);
		if (mc->screen.type >= 1 && mc->screen.type <= 4)
			L("screen: the car %s the screen (it was with the %s)", what[mc->screen.type], screen_owner(cur_screen));
		if (mc->screen.type == 1 || mc->screen.type >= 3) {
			pthread_mutex_lock(&g_mode_mu);
			if (mc->screen.type == 1) g_car_borrows = 0;
			else if (mc->screen.type == 3) g_car_borrows++;
			else if (mc->screen.type == 4 && g_car_borrows > 0) g_car_borrows--;
			pthread_mutex_unlock(&g_mode_mu);
		}
		if (mc->screen.type == 2 || mc->screen.type == 4) {
			/* Screen=Untake (2) or Screen=Unborrow (4): releasing screen to CarPlay (controller) */
			is_screen_release = 1;
			double now = mono_ms();
			pthread_mutex_lock(&g_mode_mu);
			if (cur_screen == 1) g_saw_screen_controller = 1;
			g_untake_promoted_priv = priv;
			g_last_untake_or_requi_ms = now;
			g_untake_sent_ms = now;
			pthread_mutex_unlock(&g_mode_mu);
		} else if (mc->screen.type == 1 || mc->screen.type == 3) {
			/* Screen=Take (1) or Screen=Borrow (3): Head Unit taking/borrowing screen.
			 * Only re-arm one-shot RequestUI promotion if CarPlay actually reached screen=controller (1)
			 * before this Take/Borrow; a rollback Take after a 10 s ApplicationManager timeout while
			 * cur_screen stayed 2 (e.g. phone locked / awaiting "Use CarPlay?" pairing prompt, #74)
			 * must NOT re-arm promotion into an infinite 10.000 s rollbackTransition freeze loop. */
			pthread_mutex_lock(&g_mode_mu);
			if (cur_screen == 1) g_saw_screen_controller = 1;
			if (g_untake_promoted_priv == priv && g_saw_screen_controller) {
				g_untake_promoted_priv = NULL;
				g_saw_screen_controller = 0;
				g_requi_skip_logged = 0;
			}
			pthread_mutex_unlock(&g_mode_mu);
		}
	}
	int32_t rc = real(priv, changes);
	if (rc >= 0 && is_screen_release && !disabled() && priv) {
		__atomic_store_n(&g_cp_priv, priv, __ATOMIC_RELEASE);
		maybe_schedule_resize_reconnect(priv, NULL, "ChangeModes", 1);
	}
	return rc;
}

/* May this RequestUI be promoted? A driver who taps again should get a new try, but ApplicationManager gives up
 * 10.0 s after a request and AppProjection then calls RequestUI by itself: promoting that one starts the next
 * 10 s (#74). So never 8 to 11.5 s after a request that poll_screen_wanted() saw (up to a second late), and not
 * twice for one tap. Without the request log only the old rule is left: once, then after 15 s of quiet. */
static int may_promote(void *priv, double now, double last)
{
	double seen = (double)__atomic_load_n(&g_want_seen_ms, __ATOMIC_ACQUIRE);
	if (seen > 0.0 && now - seen >= 8000.0 && now - seen <= 11500.0) return 0;
	if (g_untake_promoted_priv != priv) return 1;
	return last > 0.0 && now - last >= (seen > 0.0 ? 1500.0 : 15000.0);
}

/* A borrow that nobody gives back. The start screen borrows the screen before the phone is there. If the phone then
 * connects while it is up, libCarPlayAppFramework counts that borrow (handleSessionCopyProperty 0x16958: count = 1),
 * the confirm screen borrows once more, and AppProjection gives back only one. Untake does not end a borrow, so the
 * phone gets the screen on paper only (screen accessory, permScreen controller) and sends no picture, until the car
 * takes the screen after its rollback 10 s later: a take ends all borrows, here and on the phone (IONIQ 5, 260128,
 * at each start where the phone was faster than Home). So do that take at once, with the values the car uses.
 * Only if every borrow since the phone connected was given back, and no camera or start screen is in front. */
static int leftover_borrow(int32_t count)	/* under g_mode_mu */
{
	return count > 0 && g_car_borrows == 0 && __atomic_load_n(&g_screen, __ATOMIC_ACQUIRE) != SCR_PASSING;
}

EXPORT int32_t _Z28CarPlayAppFrameworkRequestUIP26CarPlayAppFrameworkPrivatePKc(
	void *priv, const char *in_url)
{
	static CpRequestUIFn real;
	static CpChangeModesFn real_cm;
	if (!real)
		real = (CpRequestUIFn)next("_Z28CarPlayAppFrameworkRequestUIP26CarPlayAppFrameworkPrivatePKc");
	if (!real) return ERR_PARAM;
	if (!disabled() && priv)
		L("screen: the car asks the phone for its picture (the screen is with the %s)",
		  screen_owner(*(const int32_t *)((const unsigned char *)priv + 0x1f0)));

	if (!disabled() && priv && access(NOREQUI_TAKE_FLAG, F_OK) != 0) {
		void *sess = *(void * const *)((const unsigned char *)priv + 0x240);
		int32_t scr_borrow_cnt = *(const int32_t *)((const unsigned char *)priv + 0x1e8);
		int32_t cur_screen = *(const int32_t *)((const unsigned char *)priv + 0x1f0);
		int wireless = sess != NULL && session_is_wireless(sess);	/* takes g_sess_mu, so before g_mode_mu */
		double now = mono_ms();
		int need_untake = 0, need_take = 0, log_skip = 0;
		double since_ms = 0.0;
		pthread_mutex_lock(&g_mode_mu);
		double prev_ms = g_last_untake_or_requi_ms;
		g_last_untake_or_requi_ms = now;
		if (cur_screen == 1) {
			g_saw_screen_controller = 1;
			g_untake_promoted_priv = NULL;
			g_requi_skip_logged = 0;
		} else if (wireless && leftover_borrow(scr_borrow_cnt)) {
			need_take = 1;
		} else if (wireless && scr_borrow_cnt <= 0) {
			since_ms = (prev_ms > 0.0 && now >= prev_ms) ? (now - prev_ms) : 0.0;
			if (may_promote(priv, now, prev_ms)) {
				g_untake_promoted_priv = priv;
				g_untake_sent_ms = now;
				g_saw_screen_controller = 0;
				g_requi_skip_logged = 0;
				need_untake = 1;
			} else if (!g_requi_skip_logged) {
				g_requi_skip_logged = 1;
				log_skip = 1;
			}
		}
		pthread_mutex_unlock(&g_mode_mu);

		if ((need_untake || need_take) && !real_cm)
			real_cm = (CpChangeModesFn)next("_Z30CarPlayAppFrameworkChangeModesP26CarPlayAppFrameworkPrivate30CarPlayAppFrameworkModeChanges");
		if (need_take) {
			if (real_cm) {
				CpFrameworkModeChanges mc;
				memset(&mc, 0, sizeof mc);
				mc.screen.type = 1; /* kAirPlayTransferType_Take, as AppProjection sends it after a rollback */
				mc.screen.priority = 500;
				mc.screen.take_constraint = 500;
				mc.screen.borrow_constraint = 100;
				mc.screen.borrow_id._M_p = mc.screen.borrow_id._M_local_buf;
				mc.main_audio.borrow_id._M_p = mc.main_audio.borrow_id._M_local_buf;
				int32_t cm_rc = real_cm(priv, &mc);
				L("requestUI: %d borrow(s) of the screen left over from the start of the car - ended with ChangeModes(Screen=Take) -> %d",
				  (int)scr_borrow_cnt, (int)cm_rc);
			}
		} else if (need_untake) {
			if (real_cm) {
				CpFrameworkModeChanges mc;
				memset(&mc, 0, sizeof mc);
				mc.screen.type = 2; /* kAirPlayTransferType_Untake (release screen to CarPlay) */
				mc.screen.borrow_id._M_p = mc.screen.borrow_id._M_local_buf;
				mc.main_audio.borrow_id._M_p = mc.main_audio.borrow_id._M_local_buf;
				int32_t cm_rc = real_cm(priv, &mc);
				L("requestUI: screen mode=%d (not controller, borrows=%d) - promoted with ChangeModes(Screen=Untake) -> %d",
				  (int)cur_screen, (int)scr_borrow_cnt, (int)cm_rc);
			}
		} else if (log_skip) {
			L("requestUI: screen mode=%d (not controller) - skipped repeat Untake promotion (%.0f ms since last attempt; avoiding rollbackTransition loop)",
			  (int)cur_screen, since_ms);
		}
	}
	int32_t rc = real(priv, in_url);
	if (rc >= 0 && !disabled() && priv) {
		__atomic_store_n(&g_cp_priv, priv, __ATOMIC_RELEASE);
		maybe_schedule_resize_reconnect(priv, NULL, "RequestUI", 1);
	}
	return rc;
}

/* ---- the screen that nobody asked the phone for ----
 * The car can want CarPlay in front and get no picture. ApplicationManager then waits 10 s, ignores every tap
 * meanwhile, and goes back (rollbackTransition). Seen so far:
 *  - AppProjection never asks the phone. On a CN7 (260820) with the custom button (reason 316) right after a cold
 *    boot, showWindowFG only logs "getScreenAllowed == true"; the car asked again every 10 s, for minutes.
 *  - AppProjection asks, but the phone does not take the screen the first time (11.4 s until its stream).
 * ApplicationManager writes each request to its own log, so we follow that: when CarPlay (110) is wanted and the
 * phone has not got the screen, we do what a tap on the tile does: Screen=Untake and RequestUI, up to twice per
 * request. A request made within WANT_AUTO_MS of a rollback was made by the car and belongs to the same chain, any
 * other one starts a new chain, and so does the phone connecting.
 * The asking can itself cause the next request (#74), so in one chain it is done for the first WANT_CHAIN
 * requests (only the first if AppProjection asked), then for every third: a loop that we cause ends there,
 * and one that goes on without us still gets help. Opt-out: cpaac.norequi_take. */
#ifndef APPMGR_LOG
#define APPMGR_LOG "/log_data/backtrace/AppManager_info.txt"
#endif
#define WANT_AFTER_MS 700.0	/* AppProjection asks within a few ms, if it does */
#define WANT_AGAIN_MS 4000.0	/* the phone was asked, but has not taken the screen */
#define WANT_LATE_MS 9000.0	/* too late to ask, the car gives up at 10 s */
#define WANT_OLD_MS 11500.0
#define WANT_AUTO_MS 300	/* by the times in the log; seen: 14 to 76 ms */
#define WANT_TOLD_MS 8000.0	/* how long the screen says that the phone did not answer */
#define LEFT_MS 3000.0	/* the phone may still have the screen for a moment after the driver opened something else */
#define LOST_TOLD_MS 120000.0	/* a phone that is still there is back after 8 to 20 s, in a bad moment after 83 s */
#define OPENING_FILE CPAAC_RUNDIR "/cpaac.opening"
#define WANT_CHAIN 3

static struct {			/* only cp_ctrl_thread uses it */
	double since;		/* when the open request was seen, 0 = none */
	double rolled;		/* when the last one was given up, 0 = the chain is over */
	long rolled_at;		/* the same by the clock of the log, ms of the day */
	double asked;		/* when we asked for the open request, 0 = not yet */
	int asks;		/* how often we asked for it */
	int chain;		/* requests in this chain */
	int stock;		/* AppProjection asked the phone in this chain */
	int got;		/* the phone has had the screen for the open request */
	int blind;		/* given up although the phone had the screen: no picture came */
} g_want;
static double g_lost_ms;	/* the session ended while the phone had the screen, 0 = it did not, or that is over */
static struct {
	double had;	/* when the phone was last seen with the screen, 0 = the driver has left CarPlay since */
	double left;	/* when the driver opened something else during a session */
	int linked;	/* a wireless session was there at the last look */
	unsigned no;	/* and which one: had and left belong to it */
	int meant;	/* we ended the session ourselves, for example for Android Auto; under g_sess_mu */
} g_front;

/* A CarPlay page that IONIQ Tools asked for (a key set to Maps, Music, ...), see poll_requi() */
#define REQUI_FILE CPAAC_RUNDIR "/cpaac.requi"
#define REQUI_TTL_MS 15000.0
#define REQUI_SAME_MS 2000.0	/* a screen change this soon after the key belongs to the key */
static struct {			/* only cp_ctrl_thread uses it */
	int pending;
	double since;
	char url[24];
} g_requi;

enum { WANT_NONE, WANT_CARPLAY, WANT_HOME, WANT_CAMERA, WANT_START, WANT_OTHER, WANT_ROLLBACK };

static int want_line(const char *s)
{
	const char *p = strstr(s, "requestShow AppId[");
	if (!p) return strstr(s, "rollbackTransition [1][") ? WANT_ROLLBACK : WANT_NONE;
	if (!strstr(p, "display[1]")) return WANT_NONE;
	p = strstr(p, "][");
	if (!p) return WANT_NONE;
	long app = strtol(p + 2, NULL, 10);
	return app == 110 ? WANT_CARPLAY : app == 11 ? WANT_HOME : app == 12 || app == 25 ? WANT_CAMERA
	       : app == 10 ? WANT_START : WANT_OTHER;
}

/* "... | (2026-12-27)19:18:18.062 " -> ms of the day, -1 = no time in the line */
static long want_time(const char *s)
{
	int h, m, sec, ms;
	const char *p = strstr(s, "| (20");
	if (!p || !(p = strchr(p, ')')) || sscanf(p + 1, "%2d:%2d:%2d.%3d", &h, &m, &sec, &ms) != 4) return -1;
	return ((h * 60L + m) * 60 + sec) * 1000 + ms;
}

/* the same with the date, only good for comparing two lines */
static long long want_stamp(const char *s)
{
	int y, m, d;
	const char *p = strstr(s, "| (20");
	long at = want_time(s);
	if (at < 0 || sscanf(p + 3, "%4d-%2d-%2d", &y, &m, &d) != 3) return -1;
	return ((y * 12LL + m) * 31 + d) * 86400000LL + at;
}

/* The driver went to another screen: a page that still waits for the phone must not take it away (what the car shows
 * after a camera or the start screen is no choice of the driver). */
static void requi_screen(int e, double now)
{
	if (e == WANT_NONE || e == WANT_ROLLBACK) return;
	int passing = e == WANT_CAMERA || e == WANT_START;
	if (g_requi.pending && !passing && e != WANT_CARPLAY && g_screen == SCR_NORMAL && now - g_requi.since > REQUI_SAME_MS) {
		L("requi: the driver went to another screen - '%s' dropped", g_requi.url);
		g_requi.pending = 0;
	}
	__atomic_store_n(&g_screen, passing ? SCR_PASSING : SCR_NORMAL, __ATOMIC_RELEASE);
}

static void want_event(int e, double now, long at, int with_phone)
{
	requi_screen(e, now);
	if (e == WANT_START) e = WANT_OTHER;
	if (e == WANT_ROLLBACK) {
		if (g_want.chain > 0 && with_phone) g_want.blind = 1;
		g_want.since = 0;
		g_want.rolled = now;
		g_want.rolled_at = at;
	} else if (e == WANT_OTHER || e == WANT_HOME || e == WANT_CAMERA) {
		if (e == WANT_OTHER) g_lost_ms = 0;	/* Home is where the car goes when the session ends */
		if (e != WANT_CAMERA && g_front.linked) {	/* with a session it is the driver, Home too */
			g_front.had = 0;
			g_front.left = now;
		}
		memset(&g_want, 0, sizeof g_want);
	} else if (e == WANT_CARPLAY && g_want.since <= 0) {	/* repeated while one is open: the same one */
		g_front.left = 0;
		long gap = at >= 0 && g_want.rolled_at >= 0 ? (at - g_want.rolled_at + 86400000L) % 86400000L : 0;
		if (g_want.rolled <= 0 || gap > WANT_AUTO_MS || now - g_want.rolled > 2500.0) memset(&g_want, 0, sizeof g_want);
		g_want.chain++;
		g_want.since = now;
		g_want.asked = 0;
		g_want.asks = 0;
		g_want.got = 0;
		__atomic_store_n(&g_want_seen_ms, (int64_t)now, __ATOMIC_RELEASE);
	}
}

/* Takes in what was added to the log since the last call. Only full lines count. */
static void want_read(double now, int with_phone)
{
	static off_t pos = -1;
	static int logged;
	static long long seen = -1;	/* time of the last line that was read */
	static unsigned long long dev, ino;	/* which file that was, 0 = not known */
	int restarted = 0, other = 0;
	char buf[8192];
	int fd = open(APPMGR_LOG, O_RDONLY | O_CLOEXEC | O_NOFOLLOW);
	if (fd < 0) {
		if (!logged) L("screen watch: cannot open %s (errno=%d)", APPMGR_LOG, errno);
		logged = 1;
		return;
	}
	/* A new file under the same name may already be as long as the old one. The system call itself: the car's
	 * glibc 2.25 has no fstat() that a library built today could use. If it fails, only the length tells. */
	struct stat st;
	memset(&st, 0, sizeof st);
	if (syscall(SYS_fstat, fd, &st) == 0 && st.st_ino) {
		other = ino && ((unsigned long long)st.st_ino != ino || (unsigned long long)st.st_dev != dev);
		dev = (unsigned long long)st.st_dev;
		ino = (unsigned long long)st.st_ino;
	}
	off_t end = lseek(fd, 0, SEEK_END);
	if (end >= 0 && pos < 0) {	/* first call: only what comes now */
		L("screen watch: on");
		pos = end;
	} else if (end >= 0 && (other || end < pos)) {	/* a new file: it may start with a request already */
		restarted = 1;
		pos = 0;
	}
	if (end - pos > (off_t)sizeof buf - 1) pos = end - ((off_t)sizeof buf - 1);
	if (end > pos) {
		ssize_t n = pread(fd, buf, (size_t)(end - pos), pos);
		buf[n > 0 ? n : 0] = 0;
		for (ssize_t i = 0; i < n; i++) if (!buf[i]) buf[i] = ' ';
		long long from = seen;
		for (char *s = buf, *nl; (nl = strchr(s, '\n')); s = nl + 1) {
			*nl = 0;
			long at = want_time(s);
			long long stamp = want_stamp(s);
			/* of a new file only lines later than the last one read, not a copy of old ones */
			if (!restarted || from < 0 || stamp > from) {
				want_event(want_line(s), now, at, with_phone);
				if (stamp >= 0) seen = stamp;
			}
			pos += nl + 1 - s;
		}
	}
	close(fd);
}

/* Untake (only while the car has the screen) and RequestUI(url). 0 = there was no wireless session to ask */
static int want_ask_url(void *priv, int untake, const char *url, int32_t *rc, int32_t *ru)
{
	static CpChangeModesFn cm;
	static CpRequestUIFn ui;
	if (!cm) cm = (CpChangeModesFn)next("_Z30CarPlayAppFrameworkChangeModesP26CarPlayAppFrameworkPrivate30CarPlayAppFrameworkModeChanges");
	if (!ui) ui = (CpRequestUIFn)next("_Z28CarPlayAppFrameworkRequestUIP26CarPlayAppFrameworkPrivatePKc");
	if (!cm || !ui) return 0;
	CpFrameworkModeChanges mc;
	memset(&mc, 0, sizeof mc);
	mc.screen.type = 2;	/* Untake: the screen goes to CarPlay, the sound stays as it is */
	mc.screen.borrow_id._M_p = mc.screen.borrow_id._M_local_buf;
	mc.main_audio.borrow_id._M_p = mc.main_audio.borrow_id._M_local_buf;
	int sent = 0;
	/* libCarPlayAppFramework ChangeModes/RequestUI read priv->session (+0x240) unlocked; holding g_sess_mu
	 * matches poll_vehicle_gui_theme() and prevents a use after free at teardown. */
	pthread_mutex_lock(&g_sess_mu);
	for (int step = untake ? 0 : 1; step < 2; step++) {
		void *sess = *(void * const *)((const unsigned char *)priv + 0x240);
		if (g_session == NULL || sess != g_session || !session_is_wireless(sess)) break;
		if (step == 0) *rc = cm(priv, &mc);
		else *ru = ui(priv, url ? url : "");
		sent = 1;
	}
	pthread_mutex_unlock(&g_sess_mu);
	return sent;
}

static int want_ask(void *priv, int untake, int32_t *rc, int32_t *ru)
{
	return want_ask_url(priv, untake, "", rc, ru);
}

/* For IONIQ Tools, which can show the driver that something is going on: "<phase> <uptime in s>", 1 = the car is
 * opening CarPlay, 2 = the phone did not answer, 3 = the session broke off while CarPlay was in front. No file =
 * none of these. */
static void want_tell(double now)
{
	static int told;
	static double when;
	int phase = 0;
	if (disabled()) phase = 0;
	else if (g_want.since > 0 && !g_want.got) phase = g_want.chain > 1 ? 2 : 1;
	else if (g_want.rolled > 0 && now - g_want.rolled < WANT_TOLD_MS) phase = 2;
	else if (g_lost_ms > 0) phase = 3;
	if (phase == told && (!phase || now - when < 3000.0)) return;
	if (!phase) {
		unlink(OPENING_FILE);
		told = 0;
		return;
	}
	struct timespec up;
	char line[48];
	clock_gettime(CLOCK_BOOTTIME, &up);
	int len = snprintf(line, sizeof line, "%d %ld\n", phase, (long)up.tv_sec);
	int fd = open(OPENING_FILE ".tmp", O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0644);
	if (fd < 0) return;
	int ok = write(fd, line, (size_t)len) == len;
	(void)fsetxattr(fd, "security.SMACK64", "*", 1, 0);
	close(fd);
	if (ok && rename(OPENING_FILE ".tmp", OPENING_FILE) == 0) {
		told = phase;
		when = now;
	}
}

/* Did the session end while the phone had the screen? Looked at twice a second, so the end is seen a little late:
 * the phone may give the screen back just before that, therefore 1.5 s. Not if the driver left CarPlay before. When
 * Home and the end of the session come between the same two looks nobody can tell, and it counts as broken off.
 * A session can end and the next one start between two looks. That is the same end: the picture is gone. */
static void lost_poll(double now)
{
	pthread_mutex_lock(&g_sess_mu);
	int connected = g_session != NULL, meant = g_front.meant;
	unsigned no = g_session_no;
	g_front.meant = 0;
	pthread_mutex_unlock(&g_sess_mu);
	g_front.linked = connected;
	if (meant) g_front.had = 0;
	if (!connected || no != g_front.no) {	/* the session of the last look has ended */
		if (g_front.had > 0 && now - g_front.had <= 1500.0) {
			g_lost_ms = now;
			L("screen: the session ended while CarPlay was in front");
		}
		g_front.had = g_front.left = 0;
		g_front.no = no;
	}
	void *priv = __atomic_load_n(&g_cp_priv, __ATOMIC_ACQUIRE);
	if (connected && priv && *(const int32_t *)((const unsigned char *)priv + 0x1f0) == 1 &&
	    (g_front.left <= 0 || now - g_front.left > LEFT_MS)) {
		g_front.had = now;
		g_front.left = 0;
		g_lost_ms = 0;
	}
	if (g_lost_ms > 0 && now - g_lost_ms > LOST_TOLD_MS) g_lost_ms = 0;
}

static int want_poll(double now)
{
	void *priv = __atomic_load_n(&g_cp_priv, __ATOMIC_ACQUIRE);
	int32_t cur = priv ? *(const int32_t *)((const unsigned char *)priv + 0x1f0) : 0;
	want_read(now, cur == 1);
	if (g_want.since <= 0) return 0;
	double age = now - g_want.since;
	if (age > WANT_OLD_MS) {
		g_want.since = 0;
		return 0;
	}
	if (!priv || disabled() || access(NOREQUI_TAKE_FLAG, F_OK) == 0) return 1;
	if (cur == 1 && !g_want.blind) g_want.got = 1;
	if (g_want.got || age > WANT_LATE_MS) return 1;
	pthread_mutex_lock(&g_sess_mu);
	int connected = g_session != NULL;
	pthread_mutex_unlock(&g_sess_mu);
	if (!connected) {	/* the phone is still connecting: these requests do not count */
		g_want.chain = 1;
		g_want.stock = 0;
		return 1;
	}

	pthread_mutex_lock(&g_mode_mu);
	/* the request was seen up to a second after it was made, so a call shortly before it belongs to it */
	int stock = g_untake_sent_ms > 0.0 && g_untake_sent_ms >= g_want.since - 1500.0;
	pthread_mutex_unlock(&g_mode_mu);
	if (stock) g_want.stock = 1;
	if (g_want.asks >= (stock ? 1 : 2)) return 1;
	if (g_want.asks ? now - g_want.asked < WANT_AGAIN_MS : age < (stock ? WANT_AGAIN_MS : WANT_AFTER_MS)) return 1;
	if (g_want.chain > (g_want.stock ? 1 : WANT_CHAIN) && g_want.chain % 3 != 0) return 1;
	/* a camera or pop-up has borrowed the screen: wait until it gives it back */
	if (*(const int32_t *)((const unsigned char *)priv + 0x1e8) > 0) return 1;

	int32_t rc = 0, ru = -1;
	if (!want_ask(priv, cur != 1, &rc, &ru)) return 1;	/* the phone may still be connecting */
	g_want.asks++;
	g_want.asked = now;
	L("screen watch: the car has waited %.1f s for CarPlay, %s - asked the phone (request %d, try %d): Untake -> %d, RequestUI -> %d",
	  age / 1e3, stock ? "the phone did not answer AppProjection" : g_want.asks > 1 ? "the phone did not answer"
	  : "AppProjection did not ask", g_want.chain, g_want.asks, (int)rc, (int)ru);
	return 1;
}

static int requi_url_allowed(const char *s)
{
	return strcmp(s, "") == 0 ||
	       strcmp(s, "home") == 0 ||
	       strcmp(s, "maps:") == 0 ||
	       strcmp(s, "music:") == 0 ||
	       strcmp(s, "nowplaying:") == 0 ||
	       strcmp(s, "phone:") == 0;
}

typedef int32_t (*SendHidFn)(void *, uint32_t, const void *, size_t);
/* Press + release a button of the registered wireless CarPlay button HID device, on the session of
 * priv, or on the current one without priv. Returns 1 if sent, 0 if no wireless session is ready, or
 * -1 if the HID path is unavailable. */
static int send_hid_tap(void *priv, uint8_t press, int32_t *rc_press, int32_t *rc_rel)
{
	static SendHidFn send_hid;
	if (!send_hid) send_hid = (SendHidFn)next("AirPlayReceiverSessionSendHIDReport");
	if (!send_hid || !__atomic_load_n(&g_hid_btn_ready, __ATOMIC_ACQUIRE)) return -1;
	uint32_t dev_id = __atomic_load_n(&g_hid_btn_id, __ATOMIC_ACQUIRE);
	uint8_t rel = 0x00;
	int sent = 0;

	pthread_mutex_lock(&g_sess_mu);
	void *sess = priv ? *(void * const *)((const unsigned char *)priv + 0x240) : g_session;
	void *first = sess;
	if (g_session != NULL && sess == g_session && session_is_wireless(sess)) {
		*rc_press = send_hid(sess, dev_id, &press, 1);
		sent = 1;
	}
	pthread_mutex_unlock(&g_sess_mu);
	if (!sent) return 0;

	usleep(45000);

	pthread_mutex_lock(&g_sess_mu);
	sess = priv ? *(void * const *)((const unsigned char *)priv + 0x240) : first;
	if (g_session != NULL && sess == g_session && session_is_wireless(sess)) {
		*rc_rel = send_hid(sess, dev_id, &rel, 1);
	}
	pthread_mutex_unlock(&g_sess_mu);
	return 1;
}

/* A real HID Consumer AC Home (0x0223, bit 4). On -1 the caller should fall back to RequestUI(""). */
static int send_hid_home_tap(void *priv, int32_t *rc_press, int32_t *rc_rel)
{
	return send_hid_tap(priv, 0x10, rc_press, rc_rel);
}

/* External CarPlay RequestUI / HID Home trigger (Issue #81): IONIQ Tools writes a URL scheme
 * ("maps:", "nowplaying:", "music:", "phone:", "home", or "") to /run/iap2bt/cpaac.requi. Queued
 * up to 15 s if the wireless CarPlay session is still connecting, unless the driver opens another
 * screen meanwhile. For "" or "home", sends a real HID Consumer AC Home (0x0223) tap so iOS
 * returns to CarPlay Home/Dashboard and toggles Dashboard <-> App Grid when already in CarPlay. */
static int poll_requi(double now)
{
	int fd = open(REQUI_FILE, O_RDONLY | O_CLOEXEC | O_NOFOLLOW);
	if (fd >= 0) {
		char raw[64];
		ssize_t n = read(fd, raw, sizeof raw - 1);
		close(fd);
		unlink(REQUI_FILE);
		if (n < 0) n = 0;
		raw[n] = '\0';
		char *nl = strpbrk(raw, "\r\n");
		if (nl) *nl = '\0';
		char *p = raw;
		while (*p == ' ' || *p == '\t') p++;
		size_t len = strlen(p);
		while (len > 0 && (p[len - 1] == ' ' || p[len - 1] == '\t')) p[--len] = '\0';
		if (requi_url_allowed(p)) {
			snprintf(g_requi.url, sizeof g_requi.url, "%s", p);
			g_requi.since = now;
			g_requi.pending = 1;
		} else {
			L("requi: ignored invalid url");
		}
	}
	if (!g_requi.pending) return 0;
	if (disabled()) {
		g_requi.pending = 0;
		return 0;
	}
	if (now - g_requi.since > REQUI_TTL_MS) {
		L("requi: timed out waiting for wireless session ('%s')", g_requi.url);
		g_requi.pending = 0;
		return 0;
	}
	if (g_screen == SCR_PASSING) return 1;	/* not over a camera */
	void *priv = __atomic_load_n(&g_cp_priv, __ATOMIC_ACQUIRE);
	if (!priv) return 1;
	if (*(const int32_t *)((const unsigned char *)priv + 0x1e8) > 0) return 1;
	int32_t cur = *(const int32_t *)((const unsigned char *)priv + 0x1f0);
	int is_home = (g_requi.url[0] == '\0' || strcmp(g_requi.url, "home") == 0);
	if (is_home) {
		int32_t rc = 0, ru = -1, hp = -1, hr = -1;
		if (cur == 1) {
			int h = send_hid_home_tap(priv, &hp, &hr);
			if (h == 0) return 1;	/* session still connecting */
			if (h > 0) {
				g_requi.pending = 0;
				L("requi: HID AC Home tap (cur=1 dev=%u press=%d rel=%d)",
				  (unsigned)__atomic_load_n(&g_hid_btn_id, __ATOMIC_ACQUIRE), (int)hp, (int)hr);
				return 0;
			}
			/* HID unavailable: fall back to RequestUI("") */
			if (!want_ask_url(priv, 0, "", &rc, &ru)) return 1;
			g_requi.pending = 0;
			L("requi: CarPlayAppFrameworkRequestUI('') fallback (untake=0 rc=%d ru=%d)", (int)rc, (int)ru);
			return 0;
		}
		if (!want_ask_url(priv, 1, "", &rc, &ru)) return 1;
		usleep(100000);
		int h = send_hid_home_tap(priv, &hp, &hr);
		g_requi.pending = 0;
		L("requi: CarPlay Home (untake=1 rc=%d ru=%d hid=%d press=%d rel=%d)",
		  (int)rc, (int)ru, h, (int)hp, (int)hr);
		return 0;
	}
	int32_t rc = 0, ru = -1;
	if (!want_ask_url(priv, cur != 1, g_requi.url, &rc, &ru)) return 1;
	g_requi.pending = 0;
	L("requi: CarPlayAppFrameworkRequestUI('%s') (untake=%d rc=%d ru=%d)",
	  g_requi.url, cur != 1, (int)rc, (int)ru);
	return 0;
}

/* From cp_ctrl_thread, twice a second and more often while a request is open. Returns 1 while one is. */
static int poll_screen_wanted(void)
{
	double now = mono_ms();
	lost_poll(now);
	int open_request = want_poll(now);
	int open_requi = poll_requi(now);
	want_tell(now);
	return open_request || open_requi;
}
/* ---- end of the screen that nobody asked the phone for ---- */

#define NORESIZE_RECONN_FLAG CPAAC_RUNDIR "/cpaac.noresize_reconn"
typedef int32_t (*SrvCtlFn)(void *server, uint32_t flags, const void *cmd, const void *qual, const void *params, void **out);
typedef int32_t (*CpStartFn)(void *);
typedef int32_t (*CpSetConfigFn)(void *, const void *);
typedef int32_t (*CpSetRhdFn)(void *, int32_t);
typedef int (*PclKeyReadDataFn)(unsigned int ldbid, const char *resource_id,
                                unsigned int user_no, unsigned int seat_no,
                                unsigned char *data, unsigned int size);

/* Read APP_SETTING_CONNECTIVITY_APPLE_CARPLAY_SS from AppProjection's initialized PCL instance
 * (same ldbid=0, user_no=0, seat_no=0 call AppProjection uses at 0x609dc / 0xd0c24 / 0xe5d55).
 * When Wireless CarPlay connects during cold-boot Standby (~15 s uptime, before AppStandbyClock
 * leaves Standby and CCarPlayCtrl::onStandbyStatus(11) runs at ~38-50 s), OEM AppProjection skips
 * reading APP_SETTING_CONNECTIVITY_APPLE_CARPLAY_SS at 0xd0bf8 (`if (m_bSessionActive == 0)`)
 * while still arming `m_bSplitConfigDirty = 1` at 0xd0cb0 — deferring SetConfig(1280),
 * SetHIDInfoList(hid1280), mfxsink window-width=1280, and m_splitMode until the early session ends
 * (`onCarplaySessionFinalized` at 0xe5d28; ioniqApp#30).
 * Returns: 1 = Split-Screen enabled, 0 = Full-Screen, -1 = unavailable/unreadable. */
static int pcl_carplay_split_wanted(void)
{
	static pthread_mutex_t pcl_mu = PTHREAD_MUTEX_INITIALIZER;
	static int pcl_resolved;
	static PclKeyReadDataFn pcl_read;
	unsigned char buf[64];
	int rc;

	pthread_mutex_lock(&pcl_mu);
	if (!pcl_resolved) {
		pcl_read = (PclKeyReadDataFn)dlsym(RTLD_DEFAULT, "pclKeyReadData");
		pcl_resolved = 1;
	}
	if (!pcl_read) {
		pthread_mutex_unlock(&pcl_mu);
		return -1;
	}
	memset(buf, 0, sizeof buf);
	rc = pcl_read(0, "APP_SETTING_CONNECTIVITY_APPLE_CARPLAY_SS", 0, 0, buf, (unsigned int)(sizeof buf - 1));
	pthread_mutex_unlock(&pcl_mu);
	if (rc <= 0) return -1;
	buf[sizeof buf - 1] = '\0';
	const char *p = (const char *)buf;
	while (*p == ' ' || *p == '\t') p++;
	if (p[0] == '1' && (p[1] == '\0' || p[1] == '\r' || p[1] == '\n' || p[1] == ' ')) return 1;
	if (p[0] == '0' && (p[1] == '\0' || p[1] == '\r' || p[1] == '\n' || p[1] == ' ')) return 0;
	return -1;
}

static uint32_t resolve_reconnect_target_width(uint32_t old_w, int allow_pcl, int *out_from_pcl)
{
	if (out_from_pcl) *out_from_pcl = 0;
	if (old_w < 320) return 0;
	uint32_t eff_w = effective_display_width();
	if (eff_w >= 320 && eff_w != old_w) return eff_w;
	if (!allow_pcl || old_w <= 1360) return eff_w;
	long ov_w = 0;
	if (conf_get(DISPLAY_CONF, "n3", &ov_w) && ov_w >= 320 && ov_w <= 7680) return (uint32_t)ov_w;
	if (!__atomic_load_n(&g_cp_started, __ATOMIC_ACQUIRE)) return eff_w;
	if (__atomic_load_n(&g_pcl_split_reconn_done, __ATOMIC_ACQUIRE)) return eff_w;
	if (pcl_carplay_split_wanted() == 1) {
		if (out_from_pcl) *out_from_pcl = 1;
		return 1280;
	}
	return eff_w;
}

typedef struct {
	void       *priv;
	void       *sess;
	uint32_t    old_w;
	const char *where;
	int         allow_pcl;
} ResizeReconnArg;

static void *resize_reconn_thread(void *argp)
{
	ResizeReconnArg *a = (ResizeReconnArg *)argp;
	/* Wait 200 ms so AppProjection finishes CarPlayAppFrameworkSetHIDInfoList (immediately after SetConfig)
	 * and iap2vs observes any updated /run/iap2bt/cpaac.split before the phone reconnects (#78). */
	usleep(200000);
	int from_pcl = 0;
	uint32_t now_w = resolve_reconnect_target_width(a->old_w, a->allow_pcl, &from_pcl);
	if (disabled() || access(NORESIZE_RECONN_FLAG, F_OK) == 0 || now_w < 320 || now_w == a->old_w) {
		pthread_mutex_lock(&g_sess_mu);
		if (g_resize_sess == a->sess) g_resize_sess = NULL;
		pthread_mutex_unlock(&g_sess_mu);
		free(a);
		return NULL;
	}
	void *cur_srv = NULL, *cur_sess = NULL;
	pthread_mutex_lock(&g_sess_mu);
	cur_srv = *(void * const *)((const unsigned char *)a->priv + 0x238);
	cur_sess = *(void * const *)((const unsigned char *)a->priv + 0x240);
	int still_same = (cur_srv != NULL && cur_sess == a->sess);
	if (!still_same && g_resize_sess == a->sess) g_resize_sess = NULL;
	pthread_mutex_unlock(&g_sess_mu);
	if (!still_same || !session_is_wireless(cur_sess)) {
		free(a);
		return NULL;
	}

	static pthread_mutex_t cf_mu = PTHREAD_MUTEX_INITIALIZER;
	static SrvCtlFn srv_ctl;
	static void *cf_session_died;
	pthread_mutex_lock(&cf_mu);
	if (!srv_ctl)
		srv_ctl = (SrvCtlFn)dlsym(RTLD_DEFAULT, "AirPlayReceiverServerControl");
	if (!cf_session_died) {
		void *(*cfstr_mk)(void *, const char *, uint32_t) =
			(void *(*)(void *, const char *, uint32_t))dlsym(RTLD_DEFAULT, "CFStringCreateWithCString");
		if (cfstr_mk)
			cf_session_died = cfstr_mk(NULL, "sessionDied", 0x08000100 /* kCFStringEncodingUTF8 */);
	}
	SrvCtlFn fn = srv_ctl;
	void *cmd = cf_session_died;
	pthread_mutex_unlock(&cf_mu);

	if (!fn || !cmd) {
		L("config: cannot request Split-Screen reconnect (AirPlayReceiverServerControl/CFString missing)");
		free(a);
		return NULL;
	}
	if (from_pcl) __atomic_store_n(&g_pcl_split_reconn_done, 1, __ATOMIC_RELEASE);
	__atomic_store_n(&g_resize_reconnect, 1, __ATOMIC_RELEASE);
	L("config: display width changed %u -> %u (%s%s) during wireless session -> requesting reconnect for Split-Screen update",
	  a->old_w, now_w, a->where, from_pcl ? "/PCL" : "");
	int32_t st = fn(cur_srv, 1 /* kCFObjectFlagAsync */, cmd, cur_sess, NULL, NULL);
	if (st != 0) {
		if (from_pcl) __atomic_store_n(&g_pcl_split_reconn_done, 0, __ATOMIC_RELEASE);
		__atomic_store_n(&g_resize_reconnect, 0, __ATOMIC_RELEASE);
		L("config: AirPlayReceiverServerControl(sessionDied) returned %d", (int)st);
	}
	free(a);
	return NULL;
}

static void maybe_schedule_resize_reconnect(void *priv, void *sess_hint, const char *where, int allow_pcl)
{
	if (!priv || disabled() || access(NORESIZE_RECONN_FLAG, F_OK) == 0) return;
	uint32_t old_w = __atomic_load_n(&g_sess_display_width, __ATOMIC_ACQUIRE);
	uint32_t new_w = resolve_reconnect_target_width(old_w, allow_pcl, NULL);
	if (old_w < 320 || new_w < 320 || old_w == new_w) return;
	void *srv = *(void * const *)((const unsigned char *)priv + 0x238);
	void *sess = *(void * const *)((const unsigned char *)priv + 0x240);
	if (!sess && sess_hint) sess = sess_hint;
	if (!srv || !sess || !session_is_wireless(sess)) return;

	pthread_mutex_lock(&g_sess_mu);
	if (g_resize_sess == sess) {
		pthread_mutex_unlock(&g_sess_mu);
		return;
	}
	g_resize_sess = sess;
	pthread_mutex_unlock(&g_sess_mu);

	ResizeReconnArg *a = (ResizeReconnArg *)malloc(sizeof(*a));
	if (!a) {
		pthread_mutex_lock(&g_sess_mu);
		if (g_resize_sess == sess) g_resize_sess = NULL;
		pthread_mutex_unlock(&g_sess_mu);
		return;
	}
	a->priv = priv;
	a->sess = sess;
	a->old_w = old_w;
	a->where = where ? where : "SetConfig";
	a->allow_pcl = allow_pcl;

	pthread_attr_t attr;
	pthread_attr_init(&attr);
	pthread_attr_setdetachstate(&attr, PTHREAD_CREATE_DETACHED);
	pthread_t tid;
	int prc = pthread_create(&tid, &attr, resize_reconn_thread, a);
	pthread_attr_destroy(&attr);
	if (prc != 0) {
		pthread_mutex_lock(&g_sess_mu);
		if (g_resize_sess == sess) g_resize_sess = NULL;
		pthread_mutex_unlock(&g_sess_mu);
		free(a);
	}
}

typedef struct {
	void       *priv;
	void       *sess;
	const char *where;
} RhdReconnArg;

static void *rhd_reconn_thread(void *argp)
{
	RhdReconnArg *a = (RhdReconnArg *)argp;
	usleep(200000);
	if (disabled() || access(NORESIZE_RECONN_FLAG, F_OK) == 0 ||
	    __atomic_load_n(&g_last_served_info_rhd, __ATOMIC_ACQUIRE) != 0 ||
	    __atomic_load_n(&g_rhd_reconn_done, __ATOMIC_ACQUIRE)) {
		pthread_mutex_lock(&g_sess_mu);
		if (g_resize_sess == a->sess) g_resize_sess = NULL;
		pthread_mutex_unlock(&g_sess_mu);
		free(a);
		return NULL;
	}
	void *cur_srv = NULL, *cur_sess = NULL;
	pthread_mutex_lock(&g_sess_mu);
	cur_srv = *(void * const *)((const unsigned char *)a->priv + 0x238);
	cur_sess = *(void * const *)((const unsigned char *)a->priv + 0x240);
	int still_same = (cur_srv != NULL && cur_sess == a->sess);
	if (!still_same && g_resize_sess == a->sess) g_resize_sess = NULL;
	pthread_mutex_unlock(&g_sess_mu);
	if (!still_same || !session_is_wireless(cur_sess)) {
		free(a);
		return NULL;
	}

	static pthread_mutex_t cf_mu = PTHREAD_MUTEX_INITIALIZER;
	static SrvCtlFn srv_ctl;
	static void *cf_session_died;
	pthread_mutex_lock(&cf_mu);
	if (!srv_ctl)
		srv_ctl = (SrvCtlFn)dlsym(RTLD_DEFAULT, "AirPlayReceiverServerControl");
	if (!cf_session_died) {
		void *(*cfstr_mk)(void *, const char *, uint32_t) =
			(void *(*)(void *, const char *, uint32_t))dlsym(RTLD_DEFAULT, "CFStringCreateWithCString");
		if (cfstr_mk)
			cf_session_died = cfstr_mk(NULL, "sessionDied", 0x08000100 /* kCFStringEncodingUTF8 */);
	}
	SrvCtlFn fn = srv_ctl;
	void *cmd = cf_session_died;
	pthread_mutex_unlock(&cf_mu);

	if (!fn || !cmd) {
		L("rhd: cannot request RHD reconnect (AirPlayReceiverServerControl/CFString missing)");
		pthread_mutex_lock(&g_sess_mu);
		if (g_resize_sess == a->sess) g_resize_sess = NULL;
		pthread_mutex_unlock(&g_sess_mu);
		free(a);
		return NULL;
	}
	__atomic_store_n(&g_rhd_reconn_done, 1, __ATOMIC_RELEASE);
	__atomic_store_n(&g_resize_reconnect, 1, __ATOMIC_RELEASE);
	L("rhd: rightHandDrive changed 0 -> 1 (%s) during wireless session -> requesting reconnect for RHD dock", a->where);
	int32_t st = fn(cur_srv, 1 /* kCFObjectFlagAsync */, cmd, cur_sess, NULL, NULL);
	if (st != 0) {
		__atomic_store_n(&g_rhd_reconn_done, 0, __ATOMIC_RELEASE);
		__atomic_store_n(&g_resize_reconnect, 0, __ATOMIC_RELEASE);
		L("rhd: AirPlayReceiverServerControl(sessionDied) returned %d", (int)st);
	}
	free(a);
	return NULL;
}

static void maybe_schedule_rhd_reconnect(void *priv, const char *where)
{
	if (!priv || disabled() || access(NORESIZE_RECONN_FLAG, F_OK) == 0) return;
	if (__atomic_load_n(&g_last_served_info_rhd, __ATOMIC_ACQUIRE) != 0) return;
	if (__atomic_load_n(&g_rhd_reconn_done, __ATOMIC_ACQUIRE)) return;
	void *srv = *(void * const *)((const unsigned char *)priv + 0x238);
	void *sess = *(void * const *)((const unsigned char *)priv + 0x240);
	if (!srv || !sess || !session_is_wireless(sess)) return;

	pthread_mutex_lock(&g_sess_mu);
	if (g_resize_sess == sess) {
		pthread_mutex_unlock(&g_sess_mu);
		return;
	}
	g_resize_sess = sess;
	pthread_mutex_unlock(&g_sess_mu);

	RhdReconnArg *a = (RhdReconnArg *)malloc(sizeof(*a));
	if (!a) {
		pthread_mutex_lock(&g_sess_mu);
		if (g_resize_sess == sess) g_resize_sess = NULL;
		pthread_mutex_unlock(&g_sess_mu);
		return;
	}
	a->priv = priv;
	a->sess = sess;
	a->where = where ? where : "SetConfig";

	pthread_attr_t attr;
	pthread_attr_init(&attr);
	pthread_attr_setdetachstate(&attr, PTHREAD_CREATE_DETACHED);
	pthread_t tid;
	int prc = pthread_create(&tid, &attr, rhd_reconn_thread, a);
	pthread_attr_destroy(&attr);
	if (prc != 0) {
		pthread_mutex_lock(&g_sess_mu);
		if (g_resize_sess == sess) g_resize_sess = NULL;
		pthread_mutex_unlock(&g_sess_mu);
		free(a);
	}
}

EXPORT int32_t _Z24CarPlayAppFrameworkStartP26CarPlayAppFrameworkPrivate(void *priv)
{
	static CpStartFn real;
	if (!real)
		real = (CpStartFn)next("_Z24CarPlayAppFrameworkStartP26CarPlayAppFrameworkPrivate");
	if (!real) return ERR_PARAM;
	if (priv) __atomic_store_n(&g_cp_priv, priv, __ATOMIC_RELEASE);
	int32_t rc = real(priv);
	if (rc >= 0) __atomic_store_n(&g_cp_started, 1, __ATOMIC_RELEASE);
	return rc;
}

EXPORT int32_t _Z28CarPlayAppFrameworkSetConfigP26CarPlayAppFrameworkPrivateP25CarPlayAppFrameworkConfig(
	void *priv, const void *cfg)
{
	static CpSetConfigFn real;
	if (!real)
		real = (CpSetConfigFn)next("_Z28CarPlayAppFrameworkSetConfigP26CarPlayAppFrameworkPrivateP25CarPlayAppFrameworkConfig");
	if (!real) return ERR_PARAM;
	if (priv) __atomic_store_n(&g_cp_priv, priv, __ATOMIC_RELEASE);
	int32_t rc = real(priv, cfg);
	if (rc >= 0 && !disabled() && cfg) {
		/* CarPlayAppFrameworkConfig::inWidthPixels sits at offset 0x08 and inRightHandDrive at 0x3c
		 * (verified in 260128/260820 AppProjection & libCarPlayAppFramework.so getScreenDisplays) */
		uint32_t w = *(const uint32_t *)((const unsigned char *)cfg + 0x08);
		if (w >= 320 && w <= 7680) {
			__atomic_store_n(&g_cp_cfg_width, w, __ATOMIC_RELEASE);
			if (w <= 1360) __atomic_store_n(&g_pcl_split_reconn_done, 0, __ATOMIC_RELEASE);
			sync_split_flag(effective_display_width());
			maybe_schedule_resize_reconnect(priv, NULL, "SetConfig",
			                                __atomic_load_n(&g_cp_started, __ATOMIC_ACQUIRE));
		}
		int32_t rhd = *(const int32_t *)((const unsigned char *)cfg + 0x3c);
		if (rhd == 0 || rhd == 1) {
			int eff_rhd = resolve_effective_rhd(rhd);
			if (eff_rhd >= 0) sync_rhd_flag(eff_rhd);
			if (rhd == 1 && eff_rhd == 1)
				maybe_schedule_rhd_reconnect(priv, "SetConfig");
		}
	}
	return rc;
}

EXPORT int32_t _Z36CarPlayAppFrameworkSetRightHandDriveP26CarPlayAppFrameworkPrivatei(
	void *priv, int32_t rhd)
{
	static CpSetRhdFn real;
	if (!real)
		real = (CpSetRhdFn)next("_Z36CarPlayAppFrameworkSetRightHandDriveP26CarPlayAppFrameworkPrivatei");
	if (!real) return ERR_PARAM;
	if (!disabled() && rhd >= 0) {
		int live = rhd != 0 ? 1 : 0;
		int eff_rhd = resolve_effective_rhd(live);
		if (eff_rhd >= 0) sync_rhd_flag(eff_rhd);
		if (live == 1 && eff_rhd == 1)
			maybe_schedule_rhd_reconnect(priv, "SetRightHandDrive");
	}
	return real(priv, rhd);
}

/* ---- Console TUNE switch remap in CarPlay & Android Auto (ioniqApp#128) ---- */
#ifndef TUNEKEY_MODE_A
#define TUNEKEY_MODE_A "/rw_data/ioniqapp/tunekey_mode"
#endif
#ifndef TUNEKEY_MODE_B
#define TUNEKEY_MODE_B "/rw_data/om/iap2/tunekey_mode"
#endif
#ifndef TUNEKEY_CACHE_MS
#define TUNEKEY_CACHE_MS 1000.0
#endif

enum {
	TUNE_OFF     = 0,
	TUNE_UP_NEXT = 1,
	TUNE_UP_PREV = 2
};

extern void aaw_ensure_tune_got_hook(void);

static pthread_key_t g_tune_pp_key;
static pthread_once_t g_tune_pp_key_once = PTHREAD_ONCE_INIT;
static int g_tune_pp_key_ok;
static void tune_pp_key_init(void) { g_tune_pp_key_ok = (pthread_key_create(&g_tune_pp_key, NULL) == 0); }
static int tune_pp_tl_get(void)
{
	pthread_once(&g_tune_pp_key_once, tune_pp_key_init);
	return g_tune_pp_key_ok && pthread_getspecific(g_tune_pp_key) != NULL;
}
static void tune_pp_tl_set(int on)
{
	pthread_once(&g_tune_pp_key_once, tune_pp_key_init);
	if (g_tune_pp_key_ok) pthread_setspecific(g_tune_pp_key, on ? (void *)(uintptr_t)1 : NULL);
}
static int g_tune_pp_held;
static int g_tune_pp_aa_held;

static struct {
	pthread_mutex_t mu;
	int init;
	int mode;
	double last_ms;
} g_tunekey_cfg = { PTHREAD_MUTEX_INITIALIZER, 0, TUNE_OFF, 0.0 };

static int tunekey_parse_mode(const char *buf)
{
	if (!buf) return TUNE_OFF;
	while (*buf == ' ' || *buf == '\t' || *buf == '\r' || *buf == '\n') buf++;
	char tok[24];
	size_t n = 0;
	while (buf[n] && buf[n] != ' ' && buf[n] != '\t' && buf[n] != '\r' && buf[n] != '\n' && n + 1 < sizeof tok) {
		char c = buf[n];
		if (c >= 'A' && c <= 'Z') c = (char)(c - 'A' + 'a');
		tok[n++] = c;
	}
	tok[n] = '\0';
	if (strcmp(tok, "up_next") == 0 || strcmp(tok, "1") == 0 || strcmp(tok, "on") == 0)
		return TUNE_UP_NEXT;
	if (strcmp(tok, "up_prev") == 0 || strcmp(tok, "2") == 0)
		return TUNE_UP_PREV;
	return TUNE_OFF;
}

static int tunekey_read_file(const char *path)
{
	if (!path || !path[0]) return -1;
	int fd = open(path, O_RDONLY | O_CLOEXEC);
	if (fd < 0) return -1;
	char buf[32];
	ssize_t n = read(fd, buf, sizeof buf - 1);
	close(fd);
	if (n < 0) return TUNE_OFF;
	buf[n] = '\0';
	return tunekey_parse_mode(buf);
}

static int tunekey_mode_get(void)
{
	double now = mono_ms();
	pthread_mutex_lock(&g_tunekey_cfg.mu);
	if (!g_tunekey_cfg.init || (now - g_tunekey_cfg.last_ms) >= TUNEKEY_CACHE_MS) {
		g_tunekey_cfg.last_ms = now;
		pthread_mutex_unlock(&g_tunekey_cfg.mu);
		int m = tunekey_read_file(TUNEKEY_MODE_A);
		if (m < 0) m = tunekey_read_file(TUNEKEY_MODE_B);
		if (m < 0) m = TUNE_OFF;
		pthread_mutex_lock(&g_tunekey_cfg.mu);
		g_tunekey_cfg.mode = m;
		g_tunekey_cfg.init = 1;
	}
	int res = g_tunekey_cfg.mode;
	pthread_mutex_unlock(&g_tunekey_cfg.mu);
	return res;
}

int cpaac_tune_rewrite_aa_key(unsigned int *keycode, int action)
{
	if (!keycode || *keycode != 0x57u) return 0;
	int tl = tune_pp_tl_get();
	int held = __atomic_load_n(&g_tune_pp_aa_held, __ATOMIC_ACQUIRE);
	if (!tl && !held) return 0;
	if (action == 0) {
		__atomic_store_n(&g_tune_pp_aa_held, 1, __ATOMIC_RELEASE);
		*keycode = 0x55u;	/* KEYCODE_MEDIA_PLAY_PAUSE (85) */
		return 1;
	}
	if (action == 1) {
		__atomic_store_n(&g_tune_pp_aa_held, 0, __ATOMIC_RELEASE);
		*keycode = 0x55u;
		return 1;
	}
	return 0;
}

typedef int32_t (*CpPostBtnFn)(void *priv, unsigned char *buf, unsigned long len);

EXPORT int32_t _Z29CarPlayAppFrameworkPostButtonP26CarPlayAppFrameworkPrivatePhm(
	void *priv, unsigned char *buf, unsigned long len)
{
	static CpPostBtnFn real;
	if (!real)
		real = (CpPostBtnFn)next("_Z29CarPlayAppFrameworkPostButtonP26CarPlayAppFrameworkPrivatePhm");
	if (!real) return ERR_PARAM;
	if (!disabled() && tune_pp_tl_get() && buf && len == 1 && buf[0] == 0x02u) {
		unsigned char pp = 0x08u;	/* HID Consumer Play/Pause 0xCD in stock 33B + 36B + 38B descriptors */
		return real(priv, &pp, 1);
	}
	return real(priv, buf, len);
}

typedef struct {
	const void *data;
	const char *name;
} QGenArg;

typedef _Bool (*QMetaInvokeFn)(
	void *obj, const char *member, int conn_type,
	QGenArg ret,
	QGenArg v0, QGenArg v1, QGenArg v2, QGenArg v3, QGenArg v4,
	QGenArg v5, QGenArg v6, QGenArg v7, QGenArg v8, QGenArg v9);

EXPORT _Bool _ZN11QMetaObject12invokeMethodEP7QObjectPKcN2Qt14ConnectionTypeE22QGenericReturnArgument16QGenericArgumentS7_S7_S7_S7_S7_S7_S7_S7_S7_(
	void *obj, const char *member, int conn_type,
	QGenArg ret,
	QGenArg v0, QGenArg v1, QGenArg v2, QGenArg v3, QGenArg v4,
	QGenArg v5, QGenArg v6, QGenArg v7, QGenArg v8, QGenArg v9)
{
	static QMetaInvokeFn real;
	if (!real) {
		real = (QMetaInvokeFn)next(
			"_ZN11QMetaObject12invokeMethodEP7QObjectPKcN2Qt14ConnectionTypeE22QGenericReturnArgument16QGenericArgumentS7_S7_S7_S7_S7_S7_S7_S7_S7_");
	}
	if (!real) return 0;

	if (member && strcmp(member, "faceplatekey") == 0 &&
	    v0.data && v1.data &&
	    v0.name && strcmp(v0.name, "int") == 0 &&
	    v1.name && strcmp(v1.name, "int") == 0) {
		int key = *(const int *)v0.data;
		if ((key == 0x13A || key == 0x13B) && !disabled()) {
			int status = *(const int *)v1.data;
			int held = __atomic_load_n(&g_tune_pp_held, __ATOMIC_ACQUIRE);
			int mode = tunekey_mode_get();

			if (key == 0x13A && mode != TUNE_OFF) {
				/* Car-verified polarity (ioniqApp#128): physical TUNE UP sends status=-1 (or 0xFF),
				 * physical TUNE DOWN sends status=+1. */
				int is_down = (status > 0 && status <= 0x7F);
				int is_up = (status < 0 || (status >= 0x80 && status <= 0xFF));
				if (!is_up && !is_down) return 1;	/* suppress OSD_UNSUPPORTED_ACTION */
				int mapped_key = (mode == TUNE_UP_NEXT)
					? (is_up ? 0x138 : 0x137)
					: (is_up ? 0x137 : 0x138);
				int st_down = 1, st_up = 2;
				QGenArg mv0 = { &mapped_key, "int" };
				QGenArg mv1_down = { &st_down, "int" };
				QGenArg mv1_up   = { &st_up,   "int" };
				static int logged_13a;
				if (logged_13a < 20) {
					logged_13a++;
					L("tune: 0x13a status=%d -> key=0x%x (press+rel)", status, mapped_key);
				}
				_Bool r1 = real(obj, member, conn_type, ret, mv0, mv1_down, v2, v3, v4, v5, v6, v7, v8, v9);
				_Bool r2 = real(obj, member, conn_type, ret, mv0, mv1_up,   v2, v3, v4, v5, v6, v7, v8, v9);
				return r1 && r2;
			}

			if (key == 0x13B && (mode != TUNE_OFF || (held && (status == 2 || status == 4 || status < 0)))) {
				aaw_ensure_tune_got_hook();
				int k_next = 0x138;
				QGenArg mv0 = { &k_next, "int" };
				if (status == 1 && mode != TUNE_OFF) {
					int st_down = 1;
					QGenArg mv1 = { &st_down, "int" };
					static int logged_13b;
					if (logged_13b < 20) {
						logged_13b++;
						L("tune: 0x13b press -> play/pause (via 0x138 guard)");
					}
					__atomic_store_n(&g_tune_pp_held, 1, __ATOMIC_RELEASE);
					tune_pp_tl_set(1);
					_Bool r = real(obj, member, conn_type, ret, mv0, mv1, v2, v3, v4, v5, v6, v7, v8, v9);
					tune_pp_tl_set(0);
					return r;
				}
				if (status == 2 || (held && (status == 4 || status < 0))) {
					int st_up = 2;
					QGenArg mv1 = { &st_up, "int" };
					__atomic_store_n(&g_tune_pp_held, 0, __ATOMIC_RELEASE);
					tune_pp_tl_set(1);
					_Bool r = real(obj, member, conn_type, ret, mv0, mv1, v2, v3, v4, v5, v6, v7, v8, v9);
					tune_pp_tl_set(0);
					__atomic_store_n(&g_tune_pp_aa_held, 0, __ATOMIC_RELEASE);
					return r;
				}
				return 1;	/* suppress status==3 repeat/hold & OSD_UNSUPPORTED_ACTION */
			}
		}
	}

	return real(obj, member, conn_type, ret, v0, v1, v2, v3, v4, v5, v6, v7, v8, v9);
}

/* the phone's SETUP requests (session, then streams) and the receiver's replies, for comparing
 * with LIVI's receiver (which e.g. answers the phone's offered "features" with "enabledFeatures") */
#define SETUP_DUMPS 16
typedef int32_t (*SessSetupFn)(void *session, const void *request, void **response);

/* The session SETUP reply of this SDK carries no "enabledFeatures": the phone offers iAPChannel
 * (iAP2 inside the session) and is never told it was accepted. LIVI echoes it (with viewAreas) and
 * gets audio over Wi-Fi; this car gets audio only over USB, where iAP2 has its own link. Echo the
 * features named by "enabledFeatures=a,b" in IDS_FILE that the phone offered (session SETUP only). */
static void enable_features(void *session, const void *request, void **response)
{
	char buf[256] = {0}, want[192];
	int fd = open(IDS_FILE, O_RDONLY | O_CLOEXEC);
	if (fd >= 0) {
		(void)!read(fd, buf, sizeof buf - 1);
		close(fd);
	}
	const char *p = strstr(buf, "enabledFeatures=");
	if (p) {
		p += 16;
		size_t n = strcspn(p, "\r\n");
		if (n == 0 || n >= sizeof want) return; /* explicit opt-out (iap2_noenabled / iap2_notunnel) */
		memcpy(want, p, n), want[n] = 0;
	} else {
		/* Default to iAPChannel even if cpaac.ids is momentarily being refreshed at boot */
		snprintf(want, sizeof want, "iAPChannel");
	}
	int split_stepdown = ultra_split_stepdown();
	int ultra_raw = ultra_on() && !ultra_backoff_active();
	int ultra_cfg = ultra_raw && !split_stepdown;
	if (ultra_raw && split_stepdown) {
		static uint32_t last_split_w;
		uint32_t sw = effective_display_width();
		if (last_split_w != sw) {
			last_split_w = sw;
			L("ultra: Hyundai Split-Screen (%u px <= 1360) active - stepping down from 1920x720 Center_Display chrome to single-display Climate/Vehicle Apps + Side dock",
			  sw);
		}
	}
	void *(*str)(void *, const char *, uint32_t) = (void *(*)(void *, const char *, uint32_t))dlsym(RTLD_DEFAULT, "CFStringCreateWithCString");
	const void *(*get)(const void *, const void *) = (const void *(*)(const void *, const void *))dlsym(RTLD_DEFAULT, "CFDictionaryGetValue");
	void (*set)(void *, const void *, const void *) = (void (*)(void *, const void *, const void *))dlsym(RTLD_DEFAULT, "CFDictionarySetValue");
	void *(*mcopy)(void *, long, const void *) = (void *(*)(void *, long, const void *))dlsym(RTLD_DEFAULT, "CFDictionaryCreateMutableCopy");
	long (*count)(const void *) = (long (*)(const void *))dlsym(RTLD_DEFAULT, "CFArrayGetCount");
	const void *(*at)(const void *, long) = (const void *(*)(const void *, long))dlsym(RTLD_DEFAULT, "CFArrayGetValueAtIndex");
	unsigned long (*tid)(const void *) = (unsigned long (*)(const void *))dlsym(RTLD_DEFAULT, "CFGetTypeID");
	unsigned long (*atid)(void) = (unsigned long (*)(void))dlsym(RTLD_DEFAULT, "CFArrayGetTypeID");
	int32_t (*append)(void **, const char *, size_t) = (int32_t (*)(void **, const char *, size_t))dlsym(RTLD_DEFAULT, "CFArrayEnsureCreatedAndAppendCString");
	void (*rel)(const void *) = (void (*)(const void *))dlsym(RTLD_DEFAULT, "CFRelease");
	if (!str || !get || !set || !mcopy || !count || !at || !tid || !atid || !append || !rel) {
		L("enabledFeatures: CoreUtils functions missing - SETUP reply left as is");
		return;
	}
	void *kf = str(NULL, "features", 0x08000100), *ke = str(NULL, "enabledFeatures", 0x08000100);
	const void *offered = kf ? get(request, kf) : NULL;
	void *arr = NULL, *copy = NULL;
	char said[192] = "";
	if (!offered || tid(offered) != atid() || !ke || get(*response, ke)) goto out;
	long off_n = count(offered);
	/* #256: distinguish what the phone offers from what we can serve. */
	if (access(MIC_TRACE_FLAG, F_OK) == 0) {
		long enhanced = 0;
		for (long j = 0; j < off_n; j++)
			if (is_type(at(offered, j), "enhancedSiri")) enhanced++;
		L("mic-trace: SETUP enhancedSiri offers=%ld", enhanced);
	}
	int phone_has_uisync = 0;
	for (long j = 0; j < off_n; j++) {
		if (is_type(at(offered, j), "uiSync")) { phone_has_uisync = 1; break; }
	}
	__atomic_store_n(&g_phone_uisync, phone_has_uisync, __ATOMIC_RELEASE);
	int vs = vs_effective();
	int ultra = ultra_cfg && phone_has_uisync;
	if (ultra_cfg && !phone_has_uisync) {
		L("ultra: phone SETUP did not offer uiSync (existing Classic pairing) - using Classic vehicleStateProtocol");
	}
	if (ultra_cfg) ultra_repair_flag(!phone_has_uisync);
	pthread_mutex_lock(&g_sess_mu);
	if (g_uisync_session == session) g_uisync_session = NULL;
	pthread_mutex_unlock(&g_sess_mu);
	if (vs && !strstr(want, "vehicleStateProtocol"))
		snprintf(want + strlen(want), sizeof want - strlen(want), ",vehicleStateProtocol");
	if (ultra && !strstr(want, "altScreen"))
		snprintf(want + strlen(want), sizeof want - strlen(want), ",altScreen");
	if (ultra && !strstr(want, "uiSync"))
		snprintf(want + strlen(want), sizeof want - strlen(want), ",uiSync");
	/* the corner fix's optional features (cpaac.corners) + dock/ultra viewAreas */
	long cm, cva, cfeat;
	corners_cfg(&cm, &cva, &cfeat);
	int has_dock = dock_edge() >= 0;
	int apps = vs && !ultra && apps_effective();
	int themed = ultra || apps;
	if (session) {
		pthread_mutex_lock(&g_sess_mu);
		if (g_setup_session != session) g_setup_pairing = pairing_now();
		g_setup_session = session;
		g_setup_start_ms = mono_ms();
		g_setup_was_ultra = themed;
		g_setup_was_corners = (!themed && cm != 0);
		g_setup_was_vs_dock = (vs || has_dock);
		pthread_mutex_unlock(&g_sess_mu);
	}
	/* the same sessions for which AirPlayCopyServerInfo described view areas: every VS session has a dock */
	if ((cva || has_dock || vs) && !strstr(want, "viewAreas"))
		snprintf(want + strlen(want), sizeof want - strlen(want), ",viewAreas");
	if (cfeat && !strstr(want, "cornerMasks"))
		snprintf(want + strlen(want), sizeof want - strlen(want), ",cornerMasks");
	char *saveptr = NULL;
	for (char *tok = strtok_r(want, ",", &saveptr); tok; tok = strtok_r(NULL, ",", &saveptr)) {
		if (!vs && strcmp(tok, "vehicleStateProtocol") == 0) continue;
		if (!ultra && (strcmp(tok, "altScreen") == 0 || strcmp(tok, "uiSync") == 0)) continue;
		long i;
		for (i = 0; i < off_n && !is_type(at(offered, i), tok); i++) ;
		if (i == off_n) continue;
		if (append(&arr, tok, (size_t)-1) != 0) goto out;
		snprintf(said + strlen(said), sizeof said - strlen(said), "%s%s", said[0] ? ", " : "", tok);
	}
	if (!arr || !(copy = mcopy(NULL, 0, *response))) goto out;
	set(copy, ke, arr);
	rel(*response);
	*response = copy;
	L("enabledFeatures: [%s] added to the session SETUP reply", said);
	if (strstr(said, "uiSync")) {
		pthread_mutex_lock(&g_sess_mu);
		g_uisync_session = session;
		pthread_mutex_unlock(&g_sess_mu);
	}
out:
	if (arr) rel(arr);
	if (kf) rel(kf);
	if (ke) rel(ke);
}

/* ---- the iAP data stream (type 130) ----
 * Once told iAPChannel is enabled, the phone sends its iAP2 bytes on a stream of its own: a SETUP
 * {type 130, clientTypeUUID E9459FD0-..., seed, wantsDedicatedSocket} for a TCP connection to the
 * receiver. This SDK has no type 130 (it answers {} and the phone tears the session down, run 24),
 * so the shim serves it as LIVI does (livi-cp iap_tunnel.rs): a listener, reply {type 130,
 * streamID 1, dataPort}; the phone's side is ChaCha20-Poly1305 frames [len u16 LE][ct][tag 16]
 * (aad = the 2 length bytes, 64-bit nonce = frame counter) under HKDF-SHA512(pair-verify secret,
 * "DataStream-Salt<seed>", "DataStream-Output-Encryption-Key"), carrying packages
 * [size u32 BE][kind][0 x8][type][reply token u64][0 x4][body]; 'comm' bodies are iAP2 bytes and
 * go to the bridge as tunnel data records. Our replies still go as iAPSendMessage (as LIVI's). */
#define IAP_STREAM_UUID "E9459FD0-BCAD-4C45-820F-1E72447EF2F2"
typedef int32_t (*DeriveFn)(void *ps, const void *salt, size_t salt_len, const void *info, size_t info_len,
			    size_t key_len, void *out);
static pthread_mutex_t g_pairing_mu = PTHREAD_MUTEX_INITIALIZER;
static void *g_pairing;		/* retained pair-verify session of the connection that derived control keys */

static void *pairing_now(void)
{
	pthread_mutex_lock(&g_pairing_mu);
	void *p = g_pairing;
	pthread_mutex_unlock(&g_pairing_mu);
	return p;
}

static void release_pairing_session(void)
{
	static void (*cf_release)(const void *);
	if (!cf_release) cf_release = (void (*)(const void *))dlsym(RTLD_DEFAULT, "CFRelease");
	pthread_mutex_lock(&g_pairing_mu);
	void *old = g_pairing;
	g_pairing = NULL;
	pthread_mutex_unlock(&g_pairing_mu);
	if (old && cf_release) cf_release(old);
}

EXPORT int32_t PairingSessionDeriveKey(void *ps, const void *salt, size_t salt_len, const void *info, size_t info_len,
				       size_t key_len, void *out)
{
	static DeriveFn real;
	static const void *(*cf_retain)(const void *);
	static void (*cf_release)(const void *);
	if (!real) real = (DeriveFn)next("PairingSessionDeriveKey");
	if (!real) return ERR_PARAM;
	if (!disabled() && ps && salt && salt_len == 12 && memcmp(salt, "Control-Salt", 12) == 0) {
		if (!cf_retain) cf_retain = (const void *(*)(const void *))dlsym(RTLD_DEFAULT, "CFRetain");
		if (!cf_release) cf_release = (void (*)(const void *))dlsym(RTLD_DEFAULT, "CFRelease");
		pthread_mutex_lock(&g_pairing_mu);
		if (ps != g_pairing) {
			void *old = g_pairing;
			if (cf_retain) cf_retain(ps);
			g_pairing = ps;
			pthread_mutex_unlock(&g_pairing_mu);
			if (old && cf_release) cf_release(old);
			L("pairing: control keys derived (session %p) - retained for data streams", ps);
		} else {
			pthread_mutex_unlock(&g_pairing_mu);
		}
	}
	return real(ps, salt, salt_len, info, info_len, key_len, out);
}

typedef int32_t (*OpenFn)(const uint8_t *key, const uint8_t *nonce, const void *aad, size_t aad_len,
			  const void *ct, size_t ct_len, void *pt, const uint8_t *tag);
/* The type-130 streams the shim serves: the iAP stream, the two vehicle-state lanes (while VS_INFO
 * exists), and the CarPlay Ultra uiSync lane (while ULTRA_FLAG exists), answered by iap2vs. */
enum { DS_IAP, DS_VS0, DS_VS1, DS_UISYNC, DS_KINDS };
static const char *const ds_name[DS_KINDS] = {"iAP data stream", "vehicle state 0", "vehicle state 1", "uiSync"};
static const char *const ds_uuid[DS_KINDS] = {IAP_STREAM_UUID, VS_UUID_NORMAL, VS_UUID_HIGH, UISYNC_UUID};
static const int64_t ds_stream_id[DS_KINDS] = {1, 130, 131, 132};
struct ds { void *owner; int lfd; int kind; unsigned gen; uint8_t key[32], wkey[32]; /* phone -> car, car -> phone */ };
static volatile unsigned g_ds_gen[DS_KINDS];
static void *g_ds_owner[DS_KINDS];
static volatile unsigned g_alt_gen;
static void *g_alt_owner;
static int g_alt_cfd = -1;
static pthread_mutex_t g_ds_owner_mu = PTHREAD_MUTEX_INITIALIZER;
static int g_ds_cfd = -1;	/* the iAP stream's connection */
static unsigned long g_ds_in;

/* ---- answering on the vehicle-state & uiSync lanes (LIVI iap_tunnel.rs duplex()) ----
 * The phone's messages go to iap2vs over VS_UP, its answers come back over VS_DOWN; both carry
 * ['V' 'S' lane 0][session tag u32 BE][length u32 BE][OPACK message] (lane 0/1 = vehicleState, 2 = uiSync).
 * An answer leaves as an 'asyn' 'cmnd' package on its lane, a 'sync' package from the phone also gets an
 * empty 'rply'; sealed like the phone's frames, under "DataStream-Input-Encryption-Key". */
#define VS_UP CPAAC_RUNDIR "/cpvs.up"
#define VS_DOWN CPAAC_RUNDIR "/cpvs.down"
#define VS_FRAME 0x4000
#define VS_MSG_MAX (1u << 22)
typedef int32_t (*SealFn)(const uint8_t *key, const uint8_t *nonce, const void *aad, size_t aad_len,
			  const void *pt, size_t pt_len, void *ct, uint8_t *tag);
static struct vs_tx { pthread_mutex_t mu; void *owner; int fd; uint64_t ctr; uint8_t key[32]; } g_vs_tx[3] = {
	{PTHREAD_MUTEX_INITIALIZER, NULL, -1, 0, {0}},
	{PTHREAD_MUTEX_INITIALIZER, NULL, -1, 0, {0}},
	{PTHREAD_MUTEX_INITIALIZER, NULL, -1, 0, {0}}};
static int g_vs_up = -1;
static unsigned g_vs_session;	/* + 1 at every session teardown / new session setup */
static uint32_t vs_tag(void) { return ((uint32_t)getpid() << 12) + __atomic_load_n(&g_vs_session, __ATOMIC_ACQUIRE); }

static int ds_shutdown_session(void *session)
{
	int owned[DS_KINDS] = {0}, alt_owned = 0, ds_cfd = -1, vs_gone;
	pthread_mutex_lock(&g_ds_owner_mu);
	for (int k = 0; k < DS_KINDS; k++) {
		if (!session || g_ds_owner[k] == session) {
			g_ds_owner[k] = NULL;
			__atomic_add_fetch(&g_ds_gen[k], 1u, __ATOMIC_ACQ_REL);
			owned[k] = 1;
		}
	}
	/* The phone may be back before its old session ends, and has then taken over some of the lanes: the end of the
	 * old session must leave the iAP connection and the vehicle-state tag of the new one alone. */
	vs_gone = owned[DS_VS0] || owned[DS_VS1] ||
		  ((owned[DS_IAP] || owned[DS_UISYNC]) && !g_ds_owner[DS_VS0] && !g_ds_owner[DS_VS1]);
	if (!session || g_alt_owner == session) {
		g_alt_owner = NULL;
		__atomic_add_fetch(&g_alt_gen, 1u, __ATOMIC_ACQ_REL);
		alt_owned = 1;
	}
	if (!session || owned[DS_IAP]) {
		ds_cfd = g_ds_cfd;
		if (ds_cfd >= 0) {
			(void)shutdown(ds_cfd, SHUT_RDWR);
			g_ds_cfd = -1;
		}
	}
	if (!session || alt_owned) {
		if (g_alt_cfd >= 0) {
			(void)shutdown(g_alt_cfd, SHUT_RDWR);
			g_alt_cfd = -1;
		}
	}
	pthread_mutex_unlock(&g_ds_owner_mu);
	if (vs_gone) {
		__atomic_add_fetch(&g_vs_session, 1u, __ATOMIC_ACQ_REL);
	}
	for (int lane = 0; lane < 3; lane++) {
		struct vs_tx *vt = &g_vs_tx[lane];
		pthread_mutex_lock(&vt->mu);
		if (vt->fd >= 0 && (!session || vt->owner == session)) {
			(void)shutdown(vt->fd, SHUT_RDWR);
			vt->fd = -1;
			vt->owner = NULL;
		}
		pthread_mutex_unlock(&vt->mu);
	}
	return ds_cfd;
}

/* one package to the phone; 0 if it went out whole, -1 if the lane is not connected or failed */
static int vs_send(int lane, const char *kind, const char *type, const unsigned char *token, const unsigned char *body, uint32_t n)
{
	static SealFn seal;
	if (!seal) seal = (SealFn)dlsym(RTLD_DEFAULT, "chacha20_poly1305_encrypt_all_64x64");
	uint32_t size = 32 + n;
	unsigned char *pkg = seal ? calloc(1, size) : NULL, *out = malloc(2 + VS_FRAME + 16);
	struct vs_tx *t = &g_vs_tx[lane];
	int ok = 0;
	if (pkg && out) {
		pkg[0] = (unsigned char)(size >> 24), pkg[1] = (unsigned char)(size >> 16), pkg[2] = (unsigned char)(size >> 8), pkg[3] = (unsigned char)size;
		memcpy(pkg + 4, kind, 4);
		if (type) memcpy(pkg + 16, type, 4);
		if (token) memcpy(pkg + 20, token, 8);
		if (n) memcpy(pkg + 32, body, n);
		pthread_mutex_lock(&t->mu);
		ok = t->fd >= 0;
		for (uint32_t off = 0; ok && off < size; off += VS_FRAME) {
			uint32_t len = size - off < VS_FRAME ? size - off : VS_FRAME;
			unsigned char nonce[8];
			for (int i = 0; i < 8; i++) nonce[i] = (unsigned char)(t->ctr >> (8 * i));
			out[0] = (unsigned char)len, out[1] = (unsigned char)(len >> 8);
			seal(t->key, nonce, out, 2, pkg + off, len, out + 2, out + 2 + len);
			t->ctr++;
			for (size_t at = 0, all = 2 + len + 16; ok && at < all;) {
				ssize_t w = send(t->fd, out + at, all - at, MSG_NOSIGNAL);	/* SO_SNDTIMEO set */
				if (w > 0) at += (size_t)w;
				else if (!(w < 0 && errno == EINTR)) ok = 0;
			}
			if (!ok) {	/* a part-sent frame cannot be continued: end the lane, its thread closes it */
				L("vehicle state %d: send failed (errno %d) - closing the lane", lane, errno);
				shutdown(t->fd, SHUT_RDWR);
				t->fd = -1;
			}
		}
		pthread_mutex_unlock(&t->mu);
	}
	free(pkg), free(out);
	return ok ? 0 : -1;
}

static int vs_read(int fd, unsigned char *p, size_t n)
{
	while (n) {
		ssize_t r = read(fd, p, n);
		if (r > 0) p += r, n -= (size_t)r;
		else if (!(r < 0 && errno == EINTR)) return -1;
	}
	return 0;
}

/* iap2vs -> the phone */
static void *vs_down_thread(void *arg)
{
	int fd = (int)(intptr_t)arg;
	unsigned long sent = 0;
	unsigned char h[12];
	while (vs_read(fd, h, 12) == 0) {
		uint32_t n;
		while (n = (uint32_t)h[8] << 24 | (uint32_t)h[9] << 16 | (uint32_t)h[10] << 8 | h[11],
		       h[0] != 'V' || h[1] != 'S' || h[2] > 2 || h[3] || n > VS_MSG_MAX) {
			memmove(h, h + 1, 11);	/* iap2vs was restarted halfway through a message */
			if (vs_read(fd, h + 11, 1) != 0) goto out;
		}
		unsigned char *body = malloc(n ? n : 1);
		if (!body || vs_read(fd, body, n) != 0) { free(body); break; }
		uint32_t tag = (uint32_t)h[4] << 24 | (uint32_t)h[5] << 16 | (uint32_t)h[6] << 8 | h[7];
		int lane = h[2], st = -1;
		if (tag == vs_tag()) {
			st = vs_send(lane, "asyn", "cmnd", NULL, body, n);
			if (st != 0 && lane <= 1) lane = !lane, st = vs_send(lane, "asyn", "cmnd", NULL, body, n);
		}
		if (++sent <= VS_LOG_PKGS || sent % 200 == 0 || st != 0)
			L("vehicle state %d: -> answer #%lu, %u B%s", lane, sent, n,
			  st == 0 ? "" : tag == vs_tag() ? " LOST (no lane connected)" : " dropped (session gone)");
		free(body);
	}
out:
	L("vehicle state: answers from iap2vs ended (errno %d)", errno);
	close(fd);
	return NULL;
}

/* opens the FIFOs once they exist (the bridge script makes them); called at each lane's SETUP */
static void vs_open(void)
{
	static pthread_mutex_t mu = PTHREAD_MUTEX_INITIALIZER;
	pthread_mutex_lock(&mu);
	if (g_vs_up < 0) {
		int up = open(VS_UP, O_RDWR | O_NONBLOCK | O_CLOEXEC), down = up >= 0 ? open(VS_DOWN, O_RDWR | O_CLOEXEC) : -1;
		pthread_t t;
		if (down >= 0 && pthread_create(&t, NULL, vs_down_thread, (void *)(intptr_t)down) == 0) {
			pthread_detach(t);
			__atomic_store_n(&g_vs_up, up, __ATOMIC_RELEASE);
			L("vehicle state: FIFOs open - iap2vs answers the phone");
		} else {
			if (up >= 0) close(up);
			if (down >= 0) close(down);
			L("vehicle state: no FIFOs at %s - listening only", VS_UP);
		}
	}
	pthread_mutex_unlock(&mu);
}

static size_t g_vs_owed;	/* under vs_forward's lock: bytes of a cut-off message that are still to come */

/* the phone -> iap2vs. Whole messages only: iap2vs not reading for a second loses this one */
static void vs_forward(int lane, const unsigned char *body, uint32_t n)
{
	static pthread_mutex_t mu = PTHREAD_MUTEX_INITIALIZER;
	int fd = __atomic_load_n(&g_vs_up, __ATOMIC_ACQUIRE);
	if (fd < 0) return;
	uint32_t tag = vs_tag();
	unsigned char h[12] = {'V', 'S', (unsigned char)lane, 0, (unsigned char)(tag >> 24), (unsigned char)(tag >> 16),
			       (unsigned char)(tag >> 8), (unsigned char)tag, (unsigned char)(n >> 24), (unsigned char)(n >> 16),
			       (unsigned char)(n >> 8), (unsigned char)n};
	const unsigned char *parts[2] = {h, body};
	size_t lens[2] = {sizeof h, n};
	int waited = 0;
	size_t sent = 0;
	pthread_mutex_lock(&mu);
	/* The end of a message that was cut off, as in tun_send(): iap2vs still counts on these bytes and would take
	 * the next messages for them */
	while (g_vs_owed > 0 && waited < 1000) {
		static const unsigned char zero[512];
		ssize_t w = write(fd, zero, g_vs_owed < sizeof zero ? g_vs_owed : sizeof zero);
		if (w > 0) { g_vs_owed -= (size_t)w; continue; }
		if (w < 0 && errno != EAGAIN && errno != EINTR) { waited = 1000; break; }
		struct pollfd pf = {fd, POLLOUT, 0};
		poll(&pf, 1, 50), waited += 50;
	}
	for (int i = 0; i < 2 && waited < 1000; i++)
		for (size_t off = 0; off < lens[i] && waited < 1000;) {
			ssize_t w = write(fd, parts[i] + off, lens[i] - off);
			if (w > 0) { off += (size_t)w, sent += (size_t)w; continue; }
			if (w < 0 && errno != EAGAIN && errno != EINTR) waited = 1000;
			struct pollfd pf = {fd, POLLOUT, 0};
			if (waited < 1000) poll(&pf, 1, 50), waited += 50;
		}
	if (sent > 0 && sent < lens[0] + lens[1]) g_vs_owed = lens[0] + lens[1] - sent;
	pthread_mutex_unlock(&mu);
	if (waited >= 1000) L("vehicle state %d: iap2vs not reading - %u bytes lost", lane, n);
}

/* one vehicle-state package from the phone: logged (header + the first bytes of its OPACK body) and
 * appended whole to VS_DUMP (capped) for decoding off the car */
static unsigned long g_vs_pkgs[3];
static void vs_package(int lane, const unsigned char *h, uint32_t size)
{
	unsigned long n = __atomic_add_fetch(&g_vs_pkgs[lane], 1ul, __ATOMIC_RELAXED);
	if (n <= VS_LOG_PKGS || n % 200 == 0) {
		static const char dig[] = "0123456789abcdef";
		char kind[5], type[5], hex[2 * 96 + 1];
		for (int i = 0; i < 4; i++) {
			kind[i] = (h[4 + i] >= 0x20 && h[4 + i] < 0x7f) ? (char)h[4 + i] : '.';
			type[i] = (h[16 + i] >= 0x20 && h[16 + i] < 0x7f) ? (char)h[16 + i] : '.';
		}
		kind[4] = type[4] = 0;
		uint64_t token = 0;
		for (int i = 0; i < 8; i++) token = token << 8 | h[20 + i];
		uint32_t body = size - 32, show = body < 96 ? body : 96;
		for (uint32_t i = 0; i < show; i++) hex[2 * i] = dig[h[32 + i] >> 4], hex[2 * i + 1] = dig[h[32 + i] & 15];
		hex[2 * show] = 0;
		L("vehicle state %d: <- #%lu kind '%s' type '%s' token %016llx, %u B: %s%s", lane, n, kind, type,
		  (unsigned long long)token, body, hex, show < body ? "..." : "");
	}
	int diag = 0;
	hot_cfg_get(NULL, &diag, NULL, NULL, NULL, NULL);
	if (!diag) return;
	char path[64];
	snprintf(path, sizeof path, VS_DUMP, lane);
	int fd = open(path, O_WRONLY | O_CREAT | O_APPEND | O_CLOEXEC | O_NOFOLLOW, 0644);
	if (fd < 0) return;
	off_t at = lseek(fd, 0, SEEK_END);
	if (at >= 0 && (uint64_t)at + size <= VS_DUMP_MAX) (void)!write(fd, h, size);
	close(fd);
}

static void ds_packages(int kind, unsigned char *plain, size_t *have)
{
	size_t off = 0;
	while (*have - off >= 32) {
		const unsigned char *h = plain + off;
		uint32_t size = (uint32_t)h[0] << 24 | (uint32_t)h[1] << 16 | (uint32_t)h[2] << 8 | h[3];
		if (size < 32 || size > (1u << 22)) {
			L("%s: implausible package size %u - dropping the buffer", ds_name[kind], size);
			*have = 0;
			return;
		}
		if (*have - off < size) break;
		if (kind != DS_IAP) {
			int lane = kind - DS_VS0;
			vs_package(lane, h, size);
			if (g_vs_up >= 0 && memcmp(h + 4, "rply", 4) != 0) {
				if (memcmp(h + 4, "sync", 4) == 0) vs_send(lane, "rply", NULL, h + 20, NULL, 0);
				vs_forward(lane, h + 32, size - 32);
			}
		} else if (memcmp(h + 16, "comm", 4) == 0 && size > 32) {
			if (++g_ds_in <= 3 || g_ds_in % 500 == 0) L("iAP data stream: <- phone %u bytes (%lu in)", size - 32, g_ds_in);
			tun_send(2, h + 32, size - 32);
		} else if (g_ds_in < 3) {
			L("iAP data stream: package '%.4s' kind '%.4s' (%u bytes) skipped", (const char *)h + 16, (const char *)h + 4, size - 32);
		}
		off += size;
	}
	memmove(plain, plain + off, *have - off);
	*have -= off;
}

static void *ds_thread(void *arg)
{
	struct ds *d = arg;
	const char *name = ds_name[d->kind];
	OpenFn open_frame = (OpenFn)dlsym(RTLD_DEFAULT, "chacha20_poly1305_decrypt_all_64x64");
	unsigned char *sealed = malloc(0x4000 + 18 + 65536), *plain = malloc(1u << 23);
	while (open_frame && sealed && plain && d->gen == g_ds_gen[d->kind]) {
		struct pollfd pf = {d->lfd, POLLIN, 0};
		int pr = poll(&pf, 1, 500);
		if (pr == 0) continue;
		if (pr < 0) {
			if (errno == EINTR) continue;
			break;
		}
		if (d->gen != g_ds_gen[d->kind]) break;
		int cfd = accept(d->lfd, NULL, NULL);
		if (cfd < 0) {
			if (errno == EINTR || errno == EAGAIN) continue;
			break;
		}
		if (d->gen != g_ds_gen[d->kind]) { close(cfd); break; }
		if (d->kind == DS_IAP) {
			pthread_mutex_lock(&g_ds_owner_mu);
			if (d->gen != __atomic_load_n(&g_ds_gen[d->kind], __ATOMIC_ACQUIRE)) {
				pthread_mutex_unlock(&g_ds_owner_mu);
				close(cfd);
				break;
			}
			if (g_ds_cfd >= 0 && g_ds_cfd != cfd) (void)shutdown(g_ds_cfd, SHUT_RDWR);
			g_ds_cfd = cfd;
			pthread_mutex_unlock(&g_ds_owner_mu);
		} else {
			struct vs_tx *t = &g_vs_tx[d->kind - DS_VS0];
			struct timeval tv = {2, 0};
			setsockopt(cfd, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof tv);
			pthread_mutex_lock(&t->mu);
			if (t->fd >= 0 && t->fd != cfd) (void)shutdown(t->fd, SHUT_RDWR);
			t->owner = d->owner;
			t->fd = cfd, t->ctr = 0;
			memcpy(t->key, d->wkey, sizeof t->key);
			pthread_mutex_unlock(&t->mu);
		}
		L("%s: phone connected", name);
		size_t have = 0, phave = 0;
		uint64_t ctr = 0;
		for (;;) {
			/* wake up every 1 s on all lanes (including DS_IAP) to notice generation changes */
			struct pollfd cp = {cfd, POLLIN, 0};
			int q = poll(&cp, 1, 1000);
			if (q < 0 && errno == EINTR) continue;
			if (q == 0) {
				if (d->gen != __atomic_load_n(&g_ds_gen[d->kind], __ATOMIC_ACQUIRE)) break;
				continue;
			}
			ssize_t r = q < 0 ? -1 : read(cfd, sealed + have, 0x4000 + 18 + 65536 - have);
			if (r <= 0) break;
			have += (size_t)r;
			size_t off = 0;
			int bad = 0;
			while (have - off >= 2) {
				size_t len = sealed[off] | (size_t)sealed[off + 1] << 8;
				if (have - off < 2 + len + 16) break;
				unsigned char nonce[8];
				for (int i = 0; i < 8; i++) nonce[i] = (unsigned char)(ctr >> (8 * i));
				if (phave + len > (1u << 23) ||
				    open_frame(d->key, nonce, sealed + off, 2, sealed + off + 2, len, plain + phave, sealed + off + 2 + len) != 0) {
					bad = 1;
					break;
				}
				ctr++, phave += len, off += 2 + len + 16;
			}
			if (bad) {
				L("%s: frame %llu failed to decrypt - closing", name, (unsigned long long)ctr);
				break;
			}
			memmove(sealed, sealed + off, have - off);
			have -= off;
			ds_packages(d->kind, plain, &phave);
		}
		if (d->kind == DS_IAP) {
			pthread_mutex_lock(&g_ds_owner_mu);
			if (g_ds_cfd == cfd) g_ds_cfd = -1;
			close(cfd);
			pthread_mutex_unlock(&g_ds_owner_mu);
		} else {
			struct vs_tx *t = &g_vs_tx[d->kind - DS_VS0];
			pthread_mutex_lock(&t->mu);
			if (t->fd == cfd) {
				t->fd = -1;
				t->owner = NULL;
			}
			close(cfd);
			pthread_mutex_unlock(&t->mu);
		}
		L("%s: connection closed (%llu frames)", name, (unsigned long long)ctr);
	}
	if (!open_frame) L("%s: chacha20_poly1305_decrypt_all_64x64 missing", name);
	close(d->lfd);
	free(sealed), free(plain), free(d);
	return NULL;
}

/* the SETUP's streams[] entries the shim serves (type 130, a known clientTypeUUID, a seed): the iAP
 * stream always, the vehicle-state lanes only while VS_INFO exists; the other type-130 ones
 * (uiSync, videoPlayback, ...) stay the SDK's */
struct ds_want { int kind; uint64_t seed; };
static int ds_wanted(void *session, const void *request, struct ds_want *out, int max)
{
	void *(*str)(void *, const char *, uint32_t) = (void *(*)(void *, const char *, uint32_t))dlsym(RTLD_DEFAULT, "CFStringCreateWithCString");
	const void *(*get)(const void *, const void *) = (const void *(*)(const void *, const void *))dlsym(RTLD_DEFAULT, "CFDictionaryGetValue");
	long (*count)(const void *) = (long (*)(const void *))dlsym(RTLD_DEFAULT, "CFArrayGetCount");
	const void *(*at)(const void *, long) = (const void *(*)(const void *, long))dlsym(RTLD_DEFAULT, "CFArrayGetValueAtIndex");
	int (*num)(const void *, long, void *) = (int (*)(const void *, long, void *))dlsym(RTLD_DEFAULT, "CFNumberGetValue");
	unsigned long (*tid)(const void *) = (unsigned long (*)(const void *))dlsym(RTLD_DEFAULT, "CFGetTypeID");
	unsigned long (*atid)(void) = (unsigned long (*)(void))dlsym(RTLD_DEFAULT, "CFArrayGetTypeID");
	unsigned long (*dtid)(void) = (unsigned long (*)(void))dlsym(RTLD_DEFAULT, "CFDictionaryGetTypeID");
	void (*rel)(const void *) = (void (*)(const void *))dlsym(RTLD_DEFAULT, "CFRelease");
	if (!str || !get || !count || !at || !num || !tid || !atid || !dtid || !rel) return 0;
	void *ks = str(NULL, "streams", 0x08000100), *kt = str(NULL, "type", 0x08000100),
	     *ku = str(NULL, "clientTypeUUID", 0x08000100), *kd = str(NULL, "seed", 0x08000100);
	int found = 0, vs = vs_effective(), ultra_now = ultra_effective(), ultra = ultra_now || uisync_promised(session);
	const void *streams = ks ? get(request, ks) : NULL;
	if (streams && tid(streams) != atid()) streams = NULL;
	for (long i = 0; streams && kt && ku && kd && i < count(streams) && found < max; i++) {
		const void *e = at(streams, i);
		if (!e || tid(e) != dtid()) continue;
		const void *t = get(e, kt), *u = get(e, ku), *sd = get(e, kd);
		int64_t type = 0, v = 0;
		if (!t || !num(t, 4 /* kCFNumberSInt64Type */, &type) || type != 130 || !u || !sd || !num(sd, 4, &v)) continue;
		for (int k = 0; k < DS_KINDS; k++) {
			if (!is_type(u, ds_uuid[k])) continue;
			if ((k == DS_VS0 || k == DS_VS1) && !vs) {
				L("%s: SETUP offered but the vehicle state is off - left to the SDK", ds_name[k]);
				break;
			}
			if (k == DS_UISYNC && !ultra) {
				L("%s: SETUP offered but CarPlay Ultra is off (%s) - left to the SDK", ds_name[k], ultra_off_reason());
				break;
			}
			if (k == DS_UISYNC) {
				pthread_mutex_lock(&g_sess_mu);
				double since = session == g_setup_session && g_setup_start_ms > 0.0 ? mono_ms() - g_setup_start_ms : -1.0;
				pthread_mutex_unlock(&g_sess_mu);
				if (since >= 0.0) L("%s: asked for %.1f s after the session SETUP", ds_name[k], since / 1000.0);
				if (!ultra_now)
					L("%s: CarPlay Ultra is off now (%s), but this session was promised it - answered; the change counts from the next session",
					  ds_name[k], ultra_off_reason());
			}
			out[found].kind = k, out[found].seed = (uint64_t)v, found++;
			break;
		}
	}
	if (ks) rel(ks);
	if (kt) rel(kt);
	if (ku) rel(ku);
	if (kd) rel(kd);
	return found;
}

/* the SDK's reply with {type: 130, streamID, dataPort} appended to its streams[] for each stream served */
static void *ds_reply(const void *old, int n, const int *kinds, const int *ports)
{
	void *(*str)(void *, const char *, uint32_t) = (void *(*)(void *, const char *, uint32_t))dlsym(RTLD_DEFAULT, "CFStringCreateWithCString");
	void *(*mdict)(void *, long, const void *, const void *) = (void *(*)(void *, long, const void *, const void *))dlsym(RTLD_DEFAULT, "CFDictionaryCreateMutable");
	void *(*mdcopy)(void *, long, const void *) = (void *(*)(void *, long, const void *))dlsym(RTLD_DEFAULT, "CFDictionaryCreateMutableCopy");
	void *(*marr)(void *, long, const void *) = (void *(*)(void *, long, const void *))dlsym(RTLD_DEFAULT, "CFArrayCreateMutable");
	void *(*macopy)(void *, long, const void *) = (void *(*)(void *, long, const void *))dlsym(RTLD_DEFAULT, "CFArrayCreateMutableCopy");
	void (*add)(void *, const void *) = (void (*)(void *, const void *))dlsym(RTLD_DEFAULT, "CFArrayAppendValue");
	void *(*mnum)(void *, long, const void *) = (void *(*)(void *, long, const void *))dlsym(RTLD_DEFAULT, "CFNumberCreate");
	const void *(*get)(const void *, const void *) = (const void *(*)(const void *, const void *))dlsym(RTLD_DEFAULT, "CFDictionaryGetValue");
	void (*set)(void *, const void *, const void *) = (void (*)(void *, const void *, const void *))dlsym(RTLD_DEFAULT, "CFDictionarySetValue");
	unsigned long (*tid)(const void *) = (unsigned long (*)(const void *))dlsym(RTLD_DEFAULT, "CFGetTypeID");
	unsigned long (*atid)(void) = (unsigned long (*)(void))dlsym(RTLD_DEFAULT, "CFArrayGetTypeID");
	void (*rel)(const void *) = (void (*)(const void *))dlsym(RTLD_DEFAULT, "CFRelease");
	const void *kcb = dlsym(RTLD_DEFAULT, "kCFLDictionaryKeyCallBacksCFLTypes"),
		   *vcb = dlsym(RTLD_DEFAULT, "kCFLDictionaryValueCallBacksCFLTypes"),
		   *acb = dlsym(RTLD_DEFAULT, "kCFLArrayCallBacksCFLTypes");
	if (!str || !mdict || !mdcopy || !marr || !macopy || !add || !mnum || !get || !set || !tid || !atid || !rel ||
	    !kcb || !vcb || !acb)
		return NULL;
	void *ks = str(NULL, "streams", 0x08000100);
	const void *had = (old && ks) ? get(old, ks) : NULL;
	void *top = old ? mdcopy(NULL, 0, old) : mdict(NULL, 0, kcb, vcb);
	void *arr = (had && tid(had) == atid()) ? macopy(NULL, 0, had) : marr(NULL, 0, acb);
	if (!ks || !top || !arr) goto fail;
	for (int j = 0; j < n; j++) {
		void *e = mdict(NULL, 0, kcb, vcb);
		if (!e) goto fail;
		const char *keys[3] = {"type", "streamID", "dataPort"};
		int64_t vals[3] = {130, ds_stream_id[kinds[j]], ports[j]};
		for (int i = 0; i < 3; i++) {
			void *kk = str(NULL, keys[i], 0x08000100), *v = mnum(NULL, 4, &vals[i]);
			if (kk && v) set(e, kk, v);
			if (kk) rel(kk);
			if (v) rel(v);
		}
		add(arr, e);
		rel(e);
	}
	set(top, ks, arr);
	rel(arr), rel(ks);
	return top;
fail:
	if (top) rel(top);
	if (arr) rel(arr);
	if (ks) rel(ks);
	return NULL;
}

/* one served stream: its read key (HKDF of the pair-verify secret, "DataStream-Salt<seed>",
 * "DataStream-Output-Encryption-Key"), a TCP listener and its thread; 0 and the port if it runs */
static int ds_listen(void *session, int kind, uint64_t seed, int *port_out)
{
	static DeriveFn derive;
	static const void *(*cf_retain)(const void *);
	static void (*cf_release)(const void *);
	if (!derive) derive = (DeriveFn)next("PairingSessionDeriveKey");
	if (!cf_retain) cf_retain = (const void *(*)(const void *))dlsym(RTLD_DEFAULT, "CFRetain");
	if (!cf_release) cf_release = (void (*)(const void *))dlsym(RTLD_DEFAULT, "CFRelease");
	pthread_mutex_lock(&g_pairing_mu);
	void *ps = g_pairing;
	if (ps && cf_retain) cf_retain(ps);
	pthread_mutex_unlock(&g_pairing_mu);
	if (!ps || !derive) {
		if (ps && cf_release) cf_release(ps);
		L("%s: SETUP but no pair-verify session seen - left to the SDK", ds_name[kind]);
		return -1;
	}
	struct ds *d = calloc(1, sizeof *d);
	char salt[48];
	int n = snprintf(salt, sizeof salt, "DataStream-Salt%llu", (unsigned long long)seed);
	static const char info[] = "DataStream-Output-Encryption-Key";
	if (!d || derive(ps, salt, (size_t)n, info, sizeof info - 1, 32, d->key) != 0) {
		if (cf_release) cf_release(ps);
		L("%s: key derivation failed", ds_name[kind]);
		free(d);
		return -1;
	}
	static const char winfo[] = "DataStream-Input-Encryption-Key";
	if (kind != DS_IAP) {
		if (derive(ps, salt, (size_t)n, winfo, sizeof winfo - 1, 32, d->wkey) != 0) {
			if (cf_release) cf_release(ps);
			L("%s: write key derivation failed", ds_name[kind]);
			free(d);
			return -1;
		}
		vs_open();
	}
	if (cf_release) cf_release(ps);
	d->owner = session;
	d->kind = kind;
	d->lfd = socket(AF_INET6, SOCK_STREAM | SOCK_CLOEXEC, 0);
	int no = 0, yes = 1;
	struct sockaddr_in6 a = {.sin6_family = AF_INET6};
	socklen_t al = sizeof a;
	if (d->lfd < 0 || setsockopt(d->lfd, IPPROTO_IPV6, IPV6_V6ONLY, &no, sizeof no) != 0 ||
	    setsockopt(d->lfd, SOL_SOCKET, SO_REUSEADDR, &yes, sizeof yes) != 0 || bind(d->lfd, (struct sockaddr *)&a, sizeof a) != 0 ||
	    listen(d->lfd, 2) != 0 || getsockname(d->lfd, (struct sockaddr *)&a, &al) != 0) {
		L("%s: listener failed (errno %d)", ds_name[kind], errno);
		if (d->lfd >= 0) close(d->lfd);
		free(d);
		return -1;
	}
	pthread_mutex_lock(&g_ds_owner_mu);
	if (g_ds_owner[kind] && g_ds_owner[kind] != session && kind == DS_VS1) {
		__atomic_add_fetch(&g_vs_session, 1u, __ATOMIC_ACQ_REL);
	}
	g_ds_owner[kind] = session;
	d->gen = __atomic_add_fetch(&g_ds_gen[kind], 1u, __ATOMIC_ACQ_REL);
	pthread_mutex_unlock(&g_ds_owner_mu);
	pthread_t t;
	if (pthread_create(&t, NULL, ds_thread, d) != 0) {
		L("%s: thread failed", ds_name[kind]);
		close(d->lfd), free(d);
		return -1;
	}
	pthread_detach(t);
	*port_out = ntohs(a.sin6_port);
	L("%s: SETUP answered - listening on port %d (seed %llu)", ds_name[kind], *port_out, (unsigned long long)seed);
	return 0;
}

static void data_stream_setup(void *session, const void *request, void **response)
{
	struct ds_want w[DS_KINDS + 1];
	int n = ds_wanted(session, request, w, DS_KINDS + 1), kinds[DS_KINDS + 1], ports[DS_KINDS + 1], k = 0;
	for (int i = 0; i < n; i++)
		if (ds_listen(session, w[i].kind, w[i].seed, &ports[k]) == 0) kinds[k++] = w[i].kind;
	if (!k) return;
	void *reply = ds_reply(response ? *response : NULL, k, kinds, ports);
	if (!reply) {
		L("data streams: could not build the SETUP reply");
		return;
	}
	void (*rel)(const void *) = (void (*)(const void *))dlsym(RTLD_DEFAULT, "CFRelease");
	if (*response && rel) rel(*response);
	*response = reply;
}

/* ---- CarPlay Ultra virtual cluster stream (type 111, STREAM_ALT_SCREEN) ----
 * The Gen5W_L 320.17 SDK's AirPlayReceiverSessionSetup rejects stream type 111 with
 * "Unsupported stream type". When CarPlay Ultra is active, we strip {type: 111} from
 * request["streams"] before calling real() (skipping real() altogether if 111 was the sole stream
 * in that SETUP step), accept the phone's virtual cluster H.264 TCP connection on an ephemeral
 * dual-stack port, discard its bytes cleanly, and return {type: 111, dataPort: port} in response. */
struct alt_sink { int lfd; unsigned gen; };

/* The SDK never hears of stream 111, so once the main screen stops (Car home screen, native menus) it
 * counts the session as idle and ends it after 30 s without a datagram on its keepAlivePort (DLT:
 * "Keep alive thread timeout"). The phone still has its 111 stream and sends none (#2). While that
 * stream's connection is up we send one ourselves over loopback. TCP keepalive ends the connection when
 * the phone is gone, so a real loss still times out in the SDK. Opt-out: cpaac.noaltka. */
#ifndef ALT_KA_MS
#define ALT_KA_MS 5000.0
#endif
static int g_keepalive_port;	/* keepAlivePort of the last wireless session SETUP reply, 0 = none */

static void alt_tcp_keepalive(int cfd)
{
	int on = 1, idle = 5, intvl = 5, cnt = 3;
	(void)setsockopt(cfd, SOL_SOCKET, SO_KEEPALIVE, &on, sizeof on);
	(void)setsockopt(cfd, IPPROTO_TCP, TCP_KEEPIDLE, &idle, sizeof idle);
	(void)setsockopt(cfd, IPPROTO_TCP, TCP_KEEPINTVL, &intvl, sizeof intvl);
	(void)setsockopt(cfd, IPPROTO_TCP, TCP_KEEPCNT, &cnt, sizeof cnt);
}

/* ULTRA_LOG: this workaround's own log, so that a report shows whether it works (collected as cpaac-ultra.log) */
static void alt_log(const char *f, ...)
{
	char b[320];
	double now = mono_ms();
	int n = snprintf(b, sizeof b, "[%9.3f] ", now / 1e3);
	va_list ap;
	va_start(ap, f);
	n += vsnprintf(b + n, sizeof b - (size_t)n - 1, f, ap);
	va_end(ap);
	if (n > (int)sizeof b - 2) n = sizeof b - 2;
	b[n++] = '\n';
	int fd = open(ULTRA_LOG, O_WRONLY | O_CREAT | O_APPEND | O_CLOEXEC | O_NOFOLLOW, 0644);
	if (fd < 0) return;
	if (lseek(fd, 0, SEEK_END) < 256 * 1024) (void)!write(fd, b, (size_t)n);
	close(fd);
}

/* What the kernel says about the UDP socket on port: bytes nobody has read yet, drops, and whether
 * libAirPlay's _IdleStateKeepAliveInitialize (0x19b92..0x19bd2) opened keepAliveSock in AF_INET6 (udp6,
 * when the iPhone connected over IPv6 fe80::) or AF_INET (udp, when the iPhone connected over IPv4 10.42.0.x). */
static void alt_ka_socket(int port, char *out, size_t cap, int *family_out)
{
	static const char *const tab[2] = {"/proc/net/udp6", "/proc/net/udp"};
	snprintf(out, cap, "no UDP socket on port %d", port);
	for (int t = 0; t < 2; t++) {
		FILE *f = fopen(tab[t], "re");
		char line[320];
		while (f && fgets(line, sizeof line, f)) {
			unsigned lport, unread;
			unsigned long drops;
			if (sscanf(line, " %*d: %*[0-9A-Fa-f]:%x %*[0-9A-Fa-f]:%*x %*x %*x:%x %*x:%*x %*x %*u %*u %*u %*d %*s %lu",
				   &lport, &unread, &drops) != 3 || (int)lport != port) continue;
			if (family_out) *family_out = (t == 0) ? AF_INET6 : AF_INET;
			snprintf(out, cap, "SDK socket (%s): %u bytes unread, %lu drops", tab[t] + 10, unread, drops);
			fclose(f);
			return;
		}
		if (f) fclose(f);
	}
}

struct alt_ka { int ufd, fam, port; double next, since, last_data; unsigned long sent, failed; unsigned long long bytes; };

/* one datagram to the SDK's keepalive socket; verified in libAirPlay _IdleStateKeepAliveThread (0x13a50..0x13cca):
 * keepAliveSock ([session+0x1950]) is unconnected and resets select()'s 30 s timer on any datagram whose first byte
 * does not carry bit 0x20 (low-power sleep beacon). */
static void alt_keepalive(struct alt_ka *k)
{
	static const unsigned char beat[8];
	int port = __atomic_load_n(&g_keepalive_port, __ATOMIC_ACQUIRE);
	double now = mono_ms();
	if (now < k->next) return;
	k->next = now + ALT_KA_MS;
	if (port <= 0) {
		if (!k->failed++) alt_log("no keepAlivePort in the SETUP reply - nothing sent");
		return;
	}
	if (disabled() || access(NOALTKA_FLAG, F_OK) == 0) return;
	char sock[96];
	int fam = k->fam ? k->fam : AF_INET6;
	alt_ka_socket(port, sock, sizeof sock, &fam);	/* before sending: family + what is left of previous ones */
	if (k->ufd >= 0 && (k->fam != fam || k->port != port)) {
		close(k->ufd);
		k->ufd = -1;
	}
	if (k->ufd < 0) {
		k->ufd = socket(fam, SOCK_DGRAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
		if (k->ufd >= 0) {
			int rc;
			if (fam == AF_INET) {
				struct sockaddr_in to4 = {.sin_family = AF_INET, .sin_port = htons((uint16_t)port)};
				to4.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
				rc = connect(k->ufd, (struct sockaddr *)&to4, sizeof to4);
			} else {
				struct sockaddr_in6 to6 = {.sin6_family = AF_INET6, .sin6_port = htons((uint16_t)port), .sin6_addr = IN6ADDR_LOOPBACK_INIT};
				rc = connect(k->ufd, (struct sockaddr *)&to6, sizeof to6);
			}
			if (rc != 0) close(k->ufd), k->ufd = -1;
			else k->fam = fam, k->port = port;
		}
	}
	int ok = k->ufd >= 0 && write(k->ufd, beat, sizeof beat) == (ssize_t)sizeof beat, err = ok ? 0 : errno;
	if (ok) k->sent++;
	else k->failed++;
	alt_log("keepalive %lu to port %d (%s): %s (errno %d) | %s | phone's cluster stream: %llu bytes, last %.1f s ago",
		k->sent + k->failed, port, fam == AF_INET ? "v4" : "v6", ok ? "sent" : "FAILED", err, sock, k->bytes, (now - k->last_data) / 1e3);
}

static void *alt_screen_thread(void *arg)
{
	struct alt_sink *a = arg;
	unsigned char *buf = malloc(65536);
	while (buf && a->gen == g_alt_gen) {
		struct pollfd pf = {a->lfd, POLLIN, 0};
		int pr = poll(&pf, 1, 500);
		if (pr == 0) continue;
		if (pr < 0) {
			if (errno == EINTR) continue;
			break;
		}
		if (a->gen != g_alt_gen) break;
		int cfd = accept(a->lfd, NULL, NULL);
		if (cfd < 0) {
			if (errno == EINTR || errno == EAGAIN) continue;
			break;
		}
		pthread_mutex_lock(&g_ds_owner_mu);
		if (a->gen != __atomic_load_n(&g_alt_gen, __ATOMIC_ACQUIRE)) {
			pthread_mutex_unlock(&g_ds_owner_mu);
			close(cfd);
			break;
		}
		if (g_alt_cfd >= 0 && g_alt_cfd != cfd) (void)shutdown(g_alt_cfd, SHUT_RDWR);
		g_alt_cfd = cfd;
		pthread_mutex_unlock(&g_ds_owner_mu);
		L("ultra cluster (type 111): phone connected");
		struct alt_ka k = {.ufd = -1, .since = mono_ms(), .last_data = mono_ms()};
		const char *why = "session ended by the car";
		alt_log("phone connected, keepAlivePort %d%s", __atomic_load_n(&g_keepalive_port, __ATOMIC_ACQUIRE),
			access(NOALTKA_FLAG, F_OK) == 0 ? ", keepalives off (cpaac.noaltka)" : "");
		alt_tcp_keepalive(cfd);
		for (;;) {
			alt_keepalive(&k);
			struct pollfd cp = {cfd, POLLIN, 0};
			int q = poll(&cp, 1, 1000);
			if (q < 0 && errno == EINTR) continue;
			if (q == 0) {
				if (a->gen != __atomic_load_n(&g_alt_gen, __ATOMIC_ACQUIRE)) break;
				continue;
			}
			ssize_t r = q < 0 ? -1 : recv(cfd, buf, 65536, 0);
			if (r <= 0) {
				if (a->gen == __atomic_load_n(&g_alt_gen, __ATOMIC_ACQUIRE))
					why = r == 0 ? "closed by the phone" : strerror(errno);
				break;
			}
			k.bytes += (unsigned long long)r, k.last_data = mono_ms();
		}
		pthread_mutex_lock(&g_ds_owner_mu);
		if (g_alt_cfd == cfd) g_alt_cfd = -1;
		close(cfd);
		pthread_mutex_unlock(&g_ds_owner_mu);
		if (k.ufd >= 0) close(k.ufd);
		alt_log("connection over after %.1f s (%s): %lu keepalives sent, %lu failed", (mono_ms() - k.since) / 1e3, why, k.sent, k.failed);
		L("ultra cluster (type 111): connection closed (%llu bytes drained, %lu keepalives)", k.bytes, k.sent);
	}
	close(a->lfd);
	free(buf);
	free(a);
	return NULL;
}

static int alt_screen_listen(void *session, int *port_out)
{
	struct alt_sink *a = calloc(1, sizeof *a);
	if (!a) return -1;
	a->lfd = socket(AF_INET6, SOCK_STREAM | SOCK_CLOEXEC, 0);
	int no = 0, yes = 1;
	struct sockaddr_in6 sa = {.sin6_family = AF_INET6};
	socklen_t sl = sizeof sa;
	if (a->lfd < 0 || setsockopt(a->lfd, IPPROTO_IPV6, IPV6_V6ONLY, &no, sizeof no) != 0 ||
	    setsockopt(a->lfd, SOL_SOCKET, SO_REUSEADDR, &yes, sizeof yes) != 0 ||
	    bind(a->lfd, (struct sockaddr *)&sa, sizeof sa) != 0 || listen(a->lfd, 2) != 0 ||
	    getsockname(a->lfd, (struct sockaddr *)&sa, &sl) != 0) {
		L("ultra cluster (type 111): listener failed (errno %d)", errno);
		if (a->lfd >= 0) close(a->lfd);
		free(a);
		return -1;
	}
	pthread_mutex_lock(&g_ds_owner_mu);
	g_alt_owner = session;
	a->gen = __atomic_add_fetch(&g_alt_gen, 1u, __ATOMIC_ACQ_REL);
	pthread_mutex_unlock(&g_ds_owner_mu);
	pthread_t t;
	if (pthread_create(&t, NULL, alt_screen_thread, a) != 0) {
		L("ultra cluster (type 111): thread failed");
		close(a->lfd);
		free(a);
		return -1;
	}
	pthread_detach(t);
	*port_out = ntohs(sa.sin6_port);
	L("ultra cluster (type 111): SETUP answered - draining on port %d", *port_out);
	return 0;
}

static int alt_screen_filter_request(void *session, const void *request, void **filtered_out, int *only_alt_out, int *port_out)
{
	struct cfl c;
	if (!request || !cfl_load(&c)) return 0;
	const void *streams = cfl_get(&c, request, "streams");
	if (!streams || c.tid(streams) != c.atid()) return 0;
	long n = c.count(streams), has_alt = 0;
	for (long i = 0; i < n; i++) {
		const void *e = c.at(streams, i);
		if (c.tid(e) == c.dtid() && cfl_num(&c, e, "type") == STREAM_TYPE_ALT_SCREEN) has_alt = 1;
	}
	if (!has_alt) return 0;
	if (alt_screen_listen(session, port_out) != 0) return 0;
	void *rem = cfl_arr(&c);
	if (!rem) return 0;
	for (long i = 0; i < n; i++) {
		const void *e = c.at(streams, i);
		if (c.tid(e) == c.dtid() && cfl_num(&c, e, "type") == STREAM_TYPE_ALT_SCREEN) continue;
		c.add(rem, e);
	}
	if (c.count(rem) == 0) {
		c.rel(rem);
		*only_alt_out = 1;
		*filtered_out = NULL;
		return 1;
	}
	void *copy = c.mdcopy(NULL, 0, request);
	if (!copy) {
		c.rel(rem);
		return 0;
	}
	cfl_put(&c, copy, "streams", rem);
	*only_alt_out = 0;
	*filtered_out = copy;
	return 1;
}

static void alt_screen_append_reply(void **response, int port)
{
	struct cfl c;
	if (!response || !cfl_load(&c)) return;
	void *top = *response ? c.mdcopy(NULL, 0, *response) : cfl_dict(&c);
	const void *had = *response ? cfl_get(&c, *response, "streams") : NULL;
	void *arr = cfl_arr(&c), *e = cfl_dict(&c);
	if (top && arr && e) {
		if (had && c.tid(had) == c.atid()) {
			long hn = c.count(had);
			for (long i = 0; i < hn; i++) c.add(arr, c.at(had, i));
		}
		cfl_int(&c, e, "type", STREAM_TYPE_ALT_SCREEN);
		cfl_int(&c, e, "dataPort", port);
		c.add(arr, e);
		cfl_set(&c, top, "streams", arr);
		if (*response) c.rel(*response);
		*response = top;
		top = NULL;
	}
	if (e) c.rel(e);
	if (arr) c.rel(arr);
	if (top) c.rel(top);
}

/* ---- the first picture ----
 * The logs show when the session starts and the first sound, but not the first picture. The main screen is
 * stream 110: the SDK opens a TCP port for it (dataPort in its SETUP reply) and the phone sends H.264 there.
 * One thread per stream asks the kernel (TCP_INFO) how much has arrived on that connection. It never reads the
 * data and stops after 30 s of video, or PIC_WAIT_MS without any. Arrived video is not yet a drawn picture. */
#ifndef PIC_FD_DIR
#define PIC_FD_DIR "/proc/self/fd"
#endif
#ifndef PIC_WAIT_MS
#define PIC_WAIT_MS 300000.0
#endif
#define PIC_STREAMS 20	/* logged per process */
static unsigned g_pic_gen;
struct pic { int port; unsigned gen; double t0; };

/* bytes received so far on fd if it is the phone's connection to our local port, -1 = it is not, -2 = kernel too old */
static long long pic_bytes(int fd, int port)
{
	struct sockaddr_storage a;
	socklen_t n = sizeof a;
	if (getsockname(fd, (struct sockaddr *)&a, &n) != 0) return -1;
	int lport = a.ss_family == AF_INET6 ? ntohs(((struct sockaddr_in6 *)&a)->sin6_port)
		  : a.ss_family == AF_INET ? ntohs(((struct sockaddr_in *)&a)->sin_port) : -1;
	n = sizeof a;
	if (lport != port || getpeername(fd, (struct sockaddr *)&a, &n) != 0) return -1;	/* the listening socket has no peer */
	unsigned char ti[136];	/* struct tcp_info up to tcpi_bytes_received (Linux 4.1), newer than our headers */
	uint64_t got;
	n = sizeof ti;
	if (getsockopt(fd, IPPROTO_TCP, TCP_INFO, ti, &n) != 0) return -1;
	if (n < sizeof ti) return -2;
	memcpy(&got, ti + 128, sizeof got);
	return (long long)got;
}

static int pic_find(int port)
{
	DIR *d = opendir(PIC_FD_DIR);
	struct dirent *e;
	int fd = -1;
	while (d && fd < 0 && (e = readdir(d)))
		if (e->d_name[0] >= '0' && e->d_name[0] <= '9' && pic_bytes(atoi(e->d_name), port) != -1) fd = atoi(e->d_name);
	if (d) closedir(d);
	return fd;
}

static void *pic_thread(void *arg)
{
	static const double at[] = {1, 3, 10, 30};
	struct pic p = *(struct pic *)arg;
	free(arg);
	double first = 0, now;
	long long got = 0;
	size_t mark = 0;
	int fd = -1;
	char line[120] = "";
	while (mark < sizeof at / sizeof at[0] && __atomic_load_n(&g_pic_gen, __ATOMIC_ACQUIRE) == p.gen) {
		now = mono_ms();
		if (fd < 0) fd = pic_find(p.port);
		if (fd >= 0) {
			long long b = pic_bytes(fd, p.port);
			if (b == -2) {
				L("picture: this kernel does not count received bytes - not logged");
				return NULL;
			}
			if (b < 0) break;	/* closed */
			got = b;
		}
		if (!first && got > 0) {
			first = now;
			L("picture: first video from the phone, %.1f s after its screen stream was set up", (now - p.t0) / 1e3);
		}
		if (!first && now - p.t0 > PIC_WAIT_MS) {
			L("picture: no video from the phone in %.0f s", PIC_WAIT_MS / 1e3);
			return NULL;
		}
		while (first && mark < sizeof at / sizeof at[0] && now - first >= at[mark] * 1e3) {
			size_t n = strlen(line);
			snprintf(line + n, sizeof line - n, "%s%lld kB in %.0f s", n ? ", " : "", got / 1024, at[mark++]);
		}
		/* quick around the start, then slow: a phone can wait minutes until the driver opens CarPlay */
		usleep(first || now - p.t0 < 30000 ? 100000 : 1000000);
	}
	if (line[0]) L("picture: video received: %s", line);	/* a still loading screen needs far less than a drawn one */
	return NULL;
}

static void pic_watch(int port)
{
	static int streams, told;
	if (port < 0 && !told++) L("picture: the main screen's SETUP reply has no dataPort - not logged");
	if (port <= 0 || __atomic_fetch_add(&streams, 1, __ATOMIC_RELAXED) >= PIC_STREAMS) return;
	struct pic *p = malloc(sizeof *p);
	pthread_t t;
	if (!p) return;
	p->port = port;
	p->t0 = mono_ms();
	p->gen = __atomic_add_fetch(&g_pic_gen, 1, __ATOMIC_ACQ_REL);
	if (pthread_create(&t, NULL, pic_thread, p) != 0) free(p);
	else pthread_detach(t);
}

/* dataPort of the main screen stream (type 110) in a SETUP reply, 0 = no such stream, -1 = it has no port */
static int pic_port(const void *response)
{
	struct cfl c;
	if (!response || !cfl_load(&c)) return 0;
	const void *s = cfl_get(&c, response, "streams");
	long n = s && c.tid(s) == c.atid() ? c.count(s) : 0;
	for (long i = 0; i < n; i++) {
		const void *e = c.at(s, i);
		if (e && c.tid(e) == c.dtid() && cfl_num(&c, e, "type") == 110) {
			int port = (int)cfl_num(&c, e, "dataPort");
			return port > 0 ? port : -1;
		}
	}
	return 0;
}
/* ---- end of the first picture ---- */

EXPORT int32_t AirPlayReceiverSessionSetup(void *session, const void *request, void **response)
{
	static SessSetupFn real;
	static int dumps;
	if (!real) real = (SessSetupFn)next("AirPlayReceiverSessionSetup");
	if (!real) return ERR_PARAM;
	int wireless = !disabled() && session_is_wireless(session);
	void *filtered = NULL;
	int had_alt = 0, only_alt = 0, alt_port = 0;
	if (wireless && request && response && (ultra_effective() || uisync_promised(session))) {
		had_alt = alt_screen_filter_request(session, request, &filtered, &only_alt, &alt_port);
	}
	int32_t st;
	if (had_alt && only_alt) {
		*response = NULL;
		alt_screen_append_reply(response, alt_port);
		st = *response ? 0 : ERR_PARAM;
	} else {
		st = real(session, filtered ? filtered : request, response);
		if (filtered) {
			void (*rel)(const void *) = (void (*)(const void *))dlsym(RTLD_DEFAULT, "CFRelease");
			if (rel) rel(filtered);
		}
		if (st == 0 && had_alt) {
			alt_screen_append_reply(response, alt_port);
		}
	}
	if (st == 0 && request && response && !disabled()) {
		if (session_is_wireless(session)) {
			/* If an older session hung without TEARDOWN and a new wireless session starts SETUP,
			 * retire the stale g_session now so tun_down_thread never writes to the dead session. */
			pthread_mutex_lock(&g_sess_mu);
			if (g_session && session && g_session != session) {
				g_torn_session = g_session;
				g_session = NULL;
				__atomic_store_n(&g_session_wireless, 0, __ATOMIC_RELEASE);
			}
			if (session && g_torn_session == session) {
				g_torn_session = NULL;
			}
			pthread_mutex_unlock(&g_sess_mu);
			struct cfl c;
			if (*response && cfl_load(&c) && !cfl_get(&c, request, "streams"))
				__atomic_store_n(&g_keepalive_port, (int)cfl_num(&c, *response, "keepAlivePort"), __ATOMIC_RELEASE);
			if (*response) enable_features(session, request, response);
			data_stream_setup(session, request, response);
			pic_watch(pic_port(*response));
		} else {
			static void *last_wired;
			if (__atomic_exchange_n(&last_wired, session, __ATOMIC_RELAXED) != session)
				L("SETUP: wired session %p - leaving enabledFeatures/type-130 untouched", session);
		}
	}
	if (dumps < SETUP_DUMPS) {
		dumps++;
		L("SETUP #%d: status %d", dumps, st);
		dump_plist("SETUP request", dumps, request);
		dump_plist("SETUP response", dumps, response ? *response : NULL);
	}
	return st;
}

/* ---- the RTSP "Server: AirTunes/<version>" header ----
 * libAirPlay adds it with HTTPHeader_AddFieldF(hdr, "Server", "AirTunes/%s", "320.17.6") (libCoreUtils,
 * variadic, through the PLT). Our entry point is a tail-jump trampoline: it saves the argument
 * registers (and xmm0-7), asks srv_arg() whether this is that header, swaps the 4th argument (the version) if so,
 * restores everything and jumps to the real function - every other call passes untouched. */
static int32_t addf_missing_stub(void)
{
	return ERR_PARAM;
}
__attribute__((visibility("hidden"))) void *g_addf_real = (void *)addf_missing_stub;
static void resolve_addf_real(void)
{
	void *p = __atomic_load_n(&g_addf_real, __ATOMIC_ACQUIRE);
	if (p == (void *)addf_missing_stub) {
		void *r = dlsym(RTLD_NEXT, "HTTPHeader_AddFieldF");
		if (r) __atomic_store_n(&g_addf_real, r, __ATOMIC_RELEASE);
	}
}
__attribute__((visibility("hidden"), used)) const char *srv_arg(const char *name, const char *fmt, const char *arg)
{
	resolve_addf_real();
	if (g_srcvers[0] && name && fmt && strcmp(name, "Server") == 0 && strcmp(fmt, "AirTunes/%s") == 0 && !disabled()) {
		if (wired_passthrough_now())
			return arg;
		static int said;
		if (!said++) L("RTSP Server header: AirTunes/%s -> AirTunes/%s", arg ? arg : "?", g_srcvers);
		return g_srcvers;
	}
	return arg;
}
__asm__(
	".text\n"
	".globl HTTPHeader_AddFieldF\n"
	".type HTTPHeader_AddFieldF,@function\n"
	"HTTPHeader_AddFieldF:\n"
	/* 7 pushes + 128 bytes keep the stack 16-byte aligned for the call; xmm0-7 carry float varargs */
	"	push %rdi\n	push %rsi\n	push %rdx\n	push %rcx\n	push %r8\n	push %r9\n	push %rax\n"
	"	sub $128, %rsp\n"
	"	movdqu %xmm0, 0(%rsp)\n	movdqu %xmm1, 16(%rsp)\n	movdqu %xmm2, 32(%rsp)\n	movdqu %xmm3, 48(%rsp)\n"
	"	movdqu %xmm4, 64(%rsp)\n	movdqu %xmm5, 80(%rsp)\n	movdqu %xmm6, 96(%rsp)\n	movdqu %xmm7, 112(%rsp)\n"
	"	mov %rsi, %rdi\n	mov %rdx, %rsi\n	mov %rcx, %rdx\n"
	"	call srv_arg\n"
	"	mov %rax, 152(%rsp)\n" /* the saved rcx: 128 + 3 * 8 */
	"	movdqu 0(%rsp), %xmm0\n	movdqu 16(%rsp), %xmm1\n	movdqu 32(%rsp), %xmm2\n	movdqu 48(%rsp), %xmm3\n"
	"	movdqu 64(%rsp), %xmm4\n	movdqu 80(%rsp), %xmm5\n	movdqu 96(%rsp), %xmm6\n	movdqu 112(%rsp), %xmm7\n"
	"	add $128, %rsp\n"
	"	pop %rax\n	pop %r9\n	pop %r8\n	pop %rcx\n	pop %rdx\n	pop %rsi\n	pop %rdi\n"
	"	jmp *g_addf_real(%rip)\n"
	".size HTTPHeader_AddFieldF, .-HTTPHeader_AddFieldF\n");

/* ---- GStreamer, looked up at run time (1.8.3 on the unit) ---- */
typedef struct {
	void (*eos)(void *sink, void *user);
	int (*new_preroll)(void *sink, void *user);
	int (*new_sample)(void *sink, void *user);
	void *reserved[4];
} AppSinkCallbacks;

static struct {
	int ok;
	int (*init_check)(int *, char ***, void **);
	void *(*parse_launch)(const char *, void **);
	void *(*bin_get_by_name)(void *, const char *);
	void *(*element_get_static_pad)(void *, const char *);
	int (*element_set_state)(void *, int);
	void *(*pad_new)(const char *, int);
	int (*pad_set_active)(void *, int);
	int (*pad_link)(void *, void *);
	int (*pad_push)(void *, void *);
	int (*pad_push_event)(void *, void *);
	void *(*event_new_stream_start)(const char *);
	void *(*event_new_caps)(void *);
	void *(*event_new_segment)(const void *);
	void *(*segment_new)(void);
	void (*segment_init)(void *, int);
	void (*segment_free)(void *);
	void *(*caps_from_string)(const char *);
	void *(*buffer_new_allocate)(void *, size_t, void *);
	size_t (*buffer_fill)(void *, size_t, const void *, size_t);
	size_t (*buffer_extract)(void *, size_t, void *, size_t);
	size_t (*buffer_get_sizes_range)(void *, unsigned, int, size_t *, size_t *);
	void (*mini_object_unref)(void *);
	void (*object_unref)(void *);
	void (*app_sink_set_callbacks)(void *, AppSinkCallbacks *, void *, void (*)(void *));
	void *(*app_sink_pull_sample)(void *);
	void *(*sample_get_buffer)(void *);
} G;

static int gst_load(void)
{
	static pthread_mutex_t mu = PTHREAD_MUTEX_INITIALIZER;
	pthread_mutex_lock(&mu);
	if (!G.ok) {
#define S(f, n) if (!(*(void **)&G.f = dlsym(RTLD_DEFAULT, n))) { L("gst: missing %s", n); goto out; }
		S(init_check, "gst_init_check") S(parse_launch, "gst_parse_launch") S(bin_get_by_name, "gst_bin_get_by_name")
		S(element_get_static_pad, "gst_element_get_static_pad") S(element_set_state, "gst_element_set_state")
		S(pad_new, "gst_pad_new") S(pad_set_active, "gst_pad_set_active") S(pad_link, "gst_pad_link")
		S(pad_push, "gst_pad_push") S(pad_push_event, "gst_pad_push_event")
		S(event_new_stream_start, "gst_event_new_stream_start") S(event_new_caps, "gst_event_new_caps")
		S(event_new_segment, "gst_event_new_segment") S(segment_new, "gst_segment_new")
		S(segment_init, "gst_segment_init") S(segment_free, "gst_segment_free")
		S(caps_from_string, "gst_caps_from_string") S(buffer_new_allocate, "gst_buffer_new_allocate")
		S(buffer_fill, "gst_buffer_fill") S(buffer_extract, "gst_buffer_extract")
		S(buffer_get_sizes_range, "gst_buffer_get_sizes_range") S(mini_object_unref, "gst_mini_object_unref")
		S(object_unref, "gst_object_unref") S(app_sink_set_callbacks, "gst_app_sink_set_callbacks")
		S(app_sink_pull_sample, "gst_app_sink_pull_sample") S(sample_get_buffer, "gst_sample_get_buffer")
#undef S
		if (!G.init_check(NULL, NULL, NULL)) { L("gst: gst_init_check failed"); goto out; }
		G.ok = 1;
	}
out:
	pthread_mutex_unlock(&mu);
	return G.ok;
}

/* ---- our converter ---- */
typedef struct {
	uint32_t magic;
	uint32_t codec;		/* FMT_AAC or FMT_OPUS */
	uint32_t pkt_frames;	/* output frames one packet decodes to (the silence fill) */
	ASBD src, dst;
	uint8_t asc[64];
	size_t asc_len;
	void *pipe, *srcpad, *sink;
	int broken;		/* how often the pipeline could not be built: silence until the next try */
	double retry_ms;	/* when that is */
	pthread_mutex_t pipe_mu;/* strict lock order: pipe_mu -> mu */
	pthread_mutex_t mu;
	uint8_t *pcm;		/* decoded, not yet handed out */
	size_t pcm_len, pcm_cap;
	unsigned long packets, frames_out, silent, errors;
	struct {		/* audio check on the decoded PCM, see check_audio */
		double hp_x[2], hp_y[2], prev;	/* high-pass state (mid), previous mid sample */
		double mid, side, hp, diff, n;	/* this window */
		double t_mid, t_side, t_hp, t_diff, n_tot, t_quiet; /* the whole stream */
		double t_n;				/* frames into this window */
		double b0, b1, b2, a1, a2, fc;
	} ac;
	int enc;		/* lpcm -> Opus (microphone), see enc_fill; pcm then holds one packet's input */
	OpusEncoder *opus;	/* NULL: no encoder for the format, silent frames */
	uint8_t frame[16];	/* the silent Opus packet */
	size_t frame_len;
	uint32_t pending;	/* input frames taken towards the next packet */
	unsigned long bytes;
	double worst_ms;
	int wav_fd;		/* fd + 1 of the decoded-PCM recording, 0 = none (see wav_open) */
	uint32_t wav_frames, wav_max;
	char wav_name[64];
} Conv;

#define MAXCONV 16
static Conv *g_convs[MAXCONV];
static pthread_mutex_t g_convs_mu = PTHREAD_MUTEX_INITIALIZER;
static Conv *ours(void *p)
{
	Conv *c = NULL;
	pthread_mutex_lock(&g_convs_mu);
	for (int i = 0; i < MAXCONV; i++) if (g_convs[i] && g_convs[i] == p) c = g_convs[i];
	pthread_mutex_unlock(&g_convs_mu);
	return c;
}
static int reg(Conv *c, int add)
{
	int ok = 0;
	pthread_mutex_lock(&g_convs_mu);
	for (int i = 0; i < MAXCONV && !ok; i++)
		if (add ? !g_convs[i] : g_convs[i] == c) { g_convs[i] = add ? c : NULL; ok = 1; }
	pthread_mutex_unlock(&g_convs_mu);
	return ok;
}

static int freq_index(uint32_t rate)
{
	static const uint32_t t[] = {96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000};
	for (int i = 0; i < 12; i++) if (t[i] == rate) return i;
	return -1;
}

#define CONV_PCM_CAP_MAX (4u * 1024u * 1024u)

static int on_sample(void *sink, void *user)
{
	Conv *c = user;
	void *s = G.app_sink_pull_sample(sink);
	if (!s) return 0;
	void *buf = G.sample_get_buffer(s);
	size_t n = buf ? G.buffer_get_sizes_range(buf, 0, -1, NULL, NULL) : 0;
	pthread_mutex_lock(&c->mu);
	if (n && n <= CONV_PCM_CAP_MAX && c->pcm_len <= CONV_PCM_CAP_MAX - n) {
		if (c->pcm_len + n > c->pcm_cap) {
			size_t cap = (c->pcm_len + n) * 2;
			if (cap > CONV_PCM_CAP_MAX) cap = CONV_PCM_CAP_MAX;
			uint8_t *p = realloc(c->pcm, cap);
			if (p) { c->pcm = p; c->pcm_cap = cap; }
		}
		if (c->pcm_len + n <= c->pcm_cap)
			c->pcm_len += G.buffer_extract(buf, 0, c->pcm + c->pcm_len, n);
	}
	pthread_mutex_unlock(&c->mu);
	G.mini_object_unref(s);
	return 0; /* GST_FLOW_OK */
}

static void pipe_down(Conv *c)
{
	if (c->pipe) { G.element_set_state(c->pipe, 1 /* NULL */); G.object_unref(c->pipe); }
	if (c->srcpad) G.object_unref(c->srcpad);
	if (c->sink) G.object_unref(c->sink);
	c->pipe = c->srcpad = c->sink = NULL;
}

#define PIPE_TRIES 10		/* each may take 0.1 s, so not for ever */
#define PIPE_RETRY_MS 2000.0

static int pipe_up(Conv *c)
{
	if (c->pipe) return 1;
	if (c->broken && (c->broken >= PIPE_TRIES || mono_ms() < c->retry_ms)) return 0;
	if (!gst_load()) goto fail_early;
	char hex[2 * sizeof c->asc + 1], desc[640];
	for (size_t i = 0; i < c->asc_len; i++) snprintf(hex + 2 * i, 3, "%02x", c->asc[i]);
	hex[2 * c->asc_len] = 0;
	/* libavcodec's Opus decoder always outputs 48 kHz, hence the resampler for Opus only */
	snprintf(desc, sizeof desc,
		 "%s name=d ! audioconvert dithering=none noise-shaping=none ! %saudio/x-raw,format=S16LE,layout=interleaved,rate=%u,channels=%u"
		 " ! appsink name=k sync=false async=false enable-last-sample=false",
		 c->codec == FMT_OPUS ? "avdec_opus" : "avdec_aac", c->codec == FMT_OPUS ? "audioresample ! " : "",
		 c->dst.rate, c->dst.channels);
	void *err = NULL, *dec = NULL, *sinkpad = NULL, *caps = NULL, *seg = NULL;
	c->pipe = G.parse_launch(desc, &err);
	if (!c->pipe || err) {
		struct { uint32_t domain; int code; char *message; } *ge = err;	/* GError */
		L("gst: parse_launch failed (%s)", ge && ge->message ? ge->message : "no reason given");
		void (*efree)(void *) = (void (*)(void *))dlsym(RTLD_DEFAULT, "g_error_free");
		if (err && efree) efree(err);
		goto fail;
	}
	dec = G.bin_get_by_name(c->pipe, "d");
	c->sink = G.bin_get_by_name(c->pipe, "k");
	sinkpad = dec ? G.element_get_static_pad(dec, "sink") : NULL;
	c->srcpad = G.pad_new("cpaac_src", 1 /* GST_PAD_SRC */);
	if (!dec || !c->sink || !sinkpad || !c->srcpad) { L("gst: element/pad lookup failed"); goto fail; }
	AppSinkCallbacks cb = {0};
	cb.new_sample = on_sample;
	G.app_sink_set_callbacks(c->sink, &cb, c, NULL);
	G.pad_set_active(c->srcpad, 1);
	int lr = G.pad_link(c->srcpad, sinkpad);
	if (lr != 0) { L("gst: pad_link -> %d", lr); goto fail; }
	int sr = G.element_set_state(c->pipe, 4 /* PLAYING */);
	if (sr == 0 /* FAILURE */) { L("gst: set PLAYING failed"); goto fail; }
	char cs[400];
	if (c->codec == FMT_OPUS) /* gst-libav 1.8 has no Opus caps mapping: its sink pad takes unknown/unknown */
		snprintf(cs, sizeof cs, "unknown/unknown,rate=(int)48000,channels=(int)%u", c->src.channels);
	else
		snprintf(cs, sizeof cs,
			 "audio/mpeg,mpegversion=(int)4,stream-format=(string)raw,rate=(int)%u,channels=(int)%u,codec_data=(buffer)%s",
			 c->src.rate, c->src.channels, hex);
	caps = G.caps_from_string(cs);
	seg = G.segment_new();
	if (!caps || !seg) { L("gst: caps/segment failed"); goto fail; }
	G.segment_init(seg, 3 /* GST_FORMAT_TIME */);
	G.pad_push_event(c->srcpad, G.event_new_stream_start("cpaac"));
	G.pad_push_event(c->srcpad, G.event_new_caps(caps));
	G.pad_push_event(c->srcpad, G.event_new_segment(seg));
	G.mini_object_unref(caps);
	G.segment_free(seg);
	G.object_unref(sinkpad);
	G.object_unref(dec);
	c->broken = 0;
	L("decoder up: %s -> S16LE %u Hz x%u (set_state %d)", cs, c->dst.rate, c->dst.channels, sr);
	return 1;
fail:
	if (caps) G.mini_object_unref(caps);
	if (seg) G.segment_free(seg);
	if (sinkpad) G.object_unref(sinkpad);
	if (dec) G.object_unref(dec);
	pipe_down(c);
fail_early:
	c->broken++;
	c->retry_ms = mono_ms() + PIPE_RETRY_MS;
	L("decoder unavailable - this stream plays silence%s", c->broken < PIPE_TRIES ? ", next try in 2 s" : "");
	return 0;
}

/* The microphone side, lpcm -> Opus. The unit has no Opus encoder (FFmpeg 3.0, no libopus), and its
 * stub returns success for lpcm -> 'opus' without ever storing the converter (AudioConverterNew
 * 0x16d22), so libAirPlay used a converter that was never made: AppProjection died with SIGSEGV 1.4 ms
 * after Siri opened the microphone (run 30). This one encodes with libopus (compiled in, see build.sh),
 * one packet per pkt_frames of PCM taken at the receiver's pace. If the encoder cannot be made for the
 * format, it sends a silent Opus packet instead (Siri/calls run, the phone hears nothing): a CELT frame
 * whose range-coded payload is ff fe decodes to digital silence (its first symbol is the silence flag);
 * 2.5..20 ms is one frame, longer is a code-3 packet of 20 ms frames. */
static size_t opus_silence(uint32_t frames, uint32_t rate, uint32_t channels, uint8_t *p, size_t cap)
{
	uint32_t q = rate ? (uint32_t)((uint64_t)frames * 400 / rate) : 8; /* in 2.5 ms */
	uint8_t s = channels == 2 ? 4 : 0;
	int lm = q == 1 ? 0 : q == 2 ? 1 : q == 4 ? 2 : q == 8 ? 3 : -1;
	if (lm >= 0 || q % 8 || q / 8 > 48 || 2 + 2 * (q / 8) > cap) {
		p[0] = (uint8_t)(((28 + (lm >= 0 ? lm : 3)) << 3) | s); /* CELT-only fullband, code 0 */
		p[1] = 0xff, p[2] = 0xfe;
		return 3;
	}
	p[0] = (uint8_t)((31 << 3) | s | 3);	/* CELT fullband 20 ms, code 3: M CBR frames */
	p[1] = (uint8_t)(q / 8);
	for (uint32_t i = 0; i < q / 8; i++) p[2 + 2 * i] = 0xff, p[3 + 2 * i] = 0xfe;
	return 2 + 2 * (q / 8);
}

/* An encoder for 16-bit native PCM at one of Opus' rates, same rate and channels in and out, and a
 * frame length Opus has (2.5, 5, 10, 20, 40 or 60 ms); voice tuning, 24 kbit/s per channel. */
static OpusEncoder *mic_encoder(const ASBD *src, const ASBD *dst, uint32_t frames, int *kbps)
{
	uint32_t r = dst->rate, q = (uint32_t)((uint64_t)frames * 400 / r);
	if (src->rate != r || src->channels != dst->channels || src->bits != 16 || src->bytes_per_frame != 2 * src->channels ||
	    (src->flags & 2 /* big-endian */) || (uint64_t)q * r != (uint64_t)frames * 400 ||
	    !(q == 1 || q == 2 || q == 4 || q == 8 || q == 16 || q == 24) ||
	    !(r == 8000 || r == 12000 || r == 16000 || r == 24000 || r == 48000))
		return NULL;
	int err = 0;
	OpusEncoder *e = opus_encoder_create((opus_int32)r, (int)dst->channels, OPUS_APPLICATION_VOIP, &err);
	if (!e || err != OPUS_OK) return NULL;
	*kbps = 24 * (int)dst->channels;
	opus_encoder_ctl(e, OPUS_SET_BITRATE(*kbps * 1000));
	opus_encoder_ctl(e, OPUS_SET_SIGNAL(OPUS_SIGNAL_VOICE));
	opus_encoder_ctl(e, OPUS_SET_COMPLEXITY(5));
	return e;
}

static void decode_time(double ms);

/* ---- audio check: what the phone sends, measured on the decoded PCM ----
 * Spotify sounded bad after some calls (runs 31, 33) although format, bitrate and packet sizes on
 * the wire were the same as when it sounded fine, so the difference is in the audio itself. Per
 * 10 s window and per stream: level (dBFS), stereo width (side/mid energy, dB; voice-processed
 * audio collapses to mono), treble (energy above ~11 kHz over all, 2nd-order Butterworth high-pass,
 * dB; voice processing cuts it) and the RMS frequency (from the first-difference energy: a sine of
 * f Hz gives f). Quiet windows (below -55 dBFS) are counted, not measured. */
#define AC_WINDOW_S 10
/* ---- the decoded PCM of a 48 kHz Opus stream as a WAV file (see WAV_DIR) ---- */
static void wav_header(Conv *c)
{
	uint32_t ch = c->dst.channels, rate = c->dst.rate, data = c->wav_frames * 2 * ch;
	uint8_t h[44];
	memcpy(h, "RIFF", 4);
	uint32_t v[] = {36 + data};
	memcpy(h + 4, v, 4);
	memcpy(h + 8, "WAVEfmt ", 8);
	uint32_t fmt_len = 16, byte_rate = rate * 2 * ch;
	uint16_t pcm = 1, chs = (uint16_t)ch, align = (uint16_t)(2 * ch), bits = 16;
	memcpy(h + 16, &fmt_len, 4);
	memcpy(h + 20, &pcm, 2);
	memcpy(h + 22, &chs, 2);
	memcpy(h + 24, &rate, 4);
	memcpy(h + 28, &byte_rate, 4);
	memcpy(h + 32, &align, 2);
	memcpy(h + 34, &bits, 2);
	memcpy(h + 36, "data", 4);
	memcpy(h + 40, &data, 4);
	(void)!pwrite(c->wav_fd - 1, h, sizeof h, 0);
}
static void wav_open(Conv *c)
{
	static unsigned n;
	snprintf(c->wav_name, sizeof c->wav_name, WAV_DIR "/cpaac-%u.wav", n++ % WAV_FILES + 1);
	int fd = open(c->wav_name, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0644);
	if (fd < 0) { L("recording: cannot create %s (errno %d)", c->wav_name, errno); return; }
	c->wav_fd = fd + 1;
	c->wav_frames = 0;
	c->wav_max = c->dst.rate * WAV_SECONDS;
	wav_header(c);
	lseek(fd, 44, SEEK_SET); /* pwrite leaves the offset alone: the PCM goes after the header */
	L("recording the decoded stream to %s (first %u s)", c->wav_name, WAV_SECONDS);
}
static void wav_write(Conv *c, const void *p, uint32_t frames)
{
	if (!c->wav_fd || c->wav_frames >= c->wav_max) return;
	if (frames > c->wav_max - c->wav_frames) frames = c->wav_max - c->wav_frames;
	(void)!write(c->wav_fd - 1, p, (size_t)frames * 2 * c->dst.channels);
	c->wav_frames += frames;
	if (c->wav_frames >= c->wav_max) wav_header(c);
}
static void wav_close(Conv *c)
{
	if (!c->wav_fd) return;
	wav_header(c);
	close(c->wav_fd - 1);
	L("recording: %s, %.1f s", c->wav_name, (double)c->wav_frames / c->dst.rate);
	c->wav_fd = 0;
}

static void check_init(Conv *c)
{
	double fs = c->dst.rate, fc = fs * 0.23 < 11000 ? fs * 0.23 : 11000; /* 11 kHz, lower for 16/24 kHz */
	double w = 2 * M_PI * fc / fs, cw = cos(w), al = sin(w) / (2 * M_SQRT1_2), a0 = 1 + al;
	memset(&c->ac, 0, sizeof c->ac);
	c->ac.b0 = (1 + cw) / 2 / a0, c->ac.b1 = -(1 + cw) / a0, c->ac.b2 = c->ac.b0;
	c->ac.a1 = -2 * cw / a0, c->ac.a2 = (1 - al) / a0, c->ac.fc = fc;
}
static void check_line(Conv *c, const char *what, double mid, double side, double hp, double diff, double n, double quiet)
{
	if (n < 1) {
		L("audio check (%s): quiet (%.0f s below -55 dBFS)", what, quiet);
		return;
	}
	double fs = c->dst.rate, r = diff / (mid + 1e-9) / 4;
	double rmsf = fs / M_PI * asin(sqrt(r < 1 ? r : 1));
	char width[48] = "";
	if (c->dst.channels == 2) {
		double w = 10 * log10((side + 1e-9) / (mid + 1e-9));
		snprintf(width, sizeof width, ", stereo width %s%.1f dB", w < -50 ? "mono, " : "", w);
	}
	L("audio check (%s, %.1f s%s): level %.1f dBFS%s, treble >%.1f kHz %.1f dB, rms frequency %.0f Hz",
	  what, n / fs, quiet > 0 ? ", quiet parts left out" : "", 10 * log10(mid / n / (32768.0 * 32768.0) + 1e-20), width,
	  c->ac.fc / 1000, 10 * log10((hp + 1e-9) / (mid + 1e-9)), rmsf);
}
static void check_audio(Conv *c, const int16_t *p, uint32_t frames)
{
	uint32_t ch = c->dst.channels;
	double mid = 0, side = 0, hp = 0, diff = 0;
	for (uint32_t i = 0; i < frames; i++) {
		double l = p[i * ch], r = ch == 2 ? p[i * ch + 1] : l, m = (l + r) / 2, sd = (l - r) / 2;
		double y = c->ac.b0 * m + c->ac.b1 * c->ac.hp_x[0] + c->ac.b2 * c->ac.hp_x[1] - c->ac.a1 * c->ac.hp_y[0] -
			   c->ac.a2 * c->ac.hp_y[1];
		c->ac.hp_x[1] = c->ac.hp_x[0], c->ac.hp_x[0] = m, c->ac.hp_y[1] = c->ac.hp_y[0], c->ac.hp_y[0] = y;
		mid += m * m, side += sd * sd, hp += y * y, diff += (m - c->ac.prev) * (m - c->ac.prev);
		c->ac.prev = m;
	}
	if (frames && mid / frames < 32768.0 * 32768.0 * 3.16e-6) /* -55 dBFS */
		c->ac.t_quiet += (double)frames / c->dst.rate;
	else
		c->ac.mid += mid, c->ac.side += side, c->ac.hp += hp, c->ac.diff += diff, c->ac.n += frames;
	c->ac.t_n += frames; /* window clock: all decoded frames */
	if (c->ac.t_n >= (double)AC_WINDOW_S * c->dst.rate) {
		if (c->ac.n > 0) check_line(c, "10 s window", c->ac.mid, c->ac.side, c->ac.hp, c->ac.diff, c->ac.n, 0);
		c->ac.t_mid += c->ac.mid, c->ac.t_side += c->ac.side, c->ac.t_hp += c->ac.hp, c->ac.t_diff += c->ac.diff;
		c->ac.t_n = 0, c->ac.mid = c->ac.side = c->ac.hp = c->ac.diff = 0;
		c->ac.n_tot += c->ac.n, c->ac.n = 0;
	}
}
static void check_done(Conv *c)
{
	c->ac.t_mid += c->ac.mid, c->ac.t_side += c->ac.side, c->ac.t_hp += c->ac.hp, c->ac.t_diff += c->ac.diff;
	c->ac.n_tot += c->ac.n;
	check_line(c, "whole stream", c->ac.t_mid, c->ac.t_side, c->ac.t_hp, c->ac.t_diff, c->ac.n_tot, c->ac.t_quiet);
}

/* libAirPlay's microphone loop (AirPlayReceiverSession 0x1c976) asks for one packet into the space
 * after the RTP header, feeds PCM from its ring through the input proc (0x11c50: up to the frames
 * asked for, 0xffffe5a2 when the ring is empty), sends packet_desc.size bytes when a packet came out,
 * and calls again while the ring has data. */
static int32_t enc_fill(Conv *c, void *conv, InProc proc, void *user, uint32_t *io_packets, ABL *out, APD *out_desc)
{
	if (!io_packets || !*io_packets || !out || out->n < 1 || !out->b[0].data || out->b[0].size < c->frame_len)
		return ERR_PARAM;
	uint32_t bpf = c->src.bytes_per_frame ? c->src.bytes_per_frame : 2 * c->src.channels;
	int32_t st = 0;
	while (c->pending < c->pkt_frames) {
		uint32_t n = c->pkt_frames - c->pending;
		ABL in = {1, {{c->src.channels, 0, NULL}}};
		APD *pd = NULL;
		st = proc(conv, &n, &in, &pd, user);
		if (st != 0 || n == 0) break;
		uint32_t max_take = c->pkt_frames - c->pending;
		if (n > max_take) n = max_take;
		if (c->opus && in.b[0].data) {
			size_t len = (size_t)n * bpf;
			if (len > in.b[0].size) len = in.b[0].size;
			memcpy(c->pcm + (size_t)c->pending * bpf, in.b[0].data, len);
			if (len < (size_t)n * bpf) memset(c->pcm + (size_t)c->pending * bpf + len, 0, (size_t)n * bpf - len);
		}
		c->pending += n;
	}
	if (c->pending < c->pkt_frames) {
		*io_packets = 0;
		out->b[0].size = 0;
		return st;
	}
	c->pending = 0;
	__atomic_store_n(&g_mic_ms, (int64_t)mono_ms(), __ATOMIC_RELEASE);
	int n = -1;
	if (c->opus) {
		double t0 = mono_ms();
		uint32_t cap = out->b[0].size < 1500 ? out->b[0].size : 1500;
		n = opus_encode(c->opus, (const opus_int16 *)c->pcm, (int)c->pkt_frames, out->b[0].data, (opus_int32)cap);
		double ms = mono_ms() - t0;
		if (ms > c->worst_ms) c->worst_ms = ms;
		if (n < 0 && c->errors++ < 5) L("microphone: opus_encode -> %d - sending silence", n);
	}
	if (n <= 0) {
		memcpy(out->b[0].data, c->frame, c->frame_len);
		n = (int)c->frame_len;
		c->silent++;
	}
	out->b[0].size = (uint32_t)n;
	*io_packets = 1;
	if (out_desc) { out_desc->start = 0; out_desc->var_frames = 0; out_desc->size = (uint32_t)n; }
	c->packets++;
	c->frames_out += c->pkt_frames;
	c->bytes += (unsigned long)n;
	if (c->packets == 1 || c->packets % 2000 == 0)
		L("microphone: %lu Opus packets (%lu silent), avg %lu bytes, worst encode %.2f ms", c->packets, c->silent,
		  c->bytes / c->packets, c->worst_ms);
	return 0;
}

typedef int32_t (*NewFn)(const ASBD *, const ASBD *, void **);
typedef int32_t (*ConvFn)(void *);
typedef int32_t (*SetPropFn)(void *, uint32_t, uint32_t, const void *);
typedef int32_t (*FillFn)(void *, InProc, void *, uint32_t *, ABL *, APD *);

EXPORT int32_t AudioConverterNew(const ASBD *src, const ASBD *dst, void **out)
{
	static NewFn real;
	if (!real) real = (NewFn)next("AudioConverterNew");
	if (src && dst && out && src->fmt == FMT_LPCM && dst->fmt == FMT_OPUS && dst->rate &&
	    (dst->channels == 1 || dst->channels == 2) && !audio_disabled()) {
		Conv *c = calloc(1, sizeof *c);
		if (c) {
			c->magic = CONV_MAGIC;
			c->codec = FMT_OPUS;
			c->enc = 1;
			c->src = *src;
			c->dst = *dst;
			uint32_t opus_frames = dst->frames_per_packet ? dst->frames_per_packet : dst->rate / 50;
			c->pkt_frames = opus_frames;
			if (src->rate && src->rate != dst->rate) /* input frames per packet at the PCM rate */
				c->pkt_frames = (uint32_t)((uint64_t)c->pkt_frames * src->rate / dst->rate);
			if (!c->pkt_frames) c->pkt_frames = 1;
			c->frame_len = opus_silence(opus_frames, dst->rate, dst->channels, c->frame, sizeof c->frame);
			int kbps = 0;
			c->opus = mic_encoder(src, dst, opus_frames, &kbps);
			if (c->opus && !(c->pcm = calloc(c->pkt_frames, src->bytes_per_frame))) {
				opus_encoder_destroy(c->opus);
				c->opus = NULL;
			}
			pthread_mutex_init(&c->pipe_mu, NULL);
			pthread_mutex_init(&c->mu, NULL);
			if (reg(c, 1)) {
				*out = c;
				if (c->opus)
					L("AudioConverterNew: lpcm %u Hz x%u -> Opus %u Hz x%u (%u frames/packet) - encoding with %s, "
					  "%d kbit/s voice", src->rate, src->channels, dst->rate, dst->channels, c->pkt_frames,
					  opus_get_version_string(), kbps);
				else
					L("AudioConverterNew: lpcm %u Hz x%u/%u -> Opus %u Hz x%u (%u frames/packet) - no encoder for this "
					  "format: silent Opus frames (%02x %02x %02x..., %zu bytes), the phone hears no microphone",
					  src->rate, src->channels, src->bits, dst->rate, dst->channels, c->pkt_frames, c->frame[0],
					  c->frame[1], c->frame[2], c->frame_len);
				return 0;
			}
			if (c->opus) opus_encoder_destroy(c->opus);
			free(c->pcm);
			pthread_mutex_destroy(&c->mu);
			pthread_mutex_destroy(&c->pipe_mu);
			free(c);
		}
		L("AudioConverterNew: lpcm -> Opus failed (table full or OOM) - refusing OEM stub fallback");
		return ERR_PARAM;
	}
	int opus = src && src->fmt == FMT_OPUS && (src->rate == 16000 || src->rate == 24000 || src->rate == 48000);
	if (src && dst && out && (src->fmt == FMT_AAC || opus) && dst->fmt == FMT_LPCM && dst->bits == 16 &&
	    (dst->channels == 1 || dst->channels == 2) && dst->bytes_per_frame == 2 * dst->channels && dst->rate &&
	    freq_index(src->rate) >= 0 && (src->channels == 1 || src->channels == 2) && !audio_disabled()) {
		Conv *c = calloc(1, sizeof *c);
		if (c) {
			c->magic = CONV_MAGIC;
			c->codec = src->fmt;
			c->src = *src;
			c->dst = *dst;
			uint32_t fpp = src->frames_per_packet ? src->frames_per_packet : opus ? src->rate / 50 : FRAMES_PER_PACKET;
			c->pkt_frames = (uint32_t)((uint64_t)fpp * dst->rate / src->rate);
			if (!c->pkt_frames) c->pkt_frames = 1;
			int fi = freq_index(src->rate);	/* AudioSpecificConfig: AAC-LC (2), rate index, channels */
			c->asc[0] = (uint8_t)((2 << 3) | (fi >> 1));
			c->asc[1] = (uint8_t)(((fi & 1) << 7) | (src->channels << 3));
			c->asc_len = 2;
			check_init(c);
			pthread_mutex_init(&c->pipe_mu, NULL);
			pthread_mutex_init(&c->mu, NULL);
			if (reg(c, 1)) {
				*out = c;
				L("AudioConverterNew: %s %u Hz x%u (%u frames/packet) -> lpcm %u Hz x%u/16 - decoding with %s",
				  opus ? "Opus" : "AAC-LC", src->rate, src->channels, fpp, dst->rate, dst->channels,
				  opus ? "avdec_opus" : "avdec_aac");
				if (opus && src->rate == 48000 && diag_enabled() && access(OPUS48_FLAG, F_OK) != 0) wav_open(c);
				pthread_mutex_lock(&c->pipe_mu);
				pipe_up(c); /* now, on the setup thread: the first build loads plugins (~0.1 s) */
				pthread_mutex_unlock(&c->pipe_mu);
				return 0;
			}
			pthread_mutex_destroy(&c->mu);
			pthread_mutex_destroy(&c->pipe_mu);
			free(c);
		}
	}
	/* the ones left to the unit's stub; an encoder among them "succeeds" without a converter (see
	 * opus_silence), so this line explains a crash right after it */
	if (src && dst && !disabled())
		L("AudioConverterNew: %c%c%c%c %u Hz x%u -> %c%c%c%c %u Hz x%u - left to the unit's converter",
		  (int)(src->fmt >> 24), (int)(src->fmt >> 16 & 0xff), (int)(src->fmt >> 8 & 0xff), (int)(src->fmt & 0xff),
		  src->rate, src->channels, (int)(dst->fmt >> 24), (int)(dst->fmt >> 16 & 0xff),
		  (int)(dst->fmt >> 8 & 0xff), (int)(dst->fmt & 0xff), dst->rate, dst->channels);
	return real ? real(src, dst, out) : ERR_FORMAT;
}

EXPORT int32_t AudioConverterDispose(void *conv)
{
	static ConvFn real;
	Conv *c = ours(conv);
	if (!c) {
		if (!real) real = (ConvFn)next("AudioConverterDispose");
		return real ? real(conv) : 0;
	}
	reg(c, 0);
	if (c->enc)
		L("AudioConverterDispose: microphone, %lu Opus packets (%lu silent), avg %lu bytes, worst encode %.2f ms, "
		  "%lu encode errors", c->packets, c->silent, c->packets ? c->bytes / c->packets : 0, c->worst_ms, c->errors);
	else {
		L("AudioConverterDispose: %lu packets, %lu frames out, %lu silent, %lu decode misses", c->packets,
		  c->frames_out, c->silent, c->errors);
		if (diag_enabled()) check_done(c);
		wav_close(c);
	}
	pthread_mutex_lock(&c->pipe_mu);
	if (c->opus) opus_encoder_destroy(c->opus);
	pipe_down(c);
	free(c->pcm);
	pthread_mutex_unlock(&c->pipe_mu);
	pthread_mutex_destroy(&c->mu);
	pthread_mutex_destroy(&c->pipe_mu);
	free(c);
	return 0;
}

EXPORT int32_t AudioConverterReset(void *conv)
{
	static ConvFn real;
	Conv *c = ours(conv);
	if (!c) {
		if (!real) real = (ConvFn)next("AudioConverterReset");
		return real ? real(conv) : 0;
	}
	pthread_mutex_lock(&c->pipe_mu);
	pipe_down(c); /* rebuilt on the next packet: drops decoder state after a flush/seek */
	pthread_mutex_lock(&c->mu);
	c->pcm_len = 0;
	c->pending = 0;
	if (c->opus) opus_encoder_ctl(c->opus, OPUS_RESET_STATE);
	pthread_mutex_unlock(&c->mu);
	pthread_mutex_unlock(&c->pipe_mu);
	return 0;
}

EXPORT int32_t AudioConverterSetProperty(void *conv, uint32_t prop, uint32_t size, const void *data)
{
	static SetPropFn real;
	Conv *c = ours(conv);
	if (!c) {
		if (!real) real = (SetPropFn)next("AudioConverterSetProperty");
		return real ? real(conv, prop, size, data) : 0;
	}
	if (prop == PROP_MAGIC_COOKIE && data && size >= 2 && size <= sizeof c->asc) {
		pthread_mutex_lock(&c->pipe_mu);
		memcpy(c->asc, data, size);
		c->asc_len = size;
		pipe_down(c);
		pthread_mutex_unlock(&c->pipe_mu);
		L("AudioConverterSetProperty: magic cookie %u bytes", size);
	}
	return 0;
}

EXPORT int32_t AudioConverterFillComplexBuffer(void *conv, InProc proc, void *user, uint32_t *io_frames, ABL *out,
					       APD *out_desc)
{
	static FillFn real;
	Conv *c = ours(conv);
	if (!c) {
		if (!real) real = (FillFn)next("AudioConverterFillComplexBuffer");
		return real ? real(conv, proc, user, io_frames, out, out_desc) : ERR_FORMAT;
	}
	if (c->enc) {
		pthread_mutex_lock(&c->pipe_mu);
		int32_t rc = enc_fill(c, conv, proc, user, io_frames, out, out_desc);
		pthread_mutex_unlock(&c->pipe_mu);
		return rc;
	}
	if (!io_frames || !out || out->n < 1 || !out->b[0].data || *io_frames < c->pkt_frames) return ERR_PARAM;
	uint32_t bpf = c->dst.bytes_per_frame;
	uint32_t cap = *io_frames;
	if (out->b[0].size && out->b[0].size / bpf < cap) cap = out->b[0].size / bpf;

	/* one packet per call - the receiver's input proc hands over exactly one */
	uint32_t np = 1;
	ABL in = {1, {{c->src.channels, 0, NULL}}};
	APD *pd = NULL;
	int32_t st = proc(conv, &np, &in, &pd, user);
	if (st != 0 || np == 0 || !in.b[0].data || !in.b[0].size) {
		*io_frames = 0;
		out->b[0].size = 0;
		return st;
	}
	int diag = 0;
	hot_cfg_get(NULL, &diag, NULL, NULL, NULL, NULL);
	pthread_mutex_lock(&c->pipe_mu);
	c->packets++;
	size_t have_before;
	pthread_mutex_lock(&c->mu);
	have_before = c->pcm_len;
	pthread_mutex_unlock(&c->mu);
	if (pipe_up(c)) {
		void *b = G.buffer_new_allocate(NULL, in.b[0].size, NULL);
		if (b) {
			G.buffer_fill(b, 0, in.b[0].data, in.b[0].size);
			double t0 = mono_ms();
			int fr = G.pad_push(c->srcpad, b); /* decodes synchronously; on_sample appends PCM */
			if (c->src.fmt == FMT_AAC) decode_time(mono_ms() - t0);
			if (fr < 0 && c->errors++ < 5) L("decode: pad_push -> %d (packet %u bytes)", fr, in.b[0].size);
		}
	}
	pthread_mutex_lock(&c->mu);
	uint32_t frames;
	if (c->pcm_len == have_before && c->pcm_len < (size_t)c->pkt_frames * bpf) {
		/* nothing decoded for this packet: keep the timeline with one packet of silence */
		frames = c->pkt_frames;
		if (frames > cap) frames = cap;
		memset(out->b[0].data, 0, (size_t)frames * bpf);
		wav_write(c, out->b[0].data, frames);
		c->silent++;
	} else {
		frames = (uint32_t)(c->pcm_len / bpf);
		if (frames > cap) frames = cap;
		memcpy(out->b[0].data, c->pcm, (size_t)frames * bpf);
		if (diag) check_audio(c, (const int16_t *)c->pcm, frames);
		wav_write(c, c->pcm, frames);
		memmove(c->pcm, c->pcm + (size_t)frames * bpf, c->pcm_len - (size_t)frames * bpf);
		c->pcm_len -= (size_t)frames * bpf;
	}
	pthread_mutex_unlock(&c->mu);
	c->frames_out += frames;
	unsigned long pkts = c->packets, fout = c->frames_out, sil = c->silent;
	pthread_mutex_unlock(&c->pipe_mu);
	*io_frames = frames;
	out->b[0].size = frames * bpf;
	if (out_desc) { out_desc->start = 0; out_desc->var_frames = 0; out_desc->size = out->b[0].size; }
	if (pkts == 1 || pkts % 2000 == 0)
		L("stream: %lu packets, %lu frames out, %lu silent", pkts, fout, sil);
	return 0;
}

/* ---- 102 media through the main-audio output ----
 * The media framework picks the ALSA device by stream type: GetAudioALSA (0xaa0x) has a pooled
 * device per audio type only for MainAudio (100) and one for AltAudio (101); GetCurrentAudioOutputDevice
 * (0x8eb2) maps audio types to devices only for 100 and gives every other stream type the alt-audio
 * device. So the 102 AAC stream played into plug:noti_mixer_low, which is not routed while
 * CAR_PLAY_AUDIO is the source: decoded, never heard (run 30). Elsewhere the framework already treats
 * 102 as 100 (both report platform stream type 0x8502), so the stream is told it is 100 when libAirPlay
 * sets its "streamType" property, and media plays through plug:main_mixer as wired. */
/* Opt-in EV6 Meridian Siri motor-RPM crackle workaround (ioniqApp#215):
 * Track real telephony AudioStream instances so siri_tel never collides with an active call. */
static int siri_tel_enabled(void)
{
	double now = mono_ms();
	pthread_mutex_lock(&g_cfg.mu);
	if (!g_cfg.init || (now - g_cfg.last_ms) >= HOT_CFG_STALE_MS) {
		g_cfg.last_ms = now;
		pthread_mutex_unlock(&g_cfg.mu);
		hot_cfg_refresh();
		pthread_mutex_lock(&g_cfg.mu);
	}
	int on = g_cfg.siri_tel && !g_cfg.off;
	pthread_mutex_unlock(&g_cfg.mu);
	return on && !wired_passthrough_now();
}

#define MAX_TEL_STREAMS 8
static pthread_mutex_t g_tel_mu = PTHREAD_MUTEX_INITIALIZER;
static void *g_tel_streams[MAX_TEL_STREAMS];

static void tel_stream_add(void *stream)
{
	if (!stream) return;
	pthread_mutex_lock(&g_tel_mu);
	int free_i = -1;
	for (int i = 0; i < MAX_TEL_STREAMS; i++) {
		if (g_tel_streams[i] == stream) {
			pthread_mutex_unlock(&g_tel_mu);
			return;
		}
		if (!g_tel_streams[i] && free_i < 0) free_i = i;
	}
	g_tel_streams[free_i >= 0 ? free_i : 0] = stream;
	pthread_mutex_unlock(&g_tel_mu);
}

static void tel_stream_remove(void *stream)
{
	if (!stream) return;
	pthread_mutex_lock(&g_tel_mu);
	for (int i = 0; i < MAX_TEL_STREAMS; i++) {
		if (g_tel_streams[i] == stream) g_tel_streams[i] = NULL;
	}
	pthread_mutex_unlock(&g_tel_mu);
}

static int tel_stream_any(void)
{
	int any = 0;
	pthread_mutex_lock(&g_tel_mu);
	for (int i = 0; i < MAX_TEL_STREAMS; i++) {
		if (g_tel_streams[i]) { any = 1; break; }
	}
	pthread_mutex_unlock(&g_tel_mu);
	return any;
}

typedef int32_t (*StreamSetFn)(void *stream, const void *prop, const void *value);
EXPORT int32_t _AudioStreamSetProperty(void *stream, const void *prop, const void *value)
{
	static StreamSetFn real;
	if (!real) real = (StreamSetFn)next("_AudioStreamSetProperty");
	if (!real) return ERR_FORMAT;
	if (audio_disabled() || wired_passthrough_now() || !value) return real(stream, prop, value);
	if (is_type(prop, "audioType")) {
		if (is_type(value, "telephony")) {
			tel_stream_add(stream);
		} else {
			tel_stream_remove(stream);
			if (is_type(value, "speechRecognition") && siri_tel_enabled()) {
				if (tel_stream_any()) {
					L("siri_tel: keeping speechRecognition on stream %p (real telephony call active)", stream);
				} else {
					void *(*cfstr_mk)(void *, const char *, uint32_t) =
						(void *(*)(void *, const char *, uint32_t))dlsym(RTLD_DEFAULT, "CFStringCreateWithCString");
					void (*rel)(const void *) = (void (*)(const void *))dlsym(RTLD_DEFAULT, "CFRelease");
					void *cf_tel = (cfstr_mk && rel) ? cfstr_mk(NULL, "telephony", 0x08000100 /* kCFStringEncodingUTF8 */) : NULL;
					if (cf_tel) {
						int32_t st = real(stream, prop, cf_tel);
						rel(cf_tel);
						L("siri_tel: audioType speechRecognition -> telephony (stream %p, setSiri=0, status %d)", stream, st);
						return st;
					}
				}
			}
		}
		return real(stream, prop, value);
	}
	if (!is_type(prop, "streamType")) return real(stream, prop, value);
	int64_t (*get)(const void *, int32_t *) = (int64_t (*)(const void *, int32_t *))dlsym(RTLD_DEFAULT, "CFGetInt64");
	void *(*mk)(int64_t) = (void *(*)(int64_t))dlsym(RTLD_DEFAULT, "CFNumberCreateInt64");
	void (*rel)(const void *) = (void (*)(const void *))dlsym(RTLD_DEFAULT, "CFRelease");
	int32_t err = 0;
	if (!get || !mk || !rel || get(value, &err) != 102 || err) return real(stream, prop, value);
	void *main_audio = mk(100);
	if (!main_audio) return real(stream, prop, value);
	int32_t st = real(stream, prop, main_audio);
	rel(main_audio);
	L("audio stream %p: streamType 102 -> 100, so the main-audio device plays it (status %d)", stream, st);
	return st;
}

typedef int32_t (*StreamStopFn)(void *stream, uint8_t drain);
EXPORT int32_t AudioStreamStop(void *stream, uint8_t drain)
{
	static StreamStopFn real;
	if (!real) real = (StreamStopFn)next("AudioStreamStop");
	tel_stream_remove(stream);
	return real ? real(stream, drain) : 0;
}

/* ---- ALSA delay smoothing & avail diagnostics ----
 * The receiver computes play position as samplesWritten - DeviceALSA::getDelay(). On this unit
 * snd_pcm_delay() is quantised to whole ms (multiples of 48 frames) and swings 18 ms under bursty
 * phone writes. Per-handle EMA smoothing keeps the anchor continuous without cross-talk between
 * main audio, alt audio, and mic handles. */
#define MAX_DLY_SLOTS 8
typedef struct {
	void *pcm;
	double ema, last_t;
	long returned;
	int init;
} DlySlot;
static struct { pthread_mutex_t mu; uint32_t n, mod48; long min, max, last; } AL = {PTHREAD_MUTEX_INITIALIZER, 0, 0, 0, 0, 0};
static struct { pthread_mutex_t mu; DlySlot slots[MAX_DLY_SLOTS]; double last_ema; long returned; uint32_t n; } DLY = {PTHREAD_MUTEX_INITIALIZER, {{0}}, 0, 0, 0};
static struct { pthread_mutex_t mu; uint32_t n; long min, max, last; } AV = {PTHREAD_MUTEX_INITIALIZER, 0, 0, 0, 0};

static DlySlot *dly_slot_for(void *pcm, double now)
{
	int free_idx = -1, oldest_idx = 0;
	double oldest_t = DLY.slots[0].last_t;
	for (int i = 0; i < MAX_DLY_SLOTS; i++) {
		if (DLY.slots[i].pcm == pcm) return &DLY.slots[i];
		if (!DLY.slots[i].pcm && free_idx < 0) free_idx = i;
		if (DLY.slots[i].last_t < oldest_t) {
			oldest_t = DLY.slots[i].last_t;
			oldest_idx = i;
		}
	}
	int idx = free_idx >= 0 ? free_idx : oldest_idx;
	memset(&DLY.slots[idx], 0, sizeof DLY.slots[idx]);
	DLY.slots[idx].pcm = pcm;
	DLY.slots[idx].last_t = now;
	return &DLY.slots[idx];
}

static void dly_slot_forget(void *pcm)
{
	if (!pcm) return;
	pthread_mutex_lock(&DLY.mu);
	for (int i = 0; i < MAX_DLY_SLOTS; i++) {
		if (DLY.slots[i].pcm == pcm)
			memset(&DLY.slots[i], 0, sizeof DLY.slots[i]);
	}
	pthread_mutex_unlock(&DLY.mu);
}

static int pcm_rate_scale_for(void *pcm, unsigned int *s_rate_out, unsigned int *a_rate_out);

/* int, as in alsa-lib: read as a long, an error is a large positive number, and what the caller's variable happened to
 * hold went into the smoothed delay */
EXPORT int snd_pcm_delay(void *pcm, long *delayp)
{
	static int (*real)(void *, long *);
	if (!real) real = (int (*)(void *, long *))next("snd_pcm_delay");
	if (!real) return -38;
	int rc = real(pcm, delayp);
	if (rc < 0) dly_slot_forget(pcm);	/* an underrun: the delay starts anew */
	if (rc >= 0 && delayp) {
		long v = *delayp;
		int off = 0;
		long ema_ms = DELAY_DEFAULT_MS;
		hot_cfg_get(&off, NULL, NULL, NULL, NULL, &ema_ms);
		if (!off && ema_ms > 0 && cpaac_carplay_session_active()) {
			double now = mono_ms(), alpha;
			pthread_mutex_lock(&DLY.mu);
			DlySlot *s = dly_slot_for(pcm, now);
			if (!s->init || (now - s->last_t) > 5000.0) {
				s->ema = (double)v;
				s->init = 1;
				alpha = 1.0;
			} else {
				double dt = now - s->last_t;
				if (dt < 0) dt = 10.0;
				alpha = 1.0 - exp(-dt / (double)ema_ms);
			}
			s->ema += alpha * ((double)v - s->ema);
			s->last_t = now;
			*delayp = (long)(s->ema + 0.5);
			s->returned = *delayp;
			DLY.returned = *delayp;
			DLY.last_ema = s->ema;
			DLY.n++;
			pthread_mutex_unlock(&DLY.mu);
			v = *delayp;
		}
		pthread_mutex_lock(&AL.mu);
		if (!AL.n || v < AL.min) AL.min = v;
		if (!AL.n || v > AL.max) AL.max = v;
		AL.n++, AL.last = v, AL.mod48 += (v % 48 == 0);
		pthread_mutex_unlock(&AL.mu);
		unsigned int s_rate = 0, a_rate = 0;
		if (!off && pcm_rate_scale_for(pcm, &s_rate, &a_rate))
			*delayp = (long)(((int64_t)v * (int64_t)s_rate) / (int64_t)a_rate);
	}
	return rc;
}
EXPORT long snd_pcm_avail_update(void *pcm)
{
	static long (*real)(void *);
	if (!real) real = (long (*)(void *))next("snd_pcm_avail_update");
	if (!real) return -38;
	long rc = real(pcm);
	if (rc >= 0) {
		pthread_mutex_lock(&AV.mu);
		if (!AV.n || rc < AV.min) AV.min = rc;
		if (!AV.n || rc > AV.max) AV.max = rc;
		AV.n++, AV.last = rc;
		pthread_mutex_unlock(&AV.mu);
	}
	return rc;
}

/* ---- playout check: how far ahead of the speaker the 102 media audio is ----
 * Media pops are libAirPlay underruns ("### N glitches in the last minute"): the 102 audio arrives
 * in ~400 ms bursts and whole bursts are dropped as a few ms late, although the phone asks for
 * audioLatencyMs 1000. AirPlayReceiverSessionReadAudio (the output callback's call, through the
 * PLT) is wrapped to measure, per 10 s window, the margin between the newest audio received and the
 * end of each read, the glitch count and the timing of the reads; the decode time per packet comes
 * from FillComplexBuffer. For stream type 102 ReadAudio works on the session itself (libAirPlay
 * 0x1846c): it plays packet ts at (ts + rtp offset 0x394 + latency 0x1a10) on a timeline that starts
 * at the first read (sample time 0xc90); 0x1a24 is the newest received ts, 0x1a2c the playing one,
 * 0x1a68 the session's glitch count, 0x61c the rate, 0x624 bytes per frame, 0x18f4 the sender's
 * latency in samples. Those offsets belong to this libAirPlay, so the fields are read only when
 * ReadAudio sits at its known place in the library (0x183df; the desk test builds with its fake's). */
#ifndef CPAAC_RA_OFFSET
#define CPAAC_RA_OFFSET 0x183df
#endif
#define AT(s, off) (*(const uint32_t *)((const char *)(s) + (off)))
#define PC_WINDOW_S 10 /* of audio read */
#ifndef SMOOTH_DEFAULT_MS
#define SMOOTH_DEFAULT_MS 0 /* legacy clamp: off by default (the exact-frame timeline replaced it); max_ms=N overrides */
#endif
typedef int32_t (*ReadFn)(void *session, uint32_t type, uint32_t sample_time, uint64_t host_time, void *buf, size_t len);
static struct {
	double t0, last, gap_min, gap_max, margin_sum, prev_gap, sm_sum;
	int32_t margin_min, margin_max, latency, rtp_ofs;
	uint32_t reads, short_reads, jumps, next_sample, glitches, win_frames, last_newest;
	uint32_t sm_n, sm_resync, smooth_next, asked_prev, rate, bpf, sm_mismatch;
	uint32_t exact, fm_n, fm_resets, fm_slew, exact_valid; double fm_sum;
	int smooth_valid;
	uint64_t last_host; int have_host;
	uint32_t gl_seen, gl_lines; double newest_at;	/* glitch_line */
	void *session;
} P;
static struct { pthread_mutex_t mu; double max, sum; uint32_t n; int tid; } D = {PTHREAD_MUTEX_INITIALIZER, 0, 0, 0, 0}; /* AAC decode, the receive thread */
static void decode_time(double ms)
{
	pthread_mutex_lock(&D.mu);
	D.n++, D.sum += ms, D.tid = (int)syscall(SYS_gettid);
	if (ms > D.max) D.max = ms;
	pthread_mutex_unlock(&D.mu);
}
/* One line at the read where libAirPlay's glitch count went up, with what tells the causes apart: no
 * packet for a long time and a low margin = the radio or the phone, a long read gap = the car's audio
 * thread was held up, neither = the stream itself (start, flush, seek). The 10 s summary has only the
 * number. flight_watch.sh copies these lines to flash; cpaac.log is in RAM and gone with the ignition. */
#define GLITCH_LINES 100 /* per stream */
static void glitch_line(uint32_t gl, int32_t margin, uint32_t rate, double gap, double now)
{
	if (P.gl_lines >= GLITCH_LINES) return;
	P.gl_lines++;
	pthread_mutex_lock(&D.mu);
	double dmax = D.max;
	pthread_mutex_unlock(&D.mu);
	L("audio glitch: count %u -> %u, margin %.0f ms, newest packet %.0f ms ago, read gap %.1f ms (prev %.1f), "
	  "%u jumps and longest decode %.1f ms in this window%s",
	  P.gl_seen, gl, margin * 1000.0 / rate, now - P.newest_at, gap, P.prev_gap, P.jumps, dmax,
	  P.gl_lines == GLITCH_LINES ? " - further ones not logged" : "");
}
static void playout_line(const void *s, uint32_t rate, double now)
{
	uint32_t gl = AT(s, 0x1a68);
	pthread_mutex_lock(&D.mu);
	double dmax = D.max, davg = D.n ? D.sum / D.n : 0;
	uint32_t dn = D.n;
	int dtid = D.tid;
	D.n = 0, D.sum = D.max = 0;
	pthread_mutex_unlock(&D.mu);
	double k = 1000.0 / rate;
	L("playout (102, %.1f s): %u reads every %.1f ms (%.1f-%.1f), margin %.0f / %.0f / %.0f ms (min/avg/max), "
	  "%u below zero, glitches +%u (%u session), %u sample-time jumps; decode %u packets, %.2f ms avg, %.1f max",
	  (double)P.win_frames / rate, P.reads, P.reads > 1 ? (now - P.t0) / P.reads : 0, P.gap_min, P.gap_max,
	  P.margin_min * k, P.reads ? P.margin_sum / P.reads * k : 0, P.margin_max * k, P.short_reads, gl - P.glitches,
	  gl, P.jumps, dn, davg, dmax);
	pthread_mutex_lock(&AL.mu);
	long dlmin = AL.min, dlmax = AL.max, dllast = AL.last; uint32_t dln = AL.n, dlmod = AL.mod48;
	AL.n = AL.mod48 = 0, AL.min = AL.max = 0;
	pthread_mutex_unlock(&AL.mu);
	pthread_mutex_lock(&AV.mu);
	long avmin = AV.min, avmax = AV.max, avlast = AV.last; uint32_t avn = AV.n;
	AV.n = 0, AV.min = AV.max = 0;
	pthread_mutex_unlock(&AV.mu);
	if (dln) L("alsa delay: n=%u frames min %ld / max %ld / last %ld, multiple of 48: %u/%u", dln, dlmin, dlmax, dllast, dlmod, dln);
	pthread_mutex_lock(&DLY.mu);
	long dlyret = DLY.returned; uint32_t dlyn = DLY.n; double dlyema = DLY.last_ema;
	DLY.n = 0;
	pthread_mutex_unlock(&DLY.mu);
	if (P.fm_n || P.fm_resets) {
		L("frames: %u reads exact (%+.1f ms net, %u slews), %u anchors", P.fm_n, P.fm_sum, P.fm_slew, P.fm_resets);
		P.fm_n = P.fm_slew = P.fm_resets = 0, P.fm_sum = 0;
	}
	if (dlyn) L("alsa delay: smoothed %u calls -> %ld frames last (ema %.0f)", dlyn, dlyret, dlyema);
	if (avn) L("alsa avail: n=%u frames min %ld / max %ld / last %ld", avn, avmin, avmax, avlast);
	if (P.sm_n || P.sm_resync)
		L("playout (102): smoothed %u reads (%+.1f ms net), %u resyncs", P.sm_n, P.sm_sum, P.sm_resync);
	P.glitches = gl;
	if (dtid) L("playout (102): decode ran on tid %d (last window)", dtid);
	P.t0 = now, P.reads = P.short_reads = P.jumps = P.win_frames = 0, P.sm_n = P.sm_resync = 0, P.sm_sum = 0, P.margin_sum = 0;
	P.gap_min = 1e9, P.gap_max = 0, P.margin_min = INT32_MAX, P.margin_max = INT32_MIN;
}
EXPORT int32_t AirPlayReceiverSessionReadAudio(void *session, uint32_t type, uint32_t sample_time, uint64_t host_time,
					       void *buf, size_t len)
{
	static ReadFn real;
	static int known = -1;
	if (!real) real = (ReadFn)next("AirPlayReceiverSessionReadAudio");
	if (!real) return ERR_PARAM;
	if (type == 102 && __atomic_exchange_n(&g_playout_reset, 0, __ATOMIC_ACQ_REL)) {	/* P is the 102 stream's */
		memset(&P, 0, sizeof P);
	}
	uint32_t used = sample_time;
	int off = 0;
	long fm = FRAMES_DEFAULT, sm_ms = SMOOTH_DEFAULT_MS;
	hot_cfg_get(&off, NULL, NULL, &fm, &sm_ms, NULL);
	int fm_active = 0;
	if (type == 102 && session && P.rate && P.bpf && !off && fm != 0) {
		uint32_t nframes = (uint32_t)(len / P.bpf);
		int32_t dev = (int32_t)(P.exact - sample_time);
		int32_t anchor_lim = (int32_t)(P.rate / 10);
		int32_t slew_lim = (int32_t)(P.rate / 40);
		if (anchor_lim < 1) anchor_lim = 1;
		if (slew_lim < 1) slew_lim = 1;
		if (!P.exact_valid || dev > anchor_lim || dev < -anchor_lim) {
			P.fm_resets++;
			if (P.fm_resets <= 6) L("frames: anchor at %u (dev %+d)", sample_time, dev);
		} else {
			used = P.exact;
			if (dev > slew_lim) { used -= 2; P.fm_slew++; }
			else if (dev < -slew_lim) { used += 2; P.fm_slew++; }
			P.fm_n++, P.fm_sum += (double)dev * 1000.0 / P.rate;
		}
		fm_active = 1;
		P.exact = used + nframes, P.exact_valid = 1;
	}
	if (type == 102 && session && P.rate && P.bpf && P.smooth_valid && !off && !fm_active) {
		int32_t step = (int32_t)(sample_time - P.asked_prev);
		uint32_t nframes = (uint32_t)(len / P.bpf);
		if (sm_ms > 0 && step > 0 && (uint32_t)step == nframes) {
			int32_t dev = (int32_t)(sample_time - P.smooth_next);
			int32_t lim = (int32_t)((double)sm_ms * P.rate / 1000.0);
			if (dev <= lim && dev >= -lim) {
				used = P.smooth_next;
				P.sm_n++, P.sm_sum += (double)dev * 1000.0 / P.rate;
				if (P.sm_n <= 20) L("smooth: asked %u, used %u (%+.1f ms)", sample_time, used, (double)dev * 1000.0 / P.rate);
			} else {
				P.sm_resync++;
				L("smooth: resync asked %u vs %u (%+.1f ms)", sample_time, P.smooth_next, (double)dev * 1000.0 / P.rate);
			}
		} else if (sm_ms > 0 && P.sm_mismatch < 3) {
			P.sm_mismatch++;
			L("smooth: regime mismatch (step %d frames, window %u) - not smoothing", step, nframes);
		}
		P.asked_prev = sample_time;
	}
	int32_t st = real(session, type, used, host_time, buf, len);
	if (type != 102 || !session) return st;
	if (known < 0) {
		Dl_info di = {0};
		unsigned long off_ra = dladdr((void *)real, &di) && di.dli_fbase ? (unsigned long)((char *)real - (char *)di.dli_fbase) : 0;
		known = (off_ra == CPAAC_RA_OFFSET);
		L("playout check %s (ReadAudio at %s+%#lx)", known ? "on" : "off: not the known libAirPlay",
		  di.dli_fname ? di.dli_fname : "?", off_ra);
	}
	if (!known || off) return st;
	const void *s = session;
	uint32_t rate = AT(s, 0x61c), bpf = AT(s, 0x624);
	if (!rate || !bpf) return st;
	P.rate = rate, P.bpf = bpf;
	uint32_t frames = (uint32_t)(len / bpf);
	double now = mono_ms();
	int32_t latency = (int32_t)AT(s, 0x1a10), rtp_ofs = (int32_t)AT(s, 0x394);
	static const void *with_margin;	/* the stream that has the margin, and its latency then */
	static uint32_t with_latency;
	if (session != P.session) {
		long extra_ms = 300;
		(void)conf_get(MARGIN_CONF, "extra_ms", &extra_ms);
		/* The end of any other session starts the measuring over too (g_playout_reset): the stream that
		 * plays on has its margin already. */
		uint32_t add = extra_ms > 0 ? (uint32_t)((double)extra_ms * rate / 1000.0) : 0;
		uint32_t cur = *(volatile const uint32_t *)((const char *)s + 0x1a10), told = AT(s, 0x18f4);
		int has_it = session == with_margin && cur == with_latency && cur != told;
		if (!off && add > 0 && !has_it) {
			with_margin = session, with_latency = cur + add;
			*(volatile uint32_t *)((char *)s + 0x1a10) = cur + add;
			L("playout (102): margin override +%ld ms (%u samples), latency %u -> %u", extra_ms, add, cur, cur + add);
			latency = (int32_t)(cur + add);
		}
		L("playout (102) first read: sample time %u (start %u), %u frames, rate %u, latency %d samples (sender %d), "
		  "rtp offset %d, newest ts %u, playing ts %u, glitches %u",
		  used, AT(s, 0xc90), frames, rate, latency, (int32_t)AT(s, 0x18f4), rtp_ofs, AT(s, 0x1a24),
		  AT(s, 0x1a2c), AT(s, 0x1a68));
		memset(&P, 0, sizeof P);
		P.session = session, P.rate = rate, P.bpf = bpf;
		P.latency = latency, P.rtp_ofs = rtp_ofs, P.glitches = P.gl_seen = AT(s, 0x1a68);
		P.last_newest = AT(s, 0x1a24);
		P.t0 = P.last = P.newest_at = now, P.next_sample = sample_time;
		P.gap_min = 1e9, P.margin_min = INT32_MAX, P.margin_max = INT32_MIN;
	} else if (latency != P.latency || rtp_ofs != P.rtp_ofs) {
		L("playout (102): latency %d -> %d samples, rtp offset %d -> %d", P.latency, latency, P.rtp_ofs, rtp_ofs);
		P.latency = latency, P.rtp_ofs = rtp_ofs;
		long extra_ms = 300;
		int32_t sender = (int32_t)AT(s, 0x18f4);
		(void)conf_get(MARGIN_CONF, "extra_ms", &extra_ms);
		if (!off && sender > 0 && latency == sender && extra_ms > 0) {
			uint32_t add = (uint32_t)((double)extra_ms * rate / 1000.0);
			*(volatile uint32_t *)((char *)s + 0x1a10) = (uint32_t)latency + add;
			L("playout (102): margin re-armed after the stream reset (+%ld ms), latency %d -> %u", extra_ms, latency, latency + add);
			P.latency = latency = (int32_t)((uint32_t)latency + add);
			with_margin = session, with_latency = (uint32_t)latency;
		}
	}
	double gap = P.reads ? now - P.last : 0, since = now - P.last;	/* since: also for a window's first read */
	if (P.reads) {
		if (gap < P.gap_min) P.gap_min = gap;
		if (gap > P.gap_max) P.gap_max = gap;
	}
	if (used != P.next_sample) {
		if (P.jumps < 400)
			L("jump: sample %u -> %u (%+.1f ms), gap %.1f ms (prev %.1f), newest %+d frames, "
			  "host %+lld, glitch %u, tid %d",
			  P.next_sample, used, (double)((int64_t)used - (int64_t)P.next_sample) * 1000.0 / rate,
			  gap, P.prev_gap, (int32_t)(AT(s, 0x1a24) - P.last_newest),
			  P.have_host ? (long long)(host_time - P.last_host) : 0LL, AT(s, 0x1a68), (int)syscall(SYS_gettid));
		P.jumps++;
	}
	P.next_sample = used + frames, P.last = now;
	P.smooth_next = used + frames, P.smooth_valid = 1;
	/* newest received packet's end on the play timeline, less the end of this read */
	int32_t margin = (int32_t)(AT(s, 0x1a24) + FRAMES_PER_PACKET + rtp_ofs + latency - (sample_time - AT(s, 0xc90) + frames));
	uint32_t gl = AT(s, 0x1a68);
	if (gl != P.gl_seen) {
		if ((int32_t)(gl - P.gl_seen) > 0) glitch_line(gl, margin, rate, since, now);
		P.gl_seen = gl;
	}
	if (AT(s, 0x1a24) != P.last_newest) P.newest_at = now;
	P.prev_gap = gap, P.last_newest = AT(s, 0x1a24), P.last_host = host_time, P.have_host = 1;
	P.reads++, P.margin_sum += margin, P.win_frames += frames;
	if (margin < 0) P.short_reads++;
	if (margin < P.margin_min) P.margin_min = margin;
	if (margin > P.margin_max) P.margin_max = margin;
	if (P.win_frames >= PC_WINDOW_S * rate) playout_line(s, rate, now);
	return st;
}

/* libAirPlay's own verbose lines - timing set-up, stream decisions - into DLT: its log categories
 * are exported {int level (-1 = not yet initialised), int default level, ...}; lowering the default
 * before first use lets _LogCategory_Initialize set up the usual output at that level. Core and
 * Stats at 20 add the 102 latency set-up ("Audio Latency Offset %u, Sender %d, Relative %d") and
 * the concealed-gap / dropped-late lines (Stats is rate-limited to 5 lines in 3 s); Core's lines
 * below 20 ("RTP Buffer", "Glitch") come on every read, so they stay off. */
static void verbose_airplay_logs(void)
{
	static const struct { const char *name; int32_t level; } cats[] = {
		{"gLogCategory_AirPlayReceiverCore", 0x14},
		{"gLogCategory_AirPlayReceiverServer", 0x1e},
		{"gLogCategory_AirPlayReceiverStats", 0x14},
	};
	for (unsigned i = 0; i < sizeof cats / sizeof cats[0]; i++) {
		int32_t *c = dlsym(RTLD_DEFAULT, cats[i].name);
		if (!c) continue;
		int32_t was = c[1], now = c[0];
		if (c[1] > cats[i].level) c[1] = cats[i].level;
		if (c[0] != -1 && c[0] > cats[i].level) c[0] = cats[i].level;
		L("log level %s: default %d -> %d, current %d -> %d", cats[i].name + 13, was, c[1], now, c[0]);
	}
}

/* ---- /tmp/iAp2Socket proxy (wireless NowPlaying + Artwork) & diagnostics ----
 * In wired CarPlay AppProjection talks to iAP2Service-2.0 over /tmp/iAp2Socket. In wireless
 * CarPlay iAP2 runs inside iap2bt instead, so that socket is silent. When /run/iap2bt/cpnp.down
 * exists we interpose a socketpair proxy on /tmp/iAp2Socket:
 *   - forwards all client <-> iAP2Service-2.0 traffic transparently (wired CarPlay preserved),
 *   - captures AppProjection's app_handle from its 0x2AFD registration header (offset 0x3C),
 *   - injects [len u32 BE][txn] frames arriving from iap2bt on /run/iap2bt/cpnp.down (0x55FB
 *     NowPlayingUpdate, 0x5687 FileTransferUpdate artwork) with app_handle patched at 0x3C. */
static int g_iap2_fd = -1;
static unsigned long g_iap2_msgs;
static unsigned g_np_gen;

static uint32_t np_le32(const uint8_t *p)
{
	return (uint32_t)p[0] | ((uint32_t)p[1] << 8) | ((uint32_t)p[2] << 16) | ((uint32_t)p[3] << 24);
}
static void np_put_le32(uint8_t *p, uint32_t v)
{
	p[0] = (uint8_t)(v & 0xff);
	p[1] = (uint8_t)((v >> 8) & 0xff);
	p[2] = (uint8_t)((v >> 16) & 0xff);
	p[3] = (uint8_t)((v >> 24) & 0xff);
}
static int np_read_full(int fd, void *buf, size_t n)
{
	uint8_t *p = (uint8_t *)buf;
	double deadline = mono_ms() + 1500.0;
	while (n > 0) {
		ssize_t r = read(fd, p, n);
		if (r > 0) {
			p += (size_t)r;
			n -= (size_t)r;
			deadline = mono_ms() + 1500.0;
			continue;
		}
		if (r == 0) {
			L("iap2sock: cpnp.down EOF (%zu bytes remaining)", n);
			return -1;
		}
		if (errno == EINTR) continue;
		if (errno != EAGAIN && errno != EWOULDBLOCK) {
			L("iap2sock: cpnp.down read error errno=%d (%zu bytes remaining)", errno, n);
			return -1;
		}
		double rem = deadline - mono_ms();
		int wait_ms = rem > 0.0 ? (int)(rem + 0.999) : 0;
		if (wait_ms <= 0) {
			L("iap2sock: cpnp.down read timeout (%zu bytes remaining)", n);
			return -1;
		}
		struct pollfd pfd = { .fd = fd, .events = POLLIN, .revents = 0 };
		int pr = poll(&pfd, 1, wait_ms);
		if (pr < 0) {
			if (errno == EINTR) continue;
			L("iap2sock: cpnp.down poll error errno=%d (%zu bytes remaining)", errno, n);
			return -1;
		}
		if (pr == 0) {
			L("iap2sock: cpnp.down read timeout (%zu bytes remaining)", n);
			return -1;
		}
		if (pfd.revents & (POLLERR | POLLNVAL)) {
			L("iap2sock: cpnp.down poll revents=0x%x (%zu bytes remaining)", pfd.revents, n);
			return -1;
		}
		if (!(pfd.revents & (POLLIN | POLLHUP))) {
			L("iap2sock: cpnp.down unexpected poll revents=0x%x (%zu bytes remaining)", pfd.revents, n);
			return -1;
		}
	}
	return 0;
}
static int np_send_full(int fd, const void *buf, size_t n)
{
	const uint8_t *p = (const uint8_t *)buf;
	while (n > 0) {
		ssize_t r = send(fd, p, n, MSG_NOSIGNAL);
		if (r < 0) {
			if (errno == EINTR) continue;
			return -1;
		}
		if (r == 0) return -1;
		p += (size_t)r;
		n -= (size_t)r;
	}
	return 0;
}

#define NP_DRAIN_MAX (4u * 1024u * 1024u)
#define NP_DRAIN_MS 500.0
/* Drops what is in the FIFO, so that the next bytes are the start of a frame. An artwork is larger than the pipe:
 * when the pipe was full, iap2bt is still writing the rest of a frame, so wait until nothing more comes. Not for
 * long: connect() runs on AppProjection's own thread, and the reader finds what is left and empties it again. */
static size_t np_drain(int fd)
{
	uint8_t buf[4096];
	size_t drained = 0;
	/* room to write, not the number of bytes: small frames fill the pipe's pages only partly */
	struct pollfd room = { .fd = fd, .events = POLLOUT, .revents = 0 };
	int full = poll(&room, 1, 0) == 0;
	double end = mono_ms() + NP_DRAIN_MS;
	while (drained < NP_DRAIN_MAX && mono_ms() < end) {
		ssize_t r = read(fd, buf, sizeof buf);
		if (r > 0) {
			drained += (size_t)r;
			if (drained >= 65536) full = 1;	/* a pipe's worth: it was being filled meanwhile */
			continue;
		}
		if (r < 0 && errno == EINTR) continue;
		if (r >= 0 || errno != EAGAIN || !full) break;
		struct pollfd pfd = { .fd = fd, .events = POLLIN, .revents = 0 };
		int pr = poll(&pfd, 1, 50);
		if (!(pr > 0 && (pfd.revents & POLLIN)) && !(pr < 0 && errno == EINTR)) break;
	}
	return drained;
}

#define NP_CONNECT_GRACE_MS 5000.0
#define NP_UPSTREAM_PROBE_MS 1000.0
typedef int (*ConnectFn)(int, const struct sockaddr *, socklen_t);

static pthread_mutex_t g_np_grace_mu = PTHREAD_MUTEX_INITIALIZER;
static double g_np_grace_start_ms;

static int np_wireless_active(void)
{
	pthread_mutex_lock(&g_sess_mu);
	int active = g_session != NULL;
	pthread_mutex_unlock(&g_sess_mu);
	return active;
}

struct np_proxy {
	int cli_fd;
	int real_fd;
	int np_fd;
	unsigned gen;
	struct sockaddr_un srv_addr;
	socklen_t srv_len;
	ConnectFn real_connect;
};

static int np_handle_down(struct np_proxy *p, short revents, int have_handle, uint32_t app_handle,
			  int *dropped_early, unsigned long *injected)
{
	if (!(revents & POLLIN)) {
		L("iap2sock: cpnp.down poll revents=0x%x - closing FIFO", revents);
		close(p->np_fd);
		p->np_fd = -1;
		return 0;
	}
	uint8_t hdr[4];
	if (np_read_full(p->np_fd, hdr, 4) < 0) {
		close(p->np_fd);
		p->np_fd = -1;
		return 0;
	}
	uint32_t tlen = ((uint32_t)hdr[0] << 24) | ((uint32_t)hdr[1] << 16) |
			((uint32_t)hdr[2] << 8) | (uint32_t)hdr[3];
	if (tlen < 64 || tlen > NP_MAX) {
		L("iap2sock: implausible cpnp.down frame len=%u - closing FIFO", tlen);
		close(p->np_fd);
		p->np_fd = -1;
		return 0;
	}
	uint8_t *tbuf = malloc(tlen);
	if (!tbuf) {
		L("iap2sock: cpnp.down malloc(%u) failed - closing FIFO", tlen);
		close(p->np_fd);
		p->np_fd = -1;
		return 0;
	}
	if (np_read_full(p->np_fd, tbuf, tlen) < 0) {
		free(tbuf);
		close(p->np_fd);
		p->np_fd = -1;
		return 0;
	}
	if (have_handle) {
		np_put_le32(tbuf + 0x3C, app_handle);
		uint32_t ev = np_le32(tbuf);
		int werr = np_send_full(p->cli_fd, tbuf, tlen);
		free(tbuf);
		if (werr < 0) return -1;
		(*injected)++;
		if (*injected <= 10 || *injected % 50 == 0)
			L("iap2sock: injected 0x%04x (%u bytes, handle=0x%08x, total=%lu)",
			  ev, tlen, app_handle, *injected);
	} else {
		free(tbuf);
		if (!(*dropped_early)++)
			L("iap2sock: wireless NowPlaying arrived before 0x2AFD registration - skipped");
	}
	return 0;
}

static void *np_proxy_thread(void *arg)
{
	struct np_proxy *p = (struct np_proxy *)arg;
	uint8_t *rbuf = malloc(65536);
	uint32_t app_handle = 0;
	int have_handle = 0, dropped_early = 0;
	unsigned long injected = 0;
	double next_probe_ms = p->real_fd < 0 ? mono_ms() + NP_UPSTREAM_PROBE_MS : 0.0;
	double next_np_reopen_ms = p->np_fd < 0 ? mono_ms() + 2000.0 : 0.0;

	while (rbuf && p->gen == __atomic_load_n(&g_np_gen, __ATOMIC_ACQUIRE)) {
		struct pollfd pf[3] = {0};
		pf[0].fd = p->cli_fd;
		pf[0].events = POLLIN;
		pf[1].fd = p->real_fd;
		pf[1].events = p->real_fd >= 0 ? POLLIN : 0;
		pf[2].fd = p->np_fd;
		pf[2].events = p->np_fd >= 0 ? POLLIN : 0;

		int pr = poll(pf, 3, 500);
		if (pr < 0) {
			if (errno == EINTR) continue;
			break;
		}
		if (p->gen != __atomic_load_n(&g_np_gen, __ATOMIC_ACQUIRE)) break;

		if (pr > 0 && (pf[0].revents & (POLLIN | POLLHUP | POLLERR))) {
			ssize_t n = recv(p->cli_fd, rbuf, 65536, 0);
			if (n > 0) {
				if (n >= 64 && np_le32(rbuf) == 0x2AFDu) {
					app_handle = np_le32(rbuf + 0x3C);
					have_handle = 1;
					L("iap2sock: captured app_handle=0x%08x (upstream=%s)", app_handle,
					  p->real_fd >= 0 ? "live" : "none");
				}
				if (p->real_fd >= 0 && np_send_full(p->real_fd, rbuf, (size_t)n) < 0) {
					L("iap2sock: upstream write failed (errno=%d) - closing proxy so client reconnects", errno);
					break;
				}
			} else if (n == 0 || (errno != EINTR && errno != EAGAIN)) {
				break;
			}
		}

		if (pr > 0 && p->real_fd >= 0 && (pf[1].revents & (POLLIN | POLLHUP | POLLERR))) {
			ssize_t n = recv(p->real_fd, rbuf, 65536, 0);
			if (n > 0) {
				if (np_send_full(p->cli_fd, rbuf, (size_t)n) < 0) break;
			} else if (n == 0 || (errno != EINTR && errno != EAGAIN)) {
				L("iap2sock: upstream %s (errno=%d) - closing proxy so client reconnects",
				  n == 0 ? "closed" : "read error", n == 0 ? 0 : errno);
				break;
			}
		}

		if (pr > 0 && p->np_fd >= 0 && (pf[2].revents & (POLLIN | POLLERR | POLLNVAL))) {
			if (np_handle_down(p, pf[2].revents, have_handle, app_handle, &dropped_early, &injected) < 0)
				break;
			if (p->np_fd < 0) next_np_reopen_ms = mono_ms() + 2000.0;
		}

		if (p->np_fd < 0) {
			double now = mono_ms();
			if (next_np_reopen_ms == 0.0) {
				next_np_reopen_ms = now + 2000.0;
			} else if (now >= next_np_reopen_ms) {
				next_np_reopen_ms = now + 2000.0;
				int nfd = open(NP_DOWN, O_RDWR | O_NONBLOCK | O_CLOEXEC);
				if (nfd >= 0) {
					p->np_fd = nfd;
					next_np_reopen_ms = 0.0;
					/* It was closed in the middle of a frame, and iap2bt keeps the pipe alive: without this the
					 * rest of that frame is taken for headers, 4 bytes per reopen */
					size_t drained = np_drain(nfd);
					L("iap2sock: reopened %s FIFO, dropped %zu byte(s)", NP_DOWN, drained);
				}
			}
		}

		if (p->real_fd < 0 && p->real_connect && p->srv_len > 0 && !np_wireless_active()) {
			double now = mono_ms();
			if (now >= next_probe_ms) {
				next_probe_ms = now + NP_UPSTREAM_PROBE_MS;
				if (access(p->srv_addr.sun_path, F_OK) == 0) {
					int probe_fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
					if (probe_fd >= 0) {
						int ok = p->real_connect(probe_fd, (const struct sockaddr *)&p->srv_addr, p->srv_len) == 0;
						close(probe_fd);
						if (ok) {
							L("iap2sock: upstream /tmp/iAp2Socket ready - closing proxy so client reconnects");
							break;
						}
					}
				}
			}
		}
	}

	free(rbuf);
	if (p->cli_fd >= 0) close(p->cli_fd);
	if (p->real_fd >= 0) close(p->real_fd);
	if (p->np_fd >= 0) close(p->np_fd);
	free(p);
	return NULL;
}

static void hexlog(const char *tag, const void *p, size_t n)
{
	static const char x[] = "0123456789abcdef";
	/* Keep formatted line compact (64 B = full /tmp/iAp2Socket header) so artwork never floods cpaac.log */
	char h[2 * 64 + 1];
	size_t k = n > 64 ? 64 : n;
	for (size_t i = 0; i < k; i++) {
		unsigned char b = ((const unsigned char *)p)[i];
		h[2 * i] = x[b >> 4], h[2 * i + 1] = x[b & 15];
	}
	h[2 * k] = 0;
	L("%s len=%zu%s %s", tag, n, n > k ? " (cut)" : "", h);
}
EXPORT int connect(int fd, const struct sockaddr *addr, socklen_t len)
{
	static ConnectFn real;
	if (!real) real = (ConnectFn)next("connect");
	if (!real) return -1;
	if (addr && addr->sa_family == AF_UNIX && len > offsetof(struct sockaddr_un, sun_path)) {
		const struct sockaddr_un *u = (const struct sockaddr_un *)addr;
		size_t max_path = len - offsetof(struct sockaddr_un, sun_path);
		if (max_path > sizeof u->sun_path) max_path = sizeof u->sun_path;
		if (u->sun_path[0] != '\0' && strnlen(u->sun_path, max_path) == 15 &&
		    memcmp(u->sun_path, "/tmp/iAp2Socket", 15) == 0) {
			if (!disabled() && !wired_passthrough_now() && access(NP_DOWN, F_OK) == 0) {
				/* carplay_iAP2.service uses Type=simple, so AppProjection can race
				 * iAP2Service-2.0 binding /tmp/iAp2Socket. Pass real connect errors
				 * back for up to NP_CONNECT_GRACE_MS so AppProjection's native 50 ms
				 * retry loop connects and registers cleanly, while still falling back
				 * before ApplicationManager's 10 s watchdog if iAP2Service-2.0 is absent. */
				int real_fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
				if (real_fd >= 0 && real(real_fd, addr, len) != 0) {
					int saved_errno = errno;
					close(real_fd);
					real_fd = -1;
					pthread_mutex_lock(&g_np_grace_mu);
					double now = mono_ms();
					if (g_np_grace_start_ms == 0.0) {
						g_np_grace_start_ms = now;
						L("iap2sock: /tmp/iAp2Socket not ready (errno=%d) - passing through retries for %.0f ms",
						  saved_errno, NP_CONNECT_GRACE_MS);
					}
					double elapsed = now - g_np_grace_start_ms;
					if (elapsed < NP_CONNECT_GRACE_MS) {
						pthread_mutex_unlock(&g_np_grace_mu);
						errno = saved_errno;
						return -1;
					}
					g_np_grace_start_ms = 0.0;
					pthread_mutex_unlock(&g_np_grace_mu);
					L("iap2sock: upstream unavailable after %.0f ms (errno=%d) - standalone proxy",
					  elapsed, saved_errno);
				} else if (real_fd >= 0) {
					pthread_mutex_lock(&g_np_grace_mu);
					if (g_np_grace_start_ms != 0.0) {
						L("iap2sock: upstream ready after %.0f ms", mono_ms() - g_np_grace_start_ms);
						g_np_grace_start_ms = 0.0;
					}
					pthread_mutex_unlock(&g_np_grace_mu);
				}

				int sv[2] = {-1, -1};
				int np_fd = open(NP_DOWN, O_RDWR | O_NONBLOCK | O_CLOEXEC);
				if (np_fd >= 0) {
					size_t drained = np_drain(np_fd);
					if (drained > 0)
						L("iap2sock: drained %zu stale byte(s) from %s%s",
						  drained, NP_DOWN, drained >= NP_DRAIN_MAX ? " (cap reached)" : "");
				}
				if (np_fd >= 0 && socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, sv) == 0) {
					int orig_fl = fcntl(fd, F_GETFL);
					int orig_fd = fcntl(fd, F_GETFD);
					struct np_proxy *p = calloc(1, sizeof *p);
					if (p && dup2(sv[0], fd) >= 0) {
						if (sv[0] != fd) close(sv[0]);
						if (orig_fl >= 0 && (orig_fl & O_NONBLOCK)) {
							int fl = fcntl(fd, F_GETFL);
							if (fl >= 0) (void)fcntl(fd, F_SETFL, fl | O_NONBLOCK);
						}
						if (orig_fd >= 0 && (orig_fd & FD_CLOEXEC)) {
							int fdf = fcntl(fd, F_GETFD);
							if (fdf >= 0) (void)fcntl(fd, F_SETFD, fdf | FD_CLOEXEC);
						}
						p->cli_fd = sv[1];
						p->real_fd = real_fd;
						p->np_fd = np_fd;
						struct timeval snd_tv = {2, 0};
						(void)setsockopt(p->cli_fd, SOL_SOCKET, SO_SNDTIMEO, &snd_tv, sizeof snd_tv);
						if (p->real_fd >= 0) (void)setsockopt(p->real_fd, SOL_SOCKET, SO_SNDTIMEO, &snd_tv, sizeof snd_tv);
						p->gen = __atomic_add_fetch(&g_np_gen, 1u, __ATOMIC_ACQ_REL);
						socklen_t cp_len = len <= (socklen_t)sizeof p->srv_addr
							? len : (socklen_t)sizeof p->srv_addr;
						memcpy(&p->srv_addr, addr, (size_t)cp_len);
						p->srv_len = cp_len;
						p->real_connect = real;
						pthread_attr_t attr;
						pthread_attr_init(&attr);
						pthread_attr_setdetachstate(&attr, PTHREAD_CREATE_DETACHED);
						pthread_t th;
						int rc = pthread_create(&th, &attr, np_proxy_thread, p);
						pthread_attr_destroy(&attr);
						if (rc == 0) {
							__atomic_store_n(&g_iap2_fd, fd, __ATOMIC_RELEASE);
							L("iap2sock: proxy active on fd=%d (upstream=%s, fifo=%s)",
							  fd, real_fd >= 0 ? "connected" : "none", NP_DOWN);
							return 0;
						}
						close(sv[1]);
						if (real_fd >= 0) close(real_fd);
						close(np_fd);
						free(p);
						/* fd was already dup2'd to a closed socketpair; fail cleanly */
						errno = EIO;
						return -1;
					}
					free(p);
					close(sv[0]);
					close(sv[1]);
				}
				if (real_fd >= 0) close(real_fd);
				if (np_fd >= 0) close(np_fd);
			}
			int rc = real(fd, addr, len);
			if (rc == 0) {
				__atomic_store_n(&g_iap2_fd, fd, __ATOMIC_RELEASE);
				L("iap2sock: connect fd=%d", fd);
			}
			return rc;
		}
	}
	return real(fd, addr, len);
}
typedef ssize_t (*SendFn)(int, const void *, size_t, int);
EXPORT ssize_t send(int fd, const void *buf, size_t n, int flags)
{
	static SendFn real;
	if (!real) real = (SendFn)next("send");
	if (!real) return -1;
	ssize_t r = real(fd, buf, n, flags);
	if (fd >= 0 && fd == __atomic_load_n(&g_iap2_fd, __ATOMIC_ACQUIRE)) {
		int saved_errno = errno;
		if (r < 0 && (errno == EBADF || errno == ENOTSOCK || errno == EPIPE || errno == ECONNRESET)) {
			int expected = fd;
			__atomic_compare_exchange_n(&g_iap2_fd, &expected, -1, 0, __ATOMIC_RELAXED, __ATOMIC_RELAXED);
		} else if (r > 0 && buf) {
			int off = 0, diag = 0;
			hot_cfg_get(&off, &diag, NULL, NULL, NULL, NULL);
			if (diag && !off &&
			    __atomic_load_n(&g_iap2_msgs, __ATOMIC_RELAXED) < (unsigned long)CPAAC_IAP2_LOG_MAX &&
			    __atomic_add_fetch(&g_iap2_msgs, 1ul, __ATOMIC_RELAXED) <= (unsigned long)CPAAC_IAP2_LOG_MAX)
				hexlog("iap2sock tx", buf, (size_t)r);
		}
		errno = saved_errno;
	}
	return r;
}
typedef ssize_t (*RecvFn)(int, void *, size_t, int);
EXPORT ssize_t recv(int fd, void *buf, size_t n, int flags)
{
	static RecvFn real;
	if (!real) real = (RecvFn)next("recv");
	if (!real) return -1;
	ssize_t r = real(fd, buf, n, flags);
	if (fd >= 0 && fd == __atomic_load_n(&g_iap2_fd, __ATOMIC_ACQUIRE)) {
		int saved_errno = errno;
		if (r == 0 || (r < 0 && (errno == EBADF || errno == ENOTSOCK || errno == ECONNRESET))) {
			int expected = fd;
			__atomic_compare_exchange_n(&g_iap2_fd, &expected, -1, 0, __ATOMIC_RELAXED, __ATOMIC_RELAXED);
		} else if (r > 0 && buf) {
			int off = 0, diag = 0;
			hot_cfg_get(&off, &diag, NULL, NULL, NULL, NULL);
			if (diag && !off &&
			    __atomic_load_n(&g_iap2_msgs, __ATOMIC_RELAXED) < (unsigned long)CPAAC_IAP2_LOG_MAX &&
			    __atomic_add_fetch(&g_iap2_msgs, 1ul, __ATOMIC_RELAXED) <= (unsigned long)CPAAC_IAP2_LOG_MAX)
				hexlog("iap2sock rx", buf, (size_t)r);
		}
		errno = saved_errno;
	}
	return r;
}
/* ---- Mono->Stereo ALSA Upmix & Sample-Rate Conversion for Alert/AltAudio (100/alert + 101/default) ----
 * libCarPlayMediaFramework pre-opens mainAlert48k (100/alert -> plug:main_mixer) and alt48k
 * (101/default -> plug:noti_mixer_low) with channels=2, rate=48000 (stereo S16_LE, 4 bytes/frame),
 * while wireless iOS negotiates Opus mono (channels=1, 2 bytes/frame, 48 kHz or 24/16 kHz).
 * AudioStream's output thread (0xd356..0xd371) allocates calloc(1, periodFrames * mBytesPerFrame)
 * (= 2*N bytes for 1ch S16_LE) and calls outputAlsa->write(buf, N). Note that AudioStreamContext
 * stores inputAlsa at +0x78 (only non-NULL on duplex mic streams) and outputAlsa at +0x80!
 * Without converting 1ch->2ch (and s_rate->alsa_rate when different) on outputAlsa (+0x80), ALSA
 * reads 4*N bytes out of a 2*N-byte heap buffer -> 2x speed "chipmunk" prompts + heap OOB read
 * SIGSEGV (#2). */
typedef long alsa_sframes_t;
typedef unsigned long alsa_uframes_t;
typedef struct _snd_pcm snd_pcm_t;
typedef alsa_sframes_t (*WriteiFn)(snd_pcm_t *, const void *, alsa_uframes_t);

#define MAX_PCM_CH_SLOTS 16
static pthread_mutex_t g_pcm_ch_mu = PTHREAD_MUTEX_INITIALIZER;
typedef struct {
	snd_pcm_t *pcm;
	unsigned int alsa_ch;
	unsigned int alsa_rate;
	unsigned int capture_id;
	double capture_ms;
	unsigned int stream_ch;
	unsigned int stream_rate;
	int active;
	uint32_t phase_fp;
	int16_t prev_l, prev_r;
	int has_prev;
} PcmConvSlot;
static PcmConvSlot g_pcm_ch[MAX_PCM_CH_SLOTS];

#define MAX_ASTREAM_SLOTS 12
static unsigned int g_astream_rr;
static struct {
	void *stream;
	uint32_t rate, channels, bits;
} g_astream[MAX_ASTREAM_SLOTS];

static int pcm_rate_scale_for(void *pcm, unsigned int *s_rate_out, unsigned int *a_rate_out)
{
	if (!pcm) return 0;
	int ok = 0;
	pthread_mutex_lock(&g_pcm_ch_mu);
	for (int i = 0; i < MAX_PCM_CH_SLOTS; i++) {
		if (g_pcm_ch[i].pcm == (snd_pcm_t *)pcm) {
			if (g_pcm_ch[i].active && g_pcm_ch[i].stream_rate > 0 &&
			    g_pcm_ch[i].alsa_rate > 0 && g_pcm_ch[i].stream_rate != g_pcm_ch[i].alsa_rate) {
				*s_rate_out = g_pcm_ch[i].stream_rate;
				*a_rate_out = g_pcm_ch[i].alsa_rate;
				ok = 1;
			}
			break;
		}
	}
	pthread_mutex_unlock(&g_pcm_ch_mu);
	return ok;
}

static PcmConvSlot *pcm_slot_get_or_alloc_locked(snd_pcm_t *pcm)
{
	int free_i = -1;
	for (int i = 0; i < MAX_PCM_CH_SLOTS; i++) {
		if (g_pcm_ch[i].pcm == pcm) return &g_pcm_ch[i];
		if (free_i < 0 && g_pcm_ch[i].pcm == NULL) free_i = i;
	}
	if (free_i >= 0) {
		memset(&g_pcm_ch[free_i], 0, sizeof g_pcm_ch[free_i]);
		g_pcm_ch[free_i].pcm = pcm;
		return &g_pcm_ch[free_i];
	}
	static int full_logged;
	if (!__atomic_exchange_n(&full_logged, 1, __ATOMIC_ACQ_REL))
		L("alsa: g_pcm_ch[%d] table full - new PCM handle untracked", MAX_PCM_CH_SLOTS);
	return NULL;
}

static void pcm_ch_record(snd_pcm_t *pcm, unsigned int ch)
{
	if (!pcm) return;
	pthread_mutex_lock(&g_pcm_ch_mu);
	PcmConvSlot *s = pcm_slot_get_or_alloc_locked(pcm);
	if (s) {
		s->alsa_ch = ch;
		s->active = 0;
		s->phase_fp = 0;
		s->has_prev = 0;
	}
	pthread_mutex_unlock(&g_pcm_ch_mu);
}

/* #256: use the OEM handle while it is valid. No capture, samples, or
 * untrusted ALSA strings in the trace. Start time is the first rate setting,
 * not the time the microphone was acquired by AudioManager. */
static const char *mic_trace_device(snd_pcm_t *pcm)
{
	if (!cpaac_carplay_session_active() || access(MIC_TRACE_FLAG, F_OK) || disabled() || wired_active_now())
		return NULL;
	int (*stream)(snd_pcm_t *) = (int (*)(snd_pcm_t *))next("snd_pcm_stream");
	if (!stream || stream(pcm) != 1 /* SND_PCM_STREAM_CAPTURE */) return NULL;
	const char *(*name)(snd_pcm_t *) = (const char *(*)(snd_pcm_t *))next("snd_pcm_name");
	const char *s = name ? name(pcm) : NULL;
	if (s && !strcmp(s, "plug:vr_in")) return "plug:vr_in";
	if (s && !strcmp(s, "plughw:0,3")) return "plughw:0,3";
	if (s && !strcmp(s, "hw:0,3")) return "hw:0,3";
	if (s && !strcmp(s, "telephony")) return "telephony";
	return "other";
}

static void pcm_rate_record(snd_pcm_t *pcm, unsigned int rate)
{
	if (!pcm || rate == 0) return;
	static unsigned int serial;
	const char *device = mic_trace_device(pcm);
	unsigned int id = 0;
	pthread_mutex_lock(&g_pcm_ch_mu);
	PcmConvSlot *s = pcm_slot_get_or_alloc_locked(pcm);
	if (s) {
		if (device && !s->capture_id) {
			s->capture_id = id = ++serial;
			s->capture_ms = mono_ms();
		}
		s->alsa_rate = rate;
		s->active = 0;
		s->phase_fp = 0;
		s->has_prev = 0;
	}
	pthread_mutex_unlock(&g_pcm_ch_mu);
	if (id) L("mic-trace: capture #%u device=%s first_rate=%u", id, device, rate);
}

static void pcm_ch_forget(snd_pcm_t *pcm, PcmConvSlot *closed)
{
	if (!pcm) return;
	pthread_mutex_lock(&g_pcm_ch_mu);
	for (int i = 0; i < MAX_PCM_CH_SLOTS; i++) {
		PcmConvSlot *s = &g_pcm_ch[i];
		if (s->pcm != pcm) continue;
		if (s->capture_id) *closed = *s;
		memset(s, 0, sizeof *s);
		break;
	}
	pthread_mutex_unlock(&g_pcm_ch_mu);
}

/* Upmix/resample state is latched per stream in AudioStreamPrepare (!disabled() && !noupmix);
 * never toggle it mid-stream so a live flag change cannot cause a 2x ALSA buffer over-read. */
static int pcm_conv_begin(snd_pcm_t *pcm, PcmConvSlot *snap)
{
	if (!pcm || !snap) return 0;
	int active = 0;
	pthread_mutex_lock(&g_pcm_ch_mu);
	for (int i = 0; i < MAX_PCM_CH_SLOTS; i++) {
		if (g_pcm_ch[i].pcm == pcm) {
			if (g_pcm_ch[i].active) {
				*snap = g_pcm_ch[i];
				active = 1;
			}
			break;
		}
	}
	pthread_mutex_unlock(&g_pcm_ch_mu);
	return active;
}

static void pcm_conv_commit(snd_pcm_t *pcm, uint32_t phase_fp, int16_t prev_l, int16_t prev_r, int has_prev)
{
	if (!pcm) return;
	pthread_mutex_lock(&g_pcm_ch_mu);
	for (int i = 0; i < MAX_PCM_CH_SLOTS; i++) {
		if (g_pcm_ch[i].pcm == pcm && g_pcm_ch[i].active) {
			g_pcm_ch[i].phase_fp = phase_fp;
			g_pcm_ch[i].prev_l = prev_l;
			g_pcm_ch[i].prev_r = prev_r;
			g_pcm_ch[i].has_prev = has_prev;
			break;
		}
	}
	pthread_mutex_unlock(&g_pcm_ch_mu);
}

EXPORT int snd_pcm_hw_params_set_channels(snd_pcm_t *pcm, void *params, unsigned int val)
{
	typedef int (*SetChFn)(snd_pcm_t *, void *, unsigned int);
	static SetChFn real;
	if (!real) real = (SetChFn)next("snd_pcm_hw_params_set_channels");
	if (!real) return -38;
	int r = real(pcm, params, val);
	if (r == 0) pcm_ch_record(pcm, val);
	return r;
}

EXPORT int snd_pcm_hw_params_set_rate(snd_pcm_t *pcm, void *params, unsigned int val, int dir)
{
	typedef int (*SetRateFn)(snd_pcm_t *, void *, unsigned int, int);
	static SetRateFn real;
	if (!real) real = (SetRateFn)next("snd_pcm_hw_params_set_rate");
	if (!real) return -38;
	int r = real(pcm, params, val, dir);
	if (r == 0) pcm_rate_record(pcm, val);
	return r;
}

EXPORT int snd_pcm_hw_params_set_rate_near(snd_pcm_t *pcm, void *params, unsigned int *val, int *dir)
{
	typedef int (*SetRateNearFn)(snd_pcm_t *, void *, unsigned int *, int *);
	static SetRateNearFn real;
	if (!real) real = (SetRateNearFn)next_alsa_rc4("snd_pcm_hw_params_set_rate_near", "__snd_pcm_hw_params_set_rate_near");
	if (!real) return -38;
	int r = real(pcm, params, val, dir);
	if (r == 0 && val) pcm_rate_record(pcm, *val);
	return r;
}

EXPORT int snd_pcm_close(snd_pcm_t *pcm)
{
	typedef int (*CloseFn)(snd_pcm_t *);
	static CloseFn real;
	if (!real) real = (CloseFn)next("snd_pcm_close");
	PcmConvSlot closed = {0};
	pcm_ch_forget(pcm, &closed);
	dly_slot_forget(pcm);
	double before = closed.capture_id ? mono_ms() : 0;
	int status = real ? real(pcm) : -38;
	if (closed.capture_id) {
		double elapsed = mono_ms() - before;
		if (access(MIC_TRACE_FLAG, F_OK) == 0)
			L("mic-trace: close #%u rate=%u channels=%u configured_ms=%.1f close_ms=%.1f status=%d",
			  closed.capture_id, closed.alsa_rate, closed.alsa_ch, before - closed.capture_ms, elapsed, status);
	}
	return status;
}

EXPORT void AudioStreamSetFormat(void *stream, const ASBD *fmt)
{
	typedef void (*SetFmtFn)(void *, const ASBD *);
	static SetFmtFn real;
	if (!real) real = (SetFmtFn)next("AudioStreamSetFormat");
	if (real) real(stream, fmt);
	if (!stream || !fmt) return;
	pthread_mutex_lock(&g_pcm_ch_mu);
	int free_i = -1, found = -1;
	for (int i = 0; i < MAX_ASTREAM_SLOTS; i++) {
		if (g_astream[i].stream == stream) { found = i; break; }
		if (free_i < 0 && g_astream[i].stream == NULL) free_i = i;
	}
	int idx = found >= 0 ? found : (free_i >= 0 ? free_i : (int)((g_astream_rr++) % MAX_ASTREAM_SLOTS));
	g_astream[idx].stream = stream;
	g_astream[idx].rate = fmt->rate;
	g_astream[idx].channels = fmt->channels;
	g_astream[idx].bits = fmt->bits;
	pthread_mutex_unlock(&g_pcm_ch_mu);
}

EXPORT int32_t AudioStreamPrepare(void *stream)
{
	typedef int32_t (*PrepFn)(void *);
	typedef void *(*GetCtxFn)(void *);
	static PrepFn real;
	static GetCtxFn get_ctx;
	if (!real) real = (PrepFn)next("AudioStreamPrepare");
	if (!real) return ERR_PARAM;
	int32_t st = real(stream);
	if (st != 0 || !stream || audio_disabled()) return st;
	if (!get_ctx) get_ctx = (GetCtxFn)dlsym(RTLD_DEFAULT, "AudioStreamGetContext");
	void *ctx = get_ctx ? get_ctx(stream) : NULL;
	if (!ctx || ((uintptr_t)ctx & 7u) != 0 || (uintptr_t)ctx < 0x10000u) return st;
	/* AudioStreamContext layout (verified in libCarPlayMediaFramework.so 260128/260820 @ 0xaeee..0xb1c4, 0xca9d):
	 * +0x78 = DeviceALSA *inputAlsa (capture, only when +0x28 hasInput == 1)
	 * +0x80 = DeviceALSA *outputAlsa (playback); DeviceALSA +0x08 = snd_pcm_t *mPcmHandle.
	 * The check is the lookup in g_pcm_ch below: only a handle our own hw_params hooks have seen is converted.
	 * Do not require DeviceALSA's symbols here: dlsym(RTLD_DEFAULT) returns NULL for them on the unit, which
	 * switched the conversion off for every stream in v1.2.43 (#2). */
	void *out_alsa = *(void **)((char *)ctx + 0x80);
	if (!out_alsa || ((uintptr_t)out_alsa & 7u) != 0 || (uintptr_t)out_alsa < 0x10000u) return st;
	snd_pcm_t *pcm = *(snd_pcm_t **)((char *)out_alsa + 0x08);
	if (!pcm) return st;
	int noupmix = (access(NOUPMIX_FLAG, F_OK) == 0);
	uint32_t s_rate = 0, s_ch = 0, s_bits = 0;
	unsigned int a_rate = 0, a_ch = 0;
	int matched_alsa = 0, active = 0;
	pthread_mutex_lock(&g_pcm_ch_mu);
	for (int i = 0; i < MAX_ASTREAM_SLOTS; i++) {
		if (g_astream[i].stream == stream) {
			s_rate = g_astream[i].rate;
			s_ch = g_astream[i].channels;
			s_bits = g_astream[i].bits;
			break;
		}
	}
	for (int i = 0; i < MAX_PCM_CH_SLOTS; i++) {
		if (g_pcm_ch[i].pcm == pcm) {
			matched_alsa = 1;
			a_ch = g_pcm_ch[i].alsa_ch;
			a_rate = g_pcm_ch[i].alsa_rate;
			int need_ch = (s_ch == 1 && a_ch == 2);
			int need_rate = (s_rate > 0 && a_rate > 0 && s_rate != a_rate);
			active = (!noupmix && s_bits == 16 && (s_ch == 1 || s_ch == 2) &&
			          (a_ch == 1 || a_ch == 2) && (need_ch || need_rate)) ? 1 : 0;
			g_pcm_ch[i].stream_ch = s_ch;
			g_pcm_ch[i].stream_rate = s_rate;
			g_pcm_ch[i].active = active;
			g_pcm_ch[i].phase_fp = 0;
			g_pcm_ch[i].prev_l = 0;
			g_pcm_ch[i].prev_r = 0;
			g_pcm_ch[i].has_prev = 0;
			break;
		}
	}
	pthread_mutex_unlock(&g_pcm_ch_mu);
	if (matched_alsa && active) {
		L("alsa upmix/resample: stream %p (%u Hz %uch/16-bit) -> ALSA %p (%u Hz %uch)",
		  stream, s_rate, s_ch, pcm, a_rate ? a_rate : s_rate, a_ch);
	}
	return st;
}

static alsa_sframes_t write_all_alsa_frames(WriteiFn fn, snd_pcm_t *pcm, const int16_t *out_buf,
                                            alsa_uframes_t out_frames, unsigned int alsa_ch)
{
	alsa_uframes_t wr = 0;
	while (wr < out_frames) {
		alsa_sframes_t r = fn(pcm, out_buf + wr * alsa_ch, out_frames - wr);
		if (r < 0) return r;
		if (r == 0) break;
		wr += (alsa_uframes_t)r;
	}
	return (alsa_sframes_t)wr;
}

static int16_t clamp_i16(int64_t v)
{
	if (v > 32767) return 32767;
	if (v < -32768) return -32768;
	return (int16_t)v;
}

/* The device failed after a part: how much of the input it has played, without the `lost` output frames */
static alsa_sframes_t pcm_conv_cut(snd_pcm_t *pcm, const int16_t *src, unsigned int s_ch, alsa_uframes_t in_done,
                                   alsa_uframes_t lost, uint32_t step_fp, uint32_t phase_fp)
{
	alsa_uframes_t back = (alsa_uframes_t)(((uint64_t)lost * step_fp + 0xFFFFu) >> 16);
	alsa_uframes_t done = in_done > back ? in_done - back : 1;
	const int16_t *last = src + (done - 1) * s_ch;
	pcm_conv_commit(pcm, phase_fp & 0xFFFFu, last[0], s_ch == 2 ? last[1] : last[0], 1);
	return (alsa_sframes_t)done;
}

static alsa_sframes_t write_converted_pcm(WriteiFn fn, snd_pcm_t *pcm, const void *buf,
                                          alsa_uframes_t size, const PcmConvSlot *cfg)
{
	const int16_t *src = (const int16_t *)buf;
	unsigned int s_ch = cfg->stream_ch ? cfg->stream_ch : 1;
	unsigned int a_ch = cfg->alsa_ch ? cfg->alsa_ch : 2;
	unsigned int s_rate = cfg->stream_rate;
	unsigned int a_rate = cfg->alsa_rate;

	/* Fast path: identical sample rate, 1ch -> 2ch mono-to-stereo L+R duplication */
	if ((s_rate == 0 || a_rate == 0 || s_rate == a_rate) && s_ch == 1 && a_ch == 2) {
		int16_t st_buf[1024 * 2];
		alsa_uframes_t done = 0;
		while (done < size) {
			alsa_uframes_t chunk = size - done;
			if (chunk > 1024) chunk = 1024;
			for (alsa_uframes_t i = 0; i < chunk; i++) {
				int16_t s = src[done + i];
				st_buf[2 * i] = s;
				st_buf[2 * i + 1] = s;
			}
			alsa_sframes_t r = fn(pcm, st_buf, chunk);
			if (r < 0) return done > 0 ? (alsa_sframes_t)done : r;
			done += (alsa_uframes_t)r;
			if ((alsa_uframes_t)r < chunk) break;
		}
		return (alsa_sframes_t)done;
	}

	/* General path: stateful Q16.16 linear sample-rate conversion (e.g. 24/16 kHz -> 48 kHz) + channel map */
	uint32_t step_fp = (s_rate > 0 && a_rate > 0)
		? (uint32_t)(((uint64_t)s_rate << 16) / (uint64_t)a_rate)
		: 0x10000u;
	if (step_fp == 0) step_fp = 1;
	uint32_t phase_fp = cfg->phase_fp;
	int16_t prev_l = cfg->prev_l, prev_r = cfg->prev_r;
	int has_prev = cfg->has_prev;

	int16_t out_buf[1024 * 2];
	alsa_uframes_t out_fill = 0;
	alsa_uframes_t in_done = 0;
	alsa_uframes_t taken = 0;	/* what the device has taken: nothing and an error is an error, the caller repairs it */

	for (alsa_uframes_t i = 0; i < size; i++) {
		int16_t cur_l = (s_ch == 2) ? src[2 * i] : src[i];
		int16_t cur_r = (s_ch == 2) ? src[2 * i + 1] : cur_l;
		if (!has_prev) {
			prev_l = cur_l;
			prev_r = cur_r;
			has_prev = 1;
			phase_fp = 0;
		}
		while (phase_fp < 0x10000u) {
			uint32_t frac = phase_fp & 0xFFFFu;
			int64_t il = ((int64_t)prev_l * (int64_t)(65536u - frac) + (int64_t)cur_l * (int64_t)frac) >> 16;
			int64_t ir = ((int64_t)prev_r * (int64_t)(65536u - frac) + (int64_t)cur_r * (int64_t)frac) >> 16;
			int16_t ol = clamp_i16(il);
			int16_t or_s = clamp_i16(ir);
			if (a_ch == 2) {
				out_buf[2 * out_fill] = ol;
				out_buf[2 * out_fill + 1] = or_s;
			} else {
				out_buf[out_fill] = (int16_t)(((int32_t)ol + (int32_t)or_s) >> 1);
			}
			out_fill++;
			phase_fp += step_fp;
			if (out_fill == 1024) {
				alsa_sframes_t wr = write_all_alsa_frames(fn, pcm, out_buf, out_fill, a_ch);
				out_fill = 0;
				if (wr < 0) {
					if (taken == 0) return wr;
					return pcm_conv_cut(pcm, src, s_ch, in_done, 1024, step_fp, phase_fp);
				}
				taken += (alsa_uframes_t)wr;
			}
		}
		phase_fp -= 0x10000u;
		prev_l = cur_l;
		prev_r = cur_r;
		in_done++;
	}
	if (out_fill > 0) {
		alsa_sframes_t wr = write_all_alsa_frames(fn, pcm, out_buf, out_fill, a_ch);
		if (wr < 0) {
			if (taken == 0) return wr;
			return pcm_conv_cut(pcm, src, s_ch, in_done, out_fill, step_fp, phase_fp);
		}
	}
	pcm_conv_commit(pcm, phase_fp, prev_l, prev_r, has_prev);
	return (alsa_sframes_t)in_done;
}

#if CPAAC_ALSA_WRITE_HOOKS
static unsigned long g_wr_calls, g_wr_err, g_wr_short;
typedef alsa_sframes_t (*AvailFn)(snd_pcm_t *);
typedef int (*DelayFn)(snd_pcm_t *, alsa_sframes_t *);
static void alsa_note(alsa_sframes_t r, alsa_uframes_t size, snd_pcm_t *pcm)
{
	g_wr_calls++;
	if (r < 0) { if (++g_wr_err <= 50) L("alsa: writei %lu frames -> %ld (total errors %lu)", size, r, g_wr_err); return; }
	if ((alsa_uframes_t)r != size) { if (++g_wr_short <= 50) L("alsa: writei short %ld/%lu (total shorts %lu)", r, size, g_wr_short); }
	if ((g_wr_calls % 1000) == 0) {
		AvailFn av = (AvailFn)dlsym(RTLD_NEXT, "snd_pcm_avail_update");
		DelayFn dl = (DelayFn)dlsym(RTLD_NEXT, "snd_pcm_delay");
		alsa_sframes_t a = av ? av(pcm) : -1, d = -1;
		if (dl && dl(pcm, &d) != 0) d = -1;
		L("alsa: calls=%lu avail=%ld delay=%ld errors=%lu shorts=%lu", g_wr_calls, a, d, g_wr_err, g_wr_short);
	}
}
#endif

EXPORT alsa_sframes_t snd_pcm_writei(snd_pcm_t *pcm, const void *buf, alsa_uframes_t size)
{
	static WriteiFn real;
	if (!real) real = (WriteiFn)next("snd_pcm_writei");
	if (!real) return -38; /* -ENOSYS */
	PcmConvSlot snap;
	alsa_sframes_t r = (buf && size > 0 && pcm_conv_begin(pcm, &snap))
		? write_converted_pcm(real, pcm, buf, size, &snap)
		: real(pcm, buf, size);
#if CPAAC_ALSA_WRITE_HOOKS
	alsa_note(r, size, pcm);
#endif
	return r;
}

EXPORT alsa_sframes_t snd_pcm_mmap_writei(snd_pcm_t *pcm, const void *buf, alsa_uframes_t size)
{
	static WriteiFn real;
	if (!real) real = (WriteiFn)next("snd_pcm_mmap_writei");
	if (!real) return snd_pcm_writei(pcm, buf, size);
	PcmConvSlot snap;
	alsa_sframes_t r = (buf && size > 0 && pcm_conv_begin(pcm, &snap))
		? write_converted_pcm(real, pcm, buf, size, &snap)
		: real(pcm, buf, size);
#if CPAAC_ALSA_WRITE_HOOKS
	alsa_note(r, size, pcm);
#endif
	return r;
}

#if CPAAC_ALSA_WRITE_HOOKS
/* ALSA parameter hooks: log (and optionally override) the period/buffer/resampling DeviceALSA asks
 * for. The pops are output-side; a larger buffer or a different resampling mode is the A/B
 * candidate. Config: /run/iap2bt/cpaac.alsa with period_us=, buffer_us=, resample= (0/1). */
typedef int (*HwTimeFn)(snd_pcm_t *, void *, unsigned int *, int *);
static int alsa_cfg(const char *key, long *out) { return conf_get(CPAAC_RUNDIR "/cpaac.alsa", key, out); }
EXPORT int snd_pcm_hw_params_set_period_time_near(snd_pcm_t *pcm, void *params, unsigned int *val, int *dir)
{
	static HwTimeFn real;
	if (!real) real = (HwTimeFn)next_alsa_rc4("snd_pcm_hw_params_set_period_time_near", "__snd_pcm_hw_params_set_period_time_near");
	if (!real) return -38;
	unsigned int want = val ? *val : 0;
	long ov;
	if (alsa_cfg("period_us", &ov) && ov > 0 && val) *val = (unsigned int)ov;
	int r = real(pcm, params, val, dir);
	L("alsa: period_time_near %u -> %u us (dir %d, r %d)%s", want, val ? *val : 0, dir ? *dir : 0, r,
	  (val && *val != want) ? " [override]" : "");
	return r;
}
EXPORT int snd_pcm_hw_params_set_buffer_time_near(snd_pcm_t *pcm, void *params, unsigned int *val, int *dir)
{
	static HwTimeFn real;
	if (!real) real = (HwTimeFn)next_alsa_rc4("snd_pcm_hw_params_set_buffer_time_near", "__snd_pcm_hw_params_set_buffer_time_near");
	if (!real) return -38;
	unsigned int want = val ? *val : 0;
	long ov;
	if (alsa_cfg("buffer_us", &ov) && ov > 0 && val) *val = (unsigned int)ov;
	int r = real(pcm, params, val, dir);
	L("alsa: buffer_time_near %u -> %u us (dir %d, r %d)%s", want, val ? *val : 0, dir ? *dir : 0, r,
	  (val && *val != want) ? " [override]" : "");
	return r;
}
typedef int (*ResampleFn)(snd_pcm_t *, void *, unsigned int);
EXPORT int snd_pcm_hw_params_set_rate_resample(snd_pcm_t *pcm, void *params, unsigned int val)
{
	static ResampleFn real;
	if (!real) real = (ResampleFn)next("snd_pcm_hw_params_set_rate_resample");
	if (!real) return -38;
	long ov;
	unsigned int want = val;
	if (alsa_cfg("resample", &ov)) val = (unsigned int)ov;
	int r = real(pcm, params, val);
	L("alsa: set_rate_resample %u -> %u (r %d)%s", want, val, r, val != want ? " [override]" : "");
	return r;
}
#endif /* CPAAC_ALSA_WRITE_HOOKS */

/* ---- mute keys ---- */
/* PAUSE and PLAY from iap2bt, when the driver mutes and unmutes the car (ioniqApp#58). iap2bt knows what plays;
 * here is what only the receiver knows. PLAY only takes back a PAUSE of the same session, and not when the car
 * has taken the sound since (its radio would stop) or while the microphone is open (Siri, a call).
 * Returns NULL when the key was sent, otherwise why not. */
static const char *media_key(int play)
{
	static struct { int held; unsigned session, takes; double ms; } paused;	/* only cp_ctrl_thread */
	if (disabled()) return "off";
	const char *aa_why;
	if (aaw_media_key(play, &aa_why)) return aa_why;
	pthread_mutex_lock(&g_sess_mu);
	unsigned no = g_session_no;
	pthread_mutex_unlock(&g_sess_mu);
	unsigned takes = __atomic_load_n(&g_audio_takes, __ATOMIC_ACQUIRE);
	int64_t mic = __atomic_load_n(&g_mic_ms, __ATOMIC_ACQUIRE);
	if (play) {
		int held = paused.held;
		paused.held = 0;
		if (!held || paused.session != no) return "nothing paused in this session";
		if (paused.takes != takes) return "the car has taken the sound since";
	} else if (!__atomic_load_n(&g_hid_has_pause, __ATOMIC_ACQUIRE)) {
		return "the phone has no Pause key from this connection - connect it again";
	}
	if (mic > 0 && mono_ms() - (double)mic < 1500.0) return "the microphone is open";
	int32_t hp = -1, hr = -1;
	int h = send_hid_tap(NULL, play ? 0x01 : 0x20, &hp, &hr);
	L("mute: %s (hid=%d press=%d rel=%d)", play ? "Play" : "Pause", h, (int)hp, (int)hr);
	if (h <= 0) return "no wireless CarPlay session";
	if (hp != 0) return "the key was refused";
	if (!play) {
		/* the same pause pressed once more (iap2bt, after 2 s): what the car took in between still counts */
		if (!paused.held || paused.session != no || mono_ms() - paused.ms > 4000.0) paused.takes = takes;
		paused.held = 1;
		paused.session = no;
		paused.ms = mono_ms();
	}
	return NULL;
}

/* ---- end of mute keys ---- */

/* ---- Vehicle Light/Dark GUI Theme Sync (#27, #166) ---- */
EXPORT int32_t _Z31CarPlayAppFrameworkSetNightModeP26CarPlayAppFrameworkPrivatei(void *priv, int is_night)
{
	typedef int32_t (*SetNightFn)(void *, int);
	static SetNightFn real;
	if (!real) real = (SetNightFn)next("_Z31CarPlayAppFrameworkSetNightModeP26CarPlayAppFrameworkPrivatei");
	if (!real) return -1;
	int raw = is_night ? 1 : 0;
	__atomic_store_n(&g_cp_raw_night, raw, __ATOMIC_RELAXED);
	__atomic_store_n(&g_cp_raw_night_seen, 1, __ATOMIC_RELEASE);
	if (disabled()) return real(priv, is_night);
	int want = cpaac_resolve_night_mode(raw);
	if (want < 0) want = raw;
	int prev = __atomic_exchange_n(&g_cp_applied_night, want, __ATOMIC_ACQ_REL);
	if (want != raw || want != prev) {
		L("theme: SetNightMode sensor=%d -> applied=%d (/tmp/GUI_THEME_%s)",
		  raw, want, access(GUI_THEME_NIGHT_PATH, F_OK) == 0 ? "NIGHT" :
		  (access(GUI_THEME_DAY_PATH, F_OK) == 0 ? "DAY" : "NONE"));
	}
	return real(priv, want);
}

static void poll_vehicle_gui_theme(void)
{
	if (disabled()) return;
	int raw = __atomic_load_n(&g_cp_raw_night_seen, __ATOMIC_ACQUIRE)
		  ? __atomic_load_n(&g_cp_raw_night, __ATOMIC_RELAXED)
		  : -1;
	int want = cpaac_resolve_night_mode(raw);
	int cur = __atomic_load_n(&g_cp_applied_night, __ATOMIC_ACQUIRE);
	if (want < 0 || want == cur) return;
	typedef int32_t (*SessNightFn)(void *session, uint8_t night, void *comp, void *ctx);
	static SessNightFn sess_set_night;
	if (!sess_set_night) sess_set_night = (SessNightFn)dlsym(RTLD_DEFAULT, "AirPlayReceiverSessionSetNightMode");
	if (!sess_set_night) return;
	int sent = 0;
	int32_t st = -1;
	double took = 0;
	pthread_mutex_lock(&g_sess_mu);
	if (g_session != NULL) {
		double t0 = mono_ms();
		st = sess_set_night(g_session, (uint8_t)(want ? 1 : 0), NULL, NULL);
		took = mono_ms() - t0;
		sent = 1;
	}
	pthread_mutex_unlock(&g_sess_mu);
	note_send_time("SetNightMode", took);
	if (sent && st == 0) {
		__atomic_store_n(&g_cp_applied_night, want, __ATOMIC_RELEASE);
		L("theme: live transition -> %s (sensor=%d AirPlayReceiverSessionSetNightMode=0)",
		  want ? "dark" : "light", raw);
	}
}

static void *cp_ctrl_thread(void *arg)
{
	(void)arg;
	unlink(CPAAC_CTRL_SOCK);
	int sfd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
	if (sfd < 0) {
		L("cp_ctrl: socket failed (errno=%d)", errno);
		return NULL;
	}
	struct sockaddr_un sa;
	memset(&sa, 0, sizeof sa);
	sa.sun_family = AF_UNIX;
	snprintf(sa.sun_path, sizeof sa.sun_path, "%s", CPAAC_CTRL_SOCK);
	if (bind(sfd, (struct sockaddr *)&sa, sizeof sa) != 0 || listen(sfd, 4) != 0) {
		L("cp_ctrl: bind/listen %s failed (errno=%d)", CPAAC_CTRL_SOCK, errno);
		close(sfd);
		return NULL;
	}
	(void)chmod(CPAAC_CTRL_SOCK, 0660);
	(void)setxattr(CPAAC_CTRL_SOCK, "security.SMACK64", "*", 1, 0);
	(void)fsetxattr(sfd, "security.SMACK64IPIN", "*", 1, 0);
	(void)fsetxattr(sfd, "security.SMACK64IPOUT", "@", 1, 0);
	L("cp_ctrl: listening on %s", CPAAC_CTRL_SOCK);
	int open_request = 0;
	double slow = 0;
	double want_ms = 0;
	for (;;) {
		struct pollfd lpf = { sfd, POLLIN, 0 };
		/* 100 ms sub-ticks so physical button triggers (/run/iap2bt/cpaac.requi) fire in
		 * <100 ms, while screen-wanted / theme / hot_cfg stay on their existing cadences. */
		int pr = poll(&lpf, 1, 100);
		double now = mono_ms();
		if (now - slow >= 900.0) {	/* these need no more than once a second */
			slow = now;
			hot_cfg_refresh();
			poll_vehicle_gui_theme();
			aaw_poll_vehicle_gui_theme();
		}
		if (now - want_ms >= (open_request ? 250.0 : 500.0)) {
			want_ms = now;
			poll_screen_owner();
			open_request = poll_screen_wanted();
		} else {
			if (poll_requi(now))
				open_request = 1;
		}
		if (pr <= 0 || !(lpf.revents & POLLIN)) continue;
		int cfd = accept4(sfd, NULL, NULL, SOCK_CLOEXEC);
		if (cfd < 0) {
			if (errno == EINTR) continue;
			usleep(50000);
			continue;
		}
		char cmd[64] = "";
		struct pollfd pf = { cfd, POLLIN, 0 };
		if (poll(&pf, 1, 200) > 0) {
			ssize_t r = read(cfd, cmd, sizeof cmd - 1);
			if (r > 0) cmd[r] = '\0';
		}
		if (strncmp(cmd, "DISCONNECT", 10) == 0 &&
		    (cmd[10] == '\0' || cmd[10] == '\n' || cmd[10] == '\r')) {
			(void)cpaac_teardown_wireless_session();
			(void)send(cfd, "OK\n", 3, MSG_NOSIGNAL);
		} else if (strcmp(cmd, "PAUSE\n") == 0 || strcmp(cmd, "PLAY\n") == 0) {
			const char *why = media_key(cmd[1] == 'L');
			char ans[96];
			int n = snprintf(ans, sizeof ans, "%s%s\n", why ? "NO " : "OK", why ? why : "");
			(void)send(cfd, ans, (size_t)n, MSG_NOSIGNAL);
		} else {
			(void)send(cfd, "ERR\n", 4, MSG_NOSIGNAL);
		}
		close(cfd);
	}
	return NULL;
}

static void snapshot_prev_log_on_restart(void)
{
	/* Never call fstat() on Gen5W_L glibc 2.25; use lseek(fd, 0, SEEK_END). */
	int sfd = open(LOG_FILE, O_RDONLY | O_CLOEXEC | O_NOFOLLOW);
	if (sfd < 0) return;
	off_t sz = lseek(sfd, 0, SEEK_END);
	if (sz <= 0) {
		close(sfd);
		return;
	}
	const off_t keep = 262144;
	off_t start = sz > keep ? (sz - keep) : 0;
	if (lseek(sfd, start, SEEK_SET) < 0) {
		close(sfd);
		return;
	}
	int dfd = open(PREV_LOG_FILE, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC | O_NOFOLLOW, 0644);
	if (dfd >= 0) {
		char buf[4096];
		for (;;) {
			ssize_t r = read(sfd, buf, sizeof buf);
			if (r > 0) {
				(void)!write(dfd, buf, (size_t)r);
				continue;
			}
			if (r < 0 && errno == EINTR) continue;
			break;
		}
		close(dfd);
	}
	close(sfd);
}

__attribute__((constructor)) static void hello(void)
{
	char exe[256] = "";
	ssize_t n = readlink("/proc/self/exe", exe, sizeof exe - 1);
	if (n > 0) exe[n] = 0;
	static const char app_suffix[] = "/AppProjection";
	size_t elen = strlen(exe), slen = sizeof app_suffix - 1;
	int is_app_proj = (elen >= slen && strcmp(exe + elen - slen, app_suffix) == 0);
	if (is_app_proj) {
		g_rhd_proc_start_ms = mono_ms();
		snapshot_prev_log_on_restart();
		(void)unlink(WIRED_ACTIVE_FLAG);
	}
	L("cpaac loaded into pid %d (%s)%s", (int)getpid(), exe,
	  access(OFF_FLAG, F_OK) == 0 ? " - DISABLED by " OFF_FLAG
	                              : (is_aa_only_mode() ? " - CarPlay hooks off (mode=aa)" : ""));
	int off = access(OFF_FLAG, F_OK) == 0;
	if (!off && !is_aa_only_mode()) {
		if (diag_enabled()) verbose_airplay_logs();
		/* If AppProjection crashed and was relaunched mid-session while iap2bt is still running,
		 * notify the bridge non-blockingly so it clears any zombie tunnel state and reconnects.
		 * At cold boot (no reader on TUN_UP yet) O_WRONLY|O_NONBLOCK returns ENXIO immediately. */
		int fd = open(TUN_UP, O_WRONLY | O_NONBLOCK | O_CLOEXEC);
		if (fd >= 0) {
			static const unsigned char end_rec[5] = {3, 0, 0, 0, 0};
			if (write(fd, end_rec, sizeof end_rec) == (ssize_t)sizeof end_rec)
				L("tunnel: notified bridge of fresh AppProjection start (pid %d)", (int)getpid());
			close(fd);
		}
	}
	/* also in mode=aa: IONIQ Tools can switch to CarPlay later without a new AppProjection */
	if (!off && is_app_proj) {
		int init_rhd = resolve_effective_rhd(-1);
		if (init_rhd >= 0) sync_rhd_flag(init_rhd);
		pthread_t tid;
		pthread_attr_t attr;
		pthread_attr_init(&attr);
		pthread_attr_setdetachstate(&attr, PTHREAD_CREATE_DETACHED);
		if (pthread_create(&tid, &attr, cp_ctrl_thread, NULL) != 0)
			L("cp_ctrl: pthread_create failed (errno=%d)", errno);
		pthread_attr_destroy(&attr);
	}
	resolve_addf_real();
	load_srcvers();
	if (g_srcvers[0]) L("receiver version for the phone: %s (/info, RTSP Server header)", g_srcvers);
	aaw_init(exe);
}

/* ---- Issue #146: Dual Navigation (Onboard AppNavi + CarPlay / Android Auto concurrently) ----
 * Stock Gen5W_L AppProjection arbitrates navigation exclusively through ApplicationManager D-Bus
 * (`com.lge.hyundai.avn.appmanager` `/Information` `com.lge.avn.appmanager.info`):
 *   - Phone -> Onboard cancel: both `CCarPlayCtrl::onCarplaySendNaviStatus` (0xaba20, appId=0x6e)
 *     and `CAAPCtrlBase::onCBNaviFocusChange` (0x7ca43, appId=0x6f) call
 *     `QDBusConnection::call(sessionBus, set_navi_route_guide_application(appId, status), Block)`
 *     and immediately destroy the returned `QDBusMessage` without inspecting it.
 *   - Onboard -> Phone cancel:
 *     - CarPlay: `CCarPlayCtrl::onNaviRouteGuideApplication(0x1e)` -> `ChangeModes(turn_by_turn=1)`
 *       (cleared above in `_Z30CarPlayAppFrameworkChangeModes...`).
 *     - Android Auto: `CAAPCtrlBase::onNaviRouteGuideApplication(0x1e)` ->
 *       `CAndroidAutoInterface::sendNaviFocusChange(1=NATIVE)` (intercepted via GOT hook in
 *       `vendor/aawireless.c` because `liblinux-head-unit.so` precedes `libCarPlayAppFramework.so`
 *       in `AppProjection`'s DT_NEEDED list).
 *   - Important AA focus grant detail: when `CAAPCtrlBase::onCBNaviFocusChange(true)` is suppressed
 *     here, ApplicationManager never echoes `navi_route_guide_application(0x6f)` back into
 *     `CAAPCtrlBase::onNaviRouteGuideApplication`, so we invoke `aaw_dual_nav_grant_aa_focus()`
 *     (`CAndroidAutoInterface::sendNaviFocusChange(2=PROJECTED)`) directly so AA never stalls.
 * Active whenever any of the 3 contract flags exists (cached 1 s, disabled only by cpaac.off, NOT
 * by mode=aa so Dual Navigation works identically in CarPlay, AA, and both modes). */
#ifndef CPAAC_DUAL_NAV_FLAG
#define CPAAC_DUAL_NAV_FLAG CPAAC_RUNDIR "/cpaac.dual_nav"
#endif
#ifndef CPAAC_DUAL_NAV_PERSIST_1
#define CPAAC_DUAL_NAV_PERSIST_1 "/rw_data/ioniqapp/dual_nav"
#endif
#ifndef CPAAC_DUAL_NAV_PERSIST_2
#define CPAAC_DUAL_NAV_PERSIST_2 "/rw_data/om/iap2/dual_nav"
#endif

static pthread_mutex_t g_dual_nav_mu = PTHREAD_MUTEX_INITIALIZER;
static double g_dual_nav_ms;
static int g_dual_nav_cached = -1;

int cpaac_dual_nav_enabled(void)
{
	double now = mono_ms();
	pthread_mutex_lock(&g_dual_nav_mu);
	if (g_dual_nav_cached >= 0 && (now - g_dual_nav_ms) < 1000.0) {
		int v = g_dual_nav_cached;
		pthread_mutex_unlock(&g_dual_nav_mu);
		return v;
	}
	pthread_mutex_unlock(&g_dual_nav_mu);

	int on = 0;
	if (access(OFF_FLAG, F_OK) != 0) {
		on = (access(CPAAC_DUAL_NAV_FLAG, F_OK) == 0 ||
		      access(CPAAC_DUAL_NAV_PERSIST_1, F_OK) == 0 ||
		      access(CPAAC_DUAL_NAV_PERSIST_2, F_OK) == 0);
	}
	pthread_mutex_lock(&g_dual_nav_mu);
	int prev = g_dual_nav_cached;
	g_dual_nav_cached = on;
	g_dual_nav_ms = now;
	pthread_mutex_unlock(&g_dual_nav_mu);
	if (prev >= 0 && prev != on)
		L("dual_nav: %s (live)", on ? "ON" : "OFF");
	return on;
}

/* Read-only Qt 5.4 ABI structs (verified directly in Gen5W_L libQt5Core.so.5 & libQt5DBus.so.5):
 *   - QArrayData: size at +0x04, ptrdiff_t offset at +0x10 (QString::toLatin1_helper 0x141134)
 *   - QListData::Data: alloc +0x04, begin +0x08, end +0x0c, void *array[] +0x10 (0x10f712, 0x307aa)
 *   - QVariant: union data +0x00, uint32_t type:30 at +0x08 (1=Bool, 2=Int; 0x2eb480, 0x2eb5c0)
 *   - QDBusMessage: { QDBusMessagePrivate *d_ptr; }
 *   - QDBusMessagePrivate: arguments +0x00, interface +0x18, name +0x20, int32_t type +0x48 (1=MethodCall) */
typedef struct {
	int32_t   ref;
	int32_t   size;
	uint32_t  alloc_flags;
	int32_t   _pad;
	ptrdiff_t offset;
} Qt5ArrayData;

typedef struct {
	int32_t ref;
	int32_t alloc;
	int32_t begin;
	int32_t end;
	void   *array[1];
} Qt5ListData;

typedef struct {
	union {
		int32_t i;
		uint16_t us;
		uint8_t b;
		uint64_t raw;
	} u;
	uint32_t type_flags;
	uint32_t _pad;
} Qt5Variant;

static int qt5_qstr_eq_ascii(const void *qarr_ptr, const char *ascii)
{
	if (!qarr_ptr || !ascii) return 0;
	const Qt5ArrayData *ad = (const Qt5ArrayData *)qarr_ptr;
	size_t n = strlen(ascii);
	if (ad->size != (int32_t)n) return 0;
	if (ad->offset < (ptrdiff_t)sizeof(Qt5ArrayData) || ad->offset > 4096) return 0;
	const uint16_t *u16 = (const uint16_t *)((const unsigned char *)ad + ad->offset);
	for (size_t i = 0; i < n; i++) {
		if (u16[i] != (uint16_t)(unsigned char)ascii[i]) return 0;
	}
	return 1;
}

static int qt5_dbus_parse_navi_route_guide(const void *msg, int *app_id_out, int *status_out)
{
	if (!msg) return 0;
	const unsigned char *d = *(const unsigned char *const *)msg;
	if (!d) return 0;
	int32_t msg_type = *(const int32_t *)(d + 0x48);
	if (msg_type != 1) return 0; /* QDBusMessage::MethodCallMessage */
	const void *iface_d = *(const void *const *)(d + 0x18);
	const void *name_d  = *(const void *const *)(d + 0x20);
	if (!qt5_qstr_eq_ascii(name_d, "set_navi_route_guide_application")) return 0;
	if (!qt5_qstr_eq_ascii(iface_d, "com.lge.avn.appmanager.info")) return 0;
	const Qt5ListData *args = *(const Qt5ListData *const *)(d + 0x00);
	if (!args || args->begin < 0 || args->end < args->begin + 2) return 0;
	const Qt5Variant *v0 = (const Qt5Variant *)args->array[args->begin + 0];
	const Qt5Variant *v1 = (const Qt5Variant *)args->array[args->begin + 1];
	if (!v0 || !v1) return 0;
	if ((v0->type_flags & 0x3fffffffU) != 2U) return 0; /* QMetaType::Int */
	if ((v1->type_flags & 0x3fffffffU) != 1U) return 0; /* QMetaType::Bool */
	int app_id = (int)v0->u.i;
	if (app_id != 0x6e && app_id != 0x6f) return 0; /* 110=CarPlay, 111=Android Auto */
	if (app_id_out) *app_id_out = app_id;
	if (status_out) *status_out = (v1->u.b != 0) ? 1 : 0;
	return 1;
}

/* SysV x86_64 Itanium C++ ABI (verified in AppProjection 0x7cb7c..0x7cb90, 0xabb61..0xabb75,
 * and libQt5DBus.so.5 0x13550):
 *   %rdi = hidden sret QDBusMessage* slot (returned in %rax)
 *   %rsi = const QDBusConnection *this
 *   %rdx = const QDBusMessage &message
 *   %ecx = QDBus::CallMode mode
 *   %r8d = int timeout */
typedef void *(*QDBusConnCallFn)(void *sret, const void *conn_this, const void *msg, int mode, int timeout);
typedef void (*QDBusMsgCtorFn)(void *msg_out);

EXPORT void *_ZNK15QDBusConnection4callERK12QDBusMessageN5QDBus8CallModeEi(
	void *sret, const void *conn_this, const void *msg, int mode, int timeout)
{
	static QDBusConnCallFn real;
	QDBusConnCallFn fn = __atomic_load_n(&real, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (QDBusConnCallFn)next("_ZNK15QDBusConnection4callERK12QDBusMessageN5QDBus8CallModeEi");
		if (fn) __atomic_store_n(&real, fn, __ATOMIC_RELEASE);
	}
	if (sret && msg && cpaac_dual_nav_enabled()) {
		int app_id = 0, status = 0;
		if (qt5_dbus_parse_navi_route_guide(msg, &app_id, &status)) {
			static QDBusMsgCtorFn msg_ctor;
			QDBusMsgCtorFn ctor = __atomic_load_n(&msg_ctor, __ATOMIC_ACQUIRE);
			if (!ctor) {
				ctor = (QDBusMsgCtorFn)next("_ZN12QDBusMessageC1Ev");
				if (!ctor) ctor = (QDBusMsgCtorFn)dlsym(RTLD_DEFAULT, "_ZN12QDBusMessageC1Ev");
				if (ctor) __atomic_store_n(&msg_ctor, ctor, __ATOMIC_RELEASE);
			}
			if (ctor) {
				ctor(sret);
				L("dual_nav: suppressed set_navi_route_guide_application(appId=%d [%s], status=%d) so onboard nav stays active",
				  app_id, app_id == 0x6e ? "CarPlay" : "AA", status);
				if (app_id == 0x6f && status != 0)
					aaw_dual_nav_grant_aa_focus();
				return sret;
			}
		}
	}
	return fn ? fn(sret, conn_this, msg, mode, timeout) : sret;
}

/* Called from snd_pcm_delay on the audio thread, so without g_sess_mu: tun_down_thread and
 * poll_vehicle_gui_theme hold that lock while libAirPlay sends to the phone. */
int cpaac_carplay_session_active(void)
{
	return __atomic_load_n(&g_session_wireless, __ATOMIC_ACQUIRE);
}

/* GENIVI AudioManager CommandInterface Siri source remap (opt-in siri_tel, ioniqApp#215):
 * Verified directly in 260820 AppProjection (0x5a640, 0x5b630, 0x57ce0) & libQt5DBus.so.5.4.1
 * (0x333c0..0x336e1) + /usr/share/audiomanager/CommandInterface.xml:
 *   - QDBusAbstractInterface::d_ptr at +0x08; path QString* at d+0x88, interface QString* at d+0x90,
 *     isValid byte at d+0xbc.
 *   - Connect(ushort sourceID, ushort sinkID) and ManualConnect(ushort sourceID, ushort sinkID, short modeID)
 *     pass QMetaType::UShort (0x24 = 36) values in QList<QVariant> to asyncCallWithArgumentList.
 *   - AppProjection stores the returned mainConnectionID under its own sourceID map key (0x0134) and
 *     later calls Disconnect(ushort mainConnectionID), so remapping Connect/ManualConnect 0x0134 -> 0x0132
 *     (CarPlay Siri -> CarPlay Telephony) cleanly disconnects the remapped connection on teardown.
 *   - Because asyncCallWithArgumentList copies args into QDBusMessage synchronously before returning,
 *     restoring v0->u.us to 0x0134 right after calling real() leaves caller state untouched. */
static int qt5_am_try_remap_siri_source(const void *iface, const void *method, const void *args,
					Qt5Variant **v0_out, uint16_t *sink_out, int *is_manual_out)
{
	if (!iface || !method || !args) return 0;
	const unsigned char *d = *(const unsigned char *const *)((const unsigned char *)iface + 0x08);
	if (!d || *(const uint8_t *)(d + 0xbc) == 0) return 0;
	const void *path_d  = *(const void *const *)(d + 0x88);
	const void *iface_d = *(const void *const *)(d + 0x90);
	if (!qt5_qstr_eq_ascii(path_d, "/org/genivi/audiomanager/commandinterface") &&
	    !qt5_qstr_eq_ascii(iface_d, "org.genivi.audiomanager.commandinterface"))
		return 0;
	const void *meth_d = *(const void *const *)method;
	int is_manual = 0;
	if (qt5_qstr_eq_ascii(meth_d, "ManualConnect")) is_manual = 1;
	else if (!qt5_qstr_eq_ascii(meth_d, "Connect")) return 0;
	const Qt5ListData *list = *(const Qt5ListData *const *)args;
	if (!list || list->begin < 0 || list->end < list->begin + 2) return 0;
	Qt5Variant *v0 = (Qt5Variant *)list->array[list->begin + 0];
	const Qt5Variant *v1 = (const Qt5Variant *)list->array[list->begin + 1];
	if (!v0 || !v1) return 0;
	if ((v0->type_flags & 0x3fffffffU) != 0x24U) return 0; /* QMetaType::UShort */
	if ((v1->type_flags & 0x3fffffffU) != 0x24U) return 0; /* QMetaType::UShort */
	if (v0->u.us != 0x0134U) return 0; /* 308 = CarPlay Siri / SpeechRecognition */
	if (v0_out) *v0_out = v0;
	if (sink_out) *sink_out = v1->u.us;
	if (is_manual_out) *is_manual_out = is_manual;
	return 1;
}

typedef void *(*QDBusAsyncCallListFn)(void *sret, void *iface, const void *method, const void *args);
EXPORT void *_ZN22QDBusAbstractInterface25asyncCallWithArgumentListERK7QStringRK5QListI8QVariantE(
	void *sret, void *iface, const void *method, const void *args)
{
	static QDBusAsyncCallListFn real;
	QDBusAsyncCallListFn fn = __atomic_load_n(&real, __ATOMIC_ACQUIRE);
	if (!fn) {
		fn = (QDBusAsyncCallListFn)next("_ZN22QDBusAbstractInterface25asyncCallWithArgumentListERK7QStringRK5QListI8QVariantE");
		if (fn) __atomic_store_n(&real, fn, __ATOMIC_RELEASE);
	}
	if (!fn) return sret;
	Qt5Variant *v0 = NULL;
	uint16_t sink_id = 0;
	int is_manual = 0;
	if (siri_tel_enabled() && qt5_am_try_remap_siri_source(iface, method, args, &v0, &sink_id, &is_manual)) {
		if (tel_stream_any()) {
			L("siri_tel: keeping AudioManager %s sourceID 0x0134 (real telephony call active)",
			  is_manual ? "ManualConnect" : "Connect");
		} else {
			v0->u.us = 0x0132U; /* 306 = CarPlay Telephony */
			void *ret = fn(sret, iface, method, args);
			v0->u.us = 0x0134U;
			L("siri_tel: AudioManager %s sourceID 0x0134 -> 0x0132 (sink=%u)",
			  is_manual ? "ManualConnect" : "Connect", (unsigned)sink_id);
			return ret;
		}
	}
	return fn(sret, iface, method, args);
}

static int is_wireless_rtsp_peer(const struct sockaddr_storage *local,
				 const struct sockaddr_storage *peer,
				 unsigned int wlan0_idx, unsigned int ncm0_idx,
				 int sess_is_wl)
{
	if (!local || !peer) return 0;
	if (peer->ss_family == AF_INET) {
		uint32_t ip = ntohl(((const struct sockaddr_in *)peer)->sin_addr.s_addr);
		if ((ip >> 24) == 127 || (ip & 0xFFFF0000u) == 0xA9FE0000u) return 0;
		return (ip & 0xFFFFFF00u) == 0x0A2A0000u;
	}
	if (peer->ss_family == AF_INET6) {
		const struct sockaddr_in6 *s6 = (const struct sockaddr_in6 *)peer;
		const uint8_t *b = s6->sin6_addr.s6_addr;
		if (IN6_IS_ADDR_LOOPBACK(&s6->sin6_addr)) return 0;
		if (IN6_IS_ADDR_V4MAPPED(&s6->sin6_addr)) {
			if (b[12] == 127 || (b[12] == 169 && b[13] == 254)) return 0;
			return (b[12] == 10 && b[13] == 42 && b[14] == 0);
		}
		uint32_t lscope = (local->ss_family == AF_INET6)
			? ((const struct sockaddr_in6 *)local)->sin6_scope_id : 0;
		if (ncm0_idx != 0 && (s6->sin6_scope_id == ncm0_idx || lscope == ncm0_idx))
			return 0;
		if (IN6_IS_ADDR_LINKLOCAL(&s6->sin6_addr)) {
			return wlan0_idx != 0
				? (s6->sin6_scope_id == wlan0_idx || lscope == wlan0_idx)
				: (sess_is_wl && s6->sin6_scope_id == 0);
		}
	}
	return 0;
}

int cpaac_teardown_wireless_session(void)
{
	int cleared_wl = 0;
	pthread_mutex_lock(&g_sess_mu);
	void *sess = g_session;
	int sess_is_wl = (sess != NULL) ? g_session_wireless : 0;
	if (sess != NULL && sess_is_wl) {
		g_torn_session = sess;
		g_session = NULL;
		forget_setup(sess);
		g_front.meant = 1;
		__atomic_store_n(&g_session_wireless, 0, __ATOMIC_RELEASE);
		cleared_wl = 1;
	}
	pthread_mutex_unlock(&g_sess_mu);

	if (sess != NULL && !sess_is_wl) {
		L("teardown: wired CarPlay session %p active - leaving untouched", sess);
		return 0;
	}

	int ds_cfd = ds_shutdown_session(NULL);

	unsigned int wlan0_idx = if_nametoindex("wlan0");
	unsigned int ncm0_idx = if_nametoindex("ncm0");
	int shut_count = 0;
	DIR *dir = opendir("/proc/self/fd");
	if (dir) {
		int dir_fd = dirfd(dir);
		struct dirent *ent;
		while ((ent = readdir(dir)) != NULL) {
			if (ent->d_name[0] < '0' || ent->d_name[0] > '9') continue;
			char *end = NULL;
			long v = strtol(ent->d_name, &end, 10);
			if (!end || *end != '\0' || v < 3 || v == dir_fd) continue;
			int fd = (int)v;

			struct sockaddr_storage local, peer;
			socklen_t llen = sizeof local, plen = sizeof peer;
			if (getsockname(fd, (struct sockaddr *)&local, &llen) != 0) continue;
			if (local.ss_family != AF_INET && local.ss_family != AF_INET6) continue;
			int stype = 0;
			socklen_t slen = sizeof stype;
			if (getsockopt(fd, SOL_SOCKET, SO_TYPE, &stype, &slen) != 0 || stype != SOCK_STREAM) continue;

			uint16_t lport = 0;
			if (local.ss_family == AF_INET)
				lport = ntohs(((struct sockaddr_in *)&local)->sin_port);
			else
				lport = ntohs(((struct sockaddr_in6 *)&local)->sin6_port);
			if (lport != 7000) continue;

			if (getpeername(fd, (struct sockaddr *)&peer, &plen) != 0) continue;

			if (is_wireless_rtsp_peer(&local, &peer, wlan0_idx, ncm0_idx, sess_is_wl)) {
				if (shutdown(fd, SHUT_RDWR) == 0) shut_count++;
			}
		}
		closedir(dir);
	}

	if (sess == NULL && ds_cfd < 0 && shut_count == 0) {
		return 0;
	}

	for (int w = 0; w < 25 && cpaac_carplay_session_active(); w++) {
		usleep(20000);
	}

	int forced_clear = 0;
	pthread_mutex_lock(&g_sess_mu);
	if (g_session != NULL && g_session_wireless) {
		g_torn_session = g_session;
		g_session = NULL;
		forget_setup(g_torn_session);
		g_front.meant = 1;
		__atomic_store_n(&g_session_wireless, 0, __ATOMIC_RELEASE);
		forced_clear = 1;
	}
	pthread_mutex_unlock(&g_sess_mu);
	if (cleared_wl || forced_clear) {
		cpaac_reset_screen_take_state();
		__atomic_store_n(&g_playout_reset, 1, __ATOMIC_RELEASE);
		release_pairing_session();
		tun_send(3, NULL, 0);
	}

	L("teardown: shut down %d :7000 socket(s) (ds_cfd=%d), session %s",
	  shut_count, ds_cfd, (cleared_wl || forced_clear) ? "cleared" : "inactive");
	return 1;
}
