package io.kylinlab.kylindriver

import java.nio.charset.StandardCharsets
import java.util.concurrent.locks.ReentrantLock

/** One chooser row: a compiled-in connector (ui_design §4.1). */
data class ProviderRow(
    val kind: String,
    val label: String,
    val displayName: String,
    val available: Boolean,
)

/** Result of asking the core whether a connector can be used on this host. */
data class ProbeResult(val available: Boolean, val detail: String)

/** Local queue depth. [oldestTimestampMs] is absolute epoch milliseconds. */
data class QueueStats(val pending: Int, val oldestTimestampMs: Long?)

/** One listing entry, mirroring the core's `ListItem` JSON. */
data class ListItem(
    val path: String,
    val size: Long,
    val state: String,
    val marker: String?,
    val local: Boolean,
)

/** One page of a listing. `next` is an opaque cursor owned by the core. */
data class ListPage(val items: List<ListItem>, val next: String?)

/**
 * One local-first storage client — the JVM twin of `wrappers/python`,
 * `wrappers/dart` and `wrappers/swift`.
 *
 * Handle lifetime is the part that is not a plain forwarder. Every native call
 * runs inside a counted in-flight gate, and [close] waits for that count to
 * drain before freeing the handle, so a worker thread racing a `close()` cannot
 * turn into a use-after-free inside `kd_put`. The gate lock itself is never
 * held across a native call: `kd_client_free` joins the sync worker, whose
 * status callback re-enters this class.
 *
 * [intervalMs] is an override, not a switch: the core applies it only when it is
 * greater than zero, so `0` does not disable the periodic pass — it leaves the
 * core's own default (60 000 ms) in place. A caller that passes `0` expecting a
 * quiet client still gets a background pass, only a minute later.
 */
