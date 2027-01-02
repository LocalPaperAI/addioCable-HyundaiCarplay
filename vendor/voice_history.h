/* Two seconds of mono S16 microphone history, owned by one capture thread.
 * Frame numbers start at zero on each arm. Discard history on discontinuity,
 * loss of microphone ownership, session change or disarm. */
#ifndef CPAAC_VOICE_HISTORY_H
#define CPAAC_VOICE_HISTORY_H

#include <stdint.h>
#include <string.h>

struct voice_history {
	uint64_t end;
	size_t capacity;
	int16_t pcm[2 * 24000];
};

static void voice_clear(void *p, size_t bytes)
{
	volatile unsigned char *b = p;
	while (bytes--) *b++ = 0;
}

/* A rate of zero disarms. An unsupported rate must also discard old audio. */
static int voice_arm(struct voice_history *h, unsigned rate)
{
	voice_clear(h, sizeof *h);
	if (rate != 16000 && rate != 24000) return 0;
	h->capacity = 2 * rate;
	return 1;
}

static int voice_push(struct voice_history *h, const int16_t *src, size_t n)
{
	if (!h->capacity || !src || !n || n > h->capacity || n > UINT64_MAX - h->end)
		return voice_arm(h, 0);
	size_t at = h->end % h->capacity;
	size_t first = h->capacity - at;
	if (first > n) first = n;
	memcpy(h->pcm + at, src, first * sizeof *src);
	memcpy(h->pcm, src + first, (n - first) * sizeof *src);
	h->end += n;
	return 1;
}

/* Reject the entire request if the phone asks for a future or expired frame.
 * The caller supplies space for n frames and consumes output only on success. */
static int voice_read(const struct voice_history *h, uint64_t start, int16_t *dst, size_t n)
{
	if (!dst || !n || start > h->end || h->end - start > h->capacity || n > h->end - start)
		return 0;
	size_t at = start % h->capacity;
	size_t first = h->capacity - at;
	if (first > n) first = n;
	memcpy(dst, h->pcm + at, first * sizeof *dst);
	memcpy(dst + first, h->pcm, (n - first) * sizeof *dst);
	return 1;
}

#endif
