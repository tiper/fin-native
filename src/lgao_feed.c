/* PlxNative — an unofficial native Plex client for LG webOS.
 * Copyright © 2026 Gleb Linnik. Licensed under GPL-3.0-or-later; see LICENSE at the repository
 * root, and THIRD-PARTY-NOTICES.md for the components this links or redistributes.
 * Not affiliated with, endorsed by, or sponsored by Plex GmbH or LG Electronics.
 *
 * lgao_feed.c — high-bitrate eARC carrier on LG's `lgaudiosink` (webOS 26, #1832).
 *
 * webOS 26 has no `KADP_AUDIO_FeedRenderer` (src/kadp_feed.c). `libgstlgaudiosink.so` calls
 * `module_appsrc_push_data` and `module_appsrc_push_event` (`libaabase.so.1`) through
 * R_ARM_JUMP_SLOT, so an export of the executable takes those calls. Disarmed, both forward the
 * same arguments and read nothing behind them, so another firmware's layout does not matter.
 *
 * Armed for an HBR session, the start event of the sink's bypass module (`codec="eac3" es=true`) is
 * rewritten to describe MAT at 192 kHz, 8 channels, the fields `dts_restore_plus` puts in its native
 * ES caps. From then on each 24576-byte E-AC-3 burst (32 ms) is replaced by the staged 98304-byte
 * chunk of the same time, or by silence: an E-AC-3 burst played at the MAT rate would be noise.
 *
 * ABI, read from webOS 11.2.0 (OLED65G33LA) with objdump and the sink's own DWARF:
 *   int module_appsrc_push_data(module, aud_data *, int sync)   libaabase 0xc0c, returns 0
 *   int module_appsrc_push_event(module, aud_event *)           libaabase 0xc98, returns 0
 * The callee takes the caller's reference, so everything is read BEFORE forwarding, and a replaced
 * `aud_data` is released here.
 */
#include <dlfcn.h>
#include <pthread.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

extern FILE *elogf;

struct lgao_data {
    uint32_t object[4];
    uint32_t type;       /* 0x10: 0 PCM, 1 ES, 2 and 3 metadata */
    uint32_t reserved_14;
    uint32_t pts;        /* 0x18 */
    uint32_t reserved_1c;
    uint32_t ts_lo;      /* 0x20: nanoseconds */
    uint32_t ts_hi;
    uint32_t reserved_28[3];
    uint32_t size;       /* 0x34 */
    const uint8_t *data; /* 0x38 */
};

struct lgao_value {
    struct lgao_value *prev, *next;
    const char *name;    /* 0x08 */
    uint32_t kind;       /* 0x0c: 0 int, 1 bool, 2 string, 3 memory, 4 fraction */
    union { int32_t i; uint8_t b; const char *s; } v; /* 0x10 */
    int32_t denominator; /* 0x14 */
    const void *memory;
    uint32_t memory_size; /* 0x1c */
};

struct lgao_event {
    uint32_t object[3];
    uint32_t type;       /* 0x0c */
    uint32_t flags;      /* 0x10 */
    struct { const struct lgao_value *prev, *next; } values; /* 0x14, a circular list */
};

#ifdef __arm__ /* ci/lgao-feed-test.c builds this file for the host, whose pointers are wider */
_Static_assert(sizeof(void *) == 4, "the lgaudiosink ABI is 32-bit ARM");
_Static_assert(offsetof(struct lgao_data, type) == 0x10, "aud_data.type");
_Static_assert(offsetof(struct lgao_data, ts_lo) == 0x20, "aud_data timestamp");
_Static_assert(offsetof(struct lgao_data, size) == 0x34, "aud_data.size");
_Static_assert(offsetof(struct lgao_data, data) == 0x38, "aud_data.data");
_Static_assert(offsetof(struct lgao_value, kind) == 0x0c, "aud_event value kind");
_Static_assert(offsetof(struct lgao_value, v) == 0x10, "aud_event value");
_Static_assert(offsetof(struct lgao_value, memory_size) == 0x1c, "aud_event value size");
_Static_assert(offsetof(struct lgao_event, type) == 0x0c, "aud_event.type");
_Static_assert(offsetof(struct lgao_event, values) == 0x14, "aud_event.values");
#endif