class StorageClient @JvmOverloads constructor(
    dataDir: String,
    intervalMs: Long = 60_000,
    onReconnect: Boolean = true,
    meteredOk: Boolean = true,
    logLevel: Int = 2,
) : AutoCloseable {
    private val gate = ReentrantLock()
    private val drained = gate.newCondition()

    private var inFlight = 0
    private var closing = false
    private var closed = false
    private var handle: Long = 0
    private var closeError: KylinDriverException? = null
    private val liveProviders = mutableListOf<Provider>()

    /**
     * The shim's callback context, created once per client and never replaced.
     * It used to be allocated by the first `onStatus()` and written back into a
     * plain `var`, which no lock guarded: two concurrent subscribes that both
     * read "not allocated yet" produced two contexts, and only the one that won
     * the last write was ever freed — the other kept its listener's JNI global
     * ref forever. An immutable field removes the hazard instead of serialising
     * it, and re-subscribes now only swap the listener slot, which the shim does
     * under its own mutex. (A lock held across `kd_status_subscribe` would be the
     * other fix, but a host may re-subscribe from inside a status handler, and
     * that is exactly the path where a lock across a native call deadlocks.)
     */
    private val statusContext: Long

    /** Test seam: runs once a call is counted in, so a test can hold it there. */
    internal var gateHook: (() -> Unit)? = null

    init {
        KylinDriverNative.ensureLoaded()
        // The context comes first so that a client which fails to be created
        // still hands back the one it owns; `check` on the context would leave no
        // handle to free, so the order matters only in this direction.
        val ctx = LongArray(1)
        check(KylinDriverNative.statusContextNew(ctx), "status_context_new")
        val out = LongArray(1)
        val code = KylinDriverNative.clientNew(
            dataDir, intervalMs, onReconnect, meteredOk, logLevel, out,
        )
        if (code != KdCode.OK.raw) {
            KylinDriverNative.statusContextFree(ctx[0])
            throw kdError(code, "client_new")
        }
        statusContext = ctx[0]
        handle = out[0]
    }

    /** Packed core version (`0x00MMmmpp`). */
    fun coreVersion(): Int {
        KylinDriverNative.ensureLoaded()
        return KylinDriverNative.version()
    }

    companion object {
        /**
         * `kd_error_message`: the core's static text for one `kd_result` value.
         * A host that renders its own error UI can reuse the core's wording;
         * an unknown code (a newer core) answers an empty string.
         */
        fun errorText(code: Int): String {
            KylinDriverNative.ensureLoaded()
            return KylinDriverNative.errorMessage(code).orEmpty()
        }
    }

    // -- provider chooser -------------------------------------------------

    /**
     * The chooser rows a host may offer (ui_design §4.1). A connector this
     * build ships but this host cannot use — iCloud without the CloudKit
     * bridge — is not listed at all, exactly like the Dart and Swift wrappers:
     * a row that is shown must be a row that works. [probe] still reports the
     * reason for any kind.
     */
    fun providers(): List<ProviderRow> = withHandle("provider_count") { client ->
        val count = LongArray(1)
        check(KylinDriverNative.providerCount(client, count), "provider_count")
        val rows = ArrayList<ProviderRow>(count[0].toInt())
        for (index in 0 until count[0].toInt()) {
            val fields = arrayOfNulls<String>(4)
            check(KylinDriverNative.providerInfoGet(client, index, fields), "provider_info")
            val row = ProviderRow(
                kind = fields[0].orEmpty(),
                label = fields[1].orEmpty(),
                displayName = fields[2].orEmpty(),
                available = fields[3] == "1",
            )
            if (row.available) rows += row
        }
        rows
    }

    fun probe(kind: String): ProbeResult = withHandle("provider_probe") { client ->
        val numbers = LongArray(1)
        val texts = arrayOfNulls<String>(1)
        check(KylinDriverNative.providerProbe(client, kind, numbers, texts), "provider_probe")
        ProbeResult(available = numbers[0] == 1L, detail = texts[0].orEmpty())
    }

    // -- connect ----------------------------------------------------------

    @JvmOverloads
    fun connect(
        kind: String,
        label: String? = null,
        endpoint: String? = null,
        username: String? = null,
        password: String? = null,
    ): Provider = withHandle("provider_connect") { client ->
        val out = LongArray(1)
        val code = KylinDriverNative.providerConnect(
            client, kind, label, endpoint, username, password, out,
        )
        check(code, "provider_connect")
        // Register while still counted in the gate: a close() that drained
        // concurrently would otherwise miss this provider and never free it.
        val provider = Provider(this, out[0])
        register(provider)
        provider
    }

    fun oauthStart(kind: String): String = withHandle("provider_oauth_start") { client ->
        val outLen = LongArray(1)
        var code = KylinDriverNative.providerOauthStart(client, kind, null, outLen)
        if (code != KdCode.BUFFER_TOO_SMALL.raw) {
            check(code, "provider_oauth_start")
        }
        val buffer = ByteArray(outLen[0].toInt().coerceAtLeast(1))
        code = KylinDriverNative.providerOauthStart(client, kind, buffer, outLen)
        check(code, "provider_oauth_start")
        String(buffer, 0, outLen[0].toInt(), StandardCharsets.UTF_8)
    }

    fun oauthComplete(redirectUrl: String) = withHandle("provider_oauth_complete") { client ->
        check(
            KylinDriverNative.providerOauthComplete(client, redirectUrl),
            "provider_oauth_complete",
        )
    }

    // -- queue / status ---------------------------------------------------

    fun queueStats(): QueueStats = withHandle("queue_stats") { client ->
        val out = LongArray(2)
        check(KylinDriverNative.queueStats(client, out), "queue_stats")
        QueueStats(
            pending = out[0].toInt(),
            oldestTimestampMs = if (out[0] > 0) out[1] else null,
        )
    }

    /**
     * Subscribe to status events. Events arrive on the core's sync worker
     * thread; a listener therefore must not block on this client.
     */
    fun onStatus(listener: StatusListener) = withHandle("status_subscribe") { client ->
        check(KylinDriverNative.statusSubscribe(client, statusContext, listener), "status_subscribe")
    }

    fun offStatus() = withHandle("status_unsubscribe") { client ->
        check(KylinDriverNative.statusUnsubscribe(client), "status_unsubscribe")
    }

    /** The last event the core retained, or null when none has fired yet. */
    fun lastStatus(): StatusEvent? = withHandle("status_last") { client ->
        val numbers = LongArray(4)
        val texts = arrayOfNulls<String>(2)
        val code = KylinDriverNative.statusLast(client, numbers, texts)
        if (code == KdCode.NOT_FOUND.raw) {
            null
        } else {
            check(code, "status_last")
            StatusEvent(
                kind = StatusKind.from(numbers[0].toInt()),
                rawKind = numbers[0].toInt(),
                providerId = texts[0].orEmpty(),
                pending = numbers[1].toInt(),
                total = numbers[2].toInt(),
                errorCode = numbers[3].toInt(),
                message = texts[1].orEmpty(),
            )
        }
    }

    // -- lifecycle --------------------------------------------------------

    /** What a closing client has to release, captured under the gate. */
    private class Teardown(
        val providers: List<Provider>,
        val client: Long,
        val statusContext: Long,
    )

    override fun close() {
        StatusBridge.ensureOutsideHandler("client_free")
        val teardown = beginClose() ?: return
        var failure: KylinDriverException? = null
        try {
            for (provider in teardown.providers) {
                provider.releaseHandle()
            }
            // Unsubscribes, joins the sync worker, then releases the callback
            // context — in that order, so no trampoline can outlive the refs.
            KylinDriverNative.clientFree(teardown.client, teardown.statusContext)
        } catch (error: KylinDriverException) {
            failure = error
        } finally {
            gate.lock()
            closed = true
            closeError = failure
            drained.signalAll()
            gate.unlock()
        }
        failure?.let { throw it }
    }

    /**
     * Marks the client closing and waits for every started call to finish.
     * Returns null when another thread already closed it, and rethrows that
     * thread's failure so two closers cannot disagree about the outcome.
     */
    private fun beginClose(): Teardown? {
        gate.lock()
        try {
            if (closing) {
                while (!closed) {
                    drained.awaitUninterruptibly()
                }
                closeError?.let { throw it }
                return null
            }
            closing = true
            while (inFlight > 0) {
                drained.awaitUninterruptibly()
            }
            val teardown = Teardown(liveProviders.toList(), handle, statusContext)
            liveProviders.clear()
            handle = 0
            // statusContext is never re-zeroed: it is a val, and the snapshot
            // above is what owns the pointer from here.
            return teardown
        } finally {
            gate.unlock()
        }
    }

    // -- internals --------------------------------------------------------

    /** Counts a call in, or refuses it when the client is closing. */
    private fun enterGate(operation: String): (() -> Unit)? {
        gate.lock()
        try {
            if (closing) {
                throw KylinDriverException(
                    KdCode.INVALID_ARG,
                    KdCode.INVALID_ARG.raw,
                    "client is closed",
                    operation,
                )
            }
            inFlight += 1
            return gateHook
        } finally {
            gate.unlock()
        }
    }

    private fun leaveGate() {
        gate.lock()
        try {
            inFlight -= 1
            if (inFlight == 0) {
                drained.signalAll()
            }
        } finally {
            gate.unlock()
        }
    }

    internal fun <T> withHandle(operation: String, body: (Long) -> T): T {
        val hook = enterGate(operation)
        hook?.invoke()
        try {
            return body(handle)
        } finally {
            leaveGate()
        }
    }

    internal fun forget(provider: Provider) {
        gate.lock()
        try {
            liveProviders.remove(provider)
        } finally {
            gate.unlock()
        }
    }

    /**
     * Adds a provider to the teardown registry. The registry is a plain list,
     * so every mutation of it — this one, [forget], and the swap in
     * [beginClose] — has to happen under the same lock; the in-flight count is
     * a counter, not mutual exclusion, and two concurrent `connect()` calls
     * would otherwise lose registrations.
     */
    private fun register(provider: Provider) {
        gate.lock()
        try {
            liveProviders += provider
        } finally {
            gate.unlock()
        }
    }

    /** Test seam: how many providers [close] still has to release. */
    internal fun liveProviderCount(): Int {
        gate.lock()
        try {
            return liveProviders.size
        } finally {
            gate.unlock()
        }
    }
}

