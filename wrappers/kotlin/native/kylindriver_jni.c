/*
 * JNI shim for the KylinDriver C ABI.
 *
 * This file contains no storage logic. It converts JVM values to the C types in
 * `kylindriver.h`, calls the core, and converts the results back. The core is
 * resolved with `dlopen` at run time (path supplied by
 * `KylinDriverNative.initCore`) rather than linked, mirroring the Python, Dart
 * and Swift wrappers: a host swaps the prebuilt `libkylindriver` without
 * relinking, and this shim carries no absolute build path.
 *
 * Result convention, kept uniform so the Kotlin side has one code path:
 *   every function returns `kd_result` (0 = KD_OK);
 *   outputs travel through `jlong[]`, `jbyteArray` or `String[]` arguments.
 *
 * The status callback needs care: the core invokes it from its own sync worker
 * thread, so the shim attaches that thread to the JVM for the duration of the
 * call. The callback context (`kd_jni_ctx`) is owned by the Kotlin client and
 * freed only after `kd_client_free` has joined the worker, which is what makes
 * it safe to delete the JVM global refs it holds.
 */

#include <jni.h>
#include <dlfcn.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "kylindriver.h"

/* ------------------------------------------------------------------ */
/* Core library, resolved at run time                                  */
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
} kd_api;

static kd_api api;
static int api_ready = 0;
static char last_error[512];

static void set_error(const char *format, const char *arg) {
    snprintf(last_error, sizeof(last_error), format, arg ? arg : "");
}

/* One `dlsym` per entry point: a partial binary fails here, with the name of
 * the missing symbol, instead of on first use. */
#define LOAD(field, symbol)                                                   \
    do {                                                                      \
        void *fn = dlsym(handle, symbol);                                     \
        if (fn == NULL) {                                                     \
            set_error("libkylindriver is missing %s - rebuild with scripts/build.py", symbol); \
            dlclose(handle);                                                  \
            free(path);                                                       \
            return KD_E_PROVIDER_UNAVAILABLE;                                 \
        }                                                                     \
        memcpy(&api.field, &fn, sizeof(fn));                                  \
    } while (0)

/* ------------------------------------------------------------------ */
/* JVM value conversion                                                */
/* ------------------------------------------------------------------ */

/* UTF-16 -> UTF-8. `GetStringUTFChars` yields *modified* UTF-8, which mangles
 * paths outside the BMP (emoji in a filename), so encode explicitly. */
static char *to_utf8(JNIEnv *env, jstring value) {
    if (value == NULL) {
        return NULL;
    }
    jsize len = (*env)->GetStringLength(env, value);
    const jchar *chars = (*env)->GetStringChars(env, value, NULL);
    if (chars == NULL) {
        return NULL;
    }
    size_t cap = (size_t)len * 3 + 1;
    char *out = malloc(cap);
    if (out == NULL) {
        (*env)->ReleaseStringChars(env, value, chars);
        return NULL;
    }
    size_t n = 0;
    for (jsize i = 0; i < len; i++) {
        unsigned int cp = chars[i];
        if (cp >= 0xD800 && cp <= 0xDBFF && i + 1 < len) {
            unsigned int lo = chars[i + 1];
            if (lo >= 0xDC00 && lo <= 0xDFFF) {
                cp = 0x10000u + ((cp - 0xD800u) << 10) + (lo - 0xDC00u);
                i++;
            }
        }
        if (cp < 0x80) {
            out[n++] = (char)cp;
        } else if (cp < 0x800) {
            out[n++] = (char)(0xC0 | (cp >> 6));
            out[n++] = (char)(0x80 | (cp & 0x3F));
        } else if (cp < 0x10000) {
            out[n++] = (char)(0xE0 | (cp >> 12));
            out[n++] = (char)(0x80 | ((cp >> 6) & 0x3F));
            out[n++] = (char)(0x80 | (cp & 0x3F));
        } else {
            out[n++] = (char)(0xF0 | (cp >> 18));
            out[n++] = (char)(0x80 | ((cp >> 12) & 0x3F));
            out[n++] = (char)(0x80 | ((cp >> 6) & 0x3F));
            out[n++] = (char)(0x80 | (cp & 0x3F));
        }
    }
    out[n] = '\0';
    (*env)->ReleaseStringChars(env, value, chars);
    return out;
}

