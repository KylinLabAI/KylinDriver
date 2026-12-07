package io.kylinlab.kylindriver

import java.io.File

/**
 * The JNI surface (`native/kylindriver_jni.c`), plus the two library lookups.
 *
 * Nothing here is public API: hosts use [StorageClient]. Every function returns
 * a `kd_result` and writes its outputs into the arrays it is given, so the
 * Kotlin side has exactly one error path.
 */
internal object KylinDriverNative {
    private val osName: String = System.getProperty("os.name").orEmpty().lowercase()

    private val shimName: String = when {
        osName.contains("mac") || osName.contains("darwin") -> "libkylindriver_jni.dylib"
        osName.contains("win") -> "kylindriver_jni.dll"
        else -> "libkylindriver_jni.so"
    }

    private val coreName: String = when {
        osName.contains("mac") || osName.contains("darwin") -> "libkylindriver.dylib"
        osName.contains("win") -> "kylindriver.dll"
        else -> "libkylindriver.so"
    }

    /** Loads the shim, then the core it should resolve. Throws when either is missing. */
    private val loaded: Unit = run {
        val searched = mutableListOf<String>()
        val shim = resolveShim(searched)
        if (shim == null) {
            // A packaged host — Android with both libraries as jniLibs, or a jar
            // that embeds the shim — has no filesystem path to hand `System.load`,
            // so the platform loader resolves it by name there.
            try {
                System.loadLibrary("kylindriver_jni")
            } catch (error: UnsatisfiedLinkError) {
                throw IllegalStateException(shimMissingMessage(searched), error)
            }
        } else {
            System.load(shim)
        }
        val code = initCore(resolveCore())
        if (code != KdCode.OK.raw) {
            throw IllegalStateException(
                "KylinDriver could not open libkylindriver: ${lastError() ?: "unknown error"}",
            )
        }
    }

    fun ensureLoaded() = loaded

    /** Absolute path of the shim, or `null` when the file lookup found nothing. */
    private fun resolveShim(searched: MutableList<String>): String? {
        // The wrapper's own build output, relative to the directory the JVM was
        // started in (wrappers/kotlin, or the wrapper root when run from a jar).
        for (dir in walkUp(File(System.getProperty("user.dir") ?: "."))) {
            for (relative in listOf("build/jni", "build/native", "build/kotlin/jni")) {
                val candidate = File(dir, "$relative/$shimName")
                searched += candidate.path
                if (candidate.isFile) return candidate.absolutePath
            }
            // Only the wrapper root and one level above carry a build folder.
            if (File(dir, "src/main/kotlin").isDirectory) break
        }
        for (entry in System.getProperty("java.library.path").orEmpty().split(File.pathSeparator)) {
            if (entry.isBlank()) continue
            val candidate = File(entry, shimName)
            searched += candidate.path
            if (candidate.isFile) return candidate.absolutePath
        }
        return null
    }

    private fun shimMissingMessage(searched: List<String>): String =
        "libkylindriver_jni was not found. Build it with wrappers/kotlin/build.sh, " +
            "or package it as a jniLib so System.loadLibrary resolves it. Searched:\n" +
            searched.joinToString("\n") { "  $it" }

    /** Core library discovery from app-owned build/package paths only. */
    private fun resolveCore(): String {
        val searched = mutableListOf<String>()
        if (osName.contains("android")) {
            // The APK/AAR installs the slice into nativeLibraryDir; the shim's
            // dlopen resolves the bare name through the package namespace.
            return coreName
        }
        for (dir in walkUp(File(System.getProperty("user.dir") ?: "."))) {
            for (profile in listOf("release", "debug")) {
                val candidate = File(dir, "target/$profile/$coreName")
                searched += candidate.path
                if (candidate.isFile) return candidate.absolutePath
            }
            val buildRoot = File(dir, "build")
            val children = buildRoot.listFiles()?.sortedBy { it.name }.orEmpty()
            for (child in children) {
                for (profile in listOf("release", "debug")) {
                    val nested = File(child, "$profile/lib/$coreName")
                    searched += nested.path
                    if (nested.isFile) return nested.absolutePath
                }
                val candidate = File(child, coreName)
                searched += candidate.path
                if (candidate.isFile) return candidate.absolutePath
            }
        }
        throw IllegalStateException(
            "native module kylindriver-core ($coreName) was not found in the app-owned " +
                "bundle. Build it with `python scripts/build.py build` or install the " +
                "packaged app. Searched:\n" + searched.joinToString("\n") { "  $it" },
        )
    }

