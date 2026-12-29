/* PlxNative — an unofficial native Plex client for LG webOS.
 * Copyright © 2026 Gleb Linnik. Licensed under GPL-3.0-or-later; see LICENSE at the repository root.
 *
 * lgao-feed-test.c — **do the `lgaudiosink` hooks (`src/lgao_feed.c`) forward, replace and release
 * what the sink hands them?** Built and run by `make check` (`check-c-unit`) with the HOST compiler on
 * Linux; it needs no television, no NDK and no Rust.
 *
 * It includes the real source with `dlopen` and `dlsym` answered here, so every libaabase and
 * libaudcommon call lands in a fake that records it. The fakes keep LG's ownership rule: a push takes
 * the caller's reference. `plx_receiver_feed` (Rust) is replaced by a stub that has the staged chunk
 * for a burst, or none.
 *
 * Linked `-no-pie`: the carrier names buffers by 32-bit address, and only a fixed-address executable
 * has its static buffers below 4 GiB on a 64-bit host. The ARM layouts are asserted in the source when
 * it is built for the television; the exports are `ci/check-elf.sh`'s question.
 */
#include <dlfcn.h>
#include <stdlib.h>

static void *fake_dlopen(const char *name, int flags);
static void *fake_dlsym(void *lib, const char *name);
#define dlopen fake_dlopen
#define dlsym fake_dlsym
#include "lgao_feed.c"
#undef dlopen
#undef dlsym

FILE *elogf;

#define CHECK(c) do { if (!(c)) { fprintf(stderr, "lgao-feed-test: line %d: %s\n", __LINE__, #c); exit(1); } } while (0)

#define OBJECTS 8
static struct lgao_data g_objects[OBJECTS];
static int g_released[OBJECTS];
static unsigned g_used;
static uint8_t g_burst[EAC3_BURST], g_staged[MAT_CHUNK], g_chunk[MAT_CHUNK];
static int g_out_of_memory, g_match, g_feeds;

static struct { int calls, sync; void *module; const void *arg; uint32_t type, size, pts, ts_lo, ts_hi; uint8_t first, last; } g_data;
static struct { int calls; void *module; const void *arg; } g_start;

static struct lgao_data *object(uint32_t type, uint32_t size, const uint8_t *bytes) {
    CHECK(g_used < OBJECTS);
    struct lgao_data *data = &g_objects[g_used++];
    *data = (struct lgao_data){ .type = type, .pts = 11, .ts_lo = 22, .ts_hi = 33, .size = size, .data = bytes };
    return data;
}

static void fake_put(void *o) {
    for (unsigned i = 0; i < g_used; i++)
        if (o == &g_objects[i]) { g_released[i]++; return; }
    CHECK(!"released an object nobody made");
}

static struct lgao_data *fake_new(uint32_t size) {
    CHECK(size == MAT_CHUNK);
    memset(g_chunk, 0xee, sizeof g_chunk);
    if (g_out_of_memory) return NULL;
    struct lgao_data *data = object(0, size, g_chunk);
    data->pts = data->ts_lo = data->ts_hi = 0;
    return data;
}

/* A pointer the hook must not look behind; the real callee would. */
#define OPAQUE ((void *)(uintptr_t)8)

static int fake_push_data(void *module, struct lgao_data *data, int sync) {
    g_data.calls++;
    g_data.module = module;
    g_data.arg = data;
    g_data.sync = sync;
    if (data && data != OPAQUE) {
        g_data.type = data->type;
        g_data.size = data->size;
        g_data.pts = data->pts;
        g_data.ts_lo = data->ts_lo;
        g_data.ts_hi = data->ts_hi;
        g_data.first = data->data[0];
        g_data.last = data->data[data->size - 1];
        fake_put(data);
    }
    return 70;
}

static int fake_push_event(void *module, struct lgao_event *event) {
    g_start.calls++;
    g_start.module = module;
    g_start.arg = event;
    return 90;
}

static struct lgao_value g_values[8];
static struct lgao_event g_event;

static struct lgao_value *value(const char *name) {
    for (unsigned i = 0; i < 8; i++)
        if (strcmp(g_values[i].name, name) == 0) return &g_values[i];
    CHECK(!"unknown event field");
    return NULL;
}

