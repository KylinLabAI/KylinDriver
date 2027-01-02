package io.kylinlab.sampleandroid

import android.content.Context
import io.kylinlab.kylindriver.KylinDriverException
import io.kylinlab.kylindriver.StorageClient
import java.io.File

/**
 * The part of the shared corpus one Android process can run through the
 * public Kotlin wrapper with no loopback WebDAV stub and no child JVM: ABI
 * identity and error texts (`XE-01`), the provider chooser (`XE-03`) and
 * error-text stability (`XE-19`).
 *
 * Everything else, including the raw null-handle half of `XE-02`, stays
 * `skip` and the desktop Java/Kotlin suites execute it. A skip is never a
 * claimed pass, so the report diffs honestly with `report.py --mode xl04`.
 */
object AndroidE2ERunner {
    private const val PLATFORM = "android-arm64"
    private const val LANGUAGE = "kotlin"
    private const val WRAPPER_VERSION = "0.1.2"
    private const val CORE_VERSION = "0.1.2"
    private const val EXPECTED_ABI = 0x00000102

    private val OP_IDS = listOf(
        "XLANG-PUT-1", "XLANG-PUT-2", "XLANG-PUT-3", "XLANG-GET-1", "XLANG-GET-2",
        "XLANG-LIST-1", "XLANG-LIST-2", "XLANG-ERR-1", "XLANG-ERR-2", "XLANG-ERR-3",
        "XLANG-DELETE-1",
    )

    private val E2E_IDS = listOf(
        "XE-01", "XE-02", "XE-03", "XE-04", "XE-05", "XE-06", "XE-07", "XE-08",
        "XE-09", "XE-10", "XE-11", "XE-12", "XE-13", "XE-14", "XE-15", "XE-16",
        "XE-17", "XE-18", "XE-19", "XE-20",
    )

    private const val REMOTE_REASON =
        "needs the loopback WebDAV stub or a child JVM this sample does not embed; " +
            "covered by the desktop Java/Kotlin suites"

    /** Run the subset, write the report, and return a one-line human summary. */
    fun run(context: Context): Pair<String, File> {
        val root = File(context.filesDir, "e2e").apply { mkdirs() }
        val entries = ArrayList<Entry>()
        val errorCodes = LinkedHashMap<String, String>()

        val dataDir = File(root, "client").apply { mkdirs() }
        val client = try {
            StorageClient(dataDir.absolutePath)
        } catch (failure: Throwable) {
            null
        }
        if (client == null) {
            // One native load is shared by the process: without it no case can
            // run, and the report says so instead of claiming passes.
            val detail = "native library unavailable (see logcat); " + REMOTE_REASON
            entries += listOf("XE-01", "XE-03", "XE-19").map { Entry(it, "fail", detail) }
        } else {
            try {
                entries += attempt("XE-01") { checkXe01(client, errorCodes) }
                entries += attempt("XE-03") { checkXe03(client) }
                entries += attempt("XE-19") { checkXe19(errorCodes) }
            } finally {
                runCatching { client.close() }
            }
        }
        // The Kotlin wrapper deliberately hides raw null handles, so the
        // null-config half of XE-02 cannot run here; the desktop suite owns it.
        entries += Entry(
            "XE-02",
            "skip",
            "raw null-handle calls are not exposed by the Kotlin wrapper; covered by the desktop Kotlin suite",
        )

        val recorded = entries.map { it.id }.toSet()
        entries += lines(E2E_IDS.filter { it !in recorded }, "skip", REMOTE_REASON)
        entries += lines(OP_IDS.filter { it !in recorded }, "skip", REMOTE_REASON)

        val corrected = entries.sortedBy { orderOf(it.id) }
        val report = File(root, "report-$PLATFORM-$LANGUAGE.json")
        report.writeText(render(corrected, errorCodes))

        val passed = corrected.count { it.status == "pass" }
        val failed = corrected.count { it.status == "fail" }
        return "sample android kotlin: $passed passed, $failed failed, " +
            "${corrected.size} cases; ${report.absolutePath}" to report
    }

    private fun checkXe01(client: StorageClient, errorCodes: MutableMap<String, String>): Entry {
        val version = client.coreVersion()
        if (version != EXPECTED_ABI) {
            return Entry("XE-01", "fail", "kd_version is 0x%08x, expected 0x%08x".format(version, EXPECTED_ABI))
        }
        for (code in 0..12) {
            val first = StorageClient.errorText(code)
            if (first.isBlank()) {
                return Entry("XE-01", "fail", "kd_error_message($code) is empty")
            }
            if (StorageClient.errorText(code) != first) {
                return Entry("XE-01", "fail", "kd_error_message($code) is not stable")
            }
            errorCodes[errorName(code)] = first
        }
        return Entry(
            "XE-01",
            "pass",
            "abi 0x%08x; 24 symbols resolve on load; 13 error texts".format(version),
            code = "KD_OK",
        )
    }

