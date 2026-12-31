/* PlxNative — an unofficial native Plex client for LG webOS.
 * Copyright © 2026 Gleb Linnik. Licensed under GPL-3.0-or-later; see LICENSE at the repository root.
 *
 * test_video_plane_acb.c — host regression tests for `src/video_plane.c`'s ACB bind state,
 * specifically repeat `acb_media_id()` calls on a persistent ACB handle after `PLAYSTATE_UNLOADED`.
 *
 * Driven by `ci/test_video_plane.py` (each case runs in its own process so `video_plane.c`'s
 * process-lifetime statics start clean). Uses fake `dlopen`/`dlsym` to intercept `libAcbAPI.so.1`
 * without a TV or NDK.
 */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static void *fake_dlopen(const char *name, int flags);
static void *fake_dlsym(void *lib, const char *name);
#define dlopen fake_dlopen
#define dlsym fake_dlsym
#include "video_plane.c"
#undef dlopen
#undef dlsym

FILE *elogf = NULL;

void acb_on_event(long id, long task, long ev, const char *reply) {
    (void)id; (void)task; (void)ev; (void)reply;
}

#define CHECK(c) do { \
    if (!(c)) { \
        fprintf(stderr, "test_video_plane_acb: line %d: FAILED: %s\n", __LINE__, #c); \
        exit(1); \
    } \
} while (0)

static int g_fake_lib_sentinel;
static long g_next_handle = 1;
static int g_sink_calls = 0;
static int g_media_calls = 0;
static int g_last_sink_before_media = 0;
static long g_last_sink_handle = 0;
static int g_last_sink_type = -1;
static char g_last_media_id[64];

/* Per-test scripted behavior for fake_set_sink_type and fake_set_media_id. */
#define MAX_HANDLES 8
static int g_handle_sink_seen[MAX_HANDLES];
static int g_force_sink_rv_armed = 0;
static int g_force_sink_rv = 1;
static int g_force_media_rv = 1;

static long fake_create(void) {
    CHECK(g_next_handle < MAX_HANDLES);
    return g_next_handle++;
}

static int fake_initialize(long handle, int player_type, const char *app_id,
                           void (*cb)(long, long, long, long, long, const char *)) {
    (void)player_type; (void)app_id; (void)cb;
    return handle > 0 ? 1 : 0;
}

static int fake_set_sink_type(long handle, int sink_type) {
    g_sink_calls++;
    g_last_sink_handle = handle;
    g_last_sink_type = sink_type;
    g_last_sink_before_media = (g_sink_calls == g_media_calls + 1);
    if (g_force_sink_rv_armed) {
        g_force_sink_rv_armed = 0;
        if (g_force_sink_rv == 1 && handle > 0 && handle < MAX_HANDLES) {
            g_handle_sink_seen[handle] = 1;
        }
        return g_force_sink_rv;
    }
    /* Match webOS 4.10.2 (49SM9000PLA) libAcbAPI: 1 on the handle's first setSinkType,
     * 0 on every subsequent call for that same persistent handle. */
    if (handle > 0 && handle < MAX_HANDLES && !g_handle_sink_seen[handle]) {
        g_handle_sink_seen[handle] = 1;
        return 1;
    }
    return 0;
}

static int fake_set_media_id(long handle, const char *media_id) {
    (void)handle;
    g_media_calls++;
    snprintf(g_last_media_id, sizeof g_last_media_id, "%s", media_id ? media_id : "");
    return g_force_media_rv;
}

static int fake_set_media_video_data(long handle, const char *info, long *task) {
    (void)handle; (void)info;
    if (task) *task = 2;
    return 1;
}

static int fake_set_state(long handle, int app, int play, long *task) {
    (void)handle; (void)app; (void)play;
    if (task) *task = 5;
    return 1;
}

static int fake_set_display_window(long handle, long x, long y, long w, long h, int full, long *task) {
    (void)handle; (void)x; (void)y; (void)w; (void)h; (void)full;
    if (task) *task = 3;
    return 1;
}

static void *fake_dlopen(const char *name, int flags) {
    (void)flags;
    if (name && strcmp(name, "libAcbAPI.so.1") == 0) return &g_fake_lib_sentinel;
    return NULL;
}

static void *fake_dlsym(void *lib, const char *name) {
    if (lib != &g_fake_lib_sentinel || !name) return NULL;
    if (strcmp(name, "AcbAPI_create") == 0) return (void *)fake_create;
    if (strcmp(name, "AcbAPI_initialize") == 0) return (void *)fake_initialize;
    if (strcmp(name, "AcbAPI_setSinkType") == 0) return (void *)fake_set_sink_type;
    if (strcmp(name, "AcbAPI_setMediaId") == 0) return (void *)fake_set_media_id;
    if (strcmp(name, "AcbAPI_setMediaVideoData") == 0) return (void *)fake_set_media_video_data;
    if (strcmp(name, "AcbAPI_setState") == 0) return (void *)fake_set_state;
    if (strcmp(name, "AcbAPI_setDisplayWindow") == 0) return (void *)fake_set_display_window;
    return NULL;
}

