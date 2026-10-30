package io.kylinlab.kylindriver

import java.io.File

/**
 * Structural guards for the two invariants the handle protocol cannot prove by
 * running code.
 *
 * `liveProviders` is a plain list, so every mutation of it has to happen under
 * the same `gate` lock that [StorageClient.beginClose] holds; mixing locked and
 * unlocked mutations is a data race on a non-thread-safe collection. That race
 * cannot be *shown* behaviourally: the hazard window inside `ArrayList.add` is
 * nanoseconds while the native call that precedes the registration is
 * milliseconds, and the "concurrent connect and close" case in [WrapperTests]
 * was verified to miss an unguarded `register()` three out of three times. It
 * still checks the invariant (exact tally, no throwables, no deadlock), but the
 * lock itself rests on the discipline — so the discipline is what the first case
 * asserts.
 *
 * The second case guards the callback context. It used to be allocated lazily by
 * `onStatus()` and written back into an unsynchronized `var`, which let two
 * concurrent subscribes each allocate a context and free only one. The fix makes
 * the field immutable, and the case keeps it immutable: an assignment outside the
 * constructor's `init` block is exactly the shape that reintroduced the leak.
 *
 * Both cases read a source file, so they skip when the suite runs without the
 * checkout next to the working directory. They are lint tests, not behaviour
 * tests: a legitimate refactor that renames `gate`, `liveProviders` or
 * `statusContext`, or that moves a mutation into a helper, has to update them on
 * purpose. An alias (`val l = liveProviders` and then mutating `l`) is invisible
 * to any pattern over source, which is why the behavioural stress case stays.
 */
internal object SourceGuardTests {
    private val sourcePath = "src/main/kotlin/io/kylinlab/kylindriver/StorageClient.kt"

    /**
     * Every way the registry's contents can change. Index assignment is included:
     * an unsynchronized `liveProviders[0] = x` is the same data race, and so is
     * reading through the index, which is why the guard asks for the lock either
     * way. Matching runs over the whole function body, so a call split across
     * lines is still found.
     */
    private val mutation = Regex(
        """liveProviders\s*(\+=|-=|\[|""" +
            """\.(add|addAt|addAll|insertElementAt|remove|removeAt|removeAll|removeElementAt|""" +
            """set|clear|replaceAll|retainAll|sort|sortWith|sortBy|shuffle|reverse)\s*[("])""",
    )

    /** A write to the callback context, excluding `==` and `!=`. */
    private val contextWrite = Regex("""statusContext\s*=[^=]""")

    private val contextDeclaration = Regex("""\b(?:private |internal |protected )?var statusContext\b""")

    private val functionHeader =
        Regex("""^    (?:override |private |internal |protected )*fun (?:<[^>]+> )?([A-Za-z_][A-Za-z0-9_]*)""")

    /** A block comment that opens and closes on the same line, shortest match. */
    private val blockComment = Regex("""/\*.*?\*/""")

    /**
     * One function: its name and its lines with comments removed, so neither a doc
     * comment about the discipline nor a `gate.unlock()` mentioned in prose can
     * satisfy or break the bracket check. Whole-line comments are blanked and
     * trailing `// ...` tails are cut (outside string literals), because
     * `liveProviders.add(p) // gate.lock()` would otherwise be handed to the
     * bracket check with a lock sitting in its comment.
     */
    private class Region(val name: String, val code: List<String>) {
        val joined: String = code.joinToString("\n")
    }

    fun define() {
        Tests.test("every liveProviders mutation in StorageClient.kt runs under the gate lock") {
            val regions = functionRegions()
            var checked = 0
            for (region in regions) {
                for (match in mutation.findAll(region.joined)) {
                    val at = match.range.first
                    checked += 1
                    val line = region.joined.substring(at).lineSequence().first().trim()
                    // The mutation has to sit inside ONE critical section: the
                    // nearest preceding lock must not have unlocked again before
                    // it. Anchoring the unlock search to that lock is what makes a
                    // mutation between two sections fail, and a function with two
                    // legitimate sections still passes.
                    val lockAt = region.joined.lastIndexOf("gate.lock()", at)
                    val unlockAt = if (lockAt >= 0) region.joined.indexOf("gate.unlock()", lockAt) else -1
                    assertTrue(
                        lockAt in 0 until at && unlockAt > at,
                        "${region.name}(): `$line` touches liveProviders outside a single " +
                            "gate.lock()…gate.unlock() section",
                    )
                }
            }
            assertTrue(
                checked >= 3,
                "expected register, forget and beginClose's clear to mutate the registry, " +
                    "matched only $checked sites",
            )
        }

        Tests.test("the status callback context is assigned only by the constructor") {
            val code = codeLines()
            assertTrue(
                code.any { it.contains("val statusContext") },
                "statusContext must be declared as a val",
            )
            assertTrue(
                code.none { contextDeclaration.containsMatchIn(it) },
                "statusContext must stay immutable: ${code.filter { contextDeclaration.containsMatchIn(it) }}",
            )
            val writes = code.mapIndexedNotNull { index, line ->
                if (contextWrite.containsMatchIn(line)) index else null
            }
            assertEquals(1, writes.size, "exactly one assignment to statusContext, got $writes")
            val initAt = code.indexOfFirst { it.trim() == "init {" }
            assertTrue(initAt >= 0, "no init block found in $sourcePath")
            var initEnd = -1
            for (index in initAt + 1 until code.size) {
                if (code[index] == "    }") {
                    initEnd = index
                    break
                }
            }
            assertTrue(initEnd > initAt, "the init block never closes")
            assertTrue(
                writes.single() in (initAt + 1) until initEnd,
                "statusContext is assigned at line ${writes.single()}, outside init ($initAt…$initEnd)",
            )
        }
    }

