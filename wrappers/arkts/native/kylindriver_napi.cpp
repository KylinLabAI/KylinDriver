/*
 * OHOS NAPI shim for the KylinDriver C ABI.
 *
 * This is the HarmonyOS twin of `wrappers/node/native/kylindriver_napi.c`. The
 * JS-visible surface is identical: same exported function names, same argument
 * validation, same `{ code, ... }` result convention, same integer handles and
 * the same buffer-capacity protocol. Only the host plumbing differs:
 *
 *   - `<node_api.h>` is replaced by `<napi/native_api.h>`;
 *   - the Node addon macro is replaced by an OHOS `napi_module` registered from
 *     a library constructor;
 *   - a return value is a `Uint8Array` over an `ArrayBuffer` (ArkTS has no Node
 *     `Buffer`), and a payload may be a string, an `ArrayBuffer` or a
 *     `Uint8Array`;
 *   - `open()` accepts an optional path. With a path it `dlopen`s that library
 *     exactly like Node; without one it binds the `libkylindriver.so` the shim
 *     is linked against, which is how a packaged HAR ships both `.so` files in
 *     one `libs/arm64-v8a/` directory.
 *
 * No storage logic lives here. It converts JS values to the C types in
 * `kylindriver.h`, calls the core, and converts the results back.
 *
 * Result convention, kept uniform so the ArkTS side has one code path:
 *   every function returns an object `{ code, ... }` where `code` is a
 *   `kd_result` (0 = KD_OK) and only the documented out fields are present on
 *   success. The shim never throws for a core failure: an error code is data,
 *   and `src/errors.ets` turns it into a typed exception.
 *
 * Buffer convention (tech_design §C ABI): the callee reports the needed length
 * through `out_len` and the caller re-allocates. The loop runs here instead of
 * in ArkTS so a payload crosses the boundary once per attempt rather than twice.
 *
 * Status callbacks need care: the core invokes them from its own sync worker
 * thread, and a JS function may only be called from the thread that owns the
 * env. So the shim queues a *copy* of the event through a threadsafe function
 * and dispatches it on the event loop. `napi_create_threadsafe_function` is the
 * OHOS API this needs; the module therefore requires OHOS API 12 or newer (see
 * README "Required OHOS API level").
 */

#include <dlfcn.h>
#include <napi/native_api.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <atomic>

#include "kylindriver.h"

/*
 * `kd_provider_free` and `kd_status_last` are real `#[no_mangle]` entry points
 * in `core/local/src/ffi.rs`, but the cbindgen export list does not add them to
 * the generated header. The Node shim never needed a declaration because it
 * resolves every symbol with `dlsym`; a directly linked OHOS build does, so the
 * two signatures are repeated here exactly as `ffi.rs` declares them.
 */
extern "C" void kd_provider_free(kd_provider *provider);
extern "C" kd_result kd_status_last(kd_client *client, kd_status_event *out);

#define KD_MAX_CLIENTS 64
#define KD_MAX_PROVIDERS 512
/* First-attempt capacity for `kd_get`/`kd_list`. Sized for the local-first read
 * path (a config or note document), so one call is the common case. */
#define KD_INITIAL_GET_CAP (64u * 1024u)
#define KD_INITIAL_LIST_CAP (16u * 1024u)
/* Ceiling for one authorization URL: a provider that reports a longer one is
 * refused rather than allocated for. A listing is not capped, because the core
 * has no page to fall back on - that loop is bounded by attempts instead. */
#define KD_MAX_TEXT_BYTES (1024u * 1024u)
/* A single document this large is refused rather than retried forever: the core
 * re-runs the whole read on every attempt, so a value that grows between the
 * read and the copy would otherwise loop without end. */
#define KD_MAX_GET (1024ull * 1024ull * 1024ull)
/* Ring capacity for status events waiting to reach ArkTS. Events are tiny and
 * the UI only ever needs the newest state, so a bounded ring is the honest
 * shape: when it is full the newest event is dropped rather than growing an
 * unbounded queue on a thread that must never block. */
#define KD_STATUS_RING 64

/* ------------------------------------------------------------------ */
/* Core library, resolved at run time or at link time                  */
/* ------------------------------------------------------------------ */

typedef struct kd_api {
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
    kd_result (*list)(kd_client *, kd_provider *, const char *, kd_list_page *, char *, uint32_t, uint32_t *);
    kd_result (*delete_fn)(kd_client *, kd_provider *, const char *);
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
} kd_api;

static kd_api api;
static std::atomic<int> api_ready{0};
/* Non-null only when `open()` was given a path and the core was dlopen'ed. */
static void *core_handle = NULL;

/* ------------------------------------------------------------------ */
/* Handle tables                                                       */
/* ------------------------------------------------------------------ */

/*
 * ArkTS never holds a `kd_client *`. It holds an integer handle, and the shim
 * decides what that handle means, so a stale or forged value cannot reach a
 * freed pointer.
 *
 * A handle is drawn from a monotonic counter and is never reissued: closing a
 * client frees its slot, but the slot's next occupant gets a new number, so a
 * `close()`-then-call sequence is refused with `KD_E_INVALID_ARG` instead of
 * quietly naming whichever client took the slot in the meantime. The lookup is a
 * scan of a small fixed array, which costs less than the ABI call it guards.
 */
typedef struct kd_client_slot {
    kd_client *raw;
    /* 0 while the slot is free. What `client_of` matches on. */
    int32_t handle;
    /* Non-zero while a subscription may still deliver. Written by the env
     * thread, read by the core's worker inside the callback. */
    std::atomic<int> subscribed;
    /* One queue per client, created at the first subscribe with a single
     * reference and released only after the join below, so the core's worker
     * always calls a queue whose lifetime it cannot outlive. */
    napi_threadsafe_function tsfn;
    /*
     * The JS listener, held as a reference rather than baked into the threadsafe
     * function. Re-subscribing then swaps this reference instead of replacing the
     * threadsafe function, so the core's worker never calls into an object that
     * has just been aborted (the documented rule is that a caller must hold a
     * reference while it calls). Created on the first subscribe, deleted by
     * `statusUnsubscribe`/`statusSubscribe`/`clientFree`.
     */
    napi_ref callback_ref;
    /*
     * Events cross the boundary by value. A heap item per event would leak on
     * `napi_tsfn_abort`, which discards the pending queue without telling the
     * producer, so the ring lives in the slot and the queue only carries
     * pointers into it. `produced`/`consumed` count total events, so the ring
     * needs no wrap-around bookkeeping and an aborted item is simply never read.
     */
    kd_status_event ring[KD_STATUS_RING];
    /* Initialised once, when the module loads, and never destroyed: an aborted
     * queue may still deliver one item, and a destroyed mutex it then locks is
     * undefined behaviour. The array is static, so nothing outlives it. */
    pthread_mutex_t ring_lock;
    uint64_t produced;
    uint64_t consumed;
} kd_client_slot;

typedef struct kd_provider_slot {
    kd_provider *raw;
    /* 0 while the slot is free. */
    int32_t handle;
    /* The handle of the client this provider was connected through. */
    int32_t client_id;
} kd_provider_slot;

static kd_client_slot clients[KD_MAX_CLIENTS];
static kd_provider_slot providers[KD_MAX_PROVIDERS];
static int32_t next_client_handle = 1;
static int32_t next_provider_handle = 1;

/*
 * The tables above are process-wide, not per module instance: `Init` runs once
 * per `napi_env`, while these statics are shared by every env in the process.
 * Two envs creating or freeing a client at the same time would otherwise pick
 * the same free slot or lose an increment of a handle counter, so every mutation
 * and every scan takes this lock. It is never held across a core call, so
 * nothing that can block on the sync worker runs under it.
 */
static pthread_mutex_t table_lock = PTHREAD_MUTEX_INITIALIZER;

/* The ring mutexes are per-process statics too, but `Init` is not:
 * `pthread_once` keeps the initialisation to exactly one run however many envs
 * load this module, so a late env can never re-initialise a mutex that another
 * thread is holding. */
static pthread_once_t ring_once = PTHREAD_ONCE_INIT;

static void init_ring_locks(void) {
    for (int index = 0; index < KD_MAX_CLIENTS; index++) {
        pthread_mutex_init(&clients[index].ring_lock, NULL);
    }
}