/* UTF-8 -> JVM string, written as raw UTF-16 so multi-byte text survives. */
static jstring new_string(JNIEnv *env, const char *utf8) {
    if (utf8 == NULL) {
        return NULL;
    }
    size_t len = strlen(utf8);
    jchar *buf = malloc((len + 1) * sizeof(jchar));
    if (buf == NULL) {
        return NULL;
    }
    size_t n = 0;
    size_t i = 0;
    while (i < len) {
        unsigned char c = (unsigned char)utf8[i];
        unsigned int cp;
        int extra;
        if (c < 0x80) {
            cp = c;
            extra = 0;
        } else if ((c & 0xE0) == 0xC0) {
            cp = c & 0x1Fu;
            extra = 1;
        } else if ((c & 0xF0) == 0xE0) {
            cp = c & 0x0Fu;
            extra = 2;
        } else if ((c & 0xF8) == 0xF0) {
            cp = c & 0x07u;
            extra = 3;
        } else {
            cp = 0xFFFD;
            extra = 0;
        }
        i++;
        for (int k = 0; k < extra; k++, i++) {
            if (i >= len || ((unsigned char)utf8[i] & 0xC0) != 0x80) {
                cp = 0xFFFD;
                break;
            }
            cp = (cp << 6) | ((unsigned char)utf8[i] & 0x3Fu);
        }
        if (cp >= 0x10000u) {
            cp -= 0x10000u;
            buf[n++] = (jchar)(0xD800u + (cp >> 10));
            buf[n++] = (jchar)(0xDC00u + (cp & 0x3FFu));
        } else {
            buf[n++] = (jchar)cp;
        }
    }
    jstring out = (*env)->NewString(env, buf, (jsize)n);
    free(buf);
    return out;
}

static void set_string(JNIEnv *env, jobjectArray array, jsize index, const char *utf8) {
    if (array == NULL) {
        return;
    }
    jstring value = new_string(env, utf8);
    (*env)->SetObjectArrayElement(env, array, index, value);
    if (value != NULL) {
        (*env)->DeleteLocalRef(env, value);
    }
}

static void set_long(JNIEnv *env, jlongArray array, jsize index, jlong value) {
    if (array == NULL) {
        return;
    }
    (*env)->SetLongArrayRegion(env, array, index, 1, &value);
}

/* ------------------------------------------------------------------ */
/* Status callback context                                             */
/* ------------------------------------------------------------------ */

typedef struct kd_jni_ctx {
    JavaVM *vm;
    jobject listener;          /* global ref, replaced on re-subscribe */
    jclass bridge;             /* global ref to StatusBridge */
    jmethodID dispatch;        /* StatusBridge.dispatch(...) */
    pthread_mutex_t lock;
    /* Number of trampolines that copied `listener` and have not returned from
     * the JVM call yet. Guarded by `lock`, which is how a replaced listener can
     * be released as soon as it is provably unused. */
    int dispatching;
    jobject *retired;          /* old listener refs, kept until ctx_free */
    size_t retired_len;
    size_t retired_cap;
} kd_jni_ctx;

static void ctx_free(kd_jni_ctx *ctx) {
    if (ctx == NULL) {
        return;
    }
    JNIEnv *env = NULL;
    int attached = 0;
    if ((*ctx->vm)->GetEnv(ctx->vm, (void **)&env, JNI_VERSION_1_6) == JNI_EDETACHED) {
        if ((*ctx->vm)->AttachCurrentThread(ctx->vm, (void **)&env, NULL) != JNI_OK) {
            env = NULL;
        } else {
            attached = 1;
        }
    }
    if (env != NULL) {
        if (ctx->listener != NULL) {
            (*env)->DeleteGlobalRef(env, ctx->listener);
        }
        for (size_t i = 0; i < ctx->retired_len; i++) {
            (*env)->DeleteGlobalRef(env, ctx->retired[i]);
        }
        if (ctx->bridge != NULL) {
            (*env)->DeleteGlobalRef(env, ctx->bridge);
        }
    }
    free(ctx->retired);
    pthread_mutex_destroy(&ctx->lock);
    free(ctx);
    if (attached) {
        (*ctx->vm)->DetachCurrentThread(ctx->vm);
    }
}

/* A failed JNI lookup leaves its throwable pending. Returning an error code from
 * the native method means the Kotlin side throws a KylinDriverException on top of
 * it, and throwing while an exception is pending is an illegal JNI state (a
 * verifying JVM aborts). Every failure path that ran a class or method lookup
 * clears first: the `kd_result` code carries what went wrong, not the throwable. */
static void clear_pending_exception(JNIEnv *env) {
    if ((*env)->ExceptionCheck(env)) {
        (*env)->ExceptionClear(env);
    }
}

