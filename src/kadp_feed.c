/* PlxNative — an unofficial native Plex client for LG webOS.
 * Copyright © 2026 Gleb Linnik. Licensed under GPL-3.0-or-later; see LICENSE at the repository
 * root, and THIRD-PARTY-NOTICES.md for the components this links or redistributes.
 * Not affiliated with, endorsed by, or sponsored by Plex GmbH or LG Electronics.
 *
 * kadp_feed.c — Feed-only interposer for LG's `KADP_AUDIO_FeedRenderer` (`libkadaptor.so.2.0.1`).
 *
 * # Purpose
 *
 * High-bitrate eARC passthrough (DTS-HD MA / DTS:X, TrueHD / Atmos) feeds a silent E-AC-3 carrier
 * through Starfish's ES pipeline and substitutes the HBR IEC 61937 burst right at the renderer
 * handoff (`KADP_AUDIO_FeedRenderer`) instead of exporting a process-wide libc `ioctl` interposer.
 *
 * # Firmware ABI evidence (disassembled with `objdump -d --triple=thumbv7-linux-gnueabi`)
 *
 * - `KADP_AUDIO_FeedRenderer` (`libkadaptor.so.2.0.1`):
 *     W21O `0xa37d8`, W20O `0x9fe60`, W19H `0x9d398`, W18O `0x938f0`.
 *     Exported across 2016-2024 webOS images (W16M..W24G; absent on W22O/W23O/W25G bsppart).
 *     Issues `ioctl(fd, 0x40285207, param)` where `0x40285207 = _IOW('R', 7, 0x28)` (40 bytes),
 *     `fd = *(int *)(handle + 0x04)`. Returns `-5` when `handle == NULL` or `param == NULL`
 *     (W21O `0xa39c4`, `0xa39ea`). Handles `param+0x0c == 1` (first) and `3` (last) via
 *     `KADP_AUDIO_FeedRendererBypass`, still passing `param` intact to the ioctl when
 *     `param+0x08 != 0`.
 * - Caller (`liblxa.so.2.0.0`):
 *     Imports `KADP_AUDIO_FeedRenderer` through `R_ARM_JUMP_SLOT` (W21O `0x2fe60`, W20O `0x2ee60`,
 *     W19H `0x2bc7c`). `lxao_feed` (`0x16dd4`) zero-fills a 40-byte stack struct (`sp+0x80`,
 *     `0x16e14-0x16e1e`) with `p_buffer` (`0x00`), `buffer_size` (`0x08`), `buffer_status` (`0x0c`),
 *     nanosecond `timestamp` (`0x10`, `GstClockTime` from `libgstlxaudiosink.so` `0x8b7e`,
 *     `UINT64_MAX` = none), and `data_type` (`0x20`). On `data_type == 1` (ES/bitstream renderer,
 *     opened via `KADP_AUDIO_OpenRenderer(idx + 10)` at `lxao_open_renderer` `0x16578`) the whole
 *     24576-byte E-AC-3 carrier burst is fed in one call (`0x16e5a`), and the feed helper (`0x1095c`)
 *     returns `param+0x08` (`0x109c6 ldr r5, [r6, #0x8]`).
 *
 * - Live capture verification (W19H webOS 4.10.2, >3885 calls, E-AC-3 + AAC direct play):
 *     `RTLD_NEXT` resolves `/usr/lib/libkadaptor.so.2` (`0xf3f92399`, Thumb `0x9d398`); every call
 *     showed `r04=0`, `r18_lo=0`, `r18_hi=0`, `r24=0`, `depth=1` (no re-entry), `ret=0`,
 *     distinct `type=0` (PCM) and `type=1` (ES) renderer handles, and exact nanosecond `timestamp`
 *     with 0 ns shift relative to fed `sink_pts`.
 *
 * # Forwarding contract
 *
 * Because this export preempts `KADP_AUDIO_FeedRenderer` on every 2016-2024 firmware where
 * `libkadaptor.so.2` exports it, the interposer forwards four register-sized arguments (`a0..a3`)
 * intact (no variadic ABI, no inline asm) so any firmware variant taking more than two arguments
 * stays untouched, and disarmed calls reduce to a single relaxed atomic load plus tail-forward.
 */

#include <dlfcn.h>
#include <pthread.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#ifdef PLX_DEVTRIGGERS
#include <inttypes.h>
#include <sys/stat.h>
#include <unistd.h>
#endif

extern FILE *elogf;

#define KADP_FEED_RENDERER_SYMBOL "KADP_AUDIO_FeedRenderer"

#define KADP_FLAG_ARMED   1u
#ifdef PLX_DEVTRIGGERS
#define KADP_FLAG_CAPTURE 2u
#endif

