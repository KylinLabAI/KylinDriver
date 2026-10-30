package io.kylinlab.kylindriver

/**
 * One `kd_result` value (tech_design §3.8). The enum mirrors the C constants;
 * `null` from [from] means the core is newer than this wrapper, and the typed
 * exception keeps the raw number so a host can still react to it.
 */
enum class KdCode(val raw: Int) {
    OK(0),
    INVALID_ARG(1),
    BUFFER_TOO_SMALL(2),
    NOT_FOUND(3),
    PROVIDER_UNAVAILABLE(4),
    AUTH_REQUIRED(5),
    NETWORK(6),
    STALE(7),
    VAULT(8),
    QUEUE_FULL(9),
    STORAGE(10),
    UNSUPPORTED(11),
    INTERNAL(12),
    ;

    companion object {
        fun from(raw: Int): KdCode? = entries.firstOrNull { it.raw == raw }
    }
}

/**
 * A typed core failure. [code] is the portable enum, [rawCode] the exact
 * `kd_result`, [coreMessage] the core's static description and [operation] the
 * wrapper call that failed.
 */
class KylinDriverException(
    val code: KdCode?,
    val rawCode: Int,
    val coreMessage: String,
    val operation: String?,
) : RuntimeException(
    buildString {
        append(code?.name ?: "KD_UNKNOWN_$rawCode")
        if (operation != null) append(" during ").append(operation)
        append(": ").append(coreMessage)
    },
)

/** Builds the exception for a non-zero `kd_result`, asking the core for its text. */
internal fun kdError(rawCode: Int, operation: String?): KylinDriverException {
    if (rawCode == 0) {
        throw IllegalArgumentException("kdError() is only for failures, got KD_OK")
    }
    val text = KylinDriverNative.errorMessage(rawCode).orEmpty()
    return KylinDriverException(KdCode.from(rawCode), rawCode, text, operation)
}

internal fun check(rawCode: Int, operation: String) {
    if (rawCode != KdCode.OK.raw) {
        throw kdError(rawCode, operation)
    }
}

/** `kd_status_event.kind` (tech_design §3.10). */
enum class StatusKind(val raw: Int) {
    IDLE(0),
    SYNCING(1),
    PROGRESS(2),
    ERROR(3),
    AUTH_REQUIRED(4),
    ;

    companion object {
        fun from(raw: Int): StatusKind? = entries.firstOrNull { it.raw == raw }
    }
}

/**
 * One status event. The values are copied out of the C struct during the
 * callback, so this object stays valid after the core returns.
 */
data class StatusEvent(
    val kind: StatusKind?,
    val rawKind: Int,
    val providerId: String,
    val pending: Int,
    val total: Int,
    val errorCode: Int,
    val message: String,
)

/** Receives status events. The core delivers them on its own worker thread. */
fun interface StatusListener {
    fun onStatus(event: StatusEvent)
}
