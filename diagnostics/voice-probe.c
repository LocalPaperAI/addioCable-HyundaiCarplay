/* Standalone bench probe for #256. Never deployed or run by the bridge.
 * See docs/VOICE-TRIGGER.md. No network or raw audio output. */
#define _POSIX_C_SOURCE 200809L
#include <dlfcn.h>
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <sys/resource.h>
#include <time.h>
#include "../vendor/voice_history.h"

/* Load the unit's libasound at runtime so the host build needs no unit files. */
typedef struct _snd_pcm pcm_t;
struct alsa {
	int (*open)(pcm_t **, const char *, int, int);
	int (*set_params)(pcm_t *, int, int, unsigned, unsigned, int, unsigned);
	long (*readi)(pcm_t *, void *, unsigned long);
	int (*wait)(pcm_t *, int);
	int (*close)(pcm_t *);
};

static volatile sig_atomic_t stopped;
static void stop(int sig) { (void)sig; stopped = 1; }

static double ms(clockid_t clock)
{
	struct timespec t;
	if (clock_gettime(clock, &t)) return -1;
	return t.tv_sec * 1000.0 + t.tv_nsec / 1e6;
}

static int probe(const struct alsa *a, unsigned rate)
{
	struct voice_history history;
	int16_t block[240]; /* up to 10 ms */
	pcm_t *pcm = NULL;
	if (!voice_arm(&history, rate)) return -EINVAL;
	if (stopped) return -EINTR;
	enum { CAPTURE = 1, NONBLOCK = 1, S16_LE = 2, RW_INTERLEAVED = 3 };
	int err = a->open(&pcm, "plug:vr_in", CAPTURE, NONBLOCK);
	if (err) return err;
	err = a->set_params(pcm, S16_LE, RW_INTERLEAVED, 1, rate, 1, 40000);
	double start = ms(CLOCK_MONOTONIC), cpu = ms(CLOCK_PROCESS_CPUTIME_ID);
	if (start < 0 || cpu < 0) err = -EIO;
	/* Three seconds exercise rollover. Stop on the first xrun or ownership
	 * error. A stalled input also has a wall-clock deadline. */
	while (!err && !stopped && history.end < 3 * rate) {
		double now = ms(CLOCK_MONOTONIC);
		if (now < start || now - start >= 4000) { err = -ETIMEDOUT; break; }
		unsigned remaining = 3 * rate - (unsigned)history.end;
		unsigned want = remaining < rate / 100 ? remaining : rate / 100;
		long n = a->readi(pcm, block, want);
		if (n == -EAGAIN || n == 0) {
			int ready = a->wait(pcm, 20);
			if (ready < 0) err = ready;
		} else if (n < 0) {
			err = (int)n;
		} else if (n > want || !voice_push(&history, block, (size_t)n)) {
			err = -EIO;
		}
	}
	double done = ms(CLOCK_MONOTONIC);
	cpu = ms(CLOCK_PROCESS_CPUTIME_ID) - cpu;
	int status = a->close(pcm);
	double close_ms = ms(CLOCK_MONOTONIC) - done;
	if (stopped) err = -EINTR;
	if (!err && status) err = status;
	/* Simulate a delayed request for a block crossing the wrap point. */
	if (!err && !voice_read(&history, 2 * rate - rate / 200, block, rate / 100)) err = -EIO;
	uint64_t frames = history.end;
	voice_clear(block, sizeof block);
	voice_arm(&history, 0);
	printf("rate=%u frames=%llu elapsed_ms=%.1f cpu_ms=%.2f close_ms=%.2f close_status=%d\n",
	       rate, (unsigned long long)frames, done - start, cpu, close_ms, status);
	return err;
}

int main(int argc, char **argv)
{
	if (argc != 3 || strcmp(argv[1], "--bench-capture") ||
	    (strcmp(argv[2], "16000") && strcmp(argv[2], "24000"))) {
		fprintf(stderr, "Usage: voice-probe --bench-capture 16000|24000\n");
		return 2;
	}
	struct rlimit no_core = {0, 0};
	if (setrlimit(RLIMIT_CORE, &no_core)) { perror("setrlimit"); return 1; }
	void *lib = dlopen("libasound.so.2", RTLD_NOW | RTLD_LOCAL);
	if (!lib) { fprintf(stderr, "%s\n", dlerror()); return 1; }
	struct alsa a;
#define LOAD(f) do { *(void **)(&a.f) = dlsym(lib, "snd_pcm_" #f); \
	if (!a.f) { fprintf(stderr, "missing snd_pcm_" #f "\n"); dlclose(lib); return 1; } } while (0)
	LOAD(open);
	LOAD(set_params);
	LOAD(readi);
	LOAD(wait);
	LOAD(close);
#undef LOAD
	signal(SIGINT, stop);
	signal(SIGTERM, stop);
	int err = probe(&a, !strcmp(argv[2], "16000") ? 16000 : 24000);
	dlclose(lib);
	if (err) fprintf(stderr, "capture failed (%d)\n", err);
	return err != 0;
}
