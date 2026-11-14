/* KylinDriver desktop E2E runner shared by the C samples.
 *
 * The runner is the desktop twin of `test/e2e/e2e_report.py`: it executes the
 * shared corpus (`test/case_lists/core.json`) and `XE-01` to `XE-20`, then writes
 * the frozen report document so `test/runners/report.py diff` can compare every
 * language (XL-01 to XL-04).
 *
 * The slice is resolved at runtime rather than linked: XE-20 hides the library
 * and expects exit 2 with the searched paths, and a build-time import library
 * would make the process fail before `main`. The link-time contract lives in
 * `wrappers/cpp` (CMake package config) for consumers that do want it.
 *
 * The WebDAV fixture is not embedded: `test/e2e/sample_stub.py` hosts it and
 * exposes a loopback control channel (`KYLINDRIVER_E2E_CONTROL`) for the
 * offline/reconnect and remote-byte checks. Endpoints and credentials come from
 * the environment (`KYLINDRIVER_E2E_STUB`, alice / app-password).
 */

#include <stdarg.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#ifdef _WIN32
/* winsock2.h must precede windows.h or the legacy winsock.h wins. */
#define WIN32_LEAN_AND_MEAN
#include <direct.h>
#include <io.h>
#include <process.h>
#include <winsock2.h>
#include <ws2tcpip.h>
#include <windows.h>
#pragma comment(lib, "ws2_32.lib")
#else
#include <dirent.h>
#include <dlfcn.h>
#include <limits.h>
#include <netdb.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>
#endif

#include "kylindriver.h"

#define KD_MAX_CASES 48
#define KD_MAX_HASHES 16
#define KD_MAX_PATHS 32
#define KD_TEXT 512
#define KD_PATH 640

#define KD_USER "alice"
#define KD_PASSWORD "app-password"

/* Built by the sample's CMake project (main.c). */
int kd_e2e_main(int argc, char **argv);

/* This executable, used by XE-20 to re-launch itself. */
static char g_exe[KD_PATH];

/* ------------------------------------------------------------------ */
/* the loaded slice                                                     */
/* ------------------------------------------------------------------ */

typedef struct kd_api {
    void *lib;
    kd_result (*client_new)(const kd_client_config *, kd_client **);
    void (*client_free)(kd_client *);
    kd_result (*provider_count)(kd_client *, uint32_t *);
    kd_result (*provider_info_get)(kd_client *, uint32_t, kd_provider_info *);
    kd_result (*provider_probe)(kd_client *, const char *, kd_probe_result *);
    kd_result (*provider_connect)(kd_client *, const kd_connect_request *, kd_provider **);
    kd_result (*provider_disconnect)(kd_client *, kd_provider *);
    void (*provider_free)(kd_provider *);
    kd_result (*provider_oauth_start)(kd_client *, const char *, char *, uint32_t, uint32_t *);
    kd_result (*provider_oauth_complete)(kd_client *, const char *);
    kd_result (*put)(kd_client *, kd_provider *, const char *, const uint8_t *, uint64_t);
    kd_result (*get)(kd_client *, kd_provider *, const char *, uint8_t *, uint64_t, uint64_t *);
    kd_result (*list)(kd_client *, kd_provider *, const char *, kd_list_page *, char *, uint32_t,
                      uint32_t *);
    kd_result (*delete)(kd_client *, kd_provider *, const char *);
    kd_result (*sync)(kd_client *, kd_provider *, const kd_sync_options *);
    kd_result (*queue_stats)(kd_client *, uint32_t *, uint64_t *);
    kd_result (*vault_enable)(kd_client *, kd_provider *, const char *);
    kd_result (*vault_disable)(kd_client *, kd_provider *, const char *);
    kd_result (*vault_status)(kd_client *, kd_provider *, bool *);
    kd_result (*status_subscribe)(kd_client *, kd_status_cb, void *);
    kd_result (*status_unsubscribe)(kd_client *);
    kd_result (*status_last)(kd_client *, kd_status_event *);
    const char *(*error_message)(kd_result);
    uint32_t (*version)(void);
    int symbols;
} kd_api;

#if defined(_WIN32)
static const char *kernel_library_name(void) {
    return "kylindriver.dll";
}
#else
#if defined(__APPLE__)
static const char *kernel_library_name(void) {
    return "libkylindriver.dylib";
}
#else
static const char *kernel_library_name(void) {
    return "libkylindriver.so";
}
#endif
#endif

/* The same slug `scripts/build.py` uses for the packaged slice, so a sample run
 * without `KYLINDRIVER_PLATFORM` still writes a self-describing report. */
static const char *host_platform(void) {
#if defined(_WIN32)
#if defined(_M_ARM64)
    return "windows-arm64";
#elif defined(_M_IX86)
    return "windows-x86";
#else
    return "windows-x64";
#endif
#elif defined(__APPLE__)
#if defined(__arm64__) || defined(__aarch64__)
    return "darwin-arm64";
#else
    return "darwin-x64";
#endif
#elif defined(__linux__)
#if defined(__aarch64__)
    return "linux-arm64";
#else
    return "linux-x64";
#endif
#else
    return "unknown";
#endif
}

static void *lib_open(const char *path) {
#ifdef _WIN32
    return (void *)LoadLibraryA(path);
#else
    return dlopen(path, RTLD_NOW | RTLD_LOCAL);
#endif
}

static void *lib_symbol(void *lib, const char *name) {
#ifdef _WIN32
    return (void *)GetProcAddress((HMODULE)lib, name);
#else
    return dlsym(lib, name);
#endif
}

static const char *exe_directory(void) {
#ifdef _WIN32
    static char dir[KD_PATH];
    if (GetModuleFileNameA(NULL, dir, (DWORD)sizeof(dir)) == 0) {
        return ".";
    }
    char *slash = strrchr(dir, '\\');
    if (slash == NULL) {
        return ".";
    }
    *slash = '\0';
    return dir;
#else
    /* `argv[0]` may be relative; resolve it so the slice beside the executable
     * is found no matter which directory the sample was started from. */
    static char dir[KD_PATH];
    char resolved[PATH_MAX];
    const char *source = g_exe[0] != '\0' ? g_exe : ".";
    if (realpath(source, resolved) == NULL) {
        return ".";
    }
    char *slash = strrchr(resolved, '/');
    if (slash == NULL) {
        return ".";
    }
    *slash = '\0';
    snprintf(dir, sizeof(dir), "%s", resolved);
    return dir;
#endif
}

/* The consumer-facing override every binding honors, then the packaged slice
 * beside the executable (`build/<platform>/<config>/lib` is copied next to a
 * sample by its CMake project). */
static int api_load(kd_api *api, char *searched, size_t searched_cap) {
    char beside[KD_PATH];
    char maybe[KD_PATH];
    const char *explicit_path = getenv("KYLINDRIVER_LIBRARY");
    snprintf(beside, sizeof(beside), "%s/%s", exe_directory(), kernel_library_name());

    api->lib = NULL;
    if (explicit_path != NULL && explicit_path[0] != '\0') {
        api->lib = lib_open(explicit_path);
        if (api->lib == NULL) {
            snprintf(searched, searched_cap, "%s", explicit_path);
            return -1;
        }
        snprintf(searched, searched_cap, "%s", explicit_path);
    } else {
        snprintf(maybe, sizeof(maybe), "%s/lib/%s", exe_directory(), kernel_library_name());
        api->lib = lib_open(beside);
        if (api->lib == NULL) {
            api->lib = lib_open(maybe);
            if (api->lib != NULL) {
                snprintf(searched, searched_cap, "%s", maybe);
            }
        } else {
            snprintf(searched, searched_cap, "%s", beside);
        }
        if (api->lib == NULL) {
            snprintf(searched, searched_cap, "%s, %s", beside, maybe);
            return -1;
        }
    }

#define KD_BIND(field, name)                                     \
    do {                                                         \
        *(void **)(&api->field) = lib_symbol(api->lib, name);    \
        if (api->field != NULL) {                                \
            api->symbols += 1;                                   \
        }                                                        \
    } while (0)
    KD_BIND(client_new, "kd_client_new");
    KD_BIND(client_free, "kd_client_free");
    KD_BIND(provider_count, "kd_provider_count");
    KD_BIND(provider_info_get, "kd_provider_info_get");
    KD_BIND(provider_probe, "kd_provider_probe");
    KD_BIND(provider_connect, "kd_provider_connect");
    KD_BIND(provider_disconnect, "kd_provider_disconnect");
    KD_BIND(provider_free, "kd_provider_free");
    KD_BIND(provider_oauth_start, "kd_provider_oauth_start");
    KD_BIND(provider_oauth_complete, "kd_provider_oauth_complete");
    KD_BIND(put, "kd_put");
    KD_BIND(get, "kd_get");
    KD_BIND(list, "kd_list");
    KD_BIND(delete, "kd_delete");
    KD_BIND(sync, "kd_sync");
    KD_BIND(queue_stats, "kd_queue_stats");
    KD_BIND(vault_enable, "kd_vault_enable");
    KD_BIND(vault_disable, "kd_vault_disable");
    KD_BIND(vault_status, "kd_vault_status");
    KD_BIND(status_subscribe, "kd_status_subscribe");
    KD_BIND(status_unsubscribe, "kd_status_unsubscribe");
    KD_BIND(status_last, "kd_status_last");
    KD_BIND(error_message, "kd_error_message");
    KD_BIND(version, "kd_version");
#undef KD_BIND
    if (api->symbols != 24) {
        char loaded[KD_PATH];
        snprintf(loaded, sizeof(loaded), "%s", searched);
        snprintf(searched, searched_cap, "%s (partial: %d/24 symbols)", loaded, api->symbols);
        return -1;
    }
    return 0;
}

/* ------------------------------------------------------------------ */
/* small utilities                                                      */
/* ------------------------------------------------------------------ */

static void kd_sleep_ms(unsigned ms) {
#ifdef _WIN32
    Sleep(ms);
#else
    struct timespec ts;
    ts.tv_sec = (time_t)(ms / 1000);
    ts.tv_nsec = (long)(ms % 1000) * 1000000L;
    nanosleep(&ts, NULL);
#endif
}

/* Monotonic wall-clock seconds (clock() only counts CPU time, which never
 * advances while the runner waits on the fixture). */
static double kd_now_s(void) {
#ifdef _WIN32
    return (double)GetTickCount64() / 1000.0;
#else
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (double)ts.tv_sec + (double)ts.tv_nsec / 1e9;
#endif
}

static char *kd_strdup(const char *text) {
    size_t size = strlen(text) + 1;
    char *copy = (char *)malloc(size);
    if (copy != NULL) {
        memcpy(copy, text, size);
    }
    return copy;
}

static int kd_mkdirs(const char *path) {
    char work[KD_PATH];
    size_t len = strlen(path);
    if (len >= sizeof(work)) {
        return -1;
    }
    memcpy(work, path, len + 1);
    for (size_t i = 1; i <= len; i++) {
        if (work[i] == '/' || work[i] == '\\' || work[i] == '\0') {
            char saved = work[i];
            work[i] = '\0';
#ifdef _WIN32
            _mkdir(work);
#else
            mkdir(work, 0755);
#endif
            work[i] = saved;
        }
    }
    return 0;
}

static char *kd_read_file(const char *path, size_t *out_len) {
    FILE *file = fopen(path, "rb");
    if (file == NULL) {
        return NULL;
    }
    size_t size = 0;
    char *data = NULL;
    long length = -1;
    if (fseek(file, 0, SEEK_END) == 0) {
        length = ftell(file);
        fseek(file, 0, SEEK_SET);
    }
    if (length > 0) {
        size = (size_t)length;
        data = (char *)malloc(size + 1);
        if (data != NULL && fread(data, 1, size, file) == size) {
            data[size] = '\0';
        } else {
            free(data);
            data = NULL;
        }
    }
    fclose(file);
    if (out_len != NULL) {
        *out_len = data != NULL ? size : 0;
    }
    return data;
}

static int kd_write_file(const char *path, const void *data, size_t len) {
    FILE *file = fopen(path, "wb");
    if (file == NULL) {
        return -1;
    }
    int ok = fwrite(data, 1, len, file) == len;
    fclose(file);
    return ok ? 0 : -1;
}

/* True when the directory is missing or holds nothing but `.`/`..`. */
static int kd_dir_empty(const char *path) {
#ifdef _WIN32
    char pattern[KD_PATH];
    snprintf(pattern, sizeof(pattern), "%s/*", path);
    struct _finddata_t entry;
    intptr_t handle = _findfirst(pattern, &entry);
    if (handle == -1) {
        return 1;
    }
    int empty = 1;
    do {
        if (strcmp(entry.name, ".") != 0 && strcmp(entry.name, "..") != 0) {
            empty = 0;
            break;
        }
    } while (_findnext(handle, &entry) == 0);
    _findclose(handle);
    return empty;
#else
    DIR *dir = opendir(path);
    if (dir == NULL) {
        return 1;
    }
    int empty = 1;
    struct dirent *entry = NULL;
    while ((entry = readdir(dir)) != NULL) {
        if (strcmp(entry->d_name, ".") != 0 && strcmp(entry->d_name, "..") != 0) {
            empty = 0;
            break;
        }
    }
    closedir(dir);
    return empty;
#endif
}

/* ------------------------------------------------------------------ */
/* SHA-256 (FIPS 180-4), for the report's content digests               */
/* ------------------------------------------------------------------ */

typedef struct {
    uint32_t state[8];
    uint64_t total;
    uint8_t block[64];
    size_t fill;
} kd_sha256;