/* The scan holds `table_lock`, so it never reads a half-written slot. The
 * returned pointer is only as good as the caller's own right to the handle:
 * another thread freeing that client afterwards is refused on the ArkTS side by
 * the closed-client guard, which is the same boundary a per-environment table
 * would give. */
static kd_client_slot *client_of(int32_t handle) {
    if (handle <= 0) {
        return NULL;
    }
    kd_client_slot *found = NULL;
    pthread_mutex_lock(&table_lock);
    for (int index = 0; index < KD_MAX_CLIENTS; index++) {
        if (clients[index].raw != NULL && clients[index].handle == handle) {
            found = &clients[index];
            break;
        }
    }
    pthread_mutex_unlock(&table_lock);
    return found;
}

static kd_provider_slot *provider_slot_of(int32_t handle) {
    if (handle <= 0) {
        return NULL;
    }
    kd_provider_slot *found = NULL;
    pthread_mutex_lock(&table_lock);
    for (int index = 0; index < KD_MAX_PROVIDERS; index++) {
        if (providers[index].raw != NULL && providers[index].handle == handle) {
            found = &providers[index];
            break;
        }
    }
    pthread_mutex_unlock(&table_lock);
    return found;
}

static kd_provider *provider_of(int32_t handle) {
    kd_provider_slot *slot = provider_slot_of(handle);
    return slot != NULL ? slot->raw : NULL;
}

/* ------------------------------------------------------------------ */
/* Small N-API helpers                                                 */
/* ------------------------------------------------------------------ */

static napi_value error_result(napi_env env, kd_result code) {
    napi_value obj;
    napi_create_object(env, &obj);
    napi_value num;
    napi_create_int32(env, code, &num);
    napi_set_named_property(env, obj, "code", num);
    return obj;
}

static napi_value ok_result(napi_env env, kd_result code) {
    return error_result(env, code);
}

static void set_int(napi_env env, napi_value obj, const char *name, int32_t value) {
    napi_value num;
    napi_create_int32(env, value, &num);
    napi_set_named_property(env, obj, name, num);
}

static void set_long(napi_env env, napi_value obj, const char *name, int64_t value) {
    napi_value num;
    napi_create_int64(env, value, &num);
    napi_set_named_property(env, obj, name, num);
}

static void set_bool(napi_env env, napi_value obj, const char *name, bool value) {
    napi_value flag;
    napi_get_boolean(env, value, &flag);
    napi_set_named_property(env, obj, name, flag);
}

static void set_string(napi_env env, napi_value obj, const char *name, const char *value) {
    napi_value str;
    napi_create_string_utf8(env, value ? value : "", NAPI_AUTO_LENGTH, &str);
    napi_set_named_property(env, obj, name, str);
}

/** UTF-8 from a JS string. `out` is NULL for an absent argument; `*used` says
 *  whether a buffer was allocated so the caller can free exactly once. */
static char *read_string(napi_env env, napi_value value, size_t *out_len) {
    if (value == NULL) {
        return NULL;
    }
    napi_valuetype type;
    if (napi_typeof(env, value, &type) != napi_ok || type != napi_string) {
        return NULL;
    }
    size_t len = 0;
    if (napi_get_value_string_utf8(env, value, NULL, 0, &len) != napi_ok) {
        return NULL;
    }
    char *buf = (char *)malloc(len + 1);
    if (buf == NULL) {
        return NULL;
    }
    size_t written = 0;
    if (napi_get_value_string_utf8(env, value, buf, len + 1, &written) != napi_ok) {
        free(buf);
        return NULL;
    }
    if (out_len != NULL) {
        *out_len = written;
    }
    return buf;
}

static int32_t read_int(napi_env env, napi_value value, int32_t fallback) {
    if (value == NULL) {
        return fallback;
    }
    int32_t out = 0;
    return napi_get_value_int32(env, value, &out) == napi_ok ? out : fallback;
}

static bool read_bool(napi_env env, napi_value value, bool fallback) {
    if (value == NULL) {
        return fallback;
    }
    bool out = fallback;
    return napi_get_value_bool(env, value, &out) == napi_ok ? out : fallback;
}

static napi_value get_named(napi_env env, napi_value object, const char *name) {
    /* An omitted argument reaches a callback as `undefined`, so a null check
     * alone would let that value reach `napi_get_named_property`, which fails and
     * raises a JS TypeError out of the callback instead of returning a
     * `{ code }` result. */
    if (object == NULL) {
        return NULL;
    }
    napi_valuetype type = napi_undefined;
    if (napi_typeof(env, object, &type) != napi_ok || type == napi_undefined || type == napi_null) {
        return NULL;
    }
    napi_value out = NULL;
    if (napi_get_named_property(env, object, name, &out) != napi_ok) {
        return NULL;
    }
    return out;
}

static bool type_is_absent(napi_env env, napi_value value) {
    if (value == NULL) {
        return true;
    }
    napi_valuetype type = napi_undefined;
    if (napi_typeof(env, value, &type) != napi_ok) {
        return true;
    }
    return type == napi_undefined || type == napi_null;
}

/**
 * Copy a JS string, ArrayBuffer or Uint8Array into a freshly allocated byte
 * buffer. `kd_put` takes bytes and a length, so a JS string is written as its
 * UTF-8 form (the same rule every wrapper follows: the ABI is byte-transparent,
 * the host decides the encoding, and UTF-8 is the documented default).
 *
 * Node's `Buffer` is the special case here: ArkTS has no `Buffer`, and its
 * binary payload is a `Uint8Array` (or a raw `ArrayBuffer`), so both are
 * accepted. The element type is checked rather than assumed:
 * `napi_get_typedarray_info` reports an element count, not a byte count, so
 * accepting a `Uint16Array` here would copy half of it and still report success.
 */
static uint8_t *read_bytes(napi_env env, napi_value value, size_t *out_len) {
    *out_len = 0;
    if (value == NULL) {
        return NULL;
    }
    napi_valuetype type = napi_undefined;
    if (napi_typeof(env, value, &type) != napi_ok || type == napi_undefined || type == napi_null) {
        return NULL;
    }
    if (type == napi_string) {
        return (uint8_t *)read_string(env, value, out_len);
    }
    bool is_typed = false;
    if (napi_is_typedarray(env, value, &is_typed) == napi_ok && is_typed) {
        napi_typedarray_type item = napi_uint8_array;
        size_t length = 0;
        void *data = NULL;
        napi_value buffer = NULL;
        size_t offset = 0;
        if (napi_get_typedarray_info(env, value, &item, &length, &data, &buffer, &offset) != napi_ok) {
            return NULL;
        }
        if (item != napi_uint8_array && item != napi_uint8_clamped_array) {
            return NULL;
        }
        if (length == 0) {
            /* An empty write: non-NULL, so it is not mistaken for an absent
             * payload, while `*out_len` stays 0 and `kd_put` stores zero bytes. */
            return (uint8_t *)malloc(1);
        }
        if (data == NULL) {
            return NULL;
        }
        uint8_t *copy = (uint8_t *)malloc(length);
        if (copy == NULL) {
            return NULL;
        }
        memcpy(copy, data, length);
        *out_len = length;
        return copy;
    }
    bool is_buffer = false;
    if (napi_is_arraybuffer(env, value, &is_buffer) == napi_ok && is_buffer) {
        void *data = NULL;
        size_t length = 0;
        if (napi_get_arraybuffer_info(env, value, &data, &length) != napi_ok) {
            return NULL;
        }
        if (length == 0) {
            return (uint8_t *)malloc(1);
        }
        if (data == NULL) {
            return NULL;
        }
        uint8_t *copy = (uint8_t *)malloc(length);
        if (copy == NULL) {
            return NULL;
        }
        memcpy(copy, data, length);
        *out_len = length;
        return copy;
    }
    return NULL;
}

static void get_args(napi_env env, napi_callback_info info, size_t argc, napi_value *argv) {
    napi_get_cb_info(env, info, &argc, argv, NULL, NULL);
}

/* ------------------------------------------------------------------ */
/* Module lifecycle                                                    */
/* ------------------------------------------------------------------ */

static char last_error[512];

/* One `dlsym` per entry point: a partial binary fails here, by name, instead of
 * on first use. The caller holds `table_lock` for the whole `open()`, so the
 * failure path releases the lock itself: the table must never be left
 * half-published with the lock taken. */
