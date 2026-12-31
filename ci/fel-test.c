/* Exercise the production interposer without GStreamer or a television. */
#define _GNU_SOURCE
#include <assert.h>
#include <dlfcn.h>
#include <stdio.h>
#include <string.h>

static int stock, paired, calls, drops;
static void *ordinary(const char *factory, const char *name) {
    (void)factory;
    (void)name;
    calls++;
    return &stock;
}
static void *lookup(void *handle, const char *symbol) {
    (void)handle;
    return !strcmp(symbol, "gst_element_factory_make") ? ordinary : NULL;
}
static void release(void *object) { assert(object == &paired); drops++; }
FILE *elogf;
#define dlsym lookup
#define FEL_TEST
#include "../src/fel.c"

int main(void) {
    assert(spare_buffers(1, 16, 0, "6.5.3", "", "o20n") == 4);
    assert(spare_buffers(1, 16, 0, "6.4.0", "N", "") == 4);
    assert(spare_buffers(1, 16, 0, "6.5.3", "Y", "o20n") == 2);
    assert(!spare_buffers(1, 24, 0, "10.3.1", "", ""));
    assert(!spare_buffers(1, 24, 0, "11.2", "", ""));
    assert(!spare_buffers(1, 16, 0, "6.5.3", "", "unknown"));
    assert(!spare_buffers(1, 16, 0, "6.5.3", "?", "o20n"));
    assert(!spare_buffers(1, 26, 0, "12.0", "", ""));
    assert(!spare_buffers(1, 18, 0, "7.0", "N", ""));
    assert(!spare_buffers(1, 20, 0, "8.0", "Y", ""));
    assert(!spare_buffers(1, 14, 0, "5.0", "N", ""));
    assert(!spare_buffers(2, 16, 0, "6.5.3", "N", ""));
    assert(!spare_buffers(1, 16, 1, "6.5.3", "N", ""));
    assert(!spare_buffers(1, 16, 0, "6..3", "N", ""));
    assert(!spare_buffers(1, 16, 0, "unknown", "", ""));
    assert(!plx_fel_prepare());
    const char *p7 = "{\"profileId\":7}";
    assert(!plx_fel_arm(p7));
    assert(gst_element_factory_make("h265parse", "h265-parse") == &stock);
    drop = release;
    atomic_store(&reserved, &paired);
    assert(plx_fel_arm(p7));
    assert(gst_element_factory_make("h265parse", NULL) == &stock);
    assert(gst_element_factory_make("h264parse", "h265-parse") == &stock);
    assert(gst_element_factory_make("h265parse", "h265-parse") == &paired);
    assert(!gst_element_factory_make("h265parse", "h265-parse"));
    plx_fel_reset();
    assert(!drops);
    atomic_store(&reserved, &paired);
    assert(plx_fel_arm("{\"profileId\":8}"));
    assert(drops == 1);
    assert(gst_element_factory_make("h265parse", "h265-parse") == &stock);
    assert(calls == 4);
    puts("FEL: version, fallback, disarm, recursion and ownership passed");
}