static const uint32_t KD_SHA_K[64] = {
    0x428a2f98u, 0x71374491u, 0xb5c0fbcfu, 0xe9b5dba5u, 0x3956c25bu, 0x59f111f1u, 0x923f82a4u,
    0xab1c5ed5u, 0xd807aa98u, 0x12835b01u, 0x243185beu, 0x550c7dc3u, 0x72be5d74u, 0x80deb1feu,
    0x9bdc06a7u, 0xc19bf174u, 0xe49b69c1u, 0xefbe4786u, 0x0fc19dc6u, 0x240ca1ccu, 0x2de92c6fu,
    0x4a7484aau, 0x5cb0a9dcu, 0x76f988dau, 0x983e5152u, 0xa831c66du, 0xb00327c8u, 0xbf597fc7u,
    0xc6e00bf3u, 0xd5a79147u, 0x06ca6351u, 0x14292967u, 0x27b70a85u, 0x2e1b2138u, 0x4d2c6dfcu,
    0x53380d13u, 0x650a7354u, 0x766a0abbu, 0x81c2c92eu, 0x92722c85u, 0xa2bfe8a1u, 0xa81a664bu,
    0xc24b8b70u, 0xc76c51a3u, 0xd192e819u, 0xd6990624u, 0xf40e3585u, 0x106aa070u, 0x19a4c116u,
    0x1e376c08u, 0x2748774cu, 0x34b0bcb5u, 0x391c0cb3u, 0x4ed8aa4au, 0x5b9cca4fu, 0x682e6ff3u,
    0x748f82eeu, 0x78a5636fu, 0x84c87814u, 0x8cc70208u, 0x90befffau, 0xa4506cebu, 0xbef9a3f7u,
    0xc67178f2u,
};

static uint32_t kd_rotr(uint32_t value, unsigned bits) {
    return (value >> bits) | (value << (32u - bits));
}

static void kd_sha_block(kd_sha256 *ctx, const uint8_t *block) {
    uint32_t w[64];
    for (unsigned i = 0; i < 16; i++) {
        w[i] = ((uint32_t)block[i * 4] << 24) | ((uint32_t)block[i * 4 + 1] << 16) |
               ((uint32_t)block[i * 4 + 2] << 8) | (uint32_t)block[i * 4 + 3];
    }
    for (unsigned i = 16; i < 64; i++) {
        uint32_t s0 = kd_rotr(w[i - 15], 7) ^ kd_rotr(w[i - 15], 18) ^ (w[i - 15] >> 3);
        uint32_t s1 = kd_rotr(w[i - 2], 17) ^ kd_rotr(w[i - 2], 19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16] + s0 + w[i - 7] + s1;
    }
    uint32_t a = ctx->state[0], b = ctx->state[1], c = ctx->state[2], d = ctx->state[3];
    uint32_t e = ctx->state[4], f = ctx->state[5], g = ctx->state[6], h = ctx->state[7];
    for (unsigned i = 0; i < 64; i++) {
        uint32_t s1 = kd_rotr(e, 6) ^ kd_rotr(e, 11) ^ kd_rotr(e, 25);
        uint32_t ch = (e & f) ^ ((~e) & g);
        uint32_t temp1 = h + s1 + ch + KD_SHA_K[i] + w[i];
        uint32_t s0 = kd_rotr(a, 2) ^ kd_rotr(a, 13) ^ kd_rotr(a, 22);
        uint32_t maj = (a & b) ^ (a & c) ^ (b & c);
        uint32_t temp2 = s0 + maj;
        h = g;
        g = f;
        f = e;
        e = d + temp1;
        d = c;
        c = b;
        b = a;
        a = temp1 + temp2;
    }
    ctx->state[0] += a;
    ctx->state[1] += b;
    ctx->state[2] += c;
    ctx->state[3] += d;
    ctx->state[4] += e;
    ctx->state[5] += f;
    ctx->state[6] += g;
    ctx->state[7] += h;
}

static void kd_sha256_init(kd_sha256 *ctx) {
    ctx->state[0] = 0x6a09e667u;
    ctx->state[1] = 0xbb67ae85u;
    ctx->state[2] = 0x3c6ef372u;
    ctx->state[3] = 0xa54ff53au;
    ctx->state[4] = 0x510e527fu;
    ctx->state[5] = 0x9b05688cu;
    ctx->state[6] = 0x1f83d9abu;
    ctx->state[7] = 0x5be0cd19u;
    ctx->total = 0;
    ctx->fill = 0;
}

static void kd_sha256_update(kd_sha256 *ctx, const uint8_t *data, size_t len) {
    ctx->total += len;
    while (len > 0) {
        size_t need = 64 - ctx->fill;
        size_t take = len < need ? len : need;
        memcpy(ctx->block + ctx->fill, data, take);
        ctx->fill += take;
        data += take;
        len -= take;
        if (ctx->fill == 64) {
            kd_sha_block(ctx, ctx->block);
            ctx->fill = 0;
        }
    }
}

static void kd_sha256_final(kd_sha256 *ctx, uint8_t out[32]) {
    uint64_t total = ctx->total;
    uint8_t pad = 0x80;
    kd_sha256_update(ctx, &pad, 1);
    ctx->total = total;
    uint8_t zero = 0;
    while (ctx->fill != 56) {
        kd_sha256_update(ctx, &zero, 1);
        ctx->total = total;
    }
    /* SHA-2 appends the message length in bits, not bytes. */
    uint64_t bits = total << 3;
    uint8_t length[8];
    for (unsigned i = 0; i < 8; i++) {
        length[7 - i] = (uint8_t)(bits >> (i * 8));
    }
    kd_sha256_update(ctx, length, 8);
    for (unsigned i = 0; i < 8; i++) {
        out[i * 4] = (uint8_t)(ctx->state[i] >> 24);
        out[i * 4 + 1] = (uint8_t)(ctx->state[i] >> 16);
        out[i * 4 + 2] = (uint8_t)(ctx->state[i] >> 8);
        out[i * 4 + 3] = (uint8_t)(ctx->state[i]);
    }
}

static void kd_sha256_hex(const uint8_t *data, size_t len, char out[65]) {
    kd_sha256 ctx;
    uint8_t digest[32];
    kd_sha256_init(&ctx);
    kd_sha256_update(&ctx, data, len);
    kd_sha256_final(&ctx, digest);
    for (unsigned i = 0; i < 32; i++) {
        snprintf(out + i * 2, 3, "%02x", digest[i]);
    }
    out[64] = '\0';
}

/* ------------------------------------------------------------------ */
/* base64                                                               */
/* ------------------------------------------------------------------ */

static int kd_base64_decode(const char *text, uint8_t **out, size_t *out_len) {
    size_t len = strlen(text);
    uint8_t *data = (uint8_t *)malloc(len + 1);
    if (data == NULL) {
        return -1;
    }
    size_t used = 0;
    int quartet[4] = {0, 0, 0, 0};
    int count = 0;
    for (size_t i = 0; i < len; i++) {
        char ch = text[i];
        if (ch == '=' || ch == '\n' || ch == '\r' || ch == ' ') {
            continue;
        }
        int value;
        if (ch >= 'A' && ch <= 'Z') {
            value = ch - 'A';
        } else if (ch >= 'a' && ch <= 'z') {
            value = ch - 'a' + 26;
        } else if (ch >= '0' && ch <= '9') {
            value = ch - '0' + 52;
        } else if (ch == '+') {
            value = 62;
        } else if (ch == '/') {
            value = 63;
        } else {
            free(data);
            return -1;
        }
        quartet[count++] = value;
        if (count == 4) {
            data[used++] = (uint8_t)((quartet[0] << 2) | (quartet[1] >> 4));
            data[used++] = (uint8_t)(((quartet[1] & 0x0f) << 4) | (quartet[2] >> 2));
            data[used++] = (uint8_t)(((quartet[2] & 0x03) << 6) | quartet[3]);
            count = 0;
        }
    }
    if (count == 2) {
        data[used++] = (uint8_t)((quartet[0] << 2) | (quartet[1] >> 4));
    } else if (count == 3) {
        data[used++] = (uint8_t)((quartet[0] << 2) | (quartet[1] >> 4));
        data[used++] = (uint8_t)(((quartet[1] & 0x0f) << 4) | (quartet[2] >> 2));
    }
    *out = data;
    *out_len = used;
    return 0;
}

/* ------------------------------------------------------------------ */
/* a JSON substring scanner                                             */
/*                                                                      */
/* The corpus and `kd_list`'s page are machine-generated and small, so a  */
/* targeted scanner beats a full DOM: it isolates one object/case and     */
/* reads the flat fields the contract names.                             */
/* ------------------------------------------------------------------ */

static const char *kd_skip_ws(const char *p) {
    while (*p == ' ' || *p == '\t' || *p == '\r' || *p == '\n') {
        p++;
    }
    return p;
}

static void kd_utf8_write(const char **io, uint32_t code, char *out, size_t cap, size_t *used) {
    if (code < 0x80) {
        if (*used + 1 < cap) {
            out[(*used)++] = (char)code;
        }
    } else if (code < 0x800) {
        if (*used + 2 < cap) {
            out[(*used)++] = (char)(0xc0 | (code >> 6));
            out[(*used)++] = (char)(0x80 | (code & 0x3f));
        }
    } else {
        if (*used + 3 < cap) {
            out[(*used)++] = (char)(0xe0 | (code >> 12));
            out[(*used)++] = (char)(0x80 | ((code >> 6) & 0x3f));
            out[(*used)++] = (char)(0x80 | (code & 0x3f));
        }
    }
    (void)io;
}

/* Parse a JSON string body into `out`; returns the pointer after the closing
 * quote, or NULL when the input is not a string. */
static const char *kd_json_string(const char *p, char *out, size_t cap) {
    if (*p != '"') {
        return NULL;
    }
    p++;
    size_t used = 0;
    while (*p != '\0') {
        char ch = *p++;
        if (ch == '"') {
            break;
        }
        if (ch == '\\') {
            char esc = *p++;
            switch (esc) {
                case 'n': ch = '\n'; break;
                case 'r': ch = '\r'; break;
                case 't': ch = '\t'; break;
                case 'b': ch = '\b'; break;
                case 'f': ch = '\f'; break;
                case 'u': {
                    uint32_t code = 0;
                    for (unsigned i = 0; i < 4 && *p != '\0'; i++) {
                        code <<= 4;
                        char digit = *p++;
                        if (digit >= '0' && digit <= '9') {
                            code |= (uint32_t)(digit - '0');
                        } else if (digit >= 'a' && digit <= 'f') {
                            code |= (uint32_t)(digit - 'a' + 10);
                        } else if (digit >= 'A' && digit <= 'F') {
                            code |= (uint32_t)(digit - 'A' + 10);
                        }
                    }
                    kd_utf8_write(NULL, code, out, cap, &used);
                    continue;
                }
                default: ch = esc; break;
            }
        }
        if (used + 1 < cap) {
            out[used++] = ch;
        }
    }
    out[used] = '\0';
    return p;
}

static int kd_json_field_str(const char *obj, const char *key, char *out, size_t cap) {
    char needle[96];
    snprintf(needle, sizeof(needle), "\"%s\"", key);
    const char *p = strstr(obj, needle);
    if (p == NULL) {
        return 0;
    }
    p += strlen(needle);
    p = kd_skip_ws(p);
    if (*p != ':') {
        return 0;
    }
    p = kd_skip_ws(p + 1);
    if (*p == '"') {
        return kd_json_string(p, out, cap) != NULL ? 1 : 0;
    }
    return 0;
}

static int kd_json_field_num(const char *obj, const char *key, long long *out) {
    char needle[96];
    snprintf(needle, sizeof(needle), "\"%s\"", key);
    const char *p = strstr(obj, needle);
    if (p == NULL) {
        return 0;
    }
    p += strlen(needle);
    p = kd_skip_ws(p);
    if (*p != ':') {
        return 0;
    }
    p = kd_skip_ws(p + 1);
    if (*p != '-' && (*p < '0' || *p > '9')) {
        return 0;
    }
    *out = strtoll(p, NULL, 10);
    return 1;
}

/* All strings of a flat array field such as `expected_paths`. */
static int kd_json_field_strs(const char *obj, const char *key, char paths[][KD_TEXT],
                              int max, int *count) {
    char needle[96];
    snprintf(needle, sizeof(needle), "\"%s\"", key);
    const char *p = strstr(obj, needle);
    if (p == NULL) {
        return 0;
    }
    p += strlen(needle);
    p = kd_skip_ws(p);
    if (*p != ':') {
        return 0;
    }
    p = kd_skip_ws(p + 1);
    if (*p != '[') {
        return 0;
    }
    p++;
    int used = 0;
    while (*p != '\0') {
        p = kd_skip_ws(p);
        if (*p == ']') {
            break;
        }
        if (*p == '"') {
            char item[KD_TEXT];
            p = kd_json_string(p, item, sizeof(item));
            if (p == NULL) {
                return 0;
            }
            if (used < max) {
                memcpy(paths[used], item, strlen(item) + 1);
                used++;
            }
        } else if (*p == ',') {
            p++;
        } else {
            return 0;
        }
    }
    *count = used;
    return 1;
}

/* Walk the `cases` array: each call returns the next object's [start,end). */
typedef struct {
    const char *p;
} kd_cases_iter;

static const char *kd_cases_begin(const char *json) {
    const char *p = strstr(json, "\"cases\"");
    if (p == NULL) {
        return NULL;
    }
    p = kd_skip_ws(p + 7);
    if (*p != ':') {
        return NULL;
    }
    p = kd_skip_ws(p + 1);
    return (*p == '[') ? p + 1 : NULL;
}