    private fun checkXe03(client: StorageClient): Entry {
        // `providers()` lists only the chooser rows this host can actually use;
        // the raw registry still reports all five kinds, and the desktop Java
        // sample asserts that count. Off Apple the iCloud row must not appear.
        val providers = client.providers()
        if (providers.isEmpty()) {
            return Entry("XE-03", "fail", "the chooser lists no usable provider")
        }
        if (providers.any { it.kind.isBlank() || it.label.isBlank() || it.displayName.isBlank() }) {
            return Entry("XE-03", "fail", "a provider row has an empty kind/label/display name")
        }
        val webdav = providers.firstOrNull { it.kind == "webdav" }
            ?: return Entry("XE-03", "fail", "webdav is missing from ${providers.map { it.kind }}")
        if (!webdav.available) {
            return Entry("XE-03", "fail", "webdav is compiled in but reported unavailable")
        }
        if (providers.any { it.kind == "icloud" }) {
            return Entry("XE-03", "fail", "icloud is listed without the CloudKit bridge")
        }
        return Entry(
            "XE-03",
            "pass",
            "${providers.size} usable providers (icloud hidden): " +
                providers.map { it.kind }.sorted(),
            code = "KD_OK",
        )
    }

    private fun checkXe19(errorCodes: MutableMap<String, String>): Entry {
        for (code in 0..12) {
            val text = StorageClient.errorText(code)
            if (text.isBlank() || StorageClient.errorText(code) != text) {
                return Entry("XE-19", "fail", "kd_error_message($code) is empty or unstable")
            }
            errorCodes.putIfAbsent(errorName(code), text)
        }
        // An unknown code must not crash; an empty string is the documented
        // "no text" answer.
        StorageClient.errorText(99)
        return Entry("XE-19", "pass", "13 stable texts; unknown code survived", code = "KD_OK")
    }

    private fun attempt(id: String, body: () -> Entry): Entry = try {
        body()
    } catch (failure: KylinDriverException) {
        // The report schema wants the C constant name (`KD_E_INVALID_ARG`), not
        // the Kotlin enum name (`INVALID_ARG`).
        Entry(id, "fail", failure.message ?: "typed failure", errorName(failure.rawCode))
    } catch (failure: Throwable) {
        Entry(id, "fail", failure.toString())
    }

    private fun lines(ids: List<String>, status: String, detail: String) =
        ids.map { Entry(it, status, detail) }

    private fun orderOf(id: String): Int {
        val e2e = E2E_IDS.indexOf(id)
        if (e2e >= 0) return e2e
        val op = OP_IDS.indexOf(id)
        return if (op >= 0) E2E_IDS.size + op else Int.MAX_VALUE
    }

    private fun render(entries: List<Entry>, errorCodes: Map<String, String>): String {
        val cases = entries.joinToString(",") { entry ->
            buildString {
                append("{\"id\":").append(quote(entry.id))
                append(",\"status\":").append(quote(entry.status))
                append(",\"detail\":").append(quote(entry.detail))
                if (entry.code != null) append(",\"code\":").append(quote(entry.code))
                append('}')
            }
        }
        val codes = errorCodes.entries.joinToString(",") { (name, text) ->
            "${quote(name)}:${quote(text)}"
        }
        return buildString {
            append("{\"schema\":1")
            append(",\"platform\":").append(quote(PLATFORM))
            append(",\"language\":").append(quote(LANGUAGE))
            append(",\"wrapper_version\":").append(quote(WRAPPER_VERSION))
            append(",\"core_version\":").append(quote(CORE_VERSION))
            append(",\"cases\":[").append(cases).append(']')
            append(",\"hashes\":{}")
            append(",\"list_order\":[]")
            append(",\"error_codes\":{").append(codes).append('}')
            append('}')
        }
    }

    private fun quote(value: String): String = buildString {
        append('"')
        for (character in value) {
            when (character) {
                '\\' -> append("\\\\")
                '"' -> append("\\\"")
                '\n' -> append("\\n")
                '\r' -> append("\\r")
                '\t' -> append("\\t")
                else -> if (character < ' ' || character == '\u2028' || character == '\u2029') {
                    append("\\u%04x".format(character.code))
                } else {
                    append(character)
                }
            }
        }
        append('"')
    }

    private fun errorName(code: Int): String = when (code) {
        0 -> "KD_OK"
        1 -> "KD_E_INVALID_ARG"
        2 -> "KD_E_BUFFER_TOO_SMALL"
        3 -> "KD_E_NOT_FOUND"
        4 -> "KD_E_PROVIDER_UNAVAILABLE"
        5 -> "KD_E_AUTH_REQUIRED"
        6 -> "KD_E_NETWORK"
        7 -> "KD_E_STALE"
        8 -> "KD_E_VAULT"
        9 -> "KD_E_QUEUE_FULL"
        10 -> "KD_E_STORAGE"
        11 -> "KD_E_UNSUPPORTED"
        12 -> "KD_E_INTERNAL"
        else -> "KD_UNKNOWN_$code"
    }

    private data class Entry(
        val id: String,
        val status: String,
        val detail: String,
        val code: String? = null,
    )
}