static int fake_set_int(struct lgao_event *event, const char *name, int v) {
    CHECK(event == &g_event);
    value(name)->v.i = v;
    return 0;
}

static int fake_set_bool(struct lgao_event *event, const char *name, int v) {
    CHECK(event == &g_event);
    value(name)->v.b = (uint8_t)v;
    return 0;
}

static int fake_set_str(struct lgao_event *event, const char *name, const char *v) {
    CHECK(event == &g_event);
    value(name)->v.s = v;
    return 0;
}

static void *fake_dlopen(const char *name, int flags) {
    (void)flags;
    CHECK(strcmp(name, "libaabase.so.1") == 0);
    return OPAQUE;
}

static void *fake_dlsym(void *lib, const char *name) {
    static const struct { const char *name; void (*fn)(void); } table[] = {
        { "module_appsrc_push_data", (void (*)(void))fake_push_data },
        { "module_appsrc_push_event", (void (*)(void))fake_push_event },
        { "aud_data_new", (void (*)(void))fake_new },
        { "aud_object_put", (void (*)(void))fake_put },
        { "aud_event_value_set_int", (void (*)(void))fake_set_int },
        { "aud_event_value_set_bool", (void (*)(void))fake_set_bool },
        { "aud_event_value_set_str", (void (*)(void))fake_set_str },
    };
    CHECK(lib == OPAQUE);
    for (unsigned i = 0; i < sizeof table / sizeof *table; i++)
        if (strcmp(table[i].name, name) == 0) return (void *)(uintptr_t)table[i].fn;
    CHECK(!"asked for an unknown symbol");
    return NULL;
}

int plx_receiver_feed(uintptr_t handle, struct plx_lx_aud_render_feed *param, uintptr_t a2,
                      uintptr_t a3, feed_fn real) {
    g_feeds++;
    CHECK(param->p_buffer == (uint32_t)(uintptr_t)g_burst && param->buffer_size == EAC3_BURST);
    CHECK(param->timestamp == ((uint64_t)33 << 32 | 22) && param->data_type == DATA_ES);
    struct plx_lx_aud_render_feed feed = *param;
    if (g_match) {
        feed.p_buffer = (uint32_t)(uintptr_t)g_staged;
        feed.buffer_size = MAT_CHUNK;
    }
    return real(handle, (uintptr_t)&feed, a2, a3);
}

/* The sink's start event: `codec`, `es`, then the fields `describe_mat` rewrites. */
static struct lgao_event *start(const char *codec, int es) {
    static const char *const names[8] = { "codec", "es", "acmod", "atmos", "channels", "bits-per-sample",
                                          "data-rate", "clock-x4" };
    struct lgao_value *end = (struct lgao_value *)(void *)&g_event.values;
    memset(g_values, 0, sizeof g_values);
    for (unsigned i = 0; i < 8; i++) {
        g_values[i].name = names[i];
        g_values[i].prev = i ? &g_values[i - 1] : end;
        g_values[i].next = i < 7 ? &g_values[i + 1] : end;
    }
    g_values[0].kind = 2;
    g_values[0].v.s = codec;
    g_values[1].kind = 1;
    g_values[1].v.b = (uint8_t)es;
    g_event = (struct lgao_event){ .type = EVENT_START, .values = { &g_values[7], &g_values[0] } };
    return &g_event;
}

static void settle(void) {
    for (unsigned i = 0; i < g_used; i++) CHECK(g_released[i] == 1);
    memset(g_released, 0, sizeof g_released);
    memset(&g_data, 0, sizeof g_data);
    g_used = 0;
    g_feeds = 0;
}

/* The same burst goes through as LG sent it. */
static void expect_forwarded(void *module) {
    const struct lgao_data *burst = object(DATA_ES, EAC3_BURST, g_burst);
    CHECK(plx_lgao_push_data(module, (struct lgao_data *)(uintptr_t)burst, 1) == 70);
    CHECK(g_data.calls == 1 && g_data.module == module && g_data.arg == burst && g_data.sync == 1);
    CHECK(g_feeds == 0 && g_used == 1);
    settle();
}