static bool bind_symbol(void *handle, const char *symbol, void *target, size_t size) {
    void *fn = dlsym(handle, symbol);
    if (fn == NULL) {
        snprintf(last_error, sizeof(last_error),
                 "libkylindriver is missing %s - rebuild with scripts/build.py", symbol);
        return false;
    }
    memcpy(target, &fn, size);
    return true;
}

/*
 * Populate the API table. With a non-null handle every entry is resolved with
 * `dlsym` (the Node behaviour). With a null handle the shim was linked against
 * `libkylindriver.so`, so the addresses are taken directly: this is what makes a
 * packaged HAR work, because OHOS has no filesystem path to hand `dlopen`.
 */
static bool bind_api(void *handle) {
    last_error[0] = '\0';
    if (handle == NULL) {
        api.client_new = &kd_client_new;
        api.client_free = &kd_client_free;
        api.provider_count = &kd_provider_count;
        api.provider_info_get = &kd_provider_info_get;
        api.provider_probe = &kd_provider_probe;
        api.provider_connect = &kd_provider_connect;
        api.provider_disconnect = &kd_provider_disconnect;
        api.provider_free = &kd_provider_free;
        api.provider_oauth_start = &kd_provider_oauth_start;
        api.provider_oauth_complete = &kd_provider_oauth_complete;
        api.put = &kd_put;
        api.get = &kd_get;
        api.list = &kd_list;
        api.delete_fn = &kd_delete;
        api.sync = &kd_sync;
        api.queue_stats = &kd_queue_stats;
        api.vault_enable = &kd_vault_enable;
        api.vault_disable = &kd_vault_disable;
        api.vault_status = &kd_vault_status;
        api.status_subscribe = &kd_status_subscribe;
        api.status_unsubscribe = &kd_status_unsubscribe;
        api.status_last = &kd_status_last;
        api.error_message = &kd_error_message;
        api.version = &kd_version;
        return true;
    }
    bool ok = true;
    struct load_entry {
        const char *symbol;
        void *target;
        size_t size;
    };
    const load_entry entries[] = {
        {"kd_client_new", &api.client_new, sizeof(api.client_new)},
        {"kd_client_free", &api.client_free, sizeof(api.client_free)},
        {"kd_provider_count", &api.provider_count, sizeof(api.provider_count)},
        {"kd_provider_info_get", &api.provider_info_get, sizeof(api.provider_info_get)},
        {"kd_provider_probe", &api.provider_probe, sizeof(api.provider_probe)},
        {"kd_provider_connect", &api.provider_connect, sizeof(api.provider_connect)},
        {"kd_provider_disconnect", &api.provider_disconnect, sizeof(api.provider_disconnect)},
        {"kd_provider_free", &api.provider_free, sizeof(api.provider_free)},
        {"kd_provider_oauth_start", &api.provider_oauth_start, sizeof(api.provider_oauth_start)},
        {"kd_provider_oauth_complete", &api.provider_oauth_complete,
         sizeof(api.provider_oauth_complete)},
        {"kd_put", &api.put, sizeof(api.put)},
        {"kd_get", &api.get, sizeof(api.get)},
        {"kd_list", &api.list, sizeof(api.list)},
        {"kd_delete", &api.delete_fn, sizeof(api.delete_fn)},
        {"kd_sync", &api.sync, sizeof(api.sync)},
        {"kd_queue_stats", &api.queue_stats, sizeof(api.queue_stats)},
        {"kd_vault_enable", &api.vault_enable, sizeof(api.vault_enable)},
        {"kd_vault_disable", &api.vault_disable, sizeof(api.vault_disable)},
        {"kd_vault_status", &api.vault_status, sizeof(api.vault_status)},
        {"kd_status_subscribe", &api.status_subscribe, sizeof(api.status_subscribe)},
        {"kd_status_unsubscribe", &api.status_unsubscribe, sizeof(api.status_unsubscribe)},
        {"kd_status_last", &api.status_last, sizeof(api.status_last)},
        {"kd_error_message", &api.error_message, sizeof(api.error_message)},
        {"kd_version", &api.version, sizeof(api.version)},
    };
    for (size_t index = 0; index < sizeof(entries) / sizeof(entries[0]); index++) {
        if (!bind_symbol(handle, entries[index].symbol, entries[index].target,
                         entries[index].size)) {
            ok = false;
            break;
        }
    }
    return ok;
}

/* open(path?) -> { code, version } | { code, error }
 *
 * The optional path is the one deliberate difference from Node: Node's `open()`
 * always dlopens a path, while a packaged OHOS HAR links the core and calls
 * `open()` with no argument. A non-empty string still takes the dlopen path. */
static napi_value js_open(napi_env env, napi_callback_info info) {
    napi_value argv[1] = {NULL};
    size_t argc = 1;
    get_args(env, info, argc, argv);
    /*
     * The binding is process-wide, but `open()` is reached once per env: two
     * envs starting together would otherwise both evaluate `api_ready`, both
     * bind, and each publish a different table over the one the other env is
     * already dispatching through. The lock covers the whole body; nothing here
     * blocks, since the only core call is the trivial `kd_version`.
     */
    pthread_mutex_lock(&table_lock);
    if (api_ready.load()) {
        /* Idempotent: the first binding stays for the life of the process, so
         * live handles can never be freed through a second instance. */
        int32_t version = (int32_t)api.version();
        pthread_mutex_unlock(&table_lock);
        napi_value already = ok_result(env, KD_OK);
        set_int(env, already, "version", version);
        return already;
    }
    napi_valuetype arg_type = napi_undefined;
    if (argv[0] != NULL) {
        napi_typeof(env, argv[0], &arg_type);
    }
    if (arg_type != napi_undefined && arg_type != napi_null && arg_type != napi_string) {
        pthread_mutex_unlock(&table_lock);
        napi_value obj = error_result(env, KD_E_INVALID_ARG);
        set_string(env, obj, "error", "open() takes an optional core library path as a string");
        return obj;
    }
    char *path = arg_type == napi_string ? read_string(env, argv[0], NULL) : NULL;
    void *handle = NULL;
    if (path != NULL && path[0] != '\0') {
        handle = dlopen(path, RTLD_NOW | RTLD_LOCAL);
        free(path);
        if (handle == NULL) {
            /* `dlerror()` is consumed by its first call, so the message is copied
             * before the lock is dropped and any other thread can reach it. */
            const char *why = dlerror();
            char reason[512];
            snprintf(reason, sizeof(reason), "%s", why == NULL ? "dlopen failed" : why);
            pthread_mutex_unlock(&table_lock);
            napi_value obj = error_result(env, KD_E_PROVIDER_UNAVAILABLE);
            set_string(env, obj, "error", reason);
            return obj;
        }
    } else {
        free(path);
    }
    bool bound = bind_api(handle);
    if (!bound) {
        if (handle != NULL) {
            dlclose(handle);
        }
        char reason[512];
        snprintf(reason, sizeof(reason), "%s", last_error);
        pthread_mutex_unlock(&table_lock);
        napi_value obj = error_result(env, KD_E_PROVIDER_UNAVAILABLE);
        set_string(env, obj, "error", reason);
        return obj;
    }
    core_handle = handle;
    api_ready.store(1);
    int32_t version = (int32_t)api.version();
    pthread_mutex_unlock(&table_lock);
    napi_value obj = ok_result(env, KD_OK);
    set_int(env, obj, "version", version);
    return obj;
}

/* isOpen() -> boolean. Lets `src/native.ets` report a missing core clearly. */
static napi_value js_is_open(napi_env env, napi_callback_info info) {
    (void)info;
    napi_value flag;
    napi_get_boolean(env, api_ready.load() != 0, &flag);
    return flag;
}

/* lastError() -> the dlopen/dlsym message, when there was one. */
static napi_value js_last_error(napi_env env, napi_callback_info info) {
    (void)info;
    /* Copied under the lock: another env's failed `open()` writes the same
     * buffer, and the value is only ever a diagnostic hint. */
    char reason[512];
    pthread_mutex_lock(&table_lock);
    snprintf(reason, sizeof(reason), "%s", last_error);
    pthread_mutex_unlock(&table_lock);
    napi_value message;
    napi_create_string_utf8(env, reason, NAPI_AUTO_LENGTH, &message);
    return message;
}