/* Runs on the core's sync worker thread, which the JVM does not know about. */
static void status_trampoline(void *user_data, const kd_status_event *event) {
    kd_jni_ctx *ctx = (kd_jni_ctx *)user_data;
    if (ctx == NULL || event == NULL) {
        return;
    }
    JNIEnv *env = NULL;
    int attached = 0;
    jint state = (*ctx->vm)->GetEnv(ctx->vm, (void **)&env, JNI_VERSION_1_6);
    if (state == JNI_EDETACHED) {
        if ((*ctx->vm)->AttachCurrentThreadAsDaemon(ctx->vm, (void **)&env, NULL) != JNI_OK) {
            return;  /* JVM shutting down: drop the event, never crash */
        }
        attached = 1;
    } else if (state != JNI_OK) {
        return;
    }

    pthread_mutex_lock(&ctx->lock);
    jobject listener = ctx->listener;
    jclass bridge = ctx->bridge;
    jmethodID dispatch = ctx->dispatch;
    /* Counting in under the same mutex the listener swap takes is what makes
     * "dispatching == 0" a proof that no frame holds the ref. */
    if (listener != NULL && dispatch != NULL && bridge != NULL) {
        ctx->dispatching++;
    } else {
        listener = NULL;
    }
    pthread_mutex_unlock(&ctx->lock);

    if (listener != NULL) {
        jstring provider_id = new_string(env, event->provider_id);
        jstring message = new_string(env, event->message);
        (*env)->CallStaticVoidMethod(env, bridge, dispatch, listener, (jint)event->kind,
                                     provider_id, (jint)event->pending, (jint)event->total,
                                     (jint)event->error_code, message);
        /* A host listener must never unwind through the C ABI. StatusBridge
         * already catches Throwable; this is the belt-and-braces clear. */
        clear_pending_exception(env);
        if (provider_id != NULL) {
            (*env)->DeleteLocalRef(env, provider_id);
        }
        if (message != NULL) {
            (*env)->DeleteLocalRef(env, message);
        }
        pthread_mutex_lock(&ctx->lock);
        ctx->dispatching--;
        pthread_mutex_unlock(&ctx->lock);
    }

    if (attached) {
        (*ctx->vm)->DetachCurrentThread(ctx->vm);
    }
}

/* Replace the current listener. A ref that a trampoline may still hold cannot
 * be deleted yet, so it is retired and released at ctx_free; "dispatching == 0"
 * proves none does, and then the old listener is released right here so a host
 * that re-subscribes for years does not accumulate global refs. */
static int ctx_set_listener(JNIEnv *env, kd_jni_ctx *ctx, jobject listener) {
    jobject next = (*env)->NewGlobalRef(env, listener);
    if (next == NULL) {
        clear_pending_exception(env);
        return KD_E_INTERNAL;
    }
    pthread_mutex_lock(&ctx->lock);
    jobject previous = ctx->listener;
    int release_now = previous != NULL && ctx->dispatching == 0;
    if (previous != NULL && !release_now) {
        if (ctx->retired_len == ctx->retired_cap) {
            size_t cap = ctx->retired_cap == 0 ? 4 : ctx->retired_cap * 2;
            jobject *grown = realloc(ctx->retired, cap * sizeof(jobject));
            if (grown == NULL) {
                pthread_mutex_unlock(&ctx->lock);
                (*env)->DeleteGlobalRef(env, next);
                return KD_E_INTERNAL;
            }
            ctx->retired = grown;
            ctx->retired_cap = cap;
        }
        ctx->retired[ctx->retired_len++] = previous;
    }
    ctx->listener = next;
    pthread_mutex_unlock(&ctx->lock);
    if (release_now) {
        (*env)->DeleteGlobalRef(env, previous);
    }
    return KD_OK;
}

/* ------------------------------------------------------------------ */
/* Entry points                                                        */
/* ------------------------------------------------------------------ */

