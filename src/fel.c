/* Standard Feed only. Reserve the actual bin before committing the Load and
 * the demux worker to Profile 7. A failed reservation keeps both on 8.1. */
#include <dlfcn.h>
#include <fcntl.h>
#include <sys/mman.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>
#include <stdatomic.h>

extern FILE *elogf;
#ifdef FEL_TEST
static void plx_fel_breadcrumb(const char *message) { (void)message; }
#else
#include <sentry.h>
extern int plx_diagnostics_active(void);
static void plx_fel_breadcrumb(const char *message) {
    if (!plx_diagnostics_active()) return;
    sentry_value_t crumb = sentry_value_new_breadcrumb("state", message);
    sentry_value_set_by_key(crumb, "category", sentry_value_new_string("playback"));
    sentry_add_breadcrumb(crumb);
}
#endif
static _Atomic(void *) reserved;
static atomic_int armed;
static void (*drop)(void *);

/* Upstream compat-fel-114.h and felshvc.c use different SPS accounting.
 * Zero means we cannot establish a safe decoder configuration. */
static int spare_buffers(unsigned major, unsigned minor, unsigned nano,
                         const char *release, const char *lite, const char *machine) {
    if (major != 1 || nano || !*release || strspn(release, "0123456789.") != strlen(release) ||
        strstr(release, "..") || release[strlen(release)-1] == '.') return 0;
    /* Admit a new ABI only after its packaged parser passes TV verification. */
    if (minor != 16) return 0;
    if (!strcmp(lite, "N")) return 4;
    if (!strcmp(lite, "Y")) return 2;
    /* The driver flag is root-only on some sets. Keep the known C1 default. */
    return !lite[0] && !strcmp(machine, "o20n") ? 4 : 0;
}

static int platform(char release[32], char machine[128], char lite[8]) {
    FILE *f = fopen("/usr/lib/os-release", "r");
    char line[256];
    int starfish = 0;
    if (f) {
        while (fgets(line, sizeof line, f)) {
            line[strcspn(line, "\r\n")] = 0;
            if (!strcmp(line, "ID=starfish") || !strcmp(line, "ID=\"starfish\"")) starfish = 1;
            if (!strncmp(line, "VERSION_ID=", 11)) {
                const char *v = line + 11;
                if (*v == '"') v++;
                size_t n = strspn(v, "0123456789.");
                if (n && n < 32 && (!v[n] || !strcmp(v+n, "\""))) {
                    memcpy(release, v, n);
                    release[n] = 0;
                }
            }
        }
        fclose(f);
    }
    if (!starfish) return 0;
    f = fopen("/sys/module/fwload_vdec/parameters/vdec_lite_model", "r");
    if (f) {
        if (fgets(lite, 8, f) && lite[0] != '\n' && lite[0] != '\r')
            lite[strcspn(lite, "\r\n")] = 0;
        else strcpy(lite, "?");
        fclose(f);
    }
    f = fopen("/etc/prefs/properties/machineName", "r");
    if (f) {
        if (fgets(machine, 128, f)) machine[strcspn(machine, ".-\r\n")] = 0;
        fclose(f);
    }
    return 1;
}

/* The decoder must expose the layer selector. */
static int decoder_supports_layers(void) {
    int fd = open("/usr/lib/gstreamer-1.0/libgstlxvideodec.so", O_RDONLY);
    if (fd < 0) return 0;
    struct stat st;
    int found = 0;
    if (!fstat(fd, &st) && S_ISREG(st.st_mode) && st.st_size > 0 && st.st_size <= 128*1024*1024) {
        size_t n = (size_t)st.st_size;
        void *bytes = mmap(NULL, n, PROT_READ, MAP_PRIVATE, fd, 0);
        if (bytes != MAP_FAILED) {
            found = memmem(bytes, n, "shvc-layer", 10) != NULL;
            munmap(bytes, n);
        }
    }
    close(fd);
    return found;
}

