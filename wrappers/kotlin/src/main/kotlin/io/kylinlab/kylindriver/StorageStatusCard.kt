package io.kylinlab.kylindriver

import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/**
 * The `StorageStatusCard` inline persistent indicator (ui_design §4.6).
 *
 * All copy lives in [StatusCardText], so the §4.6 wording is testable without a
 * UI host and identical across toolkits; the host renders the strings it gets.
 * The card never reports the user's data as lost (§4.6 wording rule): every
 * failure line names an action the app can still take.
 */

/** The three strings one card state renders: glyph, headline, subtitle. */
data class StatusCardText(val glyph: String, val headline: String, val subtitle: String) {
    companion object {
        fun make(snapshot: StorageSnapshot): StatusCardText {
            val glyph: String
            val headline: String
            when (snapshot.status) {
                StorageUiStatus.IDLE -> {
                    glyph = "✓"
                    headline = "All caught up"
                }
                StorageUiStatus.SYNCING -> {
                    glyph = "⇄"
                    headline = "Syncing…"
                }
                StorageUiStatus.PROBLEM -> {
                    glyph = "⚠"
                    headline = "Problem syncing"
                }
                StorageUiStatus.SIGN_IN_NEEDED -> {
                    glyph = "🔑"
                    headline = "Sign-in needed"
                }
            }

            val subtitle = when (snapshot.status) {
                StorageUiStatus.IDLE ->
                    snapshot.targetName?.let { "Saved to $it" } ?: "Saved"
                StorageUiStatus.SYNCING ->
                    // A pass announces itself before it knows how much is
                    // queued, so a zero count must not read "0 items waiting".
                    if (snapshot.pending == 0) {
                        "Checking for changes…"
                    } else {
                        val noun = if (snapshot.pending == 1) "item" else "items"
                        "${snapshot.pending} $noun waiting"
                    }
                StorageUiStatus.PROBLEM ->
                    snapshot.detail ?: "Couldn't reach the drive."
                StorageUiStatus.SIGN_IN_NEEDED ->
                    snapshot.detail ?: "Please sign in again."
            }
            return StatusCardText(glyph, headline, subtitle)
        }
    }
}

/** `HH:mm:ss` in the host's local time zone, for the expanded row. */
fun formatSyncTime(epochMillis: Long): String =
    // `SimpleDateFormat` rather than `java.time`, so the same jar runs on an
    // Android host without desugaring.
    SimpleDateFormat("HH:mm:ss", Locale.US).format(Date(epochMillis))

/**
 * The lines of the expandable detail row (§4.6): target, pending count, last
 * sync, the plain-language error and — last, and only there — the core's own
 * technical message.
 */
fun statusDetailLines(snapshot: StorageSnapshot): List<String> {
    val lines = mutableListOf<String>()
    snapshot.targetName?.let { lines += "Target: $it" }
    lines += "Pending: ${snapshot.pending}"
    snapshot.lastSyncTimeMs?.let { lines += "Last sync: ${formatSyncTime(it)}" }
    snapshot.detail?.let { lines += it }
    // The core's message is technical, so it stays below the plain line instead
    // of becoming the subtitle.
    snapshot.diagnostic?.let { lines += it }
    return lines
}