/* The first 40 bytes of src/kadp_feed.c's renderer write, which the carrier queue takes. */
struct plx_lx_aud_render_feed {
    uint32_t p_buffer, reserved_04, buffer_size, buffer_status;
    uint64_t timestamp;
    uint32_t reserved_18[2], data_type, reserved_24;
};
_Static_assert(sizeof(struct plx_lx_aud_render_feed) == 40, "LX_AUD_RENDER_FEED_T");

typedef int (*feed_fn)(uintptr_t a0, uintptr_t a1, uintptr_t a2, uintptr_t a3);
extern int plx_receiver_feed(uintptr_t handle, struct plx_lx_aud_render_feed *param, uintptr_t a2,
                             uintptr_t a3, feed_fn real);
int plx_lgao_feed_available(void);
void plx_lgao_feed_set_armed(int armed);

#define EVENT_START 1u
#define DATA_ES 1u
#define EAC3_BURST 24576u
#define MAT_CHUNK 98304u

typedef int (*push_data_fn)(void *module, struct lgao_data *data, int sync);
typedef int (*push_event_fn)(void *module, struct lgao_event *event);

int plx_lgao_push_data(void *module, struct lgao_data *data, int sync)
    __asm__("module_appsrc_push_data");
int plx_lgao_push_event(void *module, struct lgao_event *event)
    __asm__("module_appsrc_push_event");

static pthread_once_t g_once = PTHREAD_ONCE_INIT;
static push_data_fn g_push_data;
static push_event_fn g_push_event;
static struct lgao_data *(*g_data_new)(uint32_t size);
static void (*g_object_put)(void *object);
static int (*g_set_int)(struct lgao_event *event, const char *name, int value);
static int (*g_set_bool)(struct lgao_event *event, const char *name, int value);
static int (*g_set_str)(struct lgao_event *event, const char *name, const char *value);
static int g_can_carry;
static int g_armed;
static void *g_carrier; /* the module whose start event announced MAT */

/* LG loads the sink plugin locally, so RTLD_NEXT cannot see libaabase; its soname can. Its helpers
 * live in libaudcommon, a dependency the same handle searches. The handle is kept for the life of
 * the process. */
static void resolve(void) {
    void *lib = dlopen("libaabase.so.1", RTLD_LAZY);
    if (lib) {
        g_push_data = (push_data_fn)dlsym(lib, "module_appsrc_push_data");
        g_push_event = (push_event_fn)dlsym(lib, "module_appsrc_push_event");
        g_data_new = (struct lgao_data *(*)(uint32_t))dlsym(lib, "aud_data_new");
        g_object_put = (void (*)(void *))dlsym(lib, "aud_object_put");
        g_set_int = (int (*)(struct lgao_event *, const char *, int))dlsym(lib, "aud_event_value_set_int");
        g_set_bool = (int (*)(struct lgao_event *, const char *, int))dlsym(lib, "aud_event_value_set_bool");
        g_set_str = (int (*)(struct lgao_event *, const char *, const char *))dlsym(lib, "aud_event_value_set_str");
    }
    g_can_carry = g_push_data && g_push_event && g_data_new && g_object_put && g_set_int &&
                  g_set_bool && g_set_str;
    if (elogf) {
        fprintf(elogf, "lgao feed hook: libaabase=%s push=%s carrier=%s\n", lib ? "ok" : "MISSING",
                g_push_data && g_push_event ? "ok" : "MISSING", g_can_carry ? "ok" : "UNAVAILABLE");
        fflush(elogf);
    }
}

int plx_lgao_feed_available(void) {
    pthread_once(&g_once, resolve);
    return g_can_carry;
}

void plx_lgao_feed_set_armed(int armed) {
    if (armed && !plx_lgao_feed_available()) return;
    __atomic_store_n(&g_armed, armed != 0, __ATOMIC_RELEASE);
}

static const struct lgao_value *find_value(const struct lgao_event *event, const char *name) {
    const struct lgao_value *end = (const struct lgao_value *)(const void *)&event->values;
    const struct lgao_value *value = event->values.next;
    for (unsigned i = 0; value && value != end && i < 64u; i++, value = value->next)
        if (value->name && strcmp(value->name, name) == 0) return value;
    return NULL;
}