/* errorMessage(code) -> string from the core's own table. */
static napi_value js_error_message(napi_env env, napi_callback_info info) {
    napi_value argv[1] = {NULL};
    size_t argc = 1;
    get_args(env, info, argc, argv);
    if (!api_ready.load()) {
        return error_result(env, KD_E_PROVIDER_UNAVAILABLE);
    }
    int32_t code = read_int(env, argv[0], KD_E_INTERNAL);
    napi_value obj = ok_result(env, KD_OK);
    set_string(env, obj, "message", api.error_message(code));
    return obj;
}

/* ------------------------------------------------------------------ */
/* Client                                                              */
/* ------------------------------------------------------------------ */

/* clientNew({ dataDir, intervalMs, onReconnect, meteredOk, logLevel }) */
static napi_value js_client_new(napi_env env, napi_callback_info info) {
    napi_value argv[1] = {NULL};
    size_t argc = 1;
    get_args(env, info, argc, argv);
    if (!api_ready.load()) {
        return error_result(env, KD_E_PROVIDER_UNAVAILABLE);
    }
    char *data_dir = read_string(env, get_named(env, argv[0], "dataDir"), NULL);
    if (data_dir == NULL) {
        napi_value obj = error_result(env, KD_E_INVALID_ARG);
        set_string(env, obj, "error", "clientNew needs { dataDir: string }");
        return obj;
    }
    napi_value interval_value = get_named(env, argv[0], "intervalMs");
    int64_t interval_ms = 0;
    if (interval_value != NULL) {
        napi_get_value_int64(env, interval_value, &interval_ms);
    }

    kd_client_config cfg;
    memset(&cfg, 0, sizeof(cfg));
    cfg.data_dir = data_dir;
    cfg.interval_ms = (uint64_t)(interval_ms < 0 ? 0 : interval_ms);
    cfg.on_reconnect = read_bool(env, get_named(env, argv[0], "onReconnect"), true);
    /* Same defaults as `ClientConfig::new` (and as `lib/client.js`, which always
     * sends both): an omitted field must not silently narrow the file log to
     * errors or opt the client out of a metered connection. */
    cfg.metered_ok = read_bool(env, get_named(env, argv[0], "meteredOk"), true);
    cfg.log_level = read_int(env, get_named(env, argv[0], "logLevel"), 2);
    /* The host KV callbacks stay NULL: the core keeps its own metadata store.
     * Only the js-lite (wasm) build has to hand storage to the host. */
    cfg.logger = NULL;
    cfg.kv_user = NULL;
    cfg.kv_get = NULL;
    cfg.kv_set = NULL;
    cfg.kv_del = NULL;
    cfg.kv_list = NULL;

    kd_client *raw = NULL;
    kd_result code = api.client_new(&cfg, &raw);
    free(data_dir);
    if (code != KD_OK || raw == NULL) {
        /* A success code with no handle is the core breaking its contract, not a
         * usable client: report it as such rather than handing ArkTS undefined. */
        return error_result(env, code == KD_OK ? KD_E_INTERNAL : code);
    }
    int32_t handle = 0;
    pthread_mutex_lock(&table_lock);
    for (int index = 0; index < KD_MAX_CLIENTS; index++) {
        if (clients[index].raw == NULL) {
            /* The slot's mutex was initialised at load and is reused as is; only
             * the per-client fields are reset, so the ring and its lock are never
             * touched by a stale queue. */
            clients[index].raw = raw;
            clients[index].handle = next_client_handle++;
            clients[index].subscribed.store(0);
            clients[index].tsfn = NULL;
            clients[index].callback_ref = NULL;
            clients[index].produced = 0;
            clients[index].consumed = 0;
            handle = clients[index].handle;
            break;
        }
    }
    pthread_mutex_unlock(&table_lock);
    if (handle == 0) {
        /* Every slot is live: this is real exhaustion, not a high-water mark. */
        api.client_free(raw);
        return error_result(env, KD_E_QUEUE_FULL);
    }
    napi_value obj = ok_result(env, KD_OK);
    set_int(env, obj, "client", handle);
    return obj;
}

/* The core's worker calls this. It runs on the sync thread, so it may only
 * touch the ring and the atomics - never a `napi_*` call that needs an env. */
static void status_trampoline(void *user_data, const kd_status_event *event) {
    kd_client_slot *slot = (kd_client_slot *)user_data;
    /* The atomic is checked first: `raw` and `tsfn` are plain fields, and
     * `clientFree` writes them only after it has joined this worker, so a slot
     * that is still subscribed still has them and these reads cannot observe a
     * half-cleared slot. */
    if (slot == NULL || event == NULL || slot->subscribed.load() == 0) {
        return;
    }
    napi_threadsafe_function tsfn = slot->tsfn;
    if (slot->raw == NULL || tsfn == NULL) {
        return;
    }
    kd_status_event *item = NULL;
    pthread_mutex_lock(&slot->ring_lock);
    if (slot->produced - slot->consumed < KD_STATUS_RING) {
        item = &slot->ring[slot->produced % KD_STATUS_RING];
        memcpy(item, event, sizeof(*item));
        slot->produced++;
    }
    pthread_mutex_unlock(&slot->ring_lock);
    if (item == NULL) {
        /* The ring is full: the newest event is dropped rather than blocking the
         * sync worker. Nothing is lost - `kd_status_last` still holds the state
         * and the next pass re-publishes it. */
        return;
    }
    if (napi_call_threadsafe_function(tsfn, item, napi_tsfn_nonblocking) != napi_ok) {
        pthread_mutex_lock(&slot->ring_lock);
        slot->produced--;
        pthread_mutex_unlock(&slot->ring_lock);
    }
}

/* The queue's own target. Delivery never calls it: `status_call_js` resolves the
 * live listener from `slot->callback_ref`, which is what lets a subscribe swap
 * the listener without touching the queue. It exists because creating a
 * threadsafe function requires a function value. */
static napi_value status_noop(napi_env env, napi_callback_info info) {
    (void)info;
    napi_value undefined;
    napi_get_undefined(env, &undefined);
    return undefined;
}

static void status_call_js(napi_env env, napi_value js_cb, void *context, void *data) {
    (void)js_cb;
    kd_client_slot *slot = (kd_client_slot *)context;
    kd_status_event *event = (kd_status_event *)data;
    if (slot == NULL || event == NULL) {
        return;
    }
    /*
     * Read the event out of the ring *before* the counters move, then consume,
     * then call ArkTS. Consuming first would hand the slot back to the producer
     * while it is still being read; calling first would touch `slot` after the
     * callback, and a callback that closes the client has already freed it.
     *
     * The queue may also be invoked with `env == NULL` when it is aborted at
     * teardown, where "calls into JavaScript are no longer possible" but the
     * item still has to be released, hence the consume below runs in both paths.
     */
    napi_value undefined = NULL;
    napi_value listener = NULL;
    napi_value argv[6];
    bool deliverable = env != NULL && slot->callback_ref != NULL;
    if (deliverable) {
        deliverable = napi_get_reference_value(env, slot->callback_ref, &listener) == napi_ok
            && listener != NULL
            && napi_get_undefined(env, &undefined) == napi_ok
            && napi_create_int32(env, event->kind, &argv[0]) == napi_ok
            && napi_create_string_utf8(env, event->provider_id, NAPI_AUTO_LENGTH, &argv[1]) == napi_ok
            && napi_create_uint32(env, event->pending, &argv[2]) == napi_ok
            && napi_create_uint32(env, event->total, &argv[3]) == napi_ok
            && napi_create_int32(env, event->error_code, &argv[4]) == napi_ok
            && napi_create_string_utf8(env, event->message, NAPI_AUTO_LENGTH, &argv[5]) == napi_ok;
    }
    /* Only the env thread consumes, and it consumes in enqueue order, so one
     * counter frees the ring slot. */
    pthread_mutex_lock(&slot->ring_lock);
    if (slot->consumed < slot->produced) {
        slot->consumed++;
    }
    pthread_mutex_unlock(&slot->ring_lock);
    if (!deliverable) {
        /* An event that cannot be marshalled, or one that was already queued
         * when the host unsubscribed, is dropped rather than delivered with an
         * indeterminate argument handle. */
        return;
    }
    napi_value ignored = NULL;
    napi_call_function(env, undefined, listener, 6, argv, &ignored);
}