/* Verified 40-byte ARM32 layout of `LX_AUD_RENDER_FEED_T` (ioctl `0x40285207`). */
struct plx_lx_aud_render_feed {
    uint32_t p_buffer;       /* 0x00: ARM32 buffer pointer */
    uint32_t reserved_04;    /* 0x04: 0 */
    uint32_t buffer_size;    /* 0x08: chunk length in bytes (24576 for ES carrier) */
    uint32_t buffer_status;  /* 0x0c: 1 = first, 2 = normal, 3 = last */
    uint64_t timestamp;      /* 0x10: nanoseconds (UINT64_MAX = GST_CLOCK_TIME_NONE) */
    uint32_t reserved_18[2]; /* 0x18: 0 (8 bytes; logged as r18_lo, r18_hi) */
    uint32_t data_type;      /* 0x20: 1 = ES/bitstream renderer */
    uint32_t reserved_24;    /* 0x24: 0 */
};

_Static_assert(sizeof(void *) == 4,
               "KADP_AUDIO_FeedRenderer ABI requires 32-bit ARM webOS pointers");
_Static_assert(sizeof(struct plx_lx_aud_render_feed) == 40,
               "LX_AUD_RENDER_FEED_T must be 40 bytes (ioctl 0x40285207)");
_Static_assert(offsetof(struct plx_lx_aud_render_feed, p_buffer) == 0x00,
               "p_buffer offset must be 0x00");
_Static_assert(offsetof(struct plx_lx_aud_render_feed, reserved_04) == 0x04,
               "reserved_04 offset must be 0x04");
_Static_assert(offsetof(struct plx_lx_aud_render_feed, buffer_size) == 0x08,
               "buffer_size offset must be 0x08");
_Static_assert(offsetof(struct plx_lx_aud_render_feed, buffer_status) == 0x0c,
               "buffer_status offset must be 0x0c");
_Static_assert(offsetof(struct plx_lx_aud_render_feed, timestamp) == 0x10,
               "timestamp offset must be 0x10");
_Static_assert(offsetof(struct plx_lx_aud_render_feed, reserved_18) == 0x18,
               "reserved_18 offset must be 0x18");
_Static_assert(offsetof(struct plx_lx_aud_render_feed, data_type) == 0x20,
               "data_type offset must be 0x20");
_Static_assert(offsetof(struct plx_lx_aud_render_feed, reserved_24) == 0x24,
               "reserved_24 offset must be 0x24");

typedef int (*KADP_FeedRendererFn)(uintptr_t a0, uintptr_t a1, uintptr_t a2, uintptr_t a3);

static pthread_mutex_t g_resolve_lock = PTHREAD_MUTEX_INITIALIZER;
static KADP_FeedRendererFn g_real_feed_renderer = NULL;
static int g_resolved_ok = 0;
static int g_unavailable_logged = 0;
static unsigned int g_hook_flags = 0u;

int plx_kadp_feed_renderer_interposer(uintptr_t a0, uintptr_t a1, uintptr_t a2, uintptr_t a3)
    __asm__(KADP_FEED_RENDERER_SYMBOL);
int plx_kadp_feed_available(void);
void plx_kadp_feed_set_armed(int armed);
extern int plx_lgao_feed_available(void);
extern void plx_lgao_feed_set_armed(int armed);
extern int plx_receiver_feed(uintptr_t handle, struct plx_lx_aud_render_feed *param,
                             uintptr_t a2, uintptr_t a3, KADP_FeedRendererFn real);

#ifdef PLX_DEVTRIGGERS
extern int plx_runtime_path(const char *name, char *out, size_t cap);

static __thread unsigned int t_reentry_depth = 0u;
static pthread_mutex_t g_cap_lock = PTHREAD_MUTEX_INITIALIZER;
static uint64_t g_cap_calls = 0u;
static int g_cap_has_last = 0;
static int g_cap_last_has_param = 0;
static uintptr_t g_cap_last_handle = 0u;
static uint32_t g_cap_last_data_type = 0u;
static uint32_t g_cap_last_buffer_size = 0u;
static uint32_t g_cap_last_buffer_status = 0u;

/* Same trust policy as `plx_base::devtrig::trusted_file`: regular file, single link, owned by
 * this app UID or root (SSH harness), not group/other writable. */
static int kadp_capture_trigger_armed(void) {
    char path[256];
    if (!plx_runtime_path("plxnative-kadp-capture", path, sizeof path)) return 0;
    struct stat st;
    if (lstat(path, &st) != 0) return 0;
    if (!S_ISREG(st.st_mode) || st.st_nlink != 1) return 0;
    if (st.st_uid != geteuid() && st.st_uid != 0) return 0;
    if ((st.st_mode & 0022) != 0) return 0;
    return 1;
}