JNIEXPORT jint JNICALL Java_io_kylinlab_kylindriver_KylinDriverNative_initCore
  (JNIEnv *env, jobject self, jstring library_path) {
    (void)self;
    if (api_ready) {
        return KD_OK;
    }
    char *path = to_utf8(env, library_path);
    if (path == NULL) {
        set_error("library path is null%s", "");
        return KD_E_INVALID_ARG;
    }
    void *handle = dlopen(path, RTLD_NOW | RTLD_LOCAL);
    if (handle == NULL) {
        const char *reason = dlerror();
        snprintf(last_error, sizeof(last_error), "cannot load libkylindriver at %s: %s",
                 path, reason != NULL ? reason : "unknown dlopen failure");
        free(path);
        return KD_E_PROVIDER_UNAVAILABLE;
    }

    LOAD(client_new, "kd_client_new");
    LOAD(client_free, "kd_client_free");
    LOAD(provider_count, "kd_provider_count");
    LOAD(provider_info_get, "kd_provider_info_get");
    LOAD(provider_probe, "kd_provider_probe");
    LOAD(provider_connect, "kd_provider_connect");
    LOAD(provider_disconnect, "kd_provider_disconnect");
    LOAD(provider_free, "kd_provider_free");
    LOAD(provider_oauth_start, "kd_provider_oauth_start");
    LOAD(provider_oauth_complete, "kd_provider_oauth_complete");
    LOAD(put, "kd_put");
    LOAD(get, "kd_get");
    LOAD(list, "kd_list");
    LOAD(delete, "kd_delete");
    LOAD(sync, "kd_sync");
    LOAD(queue_stats, "kd_queue_stats");
    LOAD(vault_enable, "kd_vault_enable");
    LOAD(vault_disable, "kd_vault_disable");
    LOAD(vault_status, "kd_vault_status");
    LOAD(status_subscribe, "kd_status_subscribe");
    LOAD(status_unsubscribe, "kd_status_unsubscribe");
    LOAD(status_last, "kd_status_last");
    LOAD(error_message, "kd_error_message");
    LOAD(version, "kd_version");

    free(path);
    api_ready = 1;
    last_error[0] = '\0';
    return KD_OK;
}

JNIEXPORT jstring JNICALL Java_io_kylinlab_kylindriver_KylinDriverNative_lastError
  (JNIEnv *env, jobject self) {
    (void)self;
    if (last_error[0] == '\0') {
        return NULL;
    }
    return new_string(env, last_error);
}

JNIEXPORT jstring JNICALL Java_io_kylinlab_kylindriver_KylinDriverNative_errorMessage
  (JNIEnv *env, jobject self, jint code) {
    (void)self;
    if (!api_ready) {
        return NULL;
    }
    return new_string(env, api.error_message((kd_result)code));
}

JNIEXPORT jint JNICALL Java_io_kylinlab_kylindriver_KylinDriverNative_version
  (JNIEnv *env, jobject self) {
    (void)env;
    (void)self;
    if (!api_ready) {
        return 0;
    }
    return (jint)api.version();
}

JNIEXPORT jint JNICALL Java_io_kylinlab_kylindriver_KylinDriverNative_clientNew
  (JNIEnv *env, jobject self, jstring data_dir, jlong interval_ms, jboolean on_reconnect,
   jboolean metered_ok, jint log_level, jlongArray out) {
    (void)self;
    if (!api_ready) {
        return KD_E_PROVIDER_UNAVAILABLE;
    }
    char *dir = to_utf8(env, data_dir);
    if (dir == NULL) {
        return KD_E_INVALID_ARG;
    }
    kd_client_config config;
    memset(&config, 0, sizeof(config));
    config.data_dir = dir;
    config.interval_ms = (uint64_t)interval_ms;
    config.on_reconnect = on_reconnect == JNI_TRUE;
    config.metered_ok = metered_ok == JNI_TRUE;
    config.log_level = (int32_t)log_level;

    kd_client *client = NULL;
    kd_result code = api.client_new(&config, &client);
    free(dir);
    if (code == KD_OK) {
        set_long(env, out, 0, (jlong)(intptr_t)client);
    }
    return (jint)code;
}

/* `ctx` is the status callback context (0 when never subscribed). The core's
 * `kd_client_free` joins the sync worker, so once it returns no trampoline can
 * still be running and the JVM refs inside the context can be released. */
JNIEXPORT void JNICALL Java_io_kylinlab_kylindriver_KylinDriverNative_clientFree
  (JNIEnv *env, jobject self, jlong client, jlong ctx) {
    (void)env;
    (void)self;
    if (!api_ready || client == 0) {
        return;
    }
    kd_client *handle = (kd_client *)(intptr_t)client;
    if (ctx != 0) {
        api.status_unsubscribe(handle);
    }
    api.client_free(handle);
    ctx_free((kd_jni_ctx *)(intptr_t)ctx);
}

JNIEXPORT jint JNICALL Java_io_kylinlab_kylindriver_KylinDriverNative_providerCount
  (JNIEnv *env, jobject self, jlong client, jlongArray out) {
    (void)self;
    if (!api_ready) {
        return KD_E_PROVIDER_UNAVAILABLE;
    }
    uint32_t count = 0;
    kd_result code = api.provider_count((kd_client *)(intptr_t)client, &count);
    if (code == KD_OK) {
        set_long(env, out, 0, (jlong)count);
    }
    return (jint)code;
}

