package io.kylinlab.kylindriver

import java.util.concurrent.locks.ReentrantLock

/**
 * The four UI states of the status card (ui_design §4.6): caught up / syncing /
 * problem / sign-in needed. A `progress` event folds into [SYNCING], and an
 * unknown future kind folds into [PROBLEM] rather than silently disappearing.
 */
enum class StorageUiStatus { IDLE, SYNCING, PROBLEM, SIGN_IN_NEEDED }

/**
 * An immutable snapshot a card renders from. [detail] is the plain-language
 * error line; [diagnostic] is the core's own technical message, which belongs
 * only in the expandable row (§4.6).
 */
data class StorageSnapshot(
    val status: StorageUiStatus = StorageUiStatus.IDLE,
    val targetName: String? = null,
    val pending: Int = 0,
    val detail: String? = null,
    val diagnostic: String? = null,
    /** Epoch milliseconds of the last event that ended a pass, or null. */
    val lastSyncTimeMs: Long? = null,
    /** Lock glyph: the privacy lock is on (§4.5 / §4.6). */
    val vaultOn: Boolean = false,
)

/**
 * Plain §4.6 wording for a core failure. The core's own message (URLs, "access
 * token expired", …) is technical, so it never reaches the card's headline or
 * subtitle — only [StorageSnapshot.diagnostic].
 *
 * [rawKind] and [code] are the wire values from `kd_status_event`, so a newer
 * core's codes still map to a sentence instead of an enum lookup failure.
 */
fun plainStatusDetail(rawKind: Int, code: Int): String {
    if (rawKind == StatusKind.AUTH_REQUIRED.raw || code == KdCode.AUTH_REQUIRED.raw) {
        return "Please sign in again."
    }
    return when (KdCode.from(code)) {
        KdCode.NETWORK -> "Couldn't reach the drive."
        KdCode.STORAGE -> "Couldn't save on this device."
        KdCode.VAULT -> "Your privacy passphrase is needed."
        KdCode.QUEUE_FULL -> "This device is busy. We'll retry shortly."
        else -> "Something went wrong. We'll try again."
    }
}

/**
 * Maps §3.10 status events to §4.6 card states and publishes the result.
 *
 * The JVM has no main actor, so this class is deliberately toolkit-neutral: it
 * owns the state and the mapping, and a host renders it with Compose, Android
 * Views or anything else. [snapshot] is always readable; listeners are invoked
 * on the thread that produced the event — the core's sync worker — so a UI host
 * must hop before touching its toolkit. That hop is the host's choice, because
 * the right one differs per toolkit.
 *
 * [applyEvent] is pure of native handles, so tests can drive every state
 * without a loaded library.
 */