/* The sink pushes an empty start event to its decoder first, then one with `es` to the bypass. */
static int is_eac3_bypass_start(const struct lgao_event *event) {
    const struct lgao_value *codec = find_value(event, "codec");
    const struct lgao_value *es = find_value(event, "es");
    return codec && codec->kind == 2 && codec->v.s && strcmp(codec->v.s, "eac3") == 0 && es &&
           es->kind == 1 && es->v.b;
}

/* 0 when every field was set. */
static int describe_mat(struct lgao_event *event) {
    return g_set_str(event, "codec", "mat") | g_set_int(event, "acmod", 0) |
           g_set_bool(event, "atmos", 0) | g_set_int(event, "channels", 8) |
           g_set_int(event, "bits-per-sample", 16) | g_set_int(event, "data-rate", 192000) |
           g_set_bool(event, "clock-x4", 1);
}

static int forward_data(void *module, struct lgao_data *data, int sync) {
    return g_push_data ? g_push_data(module, data, sync) : -1;
}

/* `plx_receiver_feed`'s continuation: 98304 staged bytes, or the original burst when none match. */
static int push_carrier(uintptr_t module, uintptr_t feed, uintptr_t original, uintptr_t sync) {
    const struct plx_lx_aud_render_feed *param = (const struct plx_lx_aud_render_feed *)feed;
    struct lgao_data *burst = (struct lgao_data *)original;
    struct lgao_data *chunk = g_data_new(MAT_CHUNK);
    if (!chunk) {
        g_object_put(burst);
        return -1;
    }
    if (param->buffer_size == MAT_CHUNK)
        memcpy((void *)(uintptr_t)chunk->data, (const void *)(uintptr_t)param->p_buffer, MAT_CHUNK);
    else
        memset((void *)(uintptr_t)chunk->data, 0, MAT_CHUNK);
    chunk->type = DATA_ES;
    chunk->pts = burst->pts;
    chunk->reserved_1c = burst->reserved_1c;
    chunk->ts_lo = burst->ts_lo;
    chunk->ts_hi = burst->ts_hi;
    g_object_put(burst);
    return forward_data((void *)module, chunk, (int)sync);
}

__attribute__((visibility("default"), externally_visible, used))
int plx_lgao_push_data(void *module, struct lgao_data *data, int sync) {
    pthread_once(&g_once, resolve);
    if (__atomic_load_n(&g_carrier, __ATOMIC_ACQUIRE) != module || !data || data->type != DATA_ES)
        return forward_data(module, data, sync);
    if (data->size != EAC3_BURST) {
        g_object_put(data);
        return 0;
    }
    struct plx_lx_aud_render_feed param = {
        .p_buffer = (uint32_t)(uintptr_t)data->data,
        .buffer_size = data->size,
        .buffer_status = 2,
        .timestamp = ((uint64_t)data->ts_hi << 32) | data->ts_lo,
        .data_type = DATA_ES,
    };
    return plx_receiver_feed((uintptr_t)module, &param, (uintptr_t)data, (uintptr_t)sync, push_carrier);
}

__attribute__((visibility("default"), externally_visible, used))
int plx_lgao_push_event(void *module, struct lgao_event *event) {
    pthread_once(&g_once, resolve);
    int armed = __atomic_load_n(&g_armed, __ATOMIC_ACQUIRE);
    void *carrier = __atomic_load_n(&g_carrier, __ATOMIC_ACQUIRE);
    if (event && (armed || carrier == module) && event->type == EVENT_START) {
        if (armed && is_eac3_bypass_start(event)) {
            int failed = describe_mat(event);
            /* Taken over even when half-described: E-AC-3 at an unknown rate would be noise. */
            __atomic_store_n(&g_carrier, module, __ATOMIC_RELEASE);
            if (elogf) {
                fprintf(elogf, "lgao feed hook: bypass start described as MAT%s\n",
                        failed ? ", a field was REFUSED" : "");
                fflush(elogf);
            }
        } else if (carrier == module) {
            __atomic_store_n(&g_carrier, NULL, __ATOMIC_RELEASE);
        }
    }
    return g_push_event ? g_push_event(module, event) : -1;
}