    private fun sourceFile(): File {
        val file = File(sourcePath)
        if (!file.isFile) {
            throw Skip("the wrapper source is not next to the working directory: $sourcePath")
        }
        return file
    }

    /**
     * The file without comments, so prose can neither trip nor satisfy a guard.
     *
     * Three shapes matter. A whole-line comment (a line starting with `//`, with a
     * star, or with a block opener) is dropped. A block comment that opens and
     * closes on one line is removed rather than blanking the whole line, because a
     * mutation can hide behind exactly such a comment. And a block comment that
     * opens on one line and closes on another makes every line inside it prose —
     * including a fake lock call someone could write there to satisfy the bracket
     * check. (This KDoc deliberately spells those markers out in words: Kotlin block
     * comments nest, so writing a real opener here would swallow the file.)
     */
    private fun codeLines(): List<String> {
        val lines = sourceFile().readText().replace("\r\n", "\n").split("\n")
        val code = ArrayList<String>(lines.size)
        var inBlock = false
        for (raw in lines) {
            var text = raw
            if (inBlock) {
                val closeAt = text.indexOf("*/")
                if (closeAt < 0) {
                    code += ""
                    continue
                }
                text = text.substring(closeAt + 2)
                inBlock = false
            }
            text = text.replace(blockComment, "")
            val trimmed = text.trim()
            if (trimmed.startsWith("//") || trimmed.startsWith("*") || trimmed.startsWith("/*")) {
                inBlock = trimmed.startsWith("/*") && !text.contains("*/")
                code += ""
                continue
            }
            val openAt = text.indexOf("/*")
            if (openAt >= 0) {
                // A comment opening mid-line: keep the code in front of it and drop
                // everything from there on.
                text = text.substring(0, openAt)
                inBlock = true
            }
            code += stripTrailingComment(text)
        }
        return code
    }

    /**
     * Drops a trailing `// ...` comment. The scan tracks string and character
     * literals so an endpoint like `"https://dav.example"` survives: only a `//`
     * that is not inside a literal starts a comment.
     */
    private fun stripTrailingComment(line: String): String {
        var inString = false
        var inChar = false
        var index = 0
        while (index < line.length) {
            val ch = line[index]
            when {
                inString -> if (ch == '\\') index++ else if (ch == '"') inString = false
                inChar -> if (ch == '\\') index++ else if (ch == '\'') inChar = false
                ch == '"' -> inString = true
                ch == '\'' -> inChar = true
                ch == '/' && index + 1 < line.length && line[index + 1] == '/' ->
                    return line.substring(0, index)
            }
            index++
        }
        return line
    }

    /**
     * Splits the class body into functions by their 4-space-indented signature.
     * A region runs until the next signature, so it covers every line a mutation
     * can sit on without tracking brace nesting.
     *
     * The lines before the first signature are a region too. They hold the
     * property block and the `init { }` block, which is exactly where a stray
     * registration would otherwise hide unscanned; that prologue contains no
     * `gate.lock()`, so a mutation in it fails the bracket check at once.
     */
    private fun functionRegions(): List<Region> {
        val lines = codeLines()
        val starts = mutableListOf<Pair<Int, String>>()
        for (index in lines.indices) {
            val match = functionHeader.find(lines[index])
            if (match != null) starts += index to match.groupValues[1]
        }
        val regions = starts.mapIndexed { position, (start, name) ->
            val end = starts.getOrNull(position + 1)?.first ?: lines.size
            Region(name, lines.subList(start, end))
        }
        val firstStart = starts.firstOrNull()?.first ?: lines.size
        return listOf(Region("<prologue>", lines.subList(0, firstStart))) + regions
    }
}