class StorageStatusController(
    initial: StorageSnapshot = StorageSnapshot(),
    onRetry: (() -> Unit)? = null,
    onSignIn: (() -> Unit)? = null,
) {
    /** Receives every published snapshot, on the producing thread. */
    fun interface Listener {
        fun onSnapshot(snapshot: StorageSnapshot)
    }

    private val lock = ReentrantLock()
    private val listeners = mutableListOf<Listener>()

    /** The state to render. Volatile so a background read needs no lock. */
    @Volatile
    var snapshot: StorageSnapshot = initial
        private set

    /** The app-supplied "Try again" action (typically a sync pass). */
    @Volatile
    var onRetry: (() -> Unit)? = onRetry
        private set

    /**
     * The app-supplied "Sign in" action (OAuth start/complete). Kept separate
     * from [onRetry]: signing in and retrying are different actions, and a sync
     * pass can only fail again with `auth_required`.
     */
    @Volatile
    var onSignIn: (() -> Unit)? = onSignIn
        private set

    /**
     * The attached client and whether it is subscribed.
     *
     * Volatile alone was not enough. The two fields are read one after the other
     * by [detach] (`if (!subscribed)`, then `client`), and a check-then-act
     * across two independent volatiles is still a race: a detach that read
     * `subscribed == true` before a concurrent attach swapped the client would
     * unsubscribe the *new* client (a no-op, it is not subscribed yet), leave the
     * old one delivering forever, and the next detach would then see
     * `client == null` and skip the very unsubscribe it exists to perform.
     * Volatile still carries the publish guarantee for the read-only event path,
     * but [attach] and [detach] are serialized on [lifecycle].
     */
    @Volatile
    private var client: StorageClient? = null

    @Volatile
    private var subscribed = false

    /**
     * Serializes the subscription swap.
     *
     * It is deliberately not [lock]: [lock] guards the listener list and is taken
     * on the event path, and this lock is held across `kd_status_subscribe` /
     * `kd_status_unsubscribe`. The order is always [lifecycle] then [lock], never
     * the reverse — [publish] delivers to host listeners *outside* [lock], so a
     * listener that re-enters [attach] from a status event cannot hold [lock] and
     * wait for [lifecycle] while this thread holds [lifecycle] and wants [lock].
     * Neither native call is a wait-for-callback either: the trampoline releases
     * its own mutex before dispatching, and `kd_status_unsubscribe` only swaps the
     * sink out (joining the worker happens in [StorageClient.close], which never
     * takes this lock).
     */
    private val lifecycle = ReentrantLock()

    fun addListener(listener: Listener) {
        lock.lock()
        try {
            listeners += listener
        } finally {
            lock.unlock()
        }
    }

    fun removeListener(listener: Listener) {
        lock.lock()
        try {
            listeners -= listener
        } finally {
            lock.unlock()
        }
    }

    /**
     * Attaches to a live client: subscribes to status events, labels the target
     * storage, remembers how to run a manual pass for the "Try again" affordance,
     * and publishes the state the card should show for this client.
     *
     * Subscribing is edge-triggered, so an error raised before this controller
     * existed would otherwise render as "All caught up" — the snapshot is
     * therefore seeded from the event the hub already retained.
     */
    @JvmOverloads
    fun attach(
        client: StorageClient,
        targetName: String? = null,
        onRetry: (() -> Unit)? = null,
        onSignIn: (() -> Unit)? = null,
    ) {
        lifecycle.lock()
        try {
            // One controller holds at most one subscription. Attaching to a second
            // client without releasing the first leaves the first delivering into
            // this controller until *it* is closed — and no later detach could ever
            // undo it, because the slot only remembers the newest client.
            releaseSubscription()
            this.client = client
            this.onRetry = onRetry
            this.onSignIn = onSignIn
            if (targetName != null) {
                mutate { current -> current.copy(targetName = targetName) }
            }
            client.onStatus { event -> applyEvent(event) }
            subscribed = true
            publishFor(client.lastStatus())
        } finally {
            lifecycle.unlock()
        }
    }

    /**
     * Publishes the snapshot [client] is in right after an attach: the retained
     * event when there is one worth showing, otherwise a clean idle baseline.
     *
     * The baseline has to be *published*, not only written into the field. Every
     * other setter publishes, and the documented host pattern renders the last
     * snapshot its listener delivered — so a re-bind would go on showing the
     * previous client's headline and stale "Couldn't reach the drive." line until
     * this client fired its first event, which can be a whole periodic pass away
     * or never at all.
     */
    private fun publishFor(retained: StatusEvent?) {
        if (retained != null && retained.rawKind != StatusKind.IDLE.raw) {
            applyRetained(retained)
            return
        }
        publish(
            mutate { current ->
                StorageSnapshot(
                    status = StorageUiStatus.IDLE,
                    targetName = current.targetName,
                    pending = 0,
                    // No lastSyncTimeMs either: whichever pass produced that stamp
                    // belonged to the client this card was showing before, and
                    // "Last sync" must not claim it for the new one.
                    vaultOn = current.vaultOn,
                )
            },
        )
    }

    /** Seeds from the hub's retained event. `null` and idle need no work. */
    fun applyRetained(event: StatusEvent?) {
        if (event == null || event.rawKind == StatusKind.IDLE.raw) {
            return
        }
        applyEvent(event)
    }

    /** Applies one decoded event and publishes the resulting snapshot. */
    fun applyEvent(event: StatusEvent) {
        val ui = uiStatusFor(event)
        val errorish = ui == StorageUiStatus.PROBLEM || ui == StorageUiStatus.SIGN_IN_NEEDED
        // A fresh snapshot rather than a field patch: a stale error detail must
        // not survive the card returning to idle or syncing.
        val next = mutate { current ->
            StorageSnapshot(
                status = ui,
                targetName = current.targetName,
                pending = event.pending,
                detail = if (errorish) {
                    plainStatusDetail(event.rawKind, event.errorCode)
                } else {
                    null
                },
                diagnostic = if (errorish && event.message.isNotEmpty()) event.message else null,
                lastSyncTimeMs = if (ui == StorageUiStatus.IDLE) {
                    System.currentTimeMillis()
                } else {
                    current.lastSyncTimeMs
                },
                vaultOn = current.vaultOn,
            )
        }
        publish(next)
    }

    /** Reflects the privacy-lock state in the card's lock glyph. */
    fun setVaultOn(enabled: Boolean) {
        if (snapshot.vaultOn != enabled) {
            publish(mutate { it.copy(vaultOn = enabled) })
        }
    }

    /** Sets the "Saved to <name>" label (the chooser or a commit updates this). */
    fun setTargetName(name: String) {
        if (snapshot.targetName != name) {
            publish(mutate { it.copy(targetName = name) })
        }
    }

    /**
     * Runs the app-supplied retry. A failing retry reverts the card to the
     * problem state instead of wedging it on "Syncing…" forever, and the plain
     * wording is derived from the typed code.
     */
    fun retry() {
        val action = onRetry ?: return
        // A retry must not keep showing the previous error text or count under a
        // "Syncing…" headline.
        publish(
            mutate { current ->
                StorageSnapshot(
                    status = StorageUiStatus.SYNCING,
                    targetName = current.targetName,
                    pending = current.pending,
                    lastSyncTimeMs = current.lastSyncTimeMs,
                    vaultOn = current.vaultOn,
                )
            },
        )
        try {
            action()
        } catch (error: KylinDriverException) {
            publish(
                mutate { current ->
                    StorageSnapshot(
                        status = StorageUiStatus.PROBLEM,
                        targetName = current.targetName,
                        pending = current.pending,
                        detail = plainStatusDetail(StatusKind.ERROR.raw, error.rawCode),
                        diagnostic = error.coreMessage.ifEmpty { error.message },
                        lastSyncTimeMs = current.lastSyncTimeMs,
                        vaultOn = current.vaultOn,
                    )
                },
            )
        } catch (error: Throwable) {
            publish(
                mutate { current ->
                    current.copy(
                        status = StorageUiStatus.PROBLEM,
                        detail = plainStatusDetail(StatusKind.ERROR.raw, -1),
                        diagnostic = error.toString(),
                    )
                },
            )
        }
    }

    /**
     * Unsubscribes from the attached client, so no further event is delivered to
     * this controller. The stop is go-forward rather than a barrier: the core
     * clones the sink before calling it and does not wait for an in-flight
     * callback, so an event whose pass had already started can still land after
     * this returns. The native trampoline itself lives until the client is closed
     * (see [StorageClient.close]), which is the only point at which the core can
     * no longer call it.
     */
    fun detach() {
        lifecycle.lock()
        try {
            releaseSubscription()
        } finally {
            lifecycle.unlock()
        }
    }

    /** Clears the slot and unsubscribes from it; the caller holds [lifecycle]. */
    private fun releaseSubscription() {
        val target = client
        val wasSubscribed = subscribed
        client = null
        subscribed = false
        if (target != null && wasSubscribed) {
            runCatching { target.offStatus() }
        }
    }

    // -- internals --------------------------------------------------------

    private fun uiStatusFor(event: StatusEvent): StorageUiStatus {
        // An auth failure is a sign-in problem whichever kind carries it: the
        // queue flush reports it as `error` with KD_E_AUTH_REQUIRED.
        if (event.errorCode == KdCode.AUTH_REQUIRED.raw) {
            return StorageUiStatus.SIGN_IN_NEEDED
        }
        return when (event.kind) {
            StatusKind.IDLE -> StorageUiStatus.IDLE
            StatusKind.SYNCING, StatusKind.PROGRESS -> StorageUiStatus.SYNCING
            StatusKind.ERROR -> StorageUiStatus.PROBLEM
            StatusKind.AUTH_REQUIRED -> StorageUiStatus.SIGN_IN_NEEDED
            null -> StorageUiStatus.PROBLEM
        }
    }

    /** Computes the next snapshot from the current one, under the lock. */
    private fun mutate(body: (StorageSnapshot) -> StorageSnapshot): StorageSnapshot {
        lock.lock()
        try {
            val next = body(snapshot)
            snapshot = next
            return next
        } finally {
            lock.unlock()
        }
    }

    /**
     * Delivers outside the lock, so a listener may re-enter the controller.
     *
     * A snapshot the field has already moved past is not delivered. Every caller
     * computes its snapshot under [lock] and delivers after releasing it, so a host
     * setter racing an event from the worker could otherwise hand the listener the
     * older of the two and leave a host that renders "the last thing I was told" —
     * the documented Compose pattern — showing a state the field no longer holds.
     * Skipping is lossless: whoever wrote the newer snapshot publishes it himself,
     * and [mutate] always rebuilds from the current one, so that snapshot already
     * contains both changes. Delivery stays outside the lock, which is what keeps a
     * listener that hops to a UI thread and calls back deadlock-free.
     */
    private fun publish(next: StorageSnapshot) {
        if (snapshot !== next) {
            return
        }
        val targets = snapshotListeners()
        for (listener in targets) {
            runCatching { listener.onSnapshot(next) }
        }
    }

    private fun snapshotListeners(): List<Listener> {
        lock.lock()
        try {
            return listeners.toList()
        } finally {
            lock.unlock()
        }
    }
}