/* out = [kind, label, displayName, "1"/"0" available] */
JNIEXPORT jint JNICALL Java_io_kylinlab_kylindriver_KylinDriverNative_providerInfoGet
  (JNIEnv *env, jobject self, jlong client, jint index, jobjectArray out) {
    (void)self;
    if (!api_ready) {
        return KD_E_PROVIDER_UNAVAILABLE;
    }
    kd_provider_info info;
    memset(&info, 0, sizeof(info));
    kd_result code = api.provider_info_get((kd_client *)(intptr_t)client, (uint32_t)index, &info);
    if (code != KD_OK) {
        return (jint)code;
    }
    set_string(env, out, 0, info.kind);
    set_string(env, out, 1, info.label);
    set_string(env, out, 2, info.display_name);
    set_string(env, out, 3, info.available ? "1" : "0");
    return KD_OK;
}

JNIEXPORT jint JNICALL Java_io_kylinlab_kylindriver_KylinDriverNative_providerProbe
  (JNIEnv *env, jobject self, jlong client, jstring kind, jlongArray numbers, jobjectArray texts) {
    (void)self;
    if (!api_ready) {
        return KD_E_PROVIDER_UNAVAILABLE;
    }
    char *name = to_utf8(env, kind);
    if (name == NULL) {
        return KD_E_INVALID_ARG;
    }
    kd_probe_result result;
    memset(&result, 0, sizeof(result));
    kd_result code = api.provider_probe((kd_client *)(intptr_t)client, name, &result);
    free(name);
    if (code != KD_OK) {
        return (jint)code;
    }
    set_long(env, numbers, 0, result.available ? 1 : 0);
    set_string(env, texts, 0, result.detail);
    return KD_OK;
}

JNIEXPORT jint JNICALL Java_io_kylinlab_kylindriver_KylinDriverNative_providerConnect
  (JNIEnv *env, jobject self, jlong client, jstring kind, jstring label, jstring endpoint,
   jstring username, jstring password, jlongArray out) {
    (void)self;
    if (!api_ready) {
        return KD_E_PROVIDER_UNAVAILABLE;
    }
    char *c_kind = to_utf8(env, kind);
    char *c_label = to_utf8(env, label);
    char *c_endpoint = to_utf8(env, endpoint);
    char *c_username = to_utf8(env, username);
    char *c_password = to_utf8(env, password);
    if (c_kind == NULL) {
        free(c_label); free(c_endpoint); free(c_username); free(c_password);
        return KD_E_INVALID_ARG;
    }
    kd_connect_request request;
    request.kind = c_kind;
    request.label = c_label;
    request.endpoint = c_endpoint;
    request.username = c_username;
    request.password = c_password;

    kd_provider *provider = NULL;
    kd_result code = api.provider_connect((kd_client *)(intptr_t)client, &request, &provider);
    free(c_kind); free(c_label); free(c_endpoint); free(c_username); free(c_password);
    if (code == KD_OK) {
        set_long(env, out, 0, (jlong)(intptr_t)provider);
    }
    return (jint)code;
}

JNIEXPORT jint JNICALL Java_io_kylinlab_kylindriver_KylinDriverNative_providerDisconnect
  (JNIEnv *env, jobject self, jlong client, jlong provider) {
    (void)env;
    (void)self;
    if (!api_ready) {
        return KD_E_PROVIDER_UNAVAILABLE;
    }
    return (jint)api.provider_disconnect((kd_client *)(intptr_t)client,
                                        (kd_provider *)(intptr_t)provider);
}

JNIEXPORT void JNICALL Java_io_kylinlab_kylindriver_KylinDriverNative_providerFree
  (JNIEnv *env, jobject self, jlong provider) {
    (void)env;
    (void)self;
    if (!api_ready || provider == 0) {
        return;
    }
    api.provider_free((kd_provider *)(intptr_t)provider);
}