static int kd_cases_next(kd_cases_iter *iter, const char **start, const char **end) {
    const char *p = kd_skip_ws(iter->p);
    if (*p == ',') {
        p = kd_skip_ws(p + 1);
    }
    if (*p == ']' || *p == '\0') {
        return 0;
    }
    if (*p != '{') {
        return 0;
    }
    const char *begin = p;
    unsigned depth = 0;
    int in_string = 0;
    int escaped = 0;
    while (*p != '\0') {
        char ch = *p;
        if (in_string) {
            if (escaped) {
                escaped = 0;
            } else if (ch == '\\') {
                escaped = 1;
            } else if (ch == '"') {
                in_string = 0;
            }
        } else if (ch == '"') {
            in_string = 1;
        } else if (ch == '{') {
            depth++;
        } else if (ch == '}') {
            depth--;
            if (depth == 0) {
                p++;
                break;
            }
        }
        p++;
    }
    iter->p = p;
    *start = begin;
    *end = p;
    return 1;
}

/* Paths of a `kd_list` page (`{"items":[{"path":...}]}`) in order. */
static int kd_page_paths(const char *json, char paths[][KD_TEXT], int max, int *count) {
    const char *p = strstr(json, "\"items\"");
    if (p == NULL) {
        *count = 0;
        return 0;
    }
    p = kd_skip_ws(p + 7);
    if (*p != ':') {
        return 0;
    }
    p = kd_skip_ws(p + 1);
    if (*p != '[') {
        return 0;
    }
    p++;
    int used = 0;
    while (*p != '\0') {
        p = kd_skip_ws(p);
        if (*p == ']') {
            break;
        }
        if (*p == '{') {
            const char *obj_end = p;
            unsigned depth = 0;
            int in_string = 0;
            for (; *obj_end != '\0'; obj_end++) {
                char ch = *obj_end;
                if (in_string) {
                    if (ch == '\\') {
                        obj_end++;
                    } else if (ch == '"') {
                        in_string = 0;
                    }
                } else if (ch == '"') {
                    in_string = 1;
                } else if (ch == '{') {
                    depth++;
                } else if (ch == '}') {
                    depth--;
                    if (depth == 0) {
                        obj_end++;
                        break;
                    }
                }
            }
            char item[KD_TEXT];
            if (kd_json_field_str(p, "path", item, sizeof(item))) {
                if (used < max) {
                    memcpy(paths[used], item, strlen(item) + 1);
                    used++;
                }
            }
            p = obj_end;
        } else if (*p == ',') {
            p++;
        } else {
            break;
        }
    }
    *count = used;
    return 1;
}

/* ------------------------------------------------------------------ */
/* loopback HTTP client for the fixture's control channel               */
/* ------------------------------------------------------------------ */

typedef struct {
    int status;
    uint8_t *body;
    size_t len;
} kd_http;

static void kd_http_free(kd_http *res) {
    free(res->body);
    res->body = NULL;
    res->len = 0;
}

static int kd_http_connect(const char *base, char *host, size_t host_cap, int *port) {
    const char *prefix = "http://";
    if (strncmp(base, prefix, strlen(prefix)) != 0) {
        return -1;
    }
    const char *p = base + strlen(prefix);
    const char *slash = strchr(p, '/');
    const char *stop = slash != NULL ? slash : p + strlen(p);
    const char *colon = memchr(p, ':', (size_t)(stop - p));
    if (colon == NULL) {
        return -1;
    }
    size_t host_len = (size_t)(colon - p);
    if (host_len + 1 > host_cap) {
        return -1;
    }
    memcpy(host, p, host_len);
    host[host_len] = '\0';
    *port = atoi(colon + 1);
    return 0;
}

static int kd_http_post(const char *base, const char *route, const char *body, size_t body_len,
                        kd_http *out) {
    char host[128];
    int port = 0;
    out->status = 0;
    out->body = NULL;
    out->len = 0;
    if (kd_http_connect(base, host, sizeof(host), &port) != 0) {
        return -1;
    }
#ifdef _WIN32
    static int wsa_ready = 0;
    if (!wsa_ready) {
        WSADATA data;
        WSAStartup(MAKEWORD(2, 2), &data);
        wsa_ready = 1;
    }
#endif
    struct addrinfo hints;
    struct addrinfo *found = NULL;
    char port_text[8];
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_STREAM;
    snprintf(port_text, sizeof(port_text), "%d", port);
    if (getaddrinfo(host, port_text, &hints, &found) != 0) {
        return -1;
    }
    int sock = (int)socket(found->ai_family, found->ai_socktype, found->ai_protocol);
    if (sock < 0) {
        freeaddrinfo(found);
        return -1;
    }
#ifdef _WIN32
    int timeout_ms = 30000;
    setsockopt(sock, SOL_SOCKET, SO_RCVTIMEO, (const char *)&timeout_ms, sizeof(timeout_ms));
    setsockopt(sock, SOL_SOCKET, SO_SNDTIMEO, (const char *)&timeout_ms, sizeof(timeout_ms));
    int connect_len = (int)found->ai_addrlen;
#else
    struct timeval timeout;
    timeout.tv_sec = 30;
    timeout.tv_usec = 0;
    setsockopt(sock, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof(timeout));
    setsockopt(sock, SOL_SOCKET, SO_SNDTIMEO, &timeout, sizeof(timeout));
    socklen_t connect_len = found->ai_addrlen;
#endif
    int connected = connect(sock, found->ai_addr, connect_len);
    freeaddrinfo(found);
    if (connected != 0) {
#ifdef _WIN32
        closesocket(sock);
#else
        close(sock);
#endif
        return -1;
    }
    char header[512];
    int header_len = snprintf(header, sizeof(header),
                              "POST %s HTTP/1.1\r\nHost: %s:%d\r\nContent-Type: "
                              "application/octet-stream\r\nContent-Length: %llu\r\nConnection: "
                              "close\r\n\r\n",
                              route, host, port, (unsigned long long)body_len);
    size_t sent = 0;
    while (sent < (size_t)header_len) {
#ifdef _WIN32
        int step = send(sock, header + sent, header_len - (int)sent, 0);
#else
        int step = (int)send(sock, header + sent, (size_t)header_len - sent, 0);
#endif
        if (step <= 0) {
            goto fail;
        }
        sent += (size_t)step;
    }
    sent = 0;
    while (sent < body_len) {
#ifdef _WIN32
        int step = send(sock, body + sent, (int)(body_len - sent), 0);
#else
        int step = (int)send(sock, body + sent, body_len - sent, 0);
#endif
        if (step <= 0) {
            goto fail;
        }
        sent += (size_t)step;
    }
    {
        size_t cap = 4096;
        size_t used = 0;
        uint8_t *raw = (uint8_t *)malloc(cap);
        if (raw == NULL) {
            goto fail;
        }
        for (;;) {
            if (used + 1024 > cap) {
                cap *= 2;
                uint8_t *grown = (uint8_t *)realloc(raw, cap);
                if (grown == NULL) {
                    free(raw);
                    goto fail;
                }
                raw = grown;
            }
#ifdef _WIN32
            int got = recv(sock, raw + used, (int)(cap - used), 0);
#else
            int got = (int)recv(sock, raw + used, cap - used, 0);
#endif
            if (got <= 0) {
                break;
            }
            used += (size_t)got;
        }
#ifdef _WIN32
        closesocket(sock);
#else
        close(sock);
#endif
        /* split headers and body; the fixture always sends Content-Length */
        size_t split = 0;
        for (size_t i = 0; i + 3 < used; i++) {
            if (raw[i] == '\r' && raw[i + 1] == '\n' && raw[i + 2] == '\r' && raw[i + 3] == '\n') {
                split = i + 4;
                break;
            }
        }
        if (split == 0) {
            free(raw);
            return -1;
        }
        const char *status_line = (const char *)raw;
        out->status = atoi(status_line + 9);
        out->len = used - split;
        out->body = (uint8_t *)malloc(out->len + 1);
        if (out->body == NULL) {
            free(raw);
            return -1;
        }
        memcpy(out->body, raw + split, out->len);
        out->body[out->len] = '\0';
        free(raw);
        return 0;
    }
fail:
#ifdef _WIN32
    closesocket(sock);
#else
    close(sock);
#endif
    return -1;
}

/* ------------------------------------------------------------------ */
/* the report document                                                  */
/* ------------------------------------------------------------------ */

typedef struct {
    const char *language;
    const char *platform;
    const char *wrapper_version;
    const char *core_version;
    struct {
        char id[64];
        char status[8];
        char detail[KD_TEXT];
        char code[32];
        int has_code;
    } cases[KD_MAX_CASES];
    int case_count;
    struct {
        char path[KD_TEXT];
        char hex[65];
    } hashes[KD_MAX_HASHES];
    int hash_count;
    char list_order[KD_MAX_PATHS][KD_TEXT];
    int list_count;
    struct {
        char name[32];
        char text[KD_TEXT];
    } messages[16];
    int message_count;
} kd_report;

static void kd_json_escape(const char *text, char *out, size_t cap) {
    size_t used = 0;
    for (; *text != '\0' && used + 2 < cap; text++) {
        char ch = *text;
        if (ch == '"' || ch == '\\') {
            out[used++] = '\\';
            out[used++] = ch;
        } else if (ch == '\n') {
            out[used++] = '\\';
            out[used++] = 'n';
        } else if (ch == '\r') {
            out[used++] = '\\';
            out[used++] = 'r';
        } else if (ch == '\t') {
            out[used++] = '\\';
            out[used++] = 't';
        } else if ((unsigned char)ch < 0x20) {
            used += (size_t)snprintf(out + used, cap - used, "\\u%04x", (unsigned)(unsigned char)ch);
        } else {
            out[used++] = ch;
        }
    }
    out[used] = '\0';
}

static void kd_report_add(kd_report *rep, const char *id, const char *status, const char *detail,
                          const char *code) {
    if (rep->case_count >= KD_MAX_CASES) {
        return;
    }
    int at = rep->case_count++;
    snprintf(rep->cases[at].id, sizeof(rep->cases[at].id), "%s", id);
    snprintf(rep->cases[at].status, sizeof(rep->cases[at].status), "%s", status);
    snprintf(rep->cases[at].detail, sizeof(rep->cases[at].detail), "%s", detail);
    if (code != NULL && code[0] != '\0') {
        snprintf(rep->cases[at].code, sizeof(rep->cases[at].code), "%s", code);
        rep->cases[at].has_code = 1;
    }
}

static void kd_report_hash(kd_report *rep, const char *path, const char *hex) {
    for (int i = 0; i < rep->hash_count; i++) {
        if (strcmp(rep->hashes[i].path, path) == 0) {
            snprintf(rep->hashes[i].hex, sizeof(rep->hashes[i].hex), "%s", hex);
            return;
        }
    }
    if (rep->hash_count >= KD_MAX_HASHES) {
        return;
    }
    snprintf(rep->hashes[rep->hash_count].path, sizeof(rep->hashes[0].path), "%s", path);
    snprintf(rep->hashes[rep->hash_count].hex, sizeof(rep->hashes[0].hex), "%s", hex);
    rep->hash_count++;
}

static int kd_report_write(const kd_report *rep, const char *path) {
    char *json = (char *)malloc(65536);
    if (json == NULL) {
        return -1;
    }
    size_t used = 0;
    char escaped[KD_TEXT * 2];
#define KD_EMIT(...)                                                          \
    do {                                                                      \
        if (used < 65000) {                                                   \
            used += (size_t)snprintf(json + used, 65536 - used, __VA_ARGS__); \
        }                                                                     \
    } while (0)
    KD_EMIT("{\n  \"schema\": 1,\n  \"platform\": \"%s\",\n  \"language\": \"%s\",\n",
            rep->platform, rep->language);
    KD_EMIT("  \"wrapper_version\": \"%s\",\n  \"core_version\": \"%s\",\n", rep->wrapper_version,
            rep->core_version);
    KD_EMIT("  \"cases\": [\n");
    for (int i = 0; i < rep->case_count; i++) {
        kd_json_escape(rep->cases[i].detail, escaped, sizeof(escaped));
        KD_EMIT("    {\"id\": \"%s\", \"status\": \"%s\", \"detail\": \"%s\"%s%s%s}%s\n",
                rep->cases[i].id, rep->cases[i].status, escaped,
                rep->cases[i].has_code ? ", \"code\": \"" : "",
                rep->cases[i].has_code ? rep->cases[i].code : "",
                rep->cases[i].has_code ? "\"" : "",
                i + 1 < rep->case_count ? "," : "");
    }
    KD_EMIT("  ],\n  \"hashes\": {\n");
    for (int i = 0; i < rep->hash_count; i++) {
        KD_EMIT("    \"%s\": \"%s\"%s\n", rep->hashes[i].path, rep->hashes[i].hex,
                i + 1 < rep->hash_count ? "," : "");
    }
    KD_EMIT("  },\n  \"list_order\": [");
    for (int i = 0; i < rep->list_count; i++) {
        KD_EMIT("%s\"%s\"", i > 0 ? ", " : "", rep->list_order[i]);
    }
    KD_EMIT("],\n  \"error_codes\": {\n");
    for (int i = 0; i < rep->message_count; i++) {
        kd_json_escape(rep->messages[i].text, escaped, sizeof(escaped));
        KD_EMIT("    \"%s\": \"%s\"%s\n", rep->messages[i].name, escaped,
                i + 1 < rep->message_count ? "," : "");
    }
    KD_EMIT("  }\n}\n");
#undef KD_EMIT
    int rc = kd_write_file(path, json, used);
    free(json);
    return rc;
}

/* ------------------------------------------------------------------ */
/* fixture control                                                      */
/* ------------------------------------------------------------------ */

typedef struct {
    kd_api *api;
    const char *dav;
    const char *control;
    const char *base_dir;
    const char *case_list;
    kd_report *report;
    char detail[KD_TEXT];
    char code[32];
} kd_env;

static int kd_ctl(kd_env *env, const char *route, const char *body, size_t body_len, kd_http *out) {
    return kd_http_post(env->control, route, body != NULL ? body : "", body_len, out);
}