    private fun walkUp(start: File): List<File> {
        val chain = mutableListOf<File>()
        var current: File? = start.absoluteFile
        var depth = 0
        while (current != null && depth < 5) {
            chain += current
            current = current.parentFile
            depth++
        }
        return chain
    }

    // -- core library ----------------------------------------------------

    external fun initCore(libraryPath: String): Int
    external fun lastError(): String?
    external fun errorMessage(code: Int): String?
    external fun version(): Int

    // -- client ----------------------------------------------------------

    external fun clientNew(
        dataDir: String,
        intervalMs: Long,
        onReconnect: Boolean,
        meteredOk: Boolean,
        logLevel: Int,
        out: LongArray,
    ): Int

    external fun clientFree(client: Long, statusContext: Long)

    // -- chooser ---------------------------------------------------------

    external fun providerCount(client: Long, out: LongArray): Int
    external fun providerInfoGet(client: Long, index: Int, out: Array<String?>): Int
    external fun providerProbe(
        client: Long,
        kind: String,
        numbers: LongArray,
        texts: Array<String?>,
    ): Int

    // -- connect ---------------------------------------------------------

    external fun providerConnect(
        client: Long,
        kind: String,
        label: String?,
        endpoint: String?,
        username: String?,
        password: String?,
        out: LongArray,
    ): Int

    external fun providerDisconnect(client: Long, provider: Long): Int
    external fun providerFree(provider: Long)
    external fun providerOauthStart(
        client: Long,
        kind: String,
        buffer: ByteArray?,
        outLen: LongArray,
    ): Int

    external fun providerOauthComplete(client: Long, redirectUrl: String): Int

    // -- five ops --------------------------------------------------------

    external fun put(client: Long, provider: Long, path: String, data: ByteArray): Int
    external fun get(
        client: Long,
        provider: Long,
        path: String,
        buffer: ByteArray?,
        outLen: LongArray,
    ): Int

    external fun list(
        client: Long,
        provider: Long,
        prefix: String,
        buffer: ByteArray?,
        outLen: LongArray,
    ): Int

    external fun delete(client: Long, provider: Long, path: String): Int
    external fun sync(client: Long, provider: Long, restoreProbe: Boolean): Int
    external fun queueStats(client: Long, out: LongArray): Int

    // -- vault -----------------------------------------------------------

    external fun vaultEnable(client: Long, provider: Long, passphrase: String): Int
    external fun vaultDisable(client: Long, provider: Long, passphrase: String): Int
    external fun vaultStatus(client: Long, provider: Long, out: LongArray): Int

    // -- status ----------------------------------------------------------

    /** Creates the callback context a client owns for its whole life. */
    external fun statusContextNew(out: LongArray): Int

    /** Releases a context that never made it into a client. */
    external fun statusContextFree(statusContext: Long)

    external fun statusSubscribe(client: Long, statusContext: Long, listener: Any): Int

    external fun statusUnsubscribe(client: Long): Int
    external fun statusLast(client: Long, numbers: LongArray, texts: Array<String?>): Int
}

/**
 * Target of the native status trampoline. Public because the core looks the
 * class up by name; hosts never call it.
 *
 * The core delivers events on its sync worker thread, so [dispatch] also
 * records that this thread is inside a host callback: `close()` and
 * `Provider.remove()` refuse to run there, because `kd_client_free` would join
 * the very worker that is currently executing this frame.
 */
object StatusBridge {
    private val insideHandler = ThreadLocal.withInitial { false }

    internal fun isInsideHandler(): Boolean = insideHandler.get() == true

    @JvmStatic
    @Suppress("unused") // called from native code
    fun dispatch(
        listener: Any?,
        rawKind: Int,
        providerId: String?,
        pending: Int,
        total: Int,
        errorCode: Int,
        message: String?,
    ) {
        val target = listener as? StatusListener ?: return
        val event = StatusEvent(
            kind = StatusKind.from(rawKind),
            rawKind = rawKind,
            providerId = providerId.orEmpty(),
            pending = pending,
            total = total,
            errorCode = errorCode,
            message = message.orEmpty(),
        )
        val previous = insideHandler.get()
        insideHandler.set(true)
        try {
            target.onStatus(event)
        } catch (_: Throwable) {
            // A host callback must never unwind through the C ABI.
        } finally {
            insideHandler.set(previous)
        }
    }

    internal fun ensureOutsideHandler(operation: String) {
        if (isInsideHandler()) {
            throw KylinDriverException(
                KdCode.INVALID_ARG,
                KdCode.INVALID_ARG.raw,
                "close()/remove() must not run inside a status handler; " +
                    "hand the work to another thread first",
                operation,
            )
        }
    }
}