JNIEXPORT jint JNICALL Java_io_kylinlab_kylindriver_KylinDriverNative_providerOauthStart
  (JNIEnv *env, jobject self, jlong client, jstring kind, jbyteArray buffer, jlongArray out_len) {
    (void)self;
    if (!api_ready) {
        return KD_E_PROVIDER_UNAVAILABLE;
    }
    char *name = to_utf8(env, kind);
    if (name == NULL) {
        return KD_E_INVALID_ARG;
    }
    uint32_t needed = 0;
    jsize cap = buffer != NULL ? (*env)->GetArrayLength(env, buffer) : 0;
    char *scratch = NULL;
    if (cap > 0) {
        scratch = malloc((size_t)cap + 1);
        if (scratch == NULL) {
            free(name);
            return KD_E_INTERNAL;
        }
        memset(scratch, 0, (size_t)cap + 1);
    }
    kd_result code = api.provider_oauth_start((kd_client *)(intptr_t)client, name, scratch,
                                              (uint32_t)cap, &needed);
    free(name);
    set_long(env, out_len, 0, (jlong)needed);
    if (code == KD_OK && scratch != NULL) {
        (*env)->SetByteArrayRegion(env, buffer, 0, (jsize)needed, (const jbyte *)scratch);
    }
    free(scratch);
    return (jint)code;
}

JNIEXPORT jint JNICALL Java_io_kylinlab_kylindriver_KylinDriverNative_providerOauthComplete
  (JNIEnv *env, jobject self, jlong client, jstring redirect_url) {
    (void)self;
    if (!api_ready) {
        return KD_E_PROVIDER_UNAVAILABLE;
    }
    char *url = to_utf8(env, redirect_url);
    if (url == NULL) {
        return KD_E_INVALID_ARG;
    }
    kd_result code = api.provider_oauth_complete((kd_client *)(intptr_t)client, url);
    free(url);
    return (jint)code;
}

JNIEXPORT jint JNICALL Java_io_kylinlab_kylindriver_KylinDriverNative_put
  (JNIEnv *env, jobject self, jlong client, jlong provider, jstring path, jbyteArray data) {
    (void)self;
    if (!api_ready) {
        return KD_E_PROVIDER_UNAVAILABLE;
    }
    char *c_path = to_utf8(env, path);
    if (c_path == NULL) {
        return KD_E_INVALID_ARG;
    }
    jsize len = data != NULL ? (*env)->GetArrayLength(env, data) : 0;
    uint8_t *bytes = NULL;
    if (len > 0) {
        bytes = malloc((size_t)len);
        if (bytes == NULL) {
            free(c_path);
            return KD_E_INTERNAL;
        }
        (*env)->GetByteArrayRegion(env, data, 0, len, (jbyte *)bytes);
    }
    kd_result code = api.put((kd_client *)(intptr_t)client, (kd_provider *)(intptr_t)provider,
                             c_path, bytes, (uint64_t)len);
    free(bytes);
    free(c_path);
    return (jint)code;
}

JNIEXPORT jint JNICALL Java_io_kylinlab_kylindriver_KylinDriverNative_get
  (JNIEnv *env, jobject self, jlong client, jlong provider, jstring path, jbyteArray buffer,
   jlongArray out_len) {
    (void)self;
    if (!api_ready) {
        return KD_E_PROVIDER_UNAVAILABLE;
    }
    char *c_path = to_utf8(env, path);
    if (c_path == NULL) {
        return KD_E_INVALID_ARG;
    }
    jsize cap = buffer != NULL ? (*env)->GetArrayLength(env, buffer) : 0;
    uint8_t *scratch = NULL;
    if (cap > 0) {
        scratch = malloc((size_t)cap);
        if (scratch == NULL) {
            free(c_path);
            return KD_E_INTERNAL;
        }
    }
    uint64_t needed = 0;
    kd_result code = api.get((kd_client *)(intptr_t)client, (kd_provider *)(intptr_t)provider,
                             c_path, scratch, (uint64_t)cap, &needed);
    free(c_path);
    set_long(env, out_len, 0, (jlong)needed);
    if (code == KD_OK && scratch != NULL) {
        (*env)->SetByteArrayRegion(env, buffer, 0, (jsize)needed, (const jbyte *)scratch);
    }
    free(scratch);
    return (jint)code;
}

JNIEXPORT jint JNICALL Java_io_kylinlab_kylindriver_KylinDriverNative_list
  (JNIEnv *env, jobject self, jlong client, jlong provider, jstring prefix, jbyteArray buffer,
   jlongArray out_len) {
    (void)self;
    if (!api_ready) {
        return KD_E_PROVIDER_UNAVAILABLE;
    }
    char *c_prefix = to_utf8(env, prefix);
    if (c_prefix == NULL && prefix != NULL) {
        return KD_E_INVALID_ARG;
    }
    jsize cap = buffer != NULL ? (*env)->GetArrayLength(env, buffer) : 0;
    char *scratch = NULL;
    if (cap > 0) {
        scratch = malloc((size_t)cap + 1);
        if (scratch == NULL) {
            free(c_prefix);
            return KD_E_INTERNAL;
        }
        memset(scratch, 0, (size_t)cap + 1);
    }
    kd_list_page page;
    memset(&page, 0, sizeof(page));
    uint32_t needed = 0;
    kd_result code = api.list((kd_client *)(intptr_t)client, (kd_provider *)(intptr_t)provider,
                              c_prefix, &page, scratch,
                              scratch != NULL ? (uint32_t)(*env)->GetArrayLength(env, buffer) : 0,
                              &needed);
    free(c_prefix);
    set_long(env, out_len, 0, (jlong)needed);
    if (code == KD_OK && scratch != NULL) {
        (*env)->SetByteArrayRegion(env, buffer, 0, (jsize)needed, (const jbyte *)scratch);
    }
    free(scratch);
    return (jint)code;
}