static int kd_ctl_simple(kd_env *env, const char *route) {
    kd_http res;
    int rc = kd_ctl(env, route, NULL, 0, &res);
    int ok = rc == 0 && res.status == 200;
    kd_http_free(&res);
    return ok ? 0 : -1;
}

static int kd_ctl_online(kd_env *env) {
    return kd_ctl_simple(env, "/online");
}

static int kd_ctl_offline(kd_env *env) {
    return kd_ctl_simple(env, "/offline");
}

static int kd_ctl_reset(kd_env *env) {
    return kd_ctl_simple(env, "/reset");
}

/* Returns 1 when the object exists; bytes are owned by the caller. */
static int kd_remote_bytes(kd_env *env, const char *path, uint8_t **out, size_t *out_len) {
    kd_http res;
    if (kd_ctl(env, "/bytes", path, strlen(path), &res) != 0) {
        return 0;
    }
    if (res.status != 200) {
        kd_http_free(&res);
        return 0;
    }
    *out = res.body;
    *out_len = res.len;
    return 1;
}

static int kd_remote_equals(kd_env *env, const char *path, const uint8_t *data, size_t len) {
    uint8_t *remote = NULL;
    size_t remote_len = 0;
    if (!kd_remote_bytes(env, path, &remote, &remote_len)) {
        return 0;
    }
    int same = remote_len == len && memcmp(remote, data, len) == 0;
    free(remote);
    return same;
}

/* Async native sync is queued to a worker: press "sync now" until the remote
 * side (or the queue) reaches the expected state. */
static int kd_wait_remote(kd_env *env, kd_client *client, kd_provider *provider, const char *path,
                          const uint8_t *data, size_t len, double timeout_s) {
    double deadline = kd_now_s() + timeout_s;
    while (kd_now_s() < deadline) {
        if (env->api->sync(client, provider, NULL) != KD_OK) {
            return 0;
        }
        if (kd_remote_equals(env, path, data, len)) {
            return 1;
        }
        kd_sleep_ms(200);
    }
    return 0;
}

static int kd_wait_queue_zero(kd_env *env, kd_client *client, double timeout_s) {
    double deadline = kd_now_s() + timeout_s;
    while (kd_now_s() < deadline) {
        uint32_t pending = 0;
        uint64_t oldest = 0;
        if (env->api->queue_stats(client, &pending, &oldest) == KD_OK && pending == 0) {
            return 1;
        }
        kd_sleep_ms(200);
    }
    return 0;
}

static int kd_remote_exists(kd_env *env, const char *path) {
    kd_http res;
    int exists = 0;
    if (kd_ctl(env, "/etag", path, strlen(path), &res) == 0) {
        exists = res.status == 200;
    }
    kd_http_free(&res);
    return exists;
}

static int kd_wait_remote_absent(kd_env *env, kd_client *client, kd_provider *provider,
                                 const char *path, double timeout_s) {
    double deadline = kd_now_s() + timeout_s;
    while (kd_now_s() < deadline) {
        if (env->api->sync(client, provider, NULL) != KD_OK) {
            return 0;
        }
        if (!kd_remote_exists(env, path)) {
            return 1;
        }
        kd_sleep_ms(200);
    }
    return 0;
}

static kd_result kd_sync_restore(kd_env *env, kd_client *client, kd_provider *provider) {
    kd_sync_options options;
    options.restore_probe = true;
    return env->api->sync(client, provider, &options);
}

/* Defined below; declared here because the wait loop above it uses it. */
static kd_result kd_get_exact(kd_env *env, kd_client *client, kd_provider *provider,
                              const char *path, uint8_t **out, size_t *out_len);

/* Press "sync now" until a local read returns exactly `want`. */
static int kd_wait_get(kd_env *env, kd_client *client, kd_provider *provider, const char *path,
                       const uint8_t *want, size_t want_len, double timeout_s) {
    double deadline = kd_now_s() + timeout_s;
    while (kd_now_s() < deadline) {
        if (env->api->sync(client, provider, NULL) != KD_OK) {
            return 0;
        }
        uint8_t *got = NULL;
        size_t got_len = 0;
        kd_result code = kd_get_exact(env, client, provider, path, &got, &got_len);
        int same = code == KD_OK && got_len == want_len && memcmp(got, want, want_len) == 0;
        free(got);
        if (same) {
            return 1;
        }
        kd_sleep_ms(200);
    }
    return 0;
}

static const char *kd_error_name(kd_result code) {
    switch (code) {
        case KD_OK: return "KD_OK";
        case KD_E_INVALID_ARG: return "KD_E_INVALID_ARG";
        case KD_E_BUFFER_TOO_SMALL: return "KD_E_BUFFER_TOO_SMALL";
        case KD_E_NOT_FOUND: return "KD_E_NOT_FOUND";
        case KD_E_PROVIDER_UNAVAILABLE: return "KD_E_PROVIDER_UNAVAILABLE";
        case KD_E_AUTH_REQUIRED: return "KD_E_AUTH_REQUIRED";
        case KD_E_NETWORK: return "KD_E_NETWORK";
        case KD_E_STALE: return "KD_E_STALE";
        case KD_E_VAULT: return "KD_E_VAULT";
        case KD_E_QUEUE_FULL: return "KD_E_QUEUE_FULL";
        case KD_E_STORAGE: return "KD_E_STORAGE";
        case KD_E_UNSUPPORTED: return "KD_E_UNSUPPORTED";
        case KD_E_INTERNAL: return "KD_E_INTERNAL";
        default: return "KD_E_UNKNOWN";
    }
}

static void kd_set_code(kd_env *env, kd_result code) {
    snprintf(env->code, sizeof(env->code), "%s", kd_error_name(code));
}

/* Record the stable `kd_error_message` text under its `KD_*` name. */
static void kd_record_message(kd_report *rep, kd_result code, const char *text) {
    const char *name = kd_error_name(code);
    for (int i = 0; i < rep->message_count; i++) {
        if (strcmp(rep->messages[i].name, name) == 0) {
            snprintf(rep->messages[i].text, sizeof(rep->messages[0].text), "%s", text);
            return;
        }
    }
    if (rep->message_count >= 16) {
        return;
    }
    snprintf(rep->messages[rep->message_count].name, sizeof(rep->messages[0].name), "%s", name);
    snprintf(rep->messages[rep->message_count].text, sizeof(rep->messages[0].text), "%s", text);
    rep->message_count++;
}

/* Find one flat object of the corpus `cases` array by its `id`. */
static int kd_case_object(kd_env *env, const char *id, char *out, size_t cap) {
    kd_cases_iter iter = {kd_cases_begin(env->case_list)};
    const char *start = NULL;
    const char *end = NULL;
    while (kd_cases_next(&iter, &start, &end)) {
        size_t len = (size_t)(end - start);
        if (len >= 8192) {
            len = 8191;
        }
        char object[8192];
        memcpy(object, start, len);
        object[len] = '\0';
        char got[64];
        if (!kd_json_field_str(object, "id", got, sizeof(got))) {
            continue;
        }
        if (strcmp(got, id) == 0) {
            if (cap > len) {
                memcpy(out, object, len + 1);
            } else if (cap > 0) {
                memcpy(out, object, cap - 1);
                out[cap - 1] = '\0';
            }
            return 1;
        }
    }
    return 0;
}

static int kd_contains_text(const uint8_t *hay, size_t len, const char *needle) {
    size_t nlen = strlen(needle);
    if (nlen == 0 || len < nlen) {
        return 0;
    }
    for (size_t i = 0; i + nlen <= len; i++) {
        if (memcmp(hay + i, needle, nlen) == 0) {
            return 1;
        }
    }
    return 0;
}

/* ------------------------------------------------------------------ */
/* session plumbing                                                     */
/* ------------------------------------------------------------------ */

static void kd_scratch(kd_env *env, const char *name, char out[KD_PATH]) {
    const char *tmp = getenv("TEMP");
    if (tmp == NULL) {
        tmp = getenv("TMPDIR");
    }
    if (tmp == NULL) {
        tmp = "/tmp";
    }
#ifdef _WIN32
    int pid = (int)_getpid();
#else
    int pid = (int)getpid();
#endif
    snprintf(out, KD_PATH, "%s/KylinDriver/samples/%s/%s-%d-%d", tmp, env->report->language, name,
             (int)time(NULL), pid);
    kd_mkdirs(out);
}

static kd_result kd_new_client_dir(kd_env *env, const char *dir, kd_client **out) {
    kd_client_config config;
    memset(&config, 0, sizeof(config));
    config.data_dir = dir;
    config.interval_ms = 0;
    config.log_level = 0;
    return env->api->client_new(&config, out);
}

static kd_result kd_new_client(kd_env *env, const char *name, kd_client **out) {
    char dir[KD_PATH];
    kd_scratch(env, name, dir);
    return kd_new_client_dir(env, dir, out);
}

static kd_result kd_connect(kd_env *env, kd_client *client, const char *password,
                            kd_provider **out) {
    kd_connect_request request;
    memset(&request, 0, sizeof(request));
    request.kind = "webdav";
    request.label = "Sample DAV";
    request.endpoint = env->dav;
    request.username = KD_USER;
    request.password = password;
    (void)env;
    return env->api->provider_connect(client, &request, out);
}

static kd_result kd_connect_default(kd_env *env, kd_client *client, kd_provider **out) {
    return kd_connect(env, client, KD_PASSWORD, out);
}

/* Read one object with the two-call protocol. `cap` of (uint64_t)-1 means "ask
 * the core for the exact size first". */
static kd_result kd_get_exact(kd_env *env, kd_client *client, kd_provider *provider,
                              const char *path, uint8_t **out, size_t *out_len) {
    uint64_t needed = 0;
    kd_result code = env->api->get(client, provider, path, NULL, 0, &needed);
    if (code != KD_E_BUFFER_TOO_SMALL) {
        return code;
    }
    uint8_t *data = (uint8_t *)malloc((size_t)needed + 1);
    if (data == NULL) {
        return KD_E_INTERNAL;
    }
    uint64_t got = 0;
    code = env->api->get(client, provider, path, data, needed, &got);
    if (code != KD_OK) {
        free(data);
        return code;
    }
    data[got] = '\0';
    *out = data;
    *out_len = (size_t)got;
    return KD_OK;
}

static kd_result kd_list_paths(kd_env *env, kd_client *client, kd_provider *provider,
                               const char *prefix, char paths[][KD_TEXT], int max, int *count) {
    kd_list_page page;
    memset(&page, 0, sizeof(page));
    uint32_t needed = 0;
    kd_result code = env->api->list(client, provider, prefix, &page, NULL, 0, &needed);
    if (code != KD_E_BUFFER_TOO_SMALL) {
        return code;
    }
    char *text = (char *)malloc((size_t)needed + 1);
    if (text == NULL) {
        return KD_E_INTERNAL;
    }
    code = env->api->list(client, provider, prefix, &page, text, needed, &needed);
    if (code != KD_OK) {
        free(text);
        return code;
    }
    text[needed] = '\0';
    kd_page_paths(text, paths, max, count);
    free(text);
    return KD_OK;
}

static const char *kd_status_name(int kind) {
    switch (kind) {
        case 0: return "idle";
        case 1: return "syncing";
        case 2: return "progress";
        case 3: return "error";
        case 4: return "auth_required";
        default: return "unknown";
    }
}

#if defined(_WIN32)
static volatile long kd_status_count;
static volatile long kd_status_kinds[64];
static void kd_status_callback(void *user, const kd_status_event *event) {
    (void)user;
    if (event == NULL) {
        return;
    }
    long slot = InterlockedIncrement(&kd_status_count) - 1;
    if (slot < 64) {
        kd_status_kinds[slot] = event->kind;
    }
}
#else
static volatile int kd_status_count;
static volatile int kd_status_kinds[64];
static void kd_status_callback(void *user, const kd_status_event *event) {
    (void)user;
    if (event == NULL) {
        return;
    }
    int slot = __sync_fetch_and_add(&kd_status_count, 1);
    if (slot < 64) {
        kd_status_kinds[slot] = event->kind;
    }
}
#endif

static void kd_status_reset(void) {
    /* -1 marks an unwritten slot so a slot claimed but not yet stored can never
     * be mistaken for an idle (0) event. */
    for (int i = 0; i < 64; i++) {
        kd_status_kinds[i] = -1;
    }
#if defined(_WIN32)
    InterlockedExchange(&kd_status_count, 0);
#else
    __sync_lock_test_and_set(&kd_status_count, 0);
#endif
}

static int kd_status_seen(void) {
#if defined(_WIN32)
    return (int)InterlockedCompareExchange(&kd_status_count, 0, 0);
#else
    return (int)__sync_fetch_and_add(&kd_status_count, 0);
#endif
}

/* ------------------------------------------------------------------ */
/* corpus payloads                                                      */
/* ------------------------------------------------------------------ */

static int kd_case_payload(const char *obj, uint8_t **out, size_t *out_len) {
    char text[KD_TEXT * 2];
    if (kd_json_field_str(obj, "payload_utf8", text, sizeof(text))) {
        size_t len = strlen(text);
        uint8_t *data = (uint8_t *)malloc(len + 1);
        if (data == NULL) {
            return -1;
        }
        memcpy(data, text, len + 1);
        *out = data;
        *out_len = len;
        return 0;
    }
    char b64[KD_TEXT * 2];
    if (kd_json_field_str(obj, "payload_base64", b64, sizeof(b64))) {
        return kd_base64_decode(b64, out, out_len);
    }
    uint8_t *data = (uint8_t *)malloc(2);
    if (data == NULL) {
        return -1;
    }
    data[0] = 'x';
    data[1] = '\0';
    *out = data;
    *out_len = 1;
    return 0;
}