/* The burst is released and a MAT chunk with its times goes in its place. */
static void expect_replaced(void *module, uint8_t fill) {
    const struct lgao_data *burst = object(DATA_ES, EAC3_BURST, g_burst);
    CHECK(plx_lgao_push_data(module, (struct lgao_data *)(uintptr_t)burst, 1) == 70);
    CHECK(g_data.calls == 1 && g_data.module == module && g_data.arg != burst && g_data.sync == 1);
    CHECK(g_data.type == DATA_ES && g_data.size == MAT_CHUNK);
    CHECK(g_data.pts == 11 && g_data.ts_lo == 22 && g_data.ts_hi == 33);
    CHECK(g_data.first == fill && g_data.last == fill);
    CHECK(g_feeds == 1 && g_used == 2);
    settle();
}

int main(void) {
    int bypass, decoder;
    memset(g_burst, 0x55, sizeof g_burst);
    memset(g_staged, 0xab, sizeof g_staged);
    CHECK((uintptr_t)g_staged <= UINT32_MAX && (uintptr_t)g_burst <= UINT32_MAX);

    /* Disarmed: the same arguments, and nothing read behind them. */
    CHECK(plx_lgao_push_event(&bypass, OPAQUE) == 90 && g_start.arg == OPAQUE && g_start.module == &bypass);
    CHECK(plx_lgao_push_data(&bypass, OPAQUE, 3) == 70 && g_data.arg == OPAQUE && g_data.sync == 3);
    settle();
    CHECK(plx_lgao_push_event(&bypass, start("eac3", 1)) == 90 && strcmp(value("codec")->v.s, "eac3") == 0);
    expect_forwarded(&bypass);

    /* Armed: only the E-AC-3 bypass start becomes MAT. */
    plx_lgao_feed_set_armed(1);
    CHECK(plx_lgao_push_event(&decoder, start("eac3", 0)) == 90 && strcmp(value("codec")->v.s, "eac3") == 0);
    CHECK(plx_lgao_push_event(&bypass, start("aac", 1)) == 90 && strcmp(value("codec")->v.s, "aac") == 0);
    expect_forwarded(&bypass);
    CHECK(plx_lgao_push_event(&bypass, start("eac3", 1)) == 90 && g_start.arg == &g_event);
    CHECK(strcmp(value("codec")->v.s, "mat") == 0 && value("data-rate")->v.i == 192000);
    CHECK(value("channels")->v.i == 8 && value("bits-per-sample")->v.i == 16 && value("clock-x4")->v.b == 1);

    g_match = 1;
    expect_replaced(&bypass, 0xab);
    g_match = 0;
    expect_replaced(&bypass, 0); /* no staged chunk: silence, never the burst */
    expect_forwarded(&decoder);

    /* A short burst is dropped, metadata goes through, and an allocation that fails drops the burst. */
    CHECK(plx_lgao_push_data(&bypass, object(DATA_ES, 100, g_burst), 1) == 0 && g_data.calls == 0);
    settle();
    CHECK(plx_lgao_push_data(&bypass, object(2, 16, g_burst), 1) == 70 && g_data.size == 16);
    settle();
    g_out_of_memory = 1;
    CHECK(plx_lgao_push_data(&bypass, object(DATA_ES, EAC3_BURST, g_burst), 1) == -1 && g_data.calls == 0);
    settle();
    g_out_of_memory = 0;

    /* Disarmed in mid-play: the sink still runs at the MAT rate until its next start. */
    plx_lgao_feed_set_armed(0);
    expect_replaced(&bypass, 0);
    CHECK(plx_lgao_push_event(&bypass, start("eac3", 1)) == 90 && strcmp(value("codec")->v.s, "eac3") == 0);
    expect_forwarded(&bypass);

    /* And the next armed load carries again. */
    plx_lgao_feed_set_armed(1);
    CHECK(plx_lgao_push_event(&bypass, start("eac3", 1)) == 90 && strcmp(value("codec")->v.s, "mat") == 0);
    g_match = 1;
    expect_replaced(&bypass, 0xab);
    puts("lgao-feed-test: ok");
    return 0;
}