static void case_repeat_bind_webos45(void) {
    CHECK(vp_mode() == VP_ACB);
    long feed = acb_create("com.example.app", 10);
    long uri = acb_create("com.example.app", 0);
    CHECK(feed == 1 && uri == 2);

    /* 1st URI bind: setSinkType returns 1, setMediaId returns 1 -> accepted. */
    CHECK(acb_select(uri) == 1);
    CHECK(acb_media_id("uri-first") == 1);
    CHECK(g_last_sink_before_media == 1);
    CHECK(g_last_sink_handle == uri && g_last_sink_type == SINK_TYPE_MAIN);
    CHECK(strcmp(g_last_media_id, "uri-first") == 0);

    /* Unload and 2nd URI bind (track switch / replay after EOS): webOS 4.10.2 returns
     * sink_rv=0 rv=1; must still succeed because this handle's sink is already pinned. */
    long task = 0;
    CHECK(acb_unload(&task) == 1);
    CHECK(acb_media_id("uri-second") == 1);
    CHECK(g_last_sink_before_media == 1);
    CHECK(g_sink_calls == 2 && g_media_calls == 2);
    CHECK(strcmp(g_last_media_id, "uri-second") == 0);

    /* Switch to Feed for 1st and 2nd binds, then re-enter URI (Feed -> URI re-entry). */
    CHECK(acb_select(feed) == 1);
    CHECK(acb_media_id("feed-first") == 1);
    CHECK(acb_media_id("feed-second") == 1);
    CHECK(acb_select(uri) == 1);
    CHECK(acb_media_id("uri-reentry") == 1);
    CHECK(g_sink_calls == 5 && g_media_calls == 5);
}

static void case_first_bind_isolation_fail_closed(void) {
    CHECK(vp_mode() == VP_ACB);
    long feed = acb_create("com.example.app", 10);
    long uri = acb_create("com.example.app", 0);
    CHECK(feed == 1 && uri == 2);

    /* Pin Feed's handle first. */
    CHECK(acb_select(feed) == 1);
    CHECK(acb_media_id("feed-1") == 1);

    /* URI handle has NEVER been pinned: if its first setSinkType fails with 0,
     * Feed's pinned bit must NOT mask the failure. */
    CHECK(acb_select(uri) == 1);
    g_force_sink_rv_armed = 1;
    g_force_sink_rv = 0;
    CHECK(acb_media_id("uri-fail-1") == 0);

    /* Next URI attempt succeeds in pinning sink -> accepted, and repeat after that succeeds. */
    CHECK(acb_media_id("uri-ok-1") == 1);
    CHECK(acb_media_id("uri-ok-2") == 1);
}

static void case_errors_still_fail_closed(void) {
    CHECK(vp_mode() == VP_ACB);
    long uri = acb_create("com.example.app", 0);
    CHECK(uri == 1);

    /* 1st bind: setSinkType succeeds (1), but setMediaId fails (0) -> returns 0,
     * yet the handle's sink is now pinned so a retry with sink_rv=0 rv=1 succeeds. */
    g_force_media_rv = 0;
    CHECK(acb_media_id("uri-mid-fail") == 0);
    g_force_media_rv = 1;
    CHECK(acb_media_id("uri-retry") == 1);

    /* Once pinned, setMediaId failure on repeat bind must still return 0. */
    g_force_media_rv = 0;
    CHECK(acb_media_id("uri-repeat-mid-fail") == 0);
    g_force_media_rv = 1;

    /* Once pinned, a negative setSinkType error must still fail closed. */
    g_force_sink_rv_armed = 1;
    g_force_sink_rv = -1;
    CHECK(acb_media_id("uri-neg-sink") == 0);
}

static void case_log_lines(void) {
    FILE *tmp = tmpfile();
    CHECK(tmp != NULL);
    elogf = tmp;
    CHECK(vp_mode() == VP_ACB);
    long uri = acb_create("com.example.app", 0);
    CHECK(uri == 1);
    CHECK(acb_media_id("log-1") == 1);
    CHECK(acb_media_id("log-2") == 1);

    rewind(tmp);
    char buf[2048];
    size_t n = fread(buf, 1, sizeof buf - 1, tmp);
    buf[n] = '\0';
    fclose(tmp);
    elogf = NULL;

    CHECK(strstr(buf, "acb probe mediaId sink_rv=1 rv=1 sink_pinned=1\n") != NULL);
    CHECK(strstr(buf, "acb probe mediaId sink_rv=0 rv=1 sink_pinned=1\n") != NULL);
}

int main(int argc, char **argv) {
    if (argc != 2) {
        fprintf(stderr, "usage: %s <case>\n", argv[0]);
        return 2;
    }
    if (strcmp(argv[1], "repeat-bind") == 0) {
        case_repeat_bind_webos45();
    } else if (strcmp(argv[1], "first-bind-isolation") == 0) {
        case_first_bind_isolation_fail_closed();
    } else if (strcmp(argv[1], "errors-fail-closed") == 0) {
        case_errors_still_fail_closed();
    } else if (strcmp(argv[1], "log-lines") == 0) {
        case_log_lines();
    } else {
        fprintf(stderr, "unknown case: %s\n", argv[1]);
        return 2;
    }
    return 0;
}