static void kd_record_hash(kd_report *rep, const char *path, const uint8_t *data, size_t len) {
    char hex[65];
    kd_sha256_hex(data, len, hex);
    kd_report_hash(rep, path, hex);
}

/* Put `path` and wait until the fixture holds exactly those bytes. */
static int kd_put_reach(kd_env *env, kd_client *client, kd_provider *provider, const char *path,
                        const uint8_t *data, size_t len, double timeout_s) {
    if (env->api->put(client, provider, path, data, len) != KD_OK) {
        return 0;
    }
    return kd_wait_remote(env, client, provider, path, data, len, timeout_s);
}

/* ------------------------------------------------------------------ */
/* XE cases                                                             */
/* ------------------------------------------------------------------ */

static int kd_xe01(kd_env *env) {
    uint32_t version = env->api->version();
    if (version != 0x00000100u) {
        snprintf(env->detail, sizeof(env->detail), "kd_version is 0x%08x, expected 0x00000100",
                 version);
        return 1;
    }
    if (env->api->symbols != 24) {
        snprintf(env->detail, sizeof(env->detail), "%d of 24 core symbols resolved",
                 env->api->symbols);
        return 1;
    }
    for (int code = 0; code <= 12; code++) {
        const char *message = env->api->error_message(code);
        if (message == NULL || message[0] == '\0') {
            snprintf(env->detail, sizeof(env->detail), "kd_error_message(%d) is empty", code);
            return 1;
        }
        kd_record_message(env->report, code, message);
    }
    snprintf(env->detail, sizeof(env->detail),
             "abi 0x%08x, 24 symbols, 13 error texts", version);
    return 0;
}

static int kd_xe02(kd_env *env) {
    kd_client *client = NULL;
    if (kd_new_client(env, "xe02", &client) != KD_OK || client == NULL) {
        snprintf(env->detail, sizeof(env->detail), "kd_client_new did not create a client");
        return 1;
    }
    env->api->client_free(client);
    env->api->client_free(NULL);
    kd_client *rejected = NULL;
    if (env->api->client_new(NULL, &rejected) != KD_E_INVALID_ARG) {
        snprintf(env->detail, sizeof(env->detail), "kd_client_new(null config) was not typed");
        return 1;
    }
    snprintf(env->detail, sizeof(env->detail),
             "create/free ok; null config typed; null free safe");
    return 0;
}

static int kd_xe03(kd_env *env) {
    kd_client *client = NULL;
    if (kd_new_client(env, "xe03", &client) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "kd_client_new failed");
        return 1;
    }
    uint32_t count = 0;
    int rc = 1;
    int has_webdav = 0;
    if (env->api->provider_count(client, &count) != KD_OK || count != 5) {
        snprintf(env->detail, sizeof(env->detail), "kd_provider_count is %u, expected 5",
                 (unsigned)count);
        goto done;
    }
    for (uint32_t i = 0; i < count; i++) {
        kd_provider_info info;
        memset(&info, 0, sizeof(info));
        if (env->api->provider_info_get(client, i, &info) != KD_OK) {
            snprintf(env->detail, sizeof(env->detail), "kd_provider_info_get(%u) failed",
                     (unsigned)i);
            goto done;
        }
        if (info.kind[0] == '\0' || info.label[0] == '\0' || info.display_name[0] == '\0') {
            snprintf(env->detail, sizeof(env->detail), "provider %u has an empty field",
                     (unsigned)i);
            goto done;
        }
        if (strcmp(info.kind, "webdav") == 0) {
            has_webdav = 1;
            if (!info.available) {
                snprintf(env->detail, sizeof(env->detail),
                         "webdav is compiled in but reported unavailable");
                goto done;
            }
        }
    }
    if (!has_webdav) {
        snprintf(env->detail, sizeof(env->detail), "webdav is missing from the registry");
        goto done;
    }
    snprintf(env->detail, sizeof(env->detail), "%u providers, webdav available", (unsigned)count);
    rc = 0;
done:
    env->api->client_free(client);
    return rc;
}

static int kd_xe04(kd_env *env) {
    kd_client *client = NULL;
    if (kd_new_client(env, "xe04", &client) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "kd_client_new failed");
        return 1;
    }
    kd_probe_result probe;
    memset(&probe, 0, sizeof(probe));
    int rc = 1;
    if (env->api->provider_probe(client, "webdav", &probe) != KD_OK || !probe.available) {
        snprintf(env->detail, sizeof(env->detail), "webdav probe reported unavailable: %s",
                 probe.detail);
        goto done;
    }
    kd_probe_result unknown;
    memset(&unknown, 0, sizeof(unknown));
    kd_result code = env->api->provider_probe(client, "not-a-provider", &unknown);
    if (code != KD_E_INVALID_ARG && code != KD_E_PROVIDER_UNAVAILABLE) {
        snprintf(env->detail, sizeof(env->detail),
                 "unknown provider returned %d, expected a typed error", (int)code);
        goto done;
    }
    snprintf(env->detail, sizeof(env->detail), "webdav available; unknown kind typed (%d)",
             (int)code);
    rc = 0;
done:
    env->api->client_free(client);
    return rc;
}

static int kd_xe05(kd_env *env) {
    kd_client *client = NULL;
    kd_provider *provider = NULL;
    if (kd_ctl_reset(env) != 0 || kd_new_client(env, "xe05", &client) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "setup failed");
        return 1;
    }
    int rc = 1;
    if (kd_connect_default(env, client, &provider) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "connect with the right password failed");
        goto done;
    }
    if (env->api->provider_disconnect(client, provider) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "kd_provider_disconnect failed");
        goto done;
    }
    provider = NULL;

    kd_provider *wrong = NULL;
    kd_result code = kd_connect(env, client, "wrong-password", &wrong);
    if (code != KD_E_AUTH_REQUIRED) {
        snprintf(env->detail, sizeof(env->detail), "wrong credentials returned %d, expected %d",
                 (int)code, (int)KD_E_AUTH_REQUIRED);
        goto done;
    }
    uint8_t *remote = NULL;
    size_t remote_len = 0;
    if (kd_remote_bytes(env, "notes/hello.txt", &remote, &remote_len)) {
        free(remote);
        snprintf(env->detail, sizeof(env->detail),
                 "wrong credentials still wrote to the provider");
        goto done;
    }
    if (kd_connect_default(env, client, &provider) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "reconnect after a bad attempt failed");
        goto done;
    }
    snprintf(env->detail, sizeof(env->detail),
             "verified connect/disconnect ok; wrong password typed; nothing persisted");
    rc = 0;
done:
    if (provider != NULL) {
        env->api->provider_free(provider);
    }
    env->api->client_free(client);
    return rc;
}

static void kd_op_detail(kd_env *env, const char *format, ...) {
    va_list args;
    va_start(args, format);
    vsnprintf(env->detail, sizeof(env->detail), format, args);
    va_end(args);
}

/* One storage roundtrip: put the referenced corpus payload, read it back,
 * compare bytes/remote copy and record the digest. */
static int kd_storage_case(kd_env *env, const char *put_obj, const char *get_obj) {
    kd_client *client = NULL;
    kd_provider *provider = NULL;
    uint8_t *payload = NULL;
    size_t payload_len = 0;
    uint8_t *data = NULL;
    size_t data_len = 0;
    char path[KD_TEXT];
    char expected_hash[128];
    long long expected_size = -1;
    int rc = 1;
    char client_name[KD_TEXT];
    char case_id[128];
    if (!kd_json_field_str(put_obj, "id", case_id, sizeof(case_id))) {
        snprintf(case_id, sizeof(case_id), "case");
    }
    snprintf(client_name, sizeof(client_name), "storage-%s", case_id);
    if (kd_ctl_reset(env) != 0 || kd_new_client(env, client_name, &client) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "setup failed");
        return 1;
    }
    if (kd_connect_default(env, client, &provider) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "connect failed");
        goto done;
    }
    if (kd_case_payload(put_obj, &payload, &payload_len) != 0 ||
        !kd_json_field_str(put_obj, "path", path, sizeof(path))) {
        snprintf(env->detail, sizeof(env->detail), "corpus payload is unreadable");
        goto done;
    }
    if (!kd_put_reach(env, client, provider, path, payload, payload_len, 30.0)) {
        snprintf(env->detail, sizeof(env->detail), "put never reached the provider: %s", path);
        goto done;
    }
    kd_result code = kd_get_exact(env, client, provider, path, &data, &data_len);
    if (code != KD_OK || data_len != payload_len || memcmp(data, payload, payload_len) != 0) {
        snprintf(env->detail, sizeof(env->detail), "roundtrip bytes differ for %s", path);
        goto done;
    }
    kd_json_field_str(get_obj, "sha256", expected_hash, sizeof(expected_hash));
    kd_json_field_num(get_obj, "size", &expected_size);
    char hash[65];
    kd_sha256_hex(data, data_len, hash);
    if (expected_hash[0] != '\0' && strcmp(hash, expected_hash) != 0) {
        snprintf(env->detail, sizeof(env->detail), "sha256 mismatch for %s", path);
        goto done;
    }
    if (expected_size >= 0 && (long long)data_len != expected_size) {
        snprintf(env->detail, sizeof(env->detail), "get reported %lld bytes, expected %lld",
                 (long long)data_len, (long long)expected_size);
        goto done;
    }
    if (!kd_remote_equals(env, path, payload, payload_len)) {
        snprintf(env->detail, sizeof(env->detail),
                 "provider did not store %s byte-identically", path);
        goto done;
    }
    kd_record_hash(env->report, path, data, data_len);
    kd_op_detail(env, "%s: %u bytes, sha256 ok", path, (unsigned)data_len);
    rc = 0;
done:
    free(payload);
    free(data);
    if (provider != NULL) {
        env->api->provider_free(provider);
    }
    env->api->client_free(client);
    return rc;
}

/* Write one corpus object and wait until the fixture holds its bytes. */
static int kd_put_corpus(kd_env *env, kd_client *client, kd_provider *provider, const char *id) {
    char object[8192];
    char path[KD_TEXT];
    uint8_t *data = NULL;
    size_t len = 0;
    if (!kd_case_object(env, id, object, sizeof(object)) ||
        !kd_json_field_str(object, "path", path, sizeof(path)) ||
        kd_case_payload(object, &data, &len) != 0) {
        return 0;
    }
    int ok = kd_put_reach(env, client, provider, path, data, len, 30.0);
    if (ok) {
        kd_record_hash(env->report, path, data, len);
    }
    free(data);
    return ok;
}

/* Run one corpus storage pair (put object, digest object) on a fresh fixture. */
static int kd_storage_ref(kd_env *env, const char *put_id, const char *sha_id) {
    char put_obj[8192];
    char sha_obj[8192];
    if (!kd_case_object(env, put_id, put_obj, sizeof(put_obj)) ||
        !kd_case_object(env, sha_id, sha_obj, sizeof(sha_obj))) {
        snprintf(env->detail, sizeof(env->detail), "corpus lacks %s / %s", put_id, sha_id);
        return 1;
    }
    return kd_storage_case(env, put_obj, sha_obj);
}

/* Compare a listing against the corpus case's `expected_paths`. */
static int kd_list_case_check(kd_env *env, kd_client *client, kd_provider *provider,
                              const char *case_id, char out[][KD_TEXT], int max, int *out_count) {
    char object[8192];
    char prefix[KD_TEXT];
    char want[KD_MAX_PATHS][KD_TEXT];
    int want_count = 0;
    char got[KD_MAX_PATHS][KD_TEXT];
    int got_count = 0;
    if (!kd_case_object(env, case_id, object, sizeof(object))) {
        snprintf(env->detail, sizeof(env->detail), "corpus lacks %s", case_id);
        return 0;
    }
    kd_json_field_str(object, "path", prefix, sizeof(prefix));
    kd_json_field_strs(object, "expected_paths", want, KD_MAX_PATHS, &want_count);
    if (kd_list_paths(env, client, provider, prefix, got, KD_MAX_PATHS, &got_count) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "kd_list('%s') failed", prefix);
        return 0;
    }
    if (want_count != got_count) {
        snprintf(env->detail, sizeof(env->detail), "kd_list('%s') returned %d paths, expected %d",
                 prefix, got_count, want_count);
        return 0;
    }
    for (int i = 0; i < want_count; i++) {
        if (strcmp(want[i], got[i]) != 0) {
            snprintf(env->detail, sizeof(env->detail),
                     "kd_list('%s') item %d is '%s', expected '%s'", prefix, i, got[i], want[i]);
            return 0;
        }
    }
    if (out != NULL) {
        for (int i = 0; i < got_count && i < max; i++) {
            snprintf(out[i], KD_TEXT, "%s", got[i]);
        }
    }
    if (out_count != NULL) {
        *out_count = got_count;
    }
    return 1;
}

static int kd_xe06(kd_env *env) {
    return kd_storage_ref(env, "XLANG-PUT-1", "XLANG-GET-1");
}

static int kd_xe07(kd_env *env) {
    return kd_storage_ref(env, "XLANG-PUT-2", "XLANG-GET-2");
}

static int kd_xe08(kd_env *env) {
    return kd_storage_ref(env, "XLANG-PUT-3", "XLANG-PUT-3");
}