JNIEXPORT jint JNICALL Java_io_kylinlab_kylindriver_KylinDriverNative_delete
  (JNIEnv *env, jobject self, jlong client, jlong provider, jstring path) {
    (void)self;
    if (!api_ready) {
        return KD_E_PROVIDER_UNAVAILABLE;
    }
    char *c_path = to_utf8(env, path);
    if (c_path == NULL) {
        return KD_E_INVALID_ARG;
    }
    kd_result code = api.delete((kd_client *)(intptr_t)client, (kd_provider *)(intptr_t)provider,
                                c_path);
    free(c_path);
    return (jint)code;
}

JNIEXPORT jint JNICALL Java_io_kylinlab_kylindriver_KylinDriverNative_sync
  (JNIEnv *env, jobject self, jlong client, jlong provider, jboolean restore_probe) {
    (void)env;
    (void)self;
    if (!api_ready) {
        return KD_E_PROVIDER_UNAVAILABLE;
    }
    kd_sync_options options;
    memset(&options, 0, sizeof(options));
    options.restore_probe = restore_probe == JNI_TRUE;
    return (jint)api.sync((kd_client *)(intptr_t)client, (kd_provider *)(intptr_t)provider,
                          &options);
}

JNIEXPORT jint JNICALL Java_io_kylinlab_kylindriver_KylinDriverNative_queueStats
  (JNIEnv *env, jobject self, jlong client, jlongArray out) {
    (void)self;
    if (!api_ready) {
        return KD_E_PROVIDER_UNAVAILABLE;
    }
    uint32_t pending = 0;
    uint64_t oldest = 0;
    kd_result code = api.queue_stats((kd_client *)(intptr_t)client, &pending, &oldest);
    if (code == KD_OK) {
        set_long(env, out, 0, (jlong)pending);
        set_long(env, out, 1, (jlong)oldest);
    }
    return (jint)code;
}

JNIEXPORT jint JNICALL Java_io_kylinlab_kylindriver_KylinDriverNative_vaultEnable
  (JNIEnv *env, jobject self, jlong client, jlong provider, jstring passphrase) {
    (void)self;
    if (!api_ready) {
        return KD_E_PROVIDER_UNAVAILABLE;
    }
    char *secret = to_utf8(env, passphrase);
    if (secret == NULL) {
        return KD_E_INVALID_ARG;
    }
    kd_result code = api.vault_enable((kd_client *)(intptr_t)client,
                                      (kd_provider *)(intptr_t)provider, secret);
    memset(secret, 0, strlen(secret));
    free(secret);
    return (jint)code;
}

JNIEXPORT jint JNICALL Java_io_kylinlab_kylindriver_KylinDriverNative_vaultDisable
  (JNIEnv *env, jobject self, jlong client, jlong provider, jstring passphrase) {
    (void)self;
    if (!api_ready) {
        return KD_E_PROVIDER_UNAVAILABLE;
    }
    char *secret = to_utf8(env, passphrase);
    if (secret == NULL) {
        return KD_E_INVALID_ARG;
    }
    kd_result code = api.vault_disable((kd_client *)(intptr_t)client,
                                       (kd_provider *)(intptr_t)provider, secret);
    memset(secret, 0, strlen(secret));
    free(secret);
    return (jint)code;
}

JNIEXPORT jint JNICALL Java_io_kylinlab_kylindriver_KylinDriverNative_vaultStatus
  (JNIEnv *env, jobject self, jlong client, jlong provider, jlongArray out) {
    (void)self;
    if (!api_ready) {
        return KD_E_PROVIDER_UNAVAILABLE;
    }
    bool enabled = false;
    kd_result code = api.vault_status((kd_client *)(intptr_t)client,
                                      (kd_provider *)(intptr_t)provider, &enabled);
    if (code == KD_OK) {
        set_long(env, out, 0, enabled ? 1 : 0);
    }
    return (jint)code;
}