static void *make_bin(int spare) {
    char path[PATH_MAX];
    ssize_t n = readlink("/proc/self/exe", path, sizeof path);
    if (n <= 0 || (size_t)n >= sizeof path) return NULL;
    path[n] = 0;
    char *file = strrchr(path, '/');
    if (!file || sizeof path - (size_t)(++file - path) < sizeof "libgstdovifel.so") return NULL;
    strcpy(file, "libgstdovifel.so");
    struct stat st;
    if (lstat(path, &st) || !S_ISREG(st.st_mode) || !st.st_size) return NULL;

    int (*init)(int *, char ***, void **) = dlsym(RTLD_NEXT, "gst_init_check");
    void *(*load)(const char *, void **) = dlsym(RTLD_NEXT, "gst_plugin_load_file");
    const char *(*filename)(void *) = dlsym(RTLD_NEXT, "gst_plugin_get_filename");
    void *(*find)(const char *) = dlsym(RTLD_NEXT, "gst_element_factory_find");
    void *(*owner)(void *) = dlsym(RTLD_NEXT, "gst_plugin_feature_get_plugin");
    void *(*create)(void *, const char *) = dlsym(RTLD_NEXT, "gst_element_factory_create");
    void *(*pad)(void *, const char *) = dlsym(RTLD_NEXT, "gst_element_get_static_pad");
    drop = dlsym(RTLD_NEXT, "gst_object_unref");
    if (!init || !load || !filename || !find || !owner || !create || !pad || !drop ||
        !init(NULL, NULL, NULL)) return NULL;
    void *plugin = load(path, NULL);
    if (!plugin) return NULL;
    /* Require the matching app-local parser before constructing any element. */
    void *handle = dlopen(path, RTLD_NOW | RTLD_LOCAL);
    int (*configure)(int) = handle ? dlsym(handle, "plx_fel_configure") : NULL;
    int configured = configure && configure(spare);
    if (handle) dlclose(handle);
    if (!configured) { drop(plugin); return NULL; }
    void *factory = find("dovifelparse");
    void *source = factory ? owner(factory) : NULL;
    void *bin = NULL;
    if (source == plugin && filename(plugin) && !strcmp(filename(plugin), path))
        bin = create(factory, "h265-parse");
    if (source) drop(source);
    if (factory) drop(factory);
    drop(plugin);
    if (!bin) return NULL;
    /* A missing inner h265parse can leave a bin with no ghost pads. */
    void *in = pad(bin, "sink"), *out = pad(bin, "src");
    if (in) drop(in);
    if (out) drop(out);
    if (!in || !out) { drop(bin); return NULL; }
    return bin;
}

void plx_fel_reset(void) {
    atomic_store(&armed, 0);
    void *unused = atomic_exchange(&reserved, NULL);
    if (unused) drop(unused);
}

int plx_fel_prepare(void) {
    plx_fel_reset();
    char release[32] = "unknown", machine[128] = "", lite[8] = "";
    int starfish = platform(release, machine, lite);
    void (*version)(unsigned *, unsigned *, unsigned *, unsigned *) = dlsym(RTLD_NEXT, "gst_version");
    unsigned a = 0, b = 0, c = 0, nano = 0;
    if (version) version(&a, &b, &c, &nano);
    int spare = starfish && version ? spare_buffers(a, b, nano, release, lite, machine) : 0;
    int match = spare && decoder_supports_layers();
    void *bin = match ? make_bin(spare) : NULL;
    char msg[192];
    snprintf(msg, sizeof msg, "FEL: gst_version=%s%u.%u.%u.%u webOS=%s spare=%d %s",
             version ? "" : "unavailable/", a, b, c, nano, release, spare,
             bin ? "reserved" : match ? "plugin unavailable, using 8.1" : "unsupported, using 8.1");
    if (elogf) { fprintf(elogf, "%s\n", msg); fflush(elogf); }
    if (!bin) plx_fel_breadcrumb(msg);
    atomic_store(&reserved, bin);
    return bin != NULL;
}

int plx_fel_arm(const char *payload) {
    if (!payload || !strstr(payload, "\"profileId\":7}")) {
        plx_fel_reset();
        return 1;
    }
    if (!atomic_load(&reserved)) return 0;
    atomic_store(&armed, 1);
    return 1;
}

/* The bin constructs its own unnamed h265parse. Never redirect that call. */
__attribute__((visibility("default")))
void *gst_element_factory_make(const char *factory, const char *name) {
    if (factory && name && !strcmp(factory, "h265parse") && !strcmp(name, "h265-parse") &&
        atomic_load(&armed)) return atomic_exchange(&reserved, NULL);
    void *(*real)(const char *, const char *) = dlsym(RTLD_NEXT, "gst_element_factory_make");
    return real ? real(factory, name) : NULL;
}