static int kd_xe09(kd_env *env) {
    char object[8192];
    char path[KD_TEXT];
    uint8_t *payload = NULL;
    size_t payload_len = 0;
    long long size = -1;
    kd_client *client = NULL;
    kd_provider *provider = NULL;
    uint8_t *buffer = NULL;
    int rc = 1;

    if (!kd_case_object(env, "XLANG-PUT-1", object, sizeof(object)) ||
        !kd_json_field_str(object, "path", path, sizeof(path)) ||
        kd_case_payload(object, &payload, &payload_len) != 0 ||
        !kd_json_field_num(object, "size", &size)) {
        snprintf(env->detail, sizeof(env->detail), "corpus lacks XLANG-PUT-1");
        return 1;
    }
    if (kd_ctl_reset(env) != 0 || kd_new_client(env, "xe09", &client) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "setup failed");
        goto done;
    }
    if (kd_connect_default(env, client, &provider) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "connect failed");
        goto done;
    }
    if (!kd_put_reach(env, client, provider, path, payload, payload_len, 30.0)) {
        snprintf(env->detail, sizeof(env->detail), "put never reached the provider");
        goto done;
    }
    buffer = (uint8_t *)malloc((size_t)size + 16);

    uint64_t needed = 0;
    kd_result code = env->api->get(client, provider, path, NULL, 0, &needed);
    if (code != KD_E_BUFFER_TOO_SMALL || (long long)needed != size) {
        snprintf(env->detail, sizeof(env->detail),
                 "cap 0 returned %s/%llu bytes, expected BUFFER_TOO_SMALL/%lld",
                 kd_error_name(code), (unsigned long long)needed, size);
        goto done;
    }
    needed = 0;
    code = env->api->get(client, provider, path, buffer, (uint64_t)size, &needed);
    if (code != KD_OK || (long long)needed != size || memcmp(buffer, payload, (size_t)size) != 0) {
        snprintf(env->detail, sizeof(env->detail), "exact-capacity read failed");
        goto done;
    }
    needed = 0;
    code = env->api->get(client, provider, path, buffer, (uint64_t)size + 8, &needed);
    if (code != KD_OK || (long long)needed != size || memcmp(buffer, payload, (size_t)size) != 0) {
        snprintf(env->detail, sizeof(env->detail), "padded-capacity read was not byte-identical");
        goto done;
    }
    needed = 0;
    code = env->api->get(client, provider, path, buffer, (uint64_t)size - 1, &needed);
    if (code != KD_E_BUFFER_TOO_SMALL || (long long)needed != size) {
        snprintf(env->detail, sizeof(env->detail),
                 "a short buffer did not return BUFFER_TOO_SMALL with the exact length");
        goto done;
    }
    snprintf(env->detail, sizeof(env->detail), "cap 0/%lld/%lld/%lld all behaved", size, size + 8,
             size - 1);
    rc = 0;
done:
    free(buffer);
    free(payload);
    if (provider != NULL) {
        env->api->provider_free(provider);
    }
    env->api->client_free(client);
    return rc;
}

static int kd_xe10(kd_env *env) {
    kd_client *client = NULL;
    kd_provider *provider = NULL;
    char root[KD_MAX_PATHS][KD_TEXT];
    int root_count = 0;
    int rc = 1;

    if (kd_ctl_reset(env) != 0 || kd_new_client(env, "xe10", &client) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "setup failed");
        return 1;
    }
    if (kd_connect_default(env, client, &provider) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "connect failed");
        goto done;
    }
    if (!kd_put_corpus(env, client, provider, "XLANG-PUT-1") ||
        !kd_put_corpus(env, client, provider, "XLANG-PUT-2") ||
        !kd_put_corpus(env, client, provider, "XLANG-PUT-3")) {
        snprintf(env->detail, sizeof(env->detail), "corpus writes failed");
        goto done;
    }
    if (!kd_list_case_check(env, client, provider, "XLANG-LIST-1", root, KD_MAX_PATHS,
                            &root_count)) {
        goto done;
    }
    if (!kd_list_case_check(env, client, provider, "XLANG-LIST-2", NULL, KD_MAX_PATHS, NULL)) {
        goto done;
    }
    if (env->report->list_count == 0) {
        for (int i = 0; i < root_count; i++) {
            snprintf(env->report->list_order[i], KD_TEXT, "%s", root[i]);
        }
        env->report->list_count = root_count;
    }
    snprintf(env->detail, sizeof(env->detail), "root and notes listings match the corpus");
    rc = 0;
done:
    if (provider != NULL) {
        env->api->provider_free(provider);
    }
    env->api->client_free(client);
    return rc;
}

static int kd_xe11(kd_env *env) {
    char object[8192];
    char blob[KD_TEXT];
    char missing[KD_TEXT];
    kd_client *client = NULL;
    kd_provider *provider = NULL;
    char root[KD_MAX_PATHS][KD_TEXT];
    int root_count = 0;
    int rc = 1;

    if (!kd_case_object(env, "XLANG-DELETE-1", object, sizeof(object)) ||
        !kd_json_field_str(object, "path", blob, sizeof(blob)) ||
        !kd_case_object(env, "XLANG-ERR-1", object, sizeof(object)) ||
        !kd_json_field_str(object, "path", missing, sizeof(missing))) {
        snprintf(env->detail, sizeof(env->detail), "corpus lacks the delete/error paths");
        return 1;
    }
    if (kd_ctl_reset(env) != 0 || kd_new_client(env, "xe11", &client) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "setup failed");
        return 1;
    }
    if (kd_connect_default(env, client, &provider) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "connect failed");
        goto done;
    }
    if (!kd_put_corpus(env, client, provider, "XLANG-PUT-1") ||
        !kd_put_corpus(env, client, provider, "XLANG-PUT-2") ||
        !kd_put_corpus(env, client, provider, "XLANG-PUT-3")) {
        snprintf(env->detail, sizeof(env->detail), "corpus writes failed");
        goto done;
    }
    if (env->api->delete(client, provider, blob) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "kd_delete failed");
        goto done;
    }
    if (!kd_wait_remote_absent(env, client, provider, blob, 20.0)) {
        snprintf(env->detail, sizeof(env->detail), "remote delete never reached the provider");
        goto done;
    }

    uint8_t *data = NULL;
    size_t data_len = 0;
    kd_result code = kd_get_exact(env, client, provider, blob, &data, &data_len);
    free(data);
    data = NULL;
    if (code != KD_E_NOT_FOUND) {
        snprintf(env->detail, sizeof(env->detail), "get after delete returned %s, expected %s",
                 kd_error_name(code), kd_error_name(KD_E_NOT_FOUND));
        goto done;
    }
    code = kd_get_exact(env, client, provider, missing, &data, &data_len);
    free(data);
    data = NULL;
    if (code != KD_E_NOT_FOUND) {
        snprintf(env->detail, sizeof(env->detail), "get missing returned %s, expected %s",
                 kd_error_name(code), kd_error_name(KD_E_NOT_FOUND));
        goto done;
    }
    if (kd_list_paths(env, client, provider, "", root, KD_MAX_PATHS, &root_count) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "listing after delete failed");
        goto done;
    }
    for (int i = 0; i < root_count; i++) {
        if (strcmp(root[i], blob) == 0) {
            snprintf(env->detail, sizeof(env->detail), "deleted object is still listed");
            goto done;
        }
    }
    snprintf(env->detail, sizeof(env->detail),
             "delete ok; post-delete and missing reads NOT_FOUND; list clean");
    kd_set_code(env, KD_E_NOT_FOUND);
    rc = 0;
done:
    if (provider != NULL) {
        env->api->provider_free(provider);
    }
    env->api->client_free(client);
    return rc;
}

static int kd_xe12(kd_env *env) {
    char object[8192];
    char traversal[KD_TEXT];
    char empty_path[KD_TEXT];
    kd_client *client = NULL;
    kd_provider *provider = NULL;
    int rc = 1;

    if (!kd_case_object(env, "XLANG-ERR-2", object, sizeof(object)) ||
        !kd_json_field_str(object, "path", traversal, sizeof(traversal)) ||
        !kd_case_object(env, "XLANG-ERR-3", object, sizeof(object)) ||
        !kd_json_field_str(object, "path", empty_path, sizeof(empty_path))) {
        snprintf(env->detail, sizeof(env->detail), "corpus lacks the invalid-arg paths");
        return 1;
    }
    if (kd_ctl_reset(env) != 0 || kd_new_client(env, "xe12", &client) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "setup failed");
        return 1;
    }
    if (kd_connect_default(env, client, &provider) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "connect failed");
        goto done;
    }

    uint8_t *data = NULL;
    size_t data_len = 0;
    kd_result code = env->api->put(client, provider, traversal, (const uint8_t *)"x", 1);
    if (code != KD_E_INVALID_ARG) {
        snprintf(env->detail, sizeof(env->detail), "put traversal returned %s", kd_error_name(code));
        goto done;
    }
    code = kd_get_exact(env, client, provider, empty_path, &data, &data_len);
    free(data);
    data = NULL;
    if (code != KD_E_INVALID_ARG) {
        snprintf(env->detail, sizeof(env->detail), "get empty path returned %s",
                 kd_error_name(code));
        goto done;
    }
    uint64_t needed = 0;
    code = env->api->get(client, provider, "notes/hello.txt", NULL, 64, &needed);
    if (code != KD_E_INVALID_ARG) {
        snprintf(env->detail, sizeof(env->detail), "get with a null buffer returned %s",
                 kd_error_name(code));
        goto done;
    }
    code = env->api->put(NULL, provider, "notes/hello.txt", (const uint8_t *)"x", 1);
    if (code != KD_E_INVALID_ARG) {
        snprintf(env->detail, sizeof(env->detail), "put with a null client returned %s",
                 kd_error_name(code));
        goto done;
    }
    if (!kd_put_corpus(env, client, provider, "XLANG-PUT-1")) {
        snprintf(env->detail, sizeof(env->detail), "client reuse after typed errors failed");
        goto done;
    }
    snprintf(env->detail, sizeof(env->detail),
             "traversal/empty/null buffer/null client typed; client still usable");
    kd_set_code(env, KD_E_INVALID_ARG);
    rc = 0;
done:
    if (provider != NULL) {
        env->api->provider_free(provider);
    }
    env->api->client_free(client);
    return rc;
}

static int kd_xe13(kd_env *env) {
    char object[8192];
    char path[KD_TEXT];
    uint8_t *data = NULL;
    size_t data_len = 0;
    kd_client *client = NULL;
    kd_provider *provider = NULL;
    int rc = 1;

    if (!kd_case_object(env, "XLANG-PUT-1", object, sizeof(object)) ||
        !kd_json_field_str(object, "path", path, sizeof(path)) ||
        kd_case_payload(object, &data, &data_len) != 0) {
        snprintf(env->detail, sizeof(env->detail), "corpus lacks XLANG-PUT-1");
        return 1;
    }
    if (kd_ctl_reset(env) != 0 || kd_new_client(env, "xe13", &client) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "setup failed");
        goto done;
    }
    if (kd_connect_default(env, client, &provider) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "connect failed");
        goto done;
    }
    if (kd_ctl_offline(env) != 0) {
        snprintf(env->detail, sizeof(env->detail), "fixture went offline");
        goto done;
    }
    if (env->api->put(client, provider, path, data, (uint64_t)data_len) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "offline put failed");
        goto done;
    }
    uint32_t pending = 0;
    uint64_t oldest = 0;
    if (env->api->queue_stats(client, &pending, &oldest) != KD_OK || pending < 1) {
        snprintf(env->detail, sizeof(env->detail), "offline put queued %u writes, expected >= 1",
                 (unsigned)pending);
        goto done;
    }
    if (kd_ctl_online(env) != 0) {
        snprintf(env->detail, sizeof(env->detail), "fixture stayed offline");
        goto done;
    }
    if (kd_sync_restore(env, client, provider) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "kd_sync after reconnect failed");
        goto done;
    }
    if (!kd_wait_queue_zero(env, client, 30.0) ||
        !kd_remote_equals(env, path, data, data_len)) {
        snprintf(env->detail, sizeof(env->detail), "queued write never flushed to the provider");
        goto done;
    }
    kd_record_hash(env->report, path, data, data_len);
    snprintf(env->detail, sizeof(env->detail), "queued %u while offline; flushed after reconnect",
             (unsigned)pending);
    rc = 0;
done:
    free(data);
    if (provider != NULL) {
        env->api->provider_free(provider);
    }
    env->api->client_free(client);
    return rc;
}

static int kd_xe14(kd_env *env) {
    char object[8192];
    char path[KD_TEXT];
    uint8_t *data = NULL;
    size_t data_len = 0;
    kd_client *client = NULL;
    kd_provider *provider = NULL;
    int rc = 1;
    int kinds[64];
    int kind_count = 0;

    if (!kd_case_object(env, "XLANG-PUT-1", object, sizeof(object)) ||
        !kd_json_field_str(object, "path", path, sizeof(path)) ||
        kd_case_payload(object, &data, &data_len) != 0) {
        snprintf(env->detail, sizeof(env->detail), "corpus lacks XLANG-PUT-1");
        return 1;
    }
    if (kd_ctl_reset(env) != 0 || kd_new_client(env, "xe14", &client) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "setup failed");
        goto done;
    }
    if (kd_connect_default(env, client, &provider) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "connect failed");
        goto done;
    }

    kd_status_event event;
    memset(&event, 0, sizeof(event));
    if (env->api->status_last(client, &event) != KD_E_NOT_FOUND) {
        snprintf(env->detail, sizeof(env->detail),
                 "kd_status_last before events did not return NOT_FOUND");
        goto done;
    }
    if (env->api->status_subscribe(client, kd_status_callback, NULL) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "kd_status_subscribe failed");
        goto done;
    }
    (void)env->api->put(client, provider, path, data, (uint64_t)data_len);
    (void)env->api->sync(client, provider, NULL);

    double deadline = kd_now_s() + 20.0;
    while (kd_now_s() < deadline && kd_status_seen() == 0) {
        kd_sleep_ms(50);
    }
    int seen = kd_status_seen();
    if (seen <= 0) {
        snprintf(env->detail, sizeof(env->detail), "sync emitted no status events");
        goto done;
    }
    int want_idle = 0;
    int want_syncing = 0;
    kind_count = seen > 64 ? 64 : seen;
    for (int i = 0; i < kind_count; i++) {
        kinds[i] = (int)kd_status_kinds[i];
        if (kinds[i] == 0) {
            want_idle = 1;
        }
        if (kinds[i] == 1) {
            want_syncing = 1;
        }
    }
    if (!want_idle && !want_syncing) {
        snprintf(env->detail, sizeof(env->detail),
                 "sync emitted neither idle nor syncing status events");
        goto done;
    }
    memset(&event, 0, sizeof(event));
    if (env->api->status_last(client, &event) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "kd_status_last after events failed");
        goto done;
    }
    if (event.kind != 0 && event.kind != 1) {
        snprintf(env->detail, sizeof(env->detail),
                 "kd_status_last retained %s, expected a sync lifecycle event",
                 kd_status_name(event.kind));
        goto done;
    }
    if (env->api->status_unsubscribe(client) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "kd_status_unsubscribe failed");
        goto done;
    }
    int delivered = kd_status_seen();
    (void)env->api->sync(client, provider, NULL);
    kd_sleep_ms(500);
    if (kd_status_seen() != delivered) {
        snprintf(env->detail, sizeof(env->detail), "events were delivered after unsubscribe");
        goto done;
    }
    snprintf(env->detail, sizeof(env->detail),
             "idle=%d syncing=%d; unsubscribe stopped delivery at %d", want_idle, want_syncing,
             delivered);
    rc = 0;