static void kadp_log_capture(uintptr_t handle, const struct plx_lx_aud_render_feed *snap,
                             unsigned int depth, int ret) {
    if (pthread_mutex_lock(&g_cap_lock) != 0) return;

    uint64_t seq = ++g_cap_calls;
    int has_param = (snap != NULL);
    int changed = !g_cap_has_last || has_param != g_cap_last_has_param ||
                  handle != g_cap_last_handle ||
                  (has_param && (snap->data_type != g_cap_last_data_type ||
                                 snap->buffer_size != g_cap_last_buffer_size ||
                                 snap->buffer_status != g_cap_last_buffer_status));

    g_cap_has_last = 1;
    g_cap_last_has_param = has_param;
    g_cap_last_handle = handle;
    if (has_param) {
        g_cap_last_data_type = snap->data_type;
        g_cap_last_buffer_size = snap->buffer_size;
        g_cap_last_buffer_status = snap->buffer_status;
    }

    int should_log = (seq <= 32u) || ((seq % 50u) == 0u) || changed || (depth > 1u) || (ret < 0);
    if (should_log && elogf) {
        if (has_param) {
            fprintf(elogf,
                    "kadp feed cap: n=%" PRIu64 " handle=0x%" PRIxPTR
                    " status=%" PRIu32 " size=%" PRIu32 " ts_ns=%" PRIu64
                    " type=%" PRIu32 " r04=0x%" PRIx32 " r18_lo=0x%" PRIx32
                    " r18_hi=0x%" PRIx32 " r24=0x%" PRIx32
                    " depth=%u ret=%d\n",
                    seq, handle, snap->buffer_status, snap->buffer_size, snap->timestamp,
                    snap->data_type, snap->reserved_04, snap->reserved_18[0],
                    snap->reserved_18[1], snap->reserved_24, depth, ret);
        } else {
            fprintf(elogf,
                    "kadp feed cap: n=%" PRIu64 " handle=0x%" PRIxPTR
                    " param=NULL depth=%u ret=%d\n",
                    seq, handle, depth, ret);
        }
        fflush(elogf);
    }

    pthread_mutex_unlock(&g_cap_lock);
}
#endif

static int kadp_owner_is_libkadaptor(KADP_FeedRendererFn fn, Dl_info *owner) {
    if (!fn || fn == plx_kadp_feed_renderer_interposer) return 0;
    if (dladdr((void *)fn, owner) == 0 || !owner->dli_fname) return 0;
    return strstr(owner->dli_fname, "libkadaptor.so") != NULL;
}

/* Cold-path symbol resolution. Never latches `NULL` permanently because some firmware (e.g.
 * webOS 5 W20O) loads `libkadaptor.so.2` lazily via `libgstlxaudiosink.so` -> `liblxa.so.2`
 * on `Load`, after resolve-time probing. Decouples disarmed forwarding (`g_real_feed_renderer`
 * accepts any non-NULL target != self) from HBR eligibility (`g_resolved_ok` requires `dladdr`
 * ownership in `libkadaptor.so`). */