/* statusSubscribe(client, callback) -> { code } */
static napi_value js_status_subscribe(napi_env env, napi_callback_info info) {
    napi_value argv[2] = {NULL, NULL};
    size_t argc = 2;
    get_args(env, info, argc, argv);
    if (!api_ready.load()) {
        return error_result(env, KD_E_PROVIDER_UNAVAILABLE);
    }
    kd_client_slot *slot = client_of(read_int(env, argv[0], 0));
    if (slot == NULL) {
        return error_result(env, KD_E_INVALID_ARG);
    }
    napi_valuetype type = napi_undefined;
    if (argv[1] == NULL || napi_typeof(env, argv[1], &type) != napi_ok || type != napi_function) {
        return error_result(env, KD_E_INVALID_ARG);
    }
    /*
     * The queue is created once per client and released only by `clientFree`,
     * after the core has joined its worker. It cannot be replaced here: the sync
     * worker may be inside `napi_call_threadsafe_function` at this very moment,
     * and releasing a queue that no caller holds a reference to is exactly what
     * the documented rule forbids. A re-subscribe therefore swaps the listener
     * that the queue resolves, and an event already in the queue is delivered to
     * the newer listener instead of being thrown away.
     */
    if (slot->tsfn == NULL) {
        napi_value resource_name = NULL;
        napi_value target = NULL;
        napi_threadsafe_function tsfn = NULL;
        napi_status created = napi_create_string_utf8(env, "KylinDriverStatus", NAPI_AUTO_LENGTH, &resource_name);
        if (created == napi_ok) {
            created = napi_create_function(env, "statusNoop", NAPI_AUTO_LENGTH, status_noop, NULL, &target);
        }
        if (created == napi_ok) {
            /* `slot` is the callback context: the ring lives in the slot, so the
             * consumer needs to reach it to free the item it just delivered. */
            created = napi_create_threadsafe_function(
                env, target, NULL, resource_name, 0 /* unbounded queue size */, 1 /* initial threads */,
                NULL /* thread_finalize_data */, NULL /* thread_finalize_cb */, slot, status_call_js,
                &tsfn);
        }
        if (created != napi_ok || tsfn == NULL) {
            /* The core is not told about this, so nothing is in flight to unwind. */
            return error_result(env, KD_E_INTERNAL);
        }
        slot->tsfn = tsfn;
    }
    napi_ref listener = NULL;
    if (napi_create_reference(env, argv[1], 1, &listener) != napi_ok || listener == NULL) {
        return error_result(env, KD_E_INTERNAL);
    }
    napi_ref previous = slot->callback_ref;
    slot->callback_ref = listener;
    slot->subscribed.store(1);
    kd_result code = api.status_subscribe(slot->raw, status_trampoline, slot);
    if (code != KD_OK) {
        /* The core refused the new sink, so the one it had before this call is
         * still in place: put that listener back and drop the one that never
         * took, rather than leaving the slot describing a subscription that does
         * not exist. */
        slot->callback_ref = previous;
        slot->subscribed.store(previous != NULL ? 1 : 0);
        napi_delete_reference(env, listener);
        return error_result(env, code);
    }
    if (previous != NULL) {
        napi_delete_reference(env, previous);
    }
    return error_result(env, code);
}

/* statusUnsubscribe(client) -> { code } */
static napi_value js_status_unsubscribe(napi_env env, napi_callback_info info) {
    napi_value argv[1] = {NULL};
    size_t argc = 1;
    get_args(env, info, argc, argv);
    if (!api_ready.load()) {
        return error_result(env, KD_E_PROVIDER_UNAVAILABLE);
    }
    kd_client_slot *slot = client_of(read_int(env, argv[0], 0));
    if (slot == NULL) {
        return error_result(env, KD_E_INVALID_ARG);
    }
    /*
     * The flag drops before the core call. `kd_status_unsubscribe` only swaps the
     * sink out, so a pass that already cloned it can still call back, and an
     * event that arrives during the call must not be queued for a host that has
     * asked to stop - this ordering is what makes "stop" true from the moment
     * the call starts.
     *
     * The listener goes with it, so an item that was already queued is dropped
     * instead of landing on a host that has unsubscribed. The queue itself stays:
     * it can only be released after the core has joined its worker, which
     * `clientFree` does.
     */
    slot->subscribed.store(0);
    kd_result code = api.status_unsubscribe(slot->raw);
    napi_ref listener = slot->callback_ref;
    slot->callback_ref = NULL;
    if (listener != NULL) {
        napi_delete_reference(env, listener);
    }
    return error_result(env, code);
}

/* A plain event value: the fields of `kd_status_event`, no result code. The
 * subscribe path does not use it - a threadsafe callback takes positional
 * arguments, not an object - so this exists only to nest under `event`. */
static napi_value event_object(napi_env env, const kd_status_event *event) {
    napi_value obj;
    napi_create_object(env, &obj);
    set_int(env, obj, "kind", event->kind);
    set_string(env, obj, "providerId", event->provider_id);
    set_int(env, obj, "pending", (int32_t)event->pending);
    set_int(env, obj, "total", (int32_t)event->total);
    set_int(env, obj, "errorCode", event->error_code);
    set_string(env, obj, "message", event->message);
    return obj;
}

/* statusLast(client) -> { code, event|null } */
static napi_value js_status_last(napi_env env, napi_callback_info info) {
    napi_value argv[1] = {NULL};
    size_t argc = 1;
    get_args(env, info, argc, argv);
    if (!api_ready.load()) {
        return error_result(env, KD_E_PROVIDER_UNAVAILABLE);
    }
    kd_client_slot *slot = client_of(read_int(env, argv[0], 0));
    if (slot == NULL) {
        return error_result(env, KD_E_INVALID_ARG);
    }
    kd_status_event event;
    memset(&event, 0, sizeof(event));
    kd_result code = api.status_last(slot->raw, &event);
    if (code == KD_E_NOT_FOUND) {
        napi_value obj = ok_result(env, KD_OK);
        napi_value null;
        napi_get_null(env, &null);
        napi_set_named_property(env, obj, "event", null);
        return obj;
    }
    if (code != KD_OK) {
        return error_result(env, code);
    }
    napi_value obj = ok_result(env, KD_OK);
    napi_set_named_property(env, obj, "event", event_object(env, &event));
    return obj;
}

/* clientFree(client) -> { code }. Order matters: flag down, unsubscribe, let the
 * core join its worker inside `kd_client_free`, then drop the listener and abort
 * the queue. */
static napi_value js_client_free(napi_env env, napi_callback_info info) {
    napi_value argv[1] = {NULL};
    size_t argc = 1;
    get_args(env, info, argc, argv);
    int32_t id = read_int(env, argv[0], 0);
    kd_client_slot *slot = client_of(id);
    if (slot == NULL || !api_ready.load()) {
        return error_result(env, slot == NULL ? KD_E_INVALID_ARG : KD_E_PROVIDER_UNAVAILABLE);
    }
    /* Flag first, then the core call: a pass that already cloned the sink reads
     * the flag and stops queueing, so nothing new lands in the ring between here
     * and the join inside `kd_client_free`. */
    slot->subscribed.store(0);
    api.status_unsubscribe(slot->raw);
    kd_client *raw = slot->raw;
    napi_threadsafe_function tsfn = slot->tsfn;
    napi_ref listener = slot->callback_ref;
    /* What is cleared first is what makes the handle stop resolving: `handle` is
     * what `client_of` matches, and `callback_ref` is what a queued event resolves
     * its listener through. `raw` and `tsfn` are deliberately left as they are,
     * because they are also what keeps the slot unclaimable - `clientNew` only
     * takes a slot whose `raw` is NULL - and `kd_client_free` below can block for
     * as long as an in-flight request. Handing the slot to another client in the
     * middle of that join would let a straggling trampoline read the new
     * occupant's `raw`/`tsfn` and deliver the old client's event to the new
     * client's listener. */
    pthread_mutex_lock(&table_lock);
    slot->handle = 0;
    slot->callback_ref = NULL;
    pthread_mutex_unlock(&table_lock);
    api.client_free(raw);
    /* The worker is joined, so nothing can read these two any more, and the slot
     * becomes claimable at this moment. The claim path resets the ring counters. */
    pthread_mutex_lock(&table_lock);
    slot->raw = NULL;
    slot->tsfn = NULL;
    pthread_mutex_unlock(&table_lock);
    if (listener != NULL) {
        /* Deleted before the abort below: an aborted queue still drains what it
         * holds through `status_call_js`, and a reference deleted while that
         * callback may still read it would be a use-after-free. The callback
         * sees NULL and drops the item instead. */
        napi_delete_reference(env, listener);
    }
    if (tsfn != NULL) {
        /* The queue's single reference has been held since it was created, and it
         * is released here - after `kd_client_free` joined the worker, so no
         * caller can be inside `napi_call_threadsafe_function` or inside
         * `status_trampoline`. That is the rule the N-API docs state: a caller has
         * to be holding a reference while it calls. */
        napi_release_threadsafe_function(tsfn, napi_tsfn_abort);
    }
    /* A provider handle is only the core's id string (`ProviderHandle`), so it
     * outlives the client and has to be released here: dropping the ids also
     * stops a later call from reaching a client that no longer exists. The sweep
     * holds `table_lock` so that a scan in another env never finds a slot whose
     * pointer is being freed; `provider_free` is a plain free and cannot
     * re-enter this table. */
    pthread_mutex_lock(&table_lock);
    for (int index = 0; index < KD_MAX_PROVIDERS; index++) {
        if (providers[index].raw != NULL && providers[index].client_id == id) {
            api.provider_free(providers[index].raw);
            providers[index].raw = NULL;
            providers[index].handle = 0;
            providers[index].client_id = 0;
        }
    }
    pthread_mutex_unlock(&table_lock);
    /* The mutex is deliberately left initialised: an aborted queue may still
     * deliver one item, and a mutex destroyed under it would be undefined
     * behaviour. The slot hands the same mutex to its next occupant. */
    return error_result(env, KD_OK);
}