/**
 * A connected provider handle. [close] releases the handle without deleting the
 * provider or its credentials; [remove] deletes the configuration and stored
 * credentials as well.
 */
class Provider internal constructor(
    private val client: StorageClient,
    handle: Long,
) : AutoCloseable {
    private val gate = ReentrantLock()
    private val drained = gate.newCondition()

    private var inFlight = 0
    private var closed = false
    private var handle: Long = handle

    /** Test seam: runs once a call is counted in, before the native call. */
    internal var gateHook: (() -> Unit)? = null

    override fun close() {
        StatusBridge.ensureOutsideHandler("provider_free")
        val current = retireWait() ?: return
        KylinDriverNative.providerFree(current)
        client.forget(this)
    }

    /** Deletes this provider's configuration and credentials, then frees it. */
    fun remove() {
        StatusBridge.ensureOutsideHandler("provider_disconnect")
        client.withHandle("provider_disconnect") { clientHandle ->
            val current = retire("provider_disconnect")
            try {
                // `kd_provider_disconnect` frees the handle on success *and* on
                // failure, so the pointer is dropped before the result is
                // checked — a rethrow must not leave a dangling handle behind.
                check(
                    KylinDriverNative.providerDisconnect(clientHandle, current),
                    "provider_disconnect",
                )
            } finally {
                client.forget(this)
            }
        }
    }

    fun put(path: String, data: ByteArray) = perform("put") { client, provider ->
        check(KylinDriverNative.put(client, provider, path, data), "put")
    }

    fun put(path: String, text: String) = put(path, text.toByteArray(StandardCharsets.UTF_8))

    fun get(path: String): ByteArray = perform("get") { client, provider ->
        val outLen = LongArray(1)
        var code = KylinDriverNative.get(client, provider, path, null, outLen)
        if (code != KdCode.BUFFER_TOO_SMALL.raw) {
            check(code, "get")
            return@perform ByteArray(0)
        }
        // The core reports the needed length together with the short-buffer
        // code, and a zero-length payload comes back as zero: asking again with
        // a zero-length array would pass a null buffer and fail the same way.
        val size = outLen[0].toInt()
        if (size == 0) {
            return@perform ByteArray(0)
        }
        val buffer = ByteArray(size)
        code = KylinDriverNative.get(client, provider, path, buffer, outLen)
        check(code, "get")
        if (outLen[0].toInt() == buffer.size) buffer else buffer.copyOf(outLen[0].toInt())
    }

    fun getString(path: String): String = String(get(path), StandardCharsets.UTF_8)

    fun list(prefix: String = ""): ListPage = perform("list") { client, provider ->
        val outLen = LongArray(1)
        var code = KylinDriverNative.list(client, provider, prefix, null, outLen)
        if (code != KdCode.BUFFER_TOO_SMALL.raw) {
            check(code, "list")
            return@perform ListPage(emptyList(), null)
        }
        // One byte more than a zero report: `copy_bytes_out` refuses a null buffer
        // whatever the length, so an empty payload still needs a real array to be
        // read into. The core never reports 0 here (an authorize URL and a page
        // object are both non-empty), so this is parity with the Swift wrapper's
        // defensive sizing rather than a live bug.
        val buffer = ByteArray(outLen[0].toInt().coerceAtLeast(1))
        code = KylinDriverNative.list(client, provider, prefix, buffer, outLen)
        check(code, "list")
        parseListPage(String(buffer, 0, outLen[0].toInt(), StandardCharsets.UTF_8))
    }

    fun delete(path: String) = perform("delete") { client, provider ->
        check(KylinDriverNative.delete(client, provider, path), "delete")
    }

    fun sync(restoreProbe: Boolean = false) = perform("sync") { client, provider ->
        check(KylinDriverNative.sync(client, provider, restoreProbe), "sync")
    }

    fun vaultEnable(passphrase: String) = perform("vault_enable") { client, provider ->
        check(KylinDriverNative.vaultEnable(client, provider, passphrase), "vault_enable")
    }

    fun vaultDisable(passphrase: String) = perform("vault_disable") { client, provider ->
        check(KylinDriverNative.vaultDisable(client, provider, passphrase), "vault_disable")
    }

    fun vaultStatus(): Boolean = perform("vault_status") { client, provider ->
        val out = LongArray(1)
        check(KylinDriverNative.vaultStatus(client, provider, out), "vault_status")
        out[0] == 1L
    }

    // -- internals --------------------------------------------------------

    private fun <T> perform(operation: String, body: (Long, Long) -> T): T =
        client.withHandle(operation) { clientHandle ->
            val hook = enterGate(operation)
            hook?.invoke()
            try {
                body(clientHandle, handle)
            } finally {
                leaveGate()
            }
        }

    /** Counts a call in, or refuses it when the provider is closed. */
    private fun enterGate(operation: String): (() -> Unit)? {
        gate.lock()
        try {
            if (closed) {
                throw closedError(operation)
            }
            inFlight += 1
            return gateHook
        } finally {
            gate.unlock()
        }
    }

    private fun leaveGate() {
        gate.lock()
        try {
            inFlight -= 1
            if (inFlight == 0) {
                drained.signalAll()
            }
        } finally {
            gate.unlock()
        }
    }

    /** Waits for in-flight calls to finish, then takes the handle for good. */
    private fun retireWait(): Long? {
        gate.lock()
        try {
            if (closed) {
                return null
            }
            while (inFlight > 0) {
                drained.awaitUninterruptibly()
            }
            closed = true
            val current = handle
            handle = 0
            return current
        } finally {
            gate.unlock()
        }
    }

    private fun retire(operation: String): Long = retireWait() ?: throw closedError(operation)

    /** Takes the handle without waiting: the caller already drained the client. */
    private fun takeRetired(): Long? {
        gate.lock()
        try {
            if (closed) {
                return null
            }
            closed = true
            val current = handle
            handle = 0
            return current
        } finally {
            gate.unlock()
        }
    }

    /** Frees the native handle. The caller (or [StorageClient.close]) has
     * already drained every in-flight call. */
    internal fun releaseHandle() {
        val current = takeRetired() ?: return
        KylinDriverNative.providerFree(current)
        client.forget(this)
    }

    private fun closedError(operation: String) = KylinDriverException(
        KdCode.INVALID_ARG,
        KdCode.INVALID_ARG.raw,
        "provider is closed",
        operation,
    )

    private fun parseListPage(json: String): ListPage {
        val root = Json.parse(json) as? Map<*, *> ?: return ListPage(emptyList(), null)
        val items = (root["items"] as? List<*>).orEmpty().mapNotNull { entry ->
            val fields = entry as? Map<*, *> ?: return@mapNotNull null
            val path = fields["path"] as? String ?: return@mapNotNull null
            ListItem(
                path = path,
                size = (fields["size"] as? Number)?.toLong() ?: 0L,
                state = fields["state"] as? String ?: "",
                marker = fields["marker"] as? String,
                local = fields["local"] as? Boolean ?: false,
            )
        }
        return ListPage(items, root["next"] as? String)
    }
}