static int kadp_try_resolve(void) {
    if (__atomic_load_n(&g_resolved_ok, __ATOMIC_ACQUIRE)) return 1;
    if (pthread_mutex_lock(&g_resolve_lock) != 0) return 0;
    if (__atomic_load_n(&g_resolved_ok, __ATOMIC_ACQUIRE)) {
        pthread_mutex_unlock(&g_resolve_lock);
        return 1;
    }

    const char *via = "next";
    Dl_info owner;
    memset(&owner, 0, sizeof owner);

    dlerror();
    KADP_FeedRendererFn real = (KADP_FeedRendererFn)dlsym(RTLD_NEXT, KADP_FEED_RENDERER_SYMBOL);
    int lookup_ok = dlerror() == NULL;
    if (!lookup_ok || real == plx_kadp_feed_renderer_interposer) {
        real = NULL;
    }
    int valid = (real != NULL) && kadp_owner_is_libkadaptor(real, &owner);

    if (!valid) {
        dlerror();
        void *dl = dlopen("libkadaptor.so.2", RTLD_NOLOAD | RTLD_LAZY);
        if (dl) {
            dlerror();
            KADP_FeedRendererFn noload_real =
                (KADP_FeedRendererFn)dlsym(dl, KADP_FEED_RENDERER_SYMBOL);
            int noload_ok = dlerror() == NULL;
            if (!noload_ok || noload_real == plx_kadp_feed_renderer_interposer) {
                noload_real = NULL;
            }
            Dl_info noload_owner;
            memset(&noload_owner, 0, sizeof noload_owner);
            if (noload_real != NULL && kadp_owner_is_libkadaptor(noload_real, &noload_owner)) {
                real = noload_real;
                owner = noload_owner;
                via = "noload";
                valid = 1;
                /* Retain handle for process lifetime so libkadaptor stays pinned. */
                (void)dl;
            } else {
                if (!real && noload_real) {
                    real = noload_real;
                    owner = noload_owner;
                    via = "noload";
                }
                dlclose(dl);
            }
        }
    }

    if (valid) {
#ifdef PLX_DEVTRIGGERS
        int capture = kadp_capture_trigger_armed();
        if (capture) {
            /* Publish capture flag before releasing `g_real_feed_renderer` so any thread observing
             * the non-NULL pointer with ACQUIRE sees `KADP_FLAG_CAPTURE` on its RELAXED load. */
            (void)__atomic_or_fetch(&g_hook_flags, KADP_FLAG_CAPTURE, __ATOMIC_RELAXED);
        }
#endif
        __atomic_store_n(&g_real_feed_renderer, real, __ATOMIC_RELEASE);
        __atomic_store_n(&g_resolved_ok, 1, __ATOMIC_RELEASE);
        if (elogf) {
#ifdef PLX_DEVTRIGGERS
            fprintf(elogf, "kadp feed hook: real=%p owner=%s via=%s capture=%d\n",
                    (void *)real, owner.dli_fname, via, capture);
#else
            fprintf(elogf, "kadp feed hook: real=%p owner=%s via=%s\n",
                    (void *)real, owner.dli_fname, via);
#endif
            fflush(elogf);
        }
        pthread_mutex_unlock(&g_resolve_lock);
        return 1;
    }

    if (real != NULL) {
        /* Safe non-self symbol in an unexpected library: forward disarmed calls cleanly without
         * unlocking HBR substitution (`g_resolved_ok` remains 0). */
        __atomic_store_n(&g_real_feed_renderer, real, __ATOMIC_RELEASE);
    }
    if (!g_unavailable_logged) {
        g_unavailable_logged = 1;
        if (elogf) {
            fprintf(elogf, "kadp feed hook: %s real=%p owner=%s via=%s\n",
                    real ? "FORWARD-ONLY (HBR unavailable)" : "UNAVAILABLE (will retry)",
                    (void *)real, owner.dli_fname ? owner.dli_fname : "(none)", via);
            fflush(elogf);
        }
    }
    pthread_mutex_unlock(&g_resolve_lock);
    return 0;
}

/* Either renderer seam: this one, or `lgaudiosink`'s on webOS 26 (src/lgao_feed.c). */
int plx_kadp_feed_available(void) {
    return kadp_try_resolve() || plx_lgao_feed_available();
}

void plx_kadp_feed_set_armed(int armed) {
    plx_lgao_feed_set_armed(armed);
    if (armed) {
        if (!__atomic_load_n(&g_resolved_ok, __ATOMIC_ACQUIRE) && !kadp_try_resolve()) {
            return;
        }
        (void)__atomic_or_fetch(&g_hook_flags, KADP_FLAG_ARMED, __ATOMIC_RELEASE);
    } else {
        (void)__atomic_and_fetch(&g_hook_flags, ~KADP_FLAG_ARMED, __ATOMIC_RELEASE);
    }
}

__attribute__((visibility("default"), externally_visible, used))
int plx_kadp_feed_renderer_interposer(uintptr_t a0, uintptr_t a1, uintptr_t a2, uintptr_t a3) {
    KADP_FeedRendererFn real = __atomic_load_n(&g_real_feed_renderer, __ATOMIC_ACQUIRE);
    if (__builtin_expect(real == NULL, 0)) {
        (void)kadp_try_resolve();
        real = __atomic_load_n(&g_real_feed_renderer, __ATOMIC_ACQUIRE);
        if (!real) return -5;
    }

    unsigned int flags = __atomic_load_n(&g_hook_flags, __ATOMIC_RELAXED);
    if (__builtin_expect(flags == 0u, 1)) {
        return real(a0, a1, a2, a3);
    }

    int can_substitute = ((flags & KADP_FLAG_ARMED) != 0u) && (a1 != 0) &&
                         (__atomic_load_n(&g_resolved_ok, __ATOMIC_ACQUIRE) != 0);

#ifdef PLX_DEVTRIGGERS
    if (flags & KADP_FLAG_CAPTURE) {
        struct plx_lx_aud_render_feed snap = {0};
        int has_param = (a1 != 0);
        if (has_param) {
            memcpy(&snap, (const void *)a1, sizeof snap);
        }
        unsigned int depth = ++t_reentry_depth;
        int ret = can_substitute
                      ? plx_receiver_feed(a0, (struct plx_lx_aud_render_feed *)a1, a2, a3, real)
                      : real(a0, a1, a2, a3);
        --t_reentry_depth;
        kadp_log_capture(a0, has_param ? &snap : NULL, depth, ret);
        return ret;
    }
#endif

    if (can_substitute) {
        return plx_receiver_feed(a0, (struct plx_lx_aud_render_feed *)a1, a2, a3, real);
    }
    return real(a0, a1, a2, a3);
}