/* ------------------------------------------------------------------ */
/* Providers                                                           */
/* ------------------------------------------------------------------ */

/* providerCount(client) -> { code, n } */
static napi_value js_provider_count(napi_env env, napi_callback_info info) {
    napi_value argv[1] = {NULL};
    size_t argc = 1;
    get_args(env, info, argc, argv);
    kd_client_slot *slot = client_of(read_int(env, argv[0], 0));
    if (slot == NULL || !api_ready.load()) {
        return error_result(env, KD_E_INVALID_ARG);
    }
    uint32_t n = 0;
    kd_result code = api.provider_count(slot->raw, &n);
    if (code != KD_OK) {
        return error_result(env, code);
    }
    napi_value obj = ok_result(env, code);
    set_int(env, obj, "n", (int32_t)n);
    return obj;
}

/* providerInfoGet(client, index) -> { code, kind, label, displayName, available } */
static napi_value js_provider_info_get(napi_env env, napi_callback_info info) {
    napi_value argv[2] = {NULL, NULL};
    size_t argc = 2;
    get_args(env, info, argc, argv);
    kd_client_slot *slot = client_of(read_int(env, argv[0], 0));
    if (slot == NULL || !api_ready.load()) {
        return error_result(env, KD_E_INVALID_ARG);
    }
    uint32_t index = (uint32_t)read_int(env, argv[1], -1);
    kd_provider_info row;
    memset(&row, 0, sizeof(row));
    kd_result code = api.provider_info_get(slot->raw, index, &row);
    if (code != KD_OK) {
        return error_result(env, code);
    }
    napi_value obj = ok_result(env, code);
    set_string(env, obj, "kind", row.kind);
    set_string(env, obj, "label", row.label);
    set_string(env, obj, "displayName", row.display_name);
    set_bool(env, obj, "available", row.available);
    return obj;
}

/* providerProbe(client, kind) -> { code, available, detail } */
static napi_value js_provider_probe(napi_env env, napi_callback_info info) {
    napi_value argv[2] = {NULL, NULL};
    size_t argc = 2;
    get_args(env, info, argc, argv);
    kd_client_slot *slot = client_of(read_int(env, argv[0], 0));
    if (slot == NULL || !api_ready.load()) {
        return error_result(env, KD_E_INVALID_ARG);
    }
    char *kind = read_string(env, argv[1], NULL);
    if (kind == NULL) {
        return error_result(env, KD_E_INVALID_ARG);
    }
    kd_probe_result result;
    memset(&result, 0, sizeof(result));
    kd_result code = api.provider_probe(slot->raw, kind, &result);
    free(kind);
    if (code != KD_OK) {
        return error_result(env, code);
    }
    napi_value obj = ok_result(env, code);
    set_bool(env, obj, "available", result.available);
    set_string(env, obj, "detail", result.detail);
    return obj;
}

/* providerConnect(client, { kind, label, endpoint, username, password }) */
static napi_value js_provider_connect(napi_env env, napi_callback_info info) {
    napi_value argv[2] = {NULL, NULL};
    size_t argc = 2;
    get_args(env, info, argc, argv);
    kd_client_slot *slot = client_of(read_int(env, argv[0], 0));
    if (slot == NULL || !api_ready.load()) {
        return error_result(env, KD_E_INVALID_ARG);
    }
    napi_value request = argv[1];
    char *kind = read_string(env, get_named(env, request, "kind"), NULL);
    char *label = read_string(env, get_named(env, request, "label"), NULL);
    char *endpoint = read_string(env, get_named(env, request, "endpoint"), NULL);
    char *username = read_string(env, get_named(env, request, "username"), NULL);
    char *password = read_string(env, get_named(env, request, "password"), NULL);
    if (kind == NULL) {
        free(label);
        free(endpoint);
        free(username);
        free(password);
        return error_result(env, KD_E_INVALID_ARG);
    }
    kd_connect_request req;
    memset(&req, 0, sizeof(req));
    req.kind = kind;
    req.label = label;
    req.endpoint = endpoint;
    req.username = username;
    req.password = password;

    kd_provider *raw = NULL;
    kd_result code = api.provider_connect(slot->raw, &req, &raw);
    free(kind);
    free(label);
    free(endpoint);
    free(username);
    free(password);
    if (code != KD_OK) {
        return error_result(env, code);
    }
    if (raw == NULL) {
        /* A success code with no handle would otherwise put a null in the table
         * and every later call would pass the `raw != NULL` test backwards. */
        return error_result(env, KD_E_INTERNAL);
    }
    int32_t handle = 0;
    int32_t client_id = read_int(env, argv[0], 0);
    pthread_mutex_lock(&table_lock);
    for (int index = 0; index < KD_MAX_PROVIDERS; index++) {
        if (providers[index].raw == NULL) {
            providers[index].raw = raw;
            providers[index].handle = next_provider_handle++;
            providers[index].client_id = client_id;
            handle = providers[index].handle;
            break;
        }
    }
    pthread_mutex_unlock(&table_lock);
    if (handle == 0) {
        api.provider_free(raw);
        return error_result(env, KD_E_QUEUE_FULL);
    }
    napi_value obj = ok_result(env, code);
    set_int(env, obj, "provider", handle);
    return obj;
}

/* providerDisconnect(client, provider) -> { code }. Destructive: the core frees
 * the handle on success *and* on failure, so the slot is always cleared. */
static napi_value js_provider_disconnect(napi_env env, napi_callback_info info) {
    napi_value argv[2] = {NULL, NULL};
    size_t argc = 2;
    get_args(env, info, argc, argv);
    kd_client_slot *slot = client_of(read_int(env, argv[0], 0));
    kd_provider_slot *provider = provider_slot_of(read_int(env, argv[1], 0));
    if (slot == NULL || provider == NULL || !api_ready.load()) {
        return error_result(env, KD_E_INVALID_ARG);
    }
    kd_provider *raw = provider->raw;
    pthread_mutex_lock(&table_lock);
    provider->raw = NULL;
    provider->handle = 0;
    pthread_mutex_unlock(&table_lock);
    kd_result code = api.provider_disconnect(slot->raw, raw);
    return error_result(env, code);
}

/* providerFree(provider) -> { code }. Handle only: config and credentials stay. */
static napi_value js_provider_free(napi_env env, napi_callback_info info) {
    napi_value argv[1] = {NULL};
    size_t argc = 1;
    get_args(env, info, argc, argv);
    int32_t handle = read_int(env, argv[0], 0);
    kd_provider_slot *slot = provider_slot_of(handle);
    if (slot == NULL || !api_ready.load()) {
        return error_result(env, KD_E_INVALID_ARG);
    }
    kd_provider *raw = slot->raw;
    pthread_mutex_lock(&table_lock);
    slot->raw = NULL;
    slot->handle = 0;
    pthread_mutex_unlock(&table_lock);
    api.provider_free(raw);
    return error_result(env, KD_OK);
}