done:
    free(data);
    if (provider != NULL) {
        env->api->provider_free(provider);
    }
    env->api->client_free(client);
    return rc;
}

static int kd_xe15(kd_env *env) {
    char object[8192];
    char path[KD_TEXT];
    uint8_t *data = NULL;
    size_t data_len = 0;
    kd_client *client = NULL;
    kd_provider *provider = NULL;
    int rc = 1;

    if (!kd_case_object(env, "XLANG-PUT-1", object, sizeof(object)) ||
        !kd_json_field_str(object, "path", path, sizeof(path)) ||
        kd_case_payload(object, &data, &data_len) != 0) {
        snprintf(env->detail, sizeof(env->detail), "corpus lacks XLANG-PUT-1");
        return 1;
    }
    if (kd_ctl_reset(env) != 0 || kd_new_client(env, "xe15", &client) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "setup failed");
        goto done;
    }
    if (kd_connect_default(env, client, &provider) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "connect failed");
        goto done;
    }
    bool enabled = true;
    if (env->api->vault_status(client, provider, &enabled) != KD_OK || enabled) {
        snprintf(env->detail, sizeof(env->detail), "vault reported enabled before enable");
        goto done;
    }
    if (env->api->vault_enable(client, provider, KD_PASSWORD) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "kd_vault_enable failed");
        goto done;
    }
    enabled = false;
    if (env->api->vault_status(client, provider, &enabled) != KD_OK || !enabled) {
        snprintf(env->detail, sizeof(env->detail), "vault did not report enabled");
        goto done;
    }
    if (env->api->put(client, provider, path, data, (uint64_t)data_len) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "put under vault failed");
        goto done;
    }
    uint8_t *remote = NULL;
    size_t remote_len = 0;
    double deadline = kd_now_s() + 30.0;
    while (kd_now_s() < deadline) {
        (void)env->api->sync(client, provider, NULL);
        if (kd_remote_bytes(env, path, &remote, &remote_len)) {
            break;
        }
        kd_sleep_ms(200);
    }
    if (remote == NULL) {
        snprintf(env->detail, sizeof(env->detail), "sealed upload never reached the provider");
        goto done;
    }
    {
        int plaintext = kd_contains_text(remote, remote_len, "KylinDriver") ||
                        (remote_len == data_len && memcmp(remote, data, data_len) == 0);
        size_t cipher_len = remote_len;
        free(remote);
        if (plaintext) {
            snprintf(env->detail, sizeof(env->detail),
                     "remote bytes are plaintext while the vault is enabled");
            goto done;
        }
        uint8_t *got = NULL;
        size_t got_len = 0;
        kd_result code = kd_get_exact(env, client, provider, path, &got, &got_len);
        int exact = code == KD_OK && got_len == data_len && memcmp(got, data, data_len) == 0;
        free(got);
        if (!exact) {
            snprintf(env->detail, sizeof(env->detail), "vault roundtrip bytes differ");
            goto done;
        }
        kd_record_hash(env->report, path, data, data_len);
        if (env->api->vault_disable(client, provider, KD_PASSWORD) != KD_OK) {
            snprintf(env->detail, sizeof(env->detail), "kd_vault_disable failed");
            goto done;
        }
        enabled = true;
        if (env->api->vault_status(client, provider, &enabled) != KD_OK || enabled) {
            snprintf(env->detail, sizeof(env->detail), "vault still reports enabled after disable");
            goto done;
        }
        if (!kd_wait_remote(env, client, provider, path, data, data_len, 30.0)) {
            snprintf(env->detail, sizeof(env->detail),
                     "disable did not restore plaintext-at-rest");
            goto done;
        }
        snprintf(env->detail, sizeof(env->detail),
                 "ciphertext %u bytes, roundtrip exact, disable restored plaintext",
                 (unsigned)cipher_len);
        rc = 0;
    }
done:
    free(data);
    if (provider != NULL) {
        env->api->provider_free(provider);
    }
    env->api->client_free(client);
    return rc;
}

static int kd_xe16(kd_env *env) {
    const char *path = "shared/notes.md";
    const uint8_t alpha[] = "alpha";
    const uint8_t beta[] = "beta";
    const uint8_t gamma[] = "gamma";
    kd_client *first = NULL;
    kd_client *second = NULL;
    kd_provider *provider_a = NULL;
    kd_provider *provider_b = NULL;
    int rc = 1;

    if (kd_ctl_reset(env) != 0 || kd_new_client(env, "xe16-a", &first) != KD_OK ||
        kd_new_client(env, "xe16-b", &second) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "setup failed");
        return 1;
    }
    if (kd_connect_default(env, first, &provider_a) != KD_OK ||
        kd_connect_default(env, second, &provider_b) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "connect failed");
        goto done;
    }
    if (env->api->put(first, provider_a, path, alpha, sizeof(alpha) - 1) != KD_OK ||
        !kd_wait_remote(env, first, provider_a, path, alpha, sizeof(alpha) - 1, 20.0)) {
        snprintf(env->detail, sizeof(env->detail), "A's upload never reached the provider");
        goto done;
    }
    if (env->api->put(second, provider_b, path, beta, sizeof(beta) - 1) != KD_OK ||
        !kd_wait_remote(env, second, provider_b, path, beta, sizeof(beta) - 1, 20.0)) {
        snprintf(env->detail, sizeof(env->detail), "B's upload never reached the provider");
        goto done;
    }
    if (!kd_wait_get(env, first, provider_a, path, beta, sizeof(beta) - 1, 20.0)) {
        snprintf(env->detail, sizeof(env->detail), "A never pulled B's newer write");
        goto done;
    }
    if (env->api->put(first, provider_a, path, gamma, sizeof(gamma) - 1) != KD_OK ||
        !kd_wait_remote(env, first, provider_a, path, gamma, sizeof(gamma) - 1, 20.0)) {
        snprintf(env->detail, sizeof(env->detail), "A's second upload never reached the provider");
        goto done;
    }
    if (!kd_wait_get(env, second, provider_b, path, gamma, sizeof(gamma) - 1, 20.0)) {
        snprintf(env->detail, sizeof(env->detail), "B never pulled A's newer write");
        goto done;
    }
    kd_record_hash(env->report, path, gamma, sizeof(gamma) - 1);
    snprintf(env->detail, sizeof(env->detail),
             "newer marker won in both directions (tie: local wins)");
    rc = 0;
done:
    if (provider_a != NULL) {
        env->api->provider_free(provider_a);
    }
    if (provider_b != NULL) {
        env->api->provider_free(provider_b);
    }
    env->api->client_free(first);
    env->api->client_free(second);
    return rc;
}

static int kd_xe17(kd_env *env) {
    char object[8192];
    char path[KD_TEXT];
    const char *queued_path = "notes/queued.txt";
    const uint8_t queued[] = "queued after restart\n";
    uint8_t *data = NULL;
    size_t data_len = 0;
    char directory[KD_PATH];
    kd_client *first = NULL;
    kd_client *second = NULL;
    kd_client *third = NULL;
    kd_provider *provider = NULL;
    int rc = 1;

    if (!kd_case_object(env, "XLANG-PUT-1", object, sizeof(object)) ||
        !kd_json_field_str(object, "path", path, sizeof(path)) ||
        kd_case_payload(object, &data, &data_len) != 0) {
        snprintf(env->detail, sizeof(env->detail), "corpus lacks XLANG-PUT-1");
        return 1;
    }
    if (kd_ctl_reset(env) != 0) {
        snprintf(env->detail, sizeof(env->detail), "fixture reset failed");
        return 1;
    }
    kd_scratch(env, "xe17", directory);
    if (kd_new_client_dir(env, directory, &first) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "first client failed");
        goto done;
    }
    if (kd_connect_default(env, first, &provider) != KD_OK ||
        env->api->put(first, provider, path, data, (uint64_t)data_len) != KD_OK ||
        !kd_wait_remote(env, first, provider, path, data, data_len, 30.0)) {
        snprintf(env->detail, sizeof(env->detail), "initial write/sync failed");
        goto done;
    }
    env->api->provider_free(provider);
    provider = NULL;
    env->api->client_free(first);
    first = NULL;

    if (kd_ctl_offline(env) != 0) {
        snprintf(env->detail, sizeof(env->detail), "fixture went offline");
        goto done;
    }
    if (kd_new_client_dir(env, directory, &second) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "second client failed");
        goto done;
    }
    if (kd_connect_default(env, second, &provider) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "offline reconnect failed");
        goto done;
    }
    uint8_t *got = NULL;
    size_t got_len = 0;
    kd_result code = kd_get_exact(env, second, provider, path, &got, &got_len);
    int exact = code == KD_OK && got_len == data_len && memcmp(got, data, data_len) == 0;
    free(got);
    if (!exact) {
        snprintf(env->detail, sizeof(env->detail),
                 "offline read after restart did not return the synced bytes");
        goto done;
    }
    if (env->api->put(second, provider, queued_path, queued, sizeof(queued) - 1) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "offline put after restart failed");
        goto done;
    }
    uint32_t pending = 0;
    uint64_t oldest = 0;
    if (env->api->queue_stats(second, &pending, &oldest) != KD_OK || pending < 1) {
        snprintf(env->detail, sizeof(env->detail), "offline put after restart did not queue");
        goto done;
    }
    env->api->provider_free(provider);
    provider = NULL;
    env->api->client_free(second);
    second = NULL;

    if (kd_ctl_online(env) != 0) {
        snprintf(env->detail, sizeof(env->detail), "fixture stayed offline");
        goto done;
    }
    if (kd_new_client_dir(env, directory, &third) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "third client failed");
        goto done;
    }
    if (kd_connect_default(env, third, &provider) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "third connect failed");
        goto done;
    }
    double deadline = kd_now_s() + 30.0;
    int drained = 0;
    while (kd_now_s() < deadline) {
        (void)env->api->sync(third, provider, NULL);
        if (env->api->queue_stats(third, &pending, &oldest) == KD_OK && pending == 0 &&
            kd_remote_equals(env, queued_path, queued, sizeof(queued) - 1)) {
            drained = 1;
            break;
        }
        kd_sleep_ms(200);
    }
    if (!drained) {
        snprintf(env->detail, sizeof(env->detail),
                 "queued write did not survive the restart and flush");
        goto done;
    }
    kd_record_hash(env->report, queued_path, queued, sizeof(queued) - 1);
    snprintf(env->detail, sizeof(env->detail),
             "offline read exact; queued write survived restart and flushed");
    rc = 0;
done:
    free(data);
    if (provider != NULL) {
        env->api->provider_free(provider);
    }
    env->api->client_free(first);
    env->api->client_free(second);
    env->api->client_free(third);
    return rc;
}

static int kd_xe18(kd_env *env) {
    kd_client *client = NULL;
    kd_provider *handle = NULL;
    kd_provider *fresh = NULL;
    int rc = 1;

    if (kd_ctl_reset(env) != 0 || kd_new_client(env, "xe18", &client) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "setup failed");
        return 1;
    }
    if (kd_connect_default(env, client, &handle) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "connect failed");
        goto done;
    }
    if (env->api->provider_disconnect(client, handle) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "kd_provider_disconnect failed");
        goto done;
    }
    handle = NULL;
    if (kd_connect_default(env, client, &fresh) != KD_OK) {
        snprintf(env->detail, sizeof(env->detail), "reconnect failed");
        goto done;
    }
    env->api->provider_free(fresh);
    fresh = NULL;
    env->api->provider_free(NULL);

    uint32_t count = 0;
    if (env->api->provider_count(client, &count) != KD_OK || count != 5) {
        snprintf(env->detail, sizeof(env->detail),
                 "provider registry count changed after handle free");
        goto done;
    }
    snprintf(env->detail, sizeof(env->detail),
             "disconnect + fresh-free + free(null) safe; client alive");
    rc = 0;
done:
    env->api->client_free(client);
    return rc;
}

static int kd_xe19(kd_env *env) {
    int recorded = 0;
    for (int code = 0; code <= 12; code++) {
        const char *first = env->api->error_message(code);
        const char *second = env->api->error_message(code);
        if (first == NULL || first[0] == '\0') {
            snprintf(env->detail, sizeof(env->detail), "kd_error_message(%d) is empty", code);
            return 1;
        }
        if (second == NULL || strcmp(first, second) != 0) {
            snprintf(env->detail, sizeof(env->detail), "kd_error_message(%d) is not stable", code);
            return 1;
        }
        kd_record_message(env->report, code, first);
        recorded++;
    }
    (void)env->api->error_message(99);
    snprintf(env->detail, sizeof(env->detail), "%d stable texts; unknown code survived",
             recorded);
    return 0;
}