/* Creates the callback context once, before the client exists, so the Kotlin
 * client has exactly one owner for it from the start: re-subscribes only swap
 * the listener slot, and nothing can orphan a context that nobody allocated.
 * `status_context_free` is for the constructor's own error path; a context that
 * outlives its client is released by `client_free`. */
JNIEXPORT jint JNICALL Java_io_kylinlab_kylindriver_KylinDriverNative_statusContextNew
  (JNIEnv *env, jobject self, jlongArray out) {
    (void)self;
    if (!api_ready) {
        return KD_E_PROVIDER_UNAVAILABLE;
    }
    kd_jni_ctx *ctx = calloc(1, sizeof(kd_jni_ctx));
    if (ctx == NULL) {
        return KD_E_INTERNAL;
    }
    if ((*env)->GetJavaVM(env, &ctx->vm) != JNI_OK) {
        free(ctx);
        return KD_E_INTERNAL;
    }
    pthread_mutex_init(&ctx->lock, NULL);
    jclass local = (*env)->FindClass(env, "io/kylinlab/kylindriver/StatusBridge");
    if (local == NULL) {
        clear_pending_exception(env);
        ctx_free(ctx);
        return KD_E_INTERNAL;
    }
    ctx->bridge = (jclass)(*env)->NewGlobalRef(env, local);
    (*env)->DeleteLocalRef(env, local);
    if (ctx->bridge == NULL) {
        clear_pending_exception(env);
        ctx_free(ctx);
        return KD_E_INTERNAL;
    }
    ctx->dispatch = (*env)->GetStaticMethodID(
        env, ctx->bridge, "dispatch",
        "(Ljava/lang/Object;ILjava/lang/String;IIILjava/lang/String;)V");
    if (ctx->dispatch == NULL) {
        clear_pending_exception(env);
        ctx_free(ctx);
        return KD_E_INTERNAL;
    }
    set_long(env, out, 0, (jlong)(intptr_t)ctx);
    return KD_OK;
}

JNIEXPORT void JNICALL Java_io_kylinlab_kylindriver_KylinDriverNative_statusContextFree
  (JNIEnv *env, jobject self, jlong ctx_ptr) {
    (void)env;
    (void)self;
    ctx_free((kd_jni_ctx *)(intptr_t)ctx_ptr);
}

/* Replaces the listener on the client's one and only context. */
JNIEXPORT jint JNICALL Java_io_kylinlab_kylindriver_KylinDriverNative_statusSubscribe
  (JNIEnv *env, jobject self, jlong client, jlong ctx_ptr, jobject listener) {
    (void)self;
    if (!api_ready) {
        return KD_E_PROVIDER_UNAVAILABLE;
    }
    kd_jni_ctx *ctx = (kd_jni_ctx *)(intptr_t)ctx_ptr;
    if (ctx == NULL) {
        return KD_E_INVALID_ARG;
    }
    int status = ctx_set_listener(env, ctx, listener);
    if (status != KD_OK) {
        return (jint)status;
    }
    return (jint)api.status_subscribe((kd_client *)(intptr_t)client, status_trampoline, ctx);
}

JNIEXPORT jint JNICALL Java_io_kylinlab_kylindriver_KylinDriverNative_statusUnsubscribe
  (JNIEnv *env, jobject self, jlong client) {
    (void)env;
    (void)self;
    if (!api_ready) {
        return KD_E_PROVIDER_UNAVAILABLE;
    }
    return (jint)api.status_unsubscribe((kd_client *)(intptr_t)client);
}

/* numbers = [kind, pending, total, errorCode]; texts = [providerId, message] */
JNIEXPORT jint JNICALL Java_io_kylinlab_kylindriver_KylinDriverNative_statusLast
  (JNIEnv *env, jobject self, jlong client, jlongArray numbers, jobjectArray texts) {
    (void)self;
    if (!api_ready) {
        return KD_E_PROVIDER_UNAVAILABLE;
    }
    kd_status_event event;
    memset(&event, 0, sizeof(event));
    kd_result code = api.status_last((kd_client *)(intptr_t)client, &event);
    if (code != KD_OK) {
        return (jint)code;
    }
    set_long(env, numbers, 0, (jlong)event.kind);
    set_long(env, numbers, 1, (jlong)event.pending);
    set_long(env, numbers, 2, (jlong)event.total);
    set_long(env, numbers, 3, (jlong)event.error_code);
    set_string(env, texts, 0, event.provider_id);
    set_string(env, texts, 1, event.message);
    return KD_OK;
}