/* oauthStart(client, kind) -> { code, url } */
static napi_value js_oauth_start(napi_env env, napi_callback_info info) {
    napi_value argv[2] = {NULL, NULL};
    size_t argc = 2;
    get_args(env, info, argc, argv);
    kd_client_slot *slot = client_of(read_int(env, argv[0], 0));
    if (slot == NULL || !api_ready.load()) {
        return error_result(env, KD_E_INVALID_ARG);
    }
    char *kind = read_string(env, argv[1], NULL);
    if (kind == NULL) {
        return error_result(env, KD_E_INVALID_ARG);
    }
    uint32_t cap = 2048;
    /* One spare byte beyond `cap`: the core writes no terminator, and reports
     * KD_OK for `cap == len`, so the terminator we add needs room of its own. */
    char *buf = (char *)malloc((size_t)cap + 1u);
    uint32_t needed = 0;
    if (buf == NULL) {
        free(kind);
        return error_result(env, KD_E_INTERNAL);
    }
    kd_result code = api.provider_oauth_start(slot->raw, kind, buf, cap, &needed);
    /* The capacity protocol: the core reports the needed length, so an oversize
     * authorization URL is re-read into a bigger buffer here rather than in
     * ArkTS. */
    while (code == KD_E_BUFFER_TOO_SMALL && needed > cap && needed <= KD_MAX_TEXT_BYTES) {
        cap = needed + 1;
        char *grown = (char *)realloc(buf, (size_t)cap + 1u);
        if (grown == NULL) {
            free(buf);
            free(kind);
            return error_result(env, KD_E_INTERNAL);
        }
        buf = grown;
        code = api.provider_oauth_start(slot->raw, kind, buf, cap, &needed);
    }
    free(kind);
    napi_value obj = error_result(env, code);
    if (code == KD_OK) {
        buf[needed] = '\0';
        set_string(env, obj, "url", buf);
    }
    free(buf);
    return obj;
}

/* oauthComplete(client, redirectUrl) -> { code } */
static napi_value js_oauth_complete(napi_env env, napi_callback_info info) {
    napi_value argv[2] = {NULL, NULL};
    size_t argc = 2;
    get_args(env, info, argc, argv);
    kd_client_slot *slot = client_of(read_int(env, argv[0], 0));
    if (slot == NULL || !api_ready.load()) {
        return error_result(env, KD_E_INVALID_ARG);
    }
    char *url = read_string(env, argv[1], NULL);
    if (url == NULL) {
        return error_result(env, KD_E_INVALID_ARG);
    }
    kd_result code = api.provider_oauth_complete(slot->raw, url);
    free(url);
    return error_result(env, code);
}

/* ------------------------------------------------------------------ */
/* The five operations                                                 */
/* ------------------------------------------------------------------ */

/* put(client, provider, uri, data) -> { code } */
static napi_value js_put(napi_env env, napi_callback_info info) {
    napi_value argv[4] = {NULL, NULL, NULL, NULL};
    size_t argc = 4;
    get_args(env, info, argc, argv);
    kd_client_slot *slot = client_of(read_int(env, argv[0], 0));
    kd_provider *provider = provider_of(read_int(env, argv[1], 0));
    char *uri = read_string(env, argv[2], NULL);
    if (slot == NULL || provider == NULL || uri == NULL || !api_ready.load()) {
        free(uri);
        return error_result(env, KD_E_INVALID_ARG);
    }
    size_t len = 0;
    uint8_t *data = read_bytes(env, argv[3], &len);
    bool payload_absent = type_is_absent(env, argv[3]);
    if (data == NULL && !payload_absent) {
        /* A string, ArrayBuffer or Uint8Array that could not be read (or an out
         * of memory condition). Anything else is simply not a payload. */
        free(uri);
        return error_result(env, KD_E_INVALID_ARG);
    }
    /* An absent payload is an empty write: `kd_put` accepts a null `data` when
     * `len` is 0, which is how a zero-byte document round-trips. */
    kd_result code = api.put(slot->raw, provider, uri, data, (uint64_t)len);
    free(uri);
    free(data);
    return error_result(env, code);
}

/* get(client, provider, uri) -> { code, data: Uint8Array } */
static napi_value js_get(napi_env env, napi_callback_info info) {
    napi_value argv[3] = {NULL, NULL, NULL};
    size_t argc = 3;
    get_args(env, info, argc, argv);
    kd_client_slot *slot = client_of(read_int(env, argv[0], 0));
    kd_provider *provider = provider_of(read_int(env, argv[1], 0));
    char *uri = read_string(env, argv[2], NULL);
    if (slot == NULL || provider == NULL || uri == NULL || !api_ready.load()) {
        free(uri);
        return error_result(env, KD_E_INVALID_ARG);
    }
    uint64_t cap = KD_INITIAL_GET_CAP;
    uint8_t *buf = (uint8_t *)malloc((size_t)cap);
    uint64_t needed = 0;
    if (buf == NULL) {
        free(uri);
        return error_result(env, KD_E_INTERNAL);
    }
    kd_result code = api.get(slot->raw, provider, uri, buf, cap, &needed);
    while (code == KD_E_BUFFER_TOO_SMALL && needed > cap) {
        if (needed > KD_MAX_GET) {
            free(buf);
            free(uri);
            return error_result(env, KD_E_BUFFER_TOO_SMALL);
        }
        cap = needed;
        uint8_t *grown = (uint8_t *)realloc(buf, (size_t)cap);
        if (grown == NULL) {
            free(buf);
            free(uri);
            return error_result(env, KD_E_INTERNAL);
        }
        buf = grown;
        code = api.get(slot->raw, provider, uri, buf, cap, &needed);
    }
    free(uri);
    if (code != KD_OK) {
        free(buf);
        return error_result(env, code);
    }
    /* ArkTS has no Node `Buffer`, so a document is handed back as a Uint8Array
     * over an ArrayBuffer. Both are created explicitly rather than through a
     * copy helper so the zero-length case is handled here: a zero-length read
     * still has to return an empty view, not `undefined`.
     */
    napi_value buffer = NULL;
    void *copied = NULL;
    if (napi_create_arraybuffer(env, (size_t)needed, &copied, &buffer) != napi_ok
        || buffer == NULL
        || (needed > 0 && copied == NULL)) {
        free(buf);
        return error_result(env, KD_E_INTERNAL);
    }
    if (needed > 0) {
        memcpy(copied, buf, (size_t)needed);
    }
    free(buf);
    napi_value data = NULL;
    if (napi_create_typedarray(env, napi_uint8_array, (size_t)needed, buffer, 0, &data) != napi_ok
        || data == NULL) {
        return error_result(env, KD_E_INTERNAL);
    }
    napi_value obj = ok_result(env, KD_OK);
    napi_set_named_property(env, obj, "data", data);
    return obj;
}

/* list(client, provider, prefix) -> { code, json, next, total } */
static napi_value js_list(napi_env env, napi_callback_info info) {
    napi_value argv[3] = {NULL, NULL, NULL};
    size_t argc = 3;
    get_args(env, info, argc, argv);
    kd_client_slot *slot = client_of(read_int(env, argv[0], 0));
    kd_provider *provider = provider_of(read_int(env, argv[1], 0));
    char *prefix = read_string(env, argv[2], NULL);
    if (slot == NULL || provider == NULL || !api_ready.load()) {
        free(prefix);
        return error_result(env, KD_E_INVALID_ARG);
    }
    uint32_t cap = KD_INITIAL_LIST_CAP;
    char *buf = (char *)malloc((size_t)cap + 1u);
    uint32_t needed = 0;
    if (buf == NULL) {
        free(prefix);
        return error_result(env, KD_E_INTERNAL);
    }
    kd_list_page page;
    memset(&page, 0, sizeof(page));
    kd_result code = api.list(slot->raw, provider, prefix, &page, buf, cap, &needed);
    /* The capacity protocol: the core reports the length it needs, so an oversize
     * page is re-read into a bigger buffer here rather than in ArkTS. The loop is
     * bounded by attempts rather than by a size ceiling, because a listing has no
     * maximum and the core always returns `next: None`, leaving no page to fall
     * back on. A real listing converges on the second call; the attempt bound is
     * what stops a listing that grows between the read and the copy from
     * allocating for ever. */
    for (int attempt = 0; code == KD_E_BUFFER_TOO_SMALL && needed > cap && attempt < 3; attempt++) {
        cap = needed;
        char *grown = (char *)realloc(buf, (size_t)cap + 1u);
        if (grown == NULL) {
            free(prefix);
            free(buf);
            return error_result(env, KD_E_INTERNAL);
        }
        buf = grown;
        memset(&page, 0, sizeof(page));
        code = api.list(slot->raw, provider, prefix, &page, buf, cap, &needed);
    }
    free(prefix);
    napi_value obj = error_result(env, code);
    if (code == KD_OK) {
        buf[needed] = '\0';
        set_string(env, obj, "json", buf);
        set_string(env, obj, "next", page.next);
        set_int(env, obj, "total", (int32_t)page.total);
    }
    free(buf);
    return obj;
}