/* Run this executable with the library hidden and capture its exit/stderr. */
static int kd_xe20(kd_env *env) {
    char root[KD_PATH];
    char hidden[KD_PATH];
    char capture[KD_PATH];
    char command[KD_PATH * 3];
    char saved[KD_PATH];
    int had_saved = 0;
    int rc = 1;

    kd_scratch(env, "xe20", root);
    snprintf(hidden, sizeof(hidden), "%s/lib/libkylindriver-not-there", root);
    snprintf(capture, sizeof(capture), "%s-stderr.txt", root);

    const char *current = getenv("KYLINDRIVER_LIBRARY");
    if (current != NULL && current[0] != '\0') {
        snprintf(saved, sizeof(saved), "%s", current);
        had_saved = 1;
    }
#ifdef _WIN32
    _putenv_s("KYLINDRIVER_LIBRARY", hidden);
    /* Redirect the parent's stderr so the spawned child inherits the file
     * handle; `system()` would need cmd.exe quoting that breaks on some
     * paths. */
    freopen(capture, "w", stderr);
    intptr_t status = _spawnl(_P_WAIT, g_exe, g_exe, "--probe-missing-library",
                              (char *)NULL);
    freopen("CON", "w", stderr);
    int exit_code = (int)status;
#else
    setenv("KYLINDRIVER_LIBRARY", hidden, 1);
    snprintf(command, sizeof(command), "\"%s\" --probe-missing-library > \"%s\" 2>&1", g_exe,
             capture);
    int status = system(command);
    int exit_code = (status >= 0 && WIFEXITED(status)) ? WEXITSTATUS(status) : -1;
#endif
#ifdef _WIN32
    if (had_saved) {
        _putenv_s("KYLINDRIVER_LIBRARY", saved);
    } else {
        _putenv_s("KYLINDRIVER_LIBRARY", "");
    }
#else
    if (had_saved) {
        setenv("KYLINDRIVER_LIBRARY", saved, 1);
    } else {
        unsetenv("KYLINDRIVER_LIBRARY");
    }
#endif

    size_t text_len = 0;
    char *text = kd_read_file(capture, &text_len);
    char stderr_text[KD_TEXT * 2];
    snprintf(stderr_text, sizeof(stderr_text), "%s", text != NULL ? text : "");
    free(text);

    if (exit_code != 2) {
        snprintf(env->detail, sizeof(env->detail),
                 "hiding the library exited %d, expected 2: %.200s", exit_code, stderr_text);
        goto done;
    }
    if (strstr(stderr_text, hidden) == NULL) {
        snprintf(env->detail, sizeof(env->detail),
                 "the failure message did not name the library it looked for");
        goto done;
    }
    snprintf(hidden, sizeof(hidden), "%s/lib", root);
    if (!kd_dir_empty(hidden)) {
        snprintf(env->detail, sizeof(env->detail),
                 "a missing-library process still wrote content");
        goto done;
    }
    snprintf(env->detail, sizeof(env->detail), "exit 2; message names the hidden path");
    rc = 0;
done:
    return rc;
}

/* ------------------------------------------------------------------ */
/* runner                                                               */
/* ------------------------------------------------------------------ */

static void kd_run_corpus(kd_env *env) {
    kd_client *client = NULL;
    kd_provider *provider = NULL;
    if (kd_ctl_reset(env) != 0 ||
        kd_new_client(env, "op-corpus", &client) != KD_OK ||
        kd_connect_default(env, client, &provider) != KD_OK) {
        kd_report_add(env->report, "OP-CORPUS", "fail", "op corpus setup failed", "");
        if (client != NULL) {
            env->api->client_free(client);
        }
        return;
    }

    kd_cases_iter iter = {kd_cases_begin(env->case_list)};
    const char *start = NULL;
    const char *end = NULL;
    if (iter.p == NULL) {
        kd_report_add(env->report, "OP-CORPUS", "fail", "corpus has no cases array", "");
        env->api->provider_free(provider);
        env->api->client_free(client);
        return;
    }
    while (kd_cases_next(&iter, &start, &end)) {
        char object[8192];
        size_t obj_len = (size_t)(end - start);
        char id[64];
        char op[32];
        char path[KD_TEXT];
        char expect[32];
        if (obj_len >= sizeof(object)) {
            obj_len = sizeof(object) - 1;
        }
        memcpy(object, start, obj_len);
        object[obj_len] = '\0';
        kd_json_field_str(object, "id", id, sizeof(id));
        kd_json_field_str(object, "op", op, sizeof(op));
        kd_json_field_str(object, "path", path, sizeof(path));
        expect[0] = '\0';
        kd_json_field_str(object, "expect_error", expect, sizeof(expect));

        uint8_t *payload = NULL;
        size_t payload_len = 0;
        uint8_t *data = NULL;
        size_t data_len = 0;
        char paths[KD_MAX_PATHS][KD_TEXT];
        int path_count = 0;
        kd_result code = KD_E_INTERNAL;
        long long expected_size = -1;
        char expected_hash[128];

        if (strcmp(op, "put") == 0) {
            if (kd_case_payload(object, &payload, &payload_len) != 0) {
                kd_report_add(env->report, id, "fail", "payload is unreadable", "");
                continue;
            }
            code = env->api->put(client, provider, path, payload, payload_len);
            if (code == KD_OK) {
                kd_record_hash(env->report, path, payload, payload_len);
            }
        } else if (strcmp(op, "get") == 0) {
            code = kd_get_exact(env, client, provider, path, &data, &data_len);
            if (code == KD_OK) {
                kd_json_field_str(object, "sha256", expected_hash, sizeof(expected_hash));
                if (expected_hash[0] != '\0') {
                    char hash[65];
                    kd_sha256_hex(data, data_len, hash);
                    if (strcmp(hash, expected_hash) != 0) {
                        kd_report_add(env->report, id, "fail", "get sha256 mismatch", "");
                        free(data);
                        continue;
                    }
                }
                kd_record_hash(env->report, path, data, data_len);
            }
        } else if (strcmp(op, "list") == 0) {
            code = kd_list_paths(env, client, provider, path, paths, KD_MAX_PATHS, &path_count);
            if (code == KD_OK) {
                char wanted[KD_MAX_PATHS][KD_TEXT];
                int wanted_count = 0;
                kd_json_field_strs(object, "expected_paths", wanted, KD_MAX_PATHS, &wanted_count);
                int same = wanted_count == path_count;
                for (int i = 0; same && i < path_count; i++) {
                    same = strcmp(wanted[i], paths[i]) == 0;
                }
                if (!same) {
                    kd_report_add(env->report, id, "fail", "listing order differs", "");
                    continue;
                }
                if (path[0] == '\0' && path_count > 0 && env->report->list_count == 0) {
                    for (int i = 0; i < path_count; i++) {
                        snprintf(env->report->list_order[i],
                                 sizeof(env->report->list_order[i]), "%s", paths[i]);
                    }
                    env->report->list_count = path_count;
                }
            }
        } else if (strcmp(op, "delete") == 0) {
            code = env->api->delete(client, provider, path);
        } else {
            kd_report_add(env->report, id, "fail", "unknown corpus op", "");
            continue;
        }

        if (expect[0] != '\0') {
            const char *typed = kd_error_name(code);
            if (code != KD_OK && strcmp(typed, expect) == 0) {
                kd_report_add(env->report, id, "pass", "typed error matched", typed);
            } else {
                char detail[KD_TEXT];
                snprintf(detail, sizeof(detail), "expected %s, got %s", expect, typed);
                kd_report_add(env->report, id, "fail", detail, "");
            }
        } else if (code == KD_OK) {
            kd_report_add(env->report, id, "pass", "operation matched the corpus", "");
        } else {
            kd_report_add(env->report, id, "fail", "operation failed", "");
        }

        free(payload);
        free(data);
        (void)expected_size;
        (void)payload_len;
    }

    /* Wait for the last queued write (the delete case) to reach the fixture. */
    kd_wait_queue_zero(env, client, 20.0);
    env->api->provider_free(provider);
    env->api->client_free(client);
}

static int kd_e2e_run(kd_env *env) {
    kd_run_corpus(env);

#define KD_CASE(id, fn)                                                    \
    do {                                                                   \
        env->detail[0] = '\0';                                             \
        env->code[0] = '\0';                                               \
        kd_status_reset();                                                 \
        int failed = (fn)(env);                                            \
        if (failed) {                                                      \
            kd_report_add(env->report, id, "fail", env->detail, "");       \
        } else {                                                           \
            kd_report_add(env->report, id, "pass", env->detail,             \
                          env->code[0] ? env->code : "KD_OK");             \
        }                                                                  \
    } while (0)

    KD_CASE("XE-01", kd_xe01);
    KD_CASE("XE-02", kd_xe02);
    KD_CASE("XE-03", kd_xe03);
    KD_CASE("XE-04", kd_xe04);
    KD_CASE("XE-05", kd_xe05);
    KD_CASE("XE-06", kd_xe06);
    KD_CASE("XE-07", kd_xe07);
    KD_CASE("XE-08", kd_xe08);
    KD_CASE("XE-09", kd_xe09);
    KD_CASE("XE-10", kd_xe10);
    KD_CASE("XE-11", kd_xe11);
    KD_CASE("XE-12", kd_xe12);
    KD_CASE("XE-13", kd_xe13);
    KD_CASE("XE-14", kd_xe14);
    KD_CASE("XE-15", kd_xe15);
    KD_CASE("XE-16", kd_xe16);
    KD_CASE("XE-17", kd_xe17);
    KD_CASE("XE-18", kd_xe18);
    KD_CASE("XE-19", kd_xe19);
    KD_CASE("XE-20", kd_xe20);
#undef KD_CASE
    return 0;
}

int kd_e2e_main(int argc, char **argv) {
#ifdef _WIN32
    GetModuleFileNameA(NULL, g_exe, (DWORD)sizeof(g_exe));
#else
    snprintf(g_exe, sizeof(g_exe), "%s", argv[0]);
#endif
    const char *report_arg = NULL;
    int probe_missing = 0;
    for (int i = 1; i < argc; i++) {
        if (strcmp(argv[i], "--help") == 0 || strcmp(argv[i], "-h") == 0) {
            printf("usage: %s --self-test [--report <path>]\n", argv[0]);
            printf("environment: KYLINDRIVER_E2E_STUB, KYLINDRIVER_E2E_CONTROL, "
                   "KYLINDRIVER_LIBRARY, KYLINDRIVER_CASE_LIST\n");
            return 0;
        }
        if (strcmp(argv[i], "--probe-missing-library") == 0) {
            probe_missing = 1;
        } else if (strcmp(argv[i], "--report") == 0 && i + 1 < argc) {
            report_arg = argv[++i];
        }
    }
    char searched[KD_PATH];
    kd_api api;
    memset(&api, 0, sizeof(api));
    if (api_load(&api, searched, sizeof(searched)) != 0) {
        fprintf(stderr, "cannot load the KylinDriver slice; searched: %s\n", searched);
        return 2;
    }
    if (probe_missing) {
        /* The library loaded even though XE-20 hid it; nothing else to do. */
        return 0;
    }

    const char *dav = getenv("KYLINDRIVER_E2E_STUB");
    const char *control = getenv("KYLINDRIVER_E2E_CONTROL");
    if (dav == NULL || control == NULL) {
        fprintf(stderr, "KYLINDRIVER_E2E_STUB and KYLINDRIVER_E2E_CONTROL must be set "
                        "(start test/e2e/sample_stub.py --json)\n");
        return 2;
    }
    const char *case_path = getenv("KYLINDRIVER_CASE_LIST");
    char default_case[KD_PATH];
    if (case_path == NULL) {
        snprintf(default_case, sizeof(default_case), "test/case_lists/core.json");
        case_path = default_case;
    }
    size_t case_len = 0;
    char *case_list = kd_read_file(case_path, &case_len);
    if (case_list == NULL) {
        fprintf(stderr, "cannot read the shared corpus at %s\n", case_path);
        return 2;
    }
    const char *report_path = report_arg != NULL ? report_arg : getenv("KYLINDRIVER_REPORT_PATH");
    if (report_path == NULL) {
        fprintf(stderr, "pass --report <path> or set KYLINDRIVER_REPORT_PATH\n");
        free(case_list);
        return 2;
    }

    kd_report report;
    memset(&report, 0, sizeof(report));
    report.language = getenv("KYLINDRIVER_SAMPLE_LANGUAGE");
    if (report.language == NULL) {
        report.language = "cpp";
    }
    report.platform = getenv("KYLINDRIVER_PLATFORM");
    if (report.platform == NULL) {
        report.platform = host_platform();
    }
    report.wrapper_version = getenv("KYLINDRIVER_WRAPPER_VERSION");
    if (report.wrapper_version == NULL) {
        report.wrapper_version = "0.1.0";
    }
    report.core_version = getenv("KYLINDRIVER_CORE_VERSION");
    if (report.core_version == NULL) {
        report.core_version = "unknown";
    }
    kd_env env;
    memset(&env, 0, sizeof(env));
    env.api = &api;
    env.dav = dav;
    env.control = control;
    env.case_list = case_list;
    env.report = &report;

    kd_e2e_run(&env);

    int failed = 0;
    for (int i = 0; i < report.case_count; i++) {
        if (strcmp(report.cases[i].status, "pass") != 0) {
            failed++;
        }
    }
    int rc = kd_report_write(&report, report_path);
    printf("sample %s: %d cases, %d failed -> %s\n", report.language, report.case_count, failed,
           report_path);
    free(case_list);
    return rc == 0 && failed == 0 ? 0 : 1;
}
