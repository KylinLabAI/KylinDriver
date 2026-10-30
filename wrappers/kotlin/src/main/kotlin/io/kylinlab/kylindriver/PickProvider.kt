package io.kylinlab.kylindriver

/**
 * The `pickProvider()` storage chooser (ui_design §4.1).
 *
 * The rows come from [StorageClient.providers], which already lists only
 * connectors this host can actually use. The copy rules — including the honest,
 * container-scoped iCloud wording required by §3.12 — live here as pure
 * functions, so the §4.1 rules are testable without a UI host; a Compose or
 * Android Views dialog renders them (see the wrapper README).
 */

/**
 * A short, honest description line per provider kind (§4.1). Keys match the
 * core's `KINDS` table (`webdav`, `google_drive`, `onedrive`, `huawei_drive`,
 * `icloud`); an unknown kind yields an empty line rather than a guess.
 */
fun providerDescriptor(kind: String): String = when (kind) {
    "webdav" -> "Synology · QNAP · TrueNAS · Jianguoyun · …"
    "google_drive" -> "Sign in with your Google account"
    "onedrive" -> "Sign in with Microsoft"
    "huawei_drive" -> "Sign in with your HUAWEI ID"
    // §3.12: never imply access to the rest of the user's iCloud Drive.
    "icloud" -> "No access to the rest of iCloud Drive"
    else -> ""
}

/**
 * The user-facing title for a chooser row. The iCloud row is labelled with the
 * honest, container-scoped phrase (§3.12) rather than the core's internal
 * display name ("iCloud Drive (CloudKit container)"), which would imply
 * whole-Drive access.
 */
fun providerTitle(row: ProviderRow): String =
    if (row.kind == "icloud") "This app's space in your iCloud" else row.displayName

/**
 * Selection rules for the chooser. Pure value semantics — no UI, no native
 * handle — so a host keeps the same behaviour whatever toolkit it renders with.
 */
class PickProviderModel(
    val rows: List<ProviderRow>,
    val currentKind: String? = null,
    selectedKind: String? = null,
) {
    /** The picked row, or null before the host has chosen anything. */
    var selectedKind: String? = selectedKind
        private set

    /** "Continue" is enabled only once a usable row is picked. */
    val canContinue: Boolean
        get() = selection != null

    /**
     * The picked row, but only while it is still a row this host can use: a row
     * that vanished or turned unavailable between renders must not be submitted.
     */
    val selection: ProviderRow?
        get() {
            val kind = selectedKind ?: return null
            return rows.firstOrNull { it.kind == kind && it.available }
        }

    /**
     * Selects a row. Returns `false` when the row is unavailable — an absent
     * connector cannot be picked, because connecting could only fail.
     */
    fun select(row: ProviderRow): Boolean {
        if (!row.available) {
            return false
        }
        selectedKind = row.kind
        return true
    }

    fun isSelected(row: ProviderRow): Boolean = selectedKind == row.kind

    /** "currently saving here" badge on the previously chosen row (§4.1). */
    fun isCurrent(row: ProviderRow): Boolean = row.kind == currentKind
}