/* remove(client, provider, uri) -> { code } */
static napi_value js_remove(napi_env env, napi_callback_info info) {
    napi_value argv[3] = {NULL, NULL, NULL};
    size_t argc = 3;
    get_args(env, info, argc, argv);
    kd_client_slot *slot = client_of(read_int(env, argv[0], 0));
    kd_provider *provider = provider_of(read_int(env, argv[1], 0));
    char *uri = read_string(env, argv[2], NULL);
    if (slot == NULL || provider == NULL || uri == NULL || !api_ready.load()) {
        free(uri);
        return error_result(env, KD_E_INVALID_ARG);
    }
    kd_result code = api.delete_fn(slot->raw, provider, uri);
    free(uri);
    return error_result(env, code);
}

/* sync(client, provider, restoreProbe) -> { code } */
static napi_value js_sync(napi_env env, napi_callback_info info) {
    napi_value argv[3] = {NULL, NULL, NULL};
    size_t argc = 3;
    get_args(env, info, argc, argv);
    kd_client_slot *slot = client_of(read_int(env, argv[0], 0));
    kd_provider *provider = provider_of(read_int(env, argv[1], 0));
    if (slot == NULL || provider == NULL || !api_ready.load()) {
        return error_result(env, KD_E_INVALID_ARG);
    }
    kd_sync_options options;
    memset(&options, 0, sizeof(options));
    options.restore_probe = read_bool(env, argv[2], false);
    return error_result(env, api.sync(slot->raw, provider, &options));
}

/* queueStats(client) -> { code, pending, oldestMs } */
static napi_value js_queue_stats(napi_env env, napi_callback_info info) {
    napi_value argv[1] = {NULL};
    size_t argc = 1;
    get_args(env, info, argc, argv);
    kd_client_slot *slot = client_of(read_int(env, argv[0], 0));
    if (slot == NULL || !api_ready.load()) {
        return error_result(env, KD_E_INVALID_ARG);
    }
    uint32_t pending = 0;
    uint64_t oldest = 0;
    kd_result code = api.queue_stats(slot->raw, &pending, &oldest);
    if (code != KD_OK) {
        return error_result(env, code);
    }
    napi_value obj = ok_result(env, code);
    set_int(env, obj, "pending", (int32_t)pending);
    set_long(env, obj, "oldestMs", (int64_t)oldest);
    return obj;
}

/* vaultEnable / vaultDisable (client, provider, passphrase) */
static napi_value vault_set(napi_env env, napi_callback_info info, int enabled) {
    napi_value argv[3] = {NULL, NULL, NULL};
    size_t argc = 3;
    get_args(env, info, argc, argv);
    kd_client_slot *slot = client_of(read_int(env, argv[0], 0));
    kd_provider *provider = provider_of(read_int(env, argv[1], 0));
    char *passphrase = read_string(env, argv[2], NULL);
    if (slot == NULL || provider == NULL || passphrase == NULL || !api_ready.load()) {
        free(passphrase);
        return error_result(env, KD_E_INVALID_ARG);
    }
    kd_result code = enabled ? api.vault_enable(slot->raw, provider, passphrase)
                             : api.vault_disable(slot->raw, provider, passphrase);
    free(passphrase);
    return error_result(env, code);
}

static napi_value js_vault_enable(napi_env env, napi_callback_info info) {
    return vault_set(env, info, 1);
}

static napi_value js_vault_disable(napi_env env, napi_callback_info info) {
    return vault_set(env, info, 0);
}

/* vaultStatus(client, provider) -> { code, enabled } */
static napi_value js_vault_status(napi_env env, napi_callback_info info) {
    napi_value argv[2] = {NULL, NULL};
    size_t argc = 2;
    get_args(env, info, argc, argv);
    kd_client_slot *slot = client_of(read_int(env, argv[0], 0));
    kd_provider *provider = provider_of(read_int(env, argv[1], 0));
    if (slot == NULL || provider == NULL || !api_ready.load()) {
        return error_result(env, KD_E_INVALID_ARG);
    }
    bool enabled = false;
    kd_result code = api.vault_status(slot->raw, provider, &enabled);
    if (code != KD_OK) {
        return error_result(env, code);
    }
    napi_value obj = ok_result(env, code);
    set_bool(env, obj, "enabled", enabled);
    return obj;
}

/* ------------------------------------------------------------------ */
/* Registration                                                        */
/* ------------------------------------------------------------------ */

#define EXPORT(name, fn)                                                       \
    do {                                                                       \
        napi_value value = NULL;                                               \
        napi_create_function(env, name, NAPI_AUTO_LENGTH, fn, NULL, &value);    \
        napi_set_named_property(env, exports, name, value);                     \
    } while (0)

static napi_value Init(napi_env env, napi_value exports) {
    /* One `Init` call per env, one ring mutex per slot per process:
     * `pthread_once` is what reconciles the two. */
    pthread_once(&ring_once, init_ring_locks);
    EXPORT("open", js_open);
    EXPORT("isOpen", js_is_open);
    EXPORT("lastError", js_last_error);
    EXPORT("errorMessage", js_error_message);
    EXPORT("clientNew", js_client_new);
    EXPORT("clientFree", js_client_free);
    EXPORT("providerCount", js_provider_count);
    EXPORT("providerInfoGet", js_provider_info_get);
    EXPORT("providerProbe", js_provider_probe);
    EXPORT("providerConnect", js_provider_connect);
    EXPORT("providerDisconnect", js_provider_disconnect);
    EXPORT("providerFree", js_provider_free);
    EXPORT("oauthStart", js_oauth_start);
    EXPORT("oauthComplete", js_oauth_complete);
    EXPORT("put", js_put);
    EXPORT("get", js_get);
    EXPORT("list", js_list);
    EXPORT("remove", js_remove);
    EXPORT("sync", js_sync);
    EXPORT("queueStats", js_queue_stats);
    EXPORT("vaultEnable", js_vault_enable);
    EXPORT("vaultDisable", js_vault_disable);
    EXPORT("vaultStatus", js_vault_status);
    EXPORT("statusSubscribe", js_status_subscribe);
    EXPORT("statusUnsubscribe", js_status_unsubscribe);
    EXPORT("statusLast", js_status_last);
    return exports;
}

/*
 * OHOS module registration. There is no `NAPI_MODULE` macro: the module is a
 * `napi_module` value handed to `napi_module_register` from a library
 * constructor, which the OHOS loader runs when the `.so` is imported. The name
 * must match the library the ArkTS side imports (`libkylindriver_napi.so`).
 */
static napi_module kylindriver_module = {
    1,                          /* nm_version */
    0,                          /* nm_flags */
    nullptr,                    /* nm_filename */
    Init,                       /* nm_register_func */
    "kylindriver_napi",         /* nm_modname */
    nullptr,                    /* nm_priv */
    {0, 0, 0, 0},               /* reserved */
};

extern "C" __attribute__((constructor)) void RegisterKylinDriverModule(void) {
    /*
     * OHOS has no keyring backend (`core/local/Cargo.toml`), so the core's
     * `OsCredStore` cannot persist a credential on this platform. The C ABI
     * chooses the in-memory store only through `KYLINDRIVER_CRED_STORE`, and an
     * ArkTS app has no process environment to set it in, so the shim seeds it
     * unless the host already selected a store.
     */
    setenv("KYLINDRIVER_CRED_STORE", "memory", 0);
    napi_module_register(&kylindriver_module);
}
