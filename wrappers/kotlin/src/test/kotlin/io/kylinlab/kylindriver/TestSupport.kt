package io.kylinlab.kylindriver

/**
 * A four-function test runner.
 *
 * The JVM wrapper has no test-framework dependency on purpose (no Gradle, no
 * JUnit jar to download), so the suite is a plain `main()` that prints one line
 * per case and exits non-zero on failure. `wrappers/kotlin/test.sh` runs it.
 */
internal object Tests {
    private class Case(val name: String, val body: () -> Unit)

    private val cases = mutableListOf<Case>()
    private var passed = 0
    private var skipped = 0

    fun test(name: String, body: () -> Unit) {
        cases += Case(name, body)
    }

    fun run(): Int {
        var failed = 0
        passed = 0
        skipped = 0
        for (case in cases) {
            val started = System.nanoTime()
            try {
                case.body()
                val millis = (System.nanoTime() - started) / 1_000_000
                passed += 1
                println("PASS  ${case.name} (${millis} ms)")
            } catch (skip: Skip) {
                skipped += 1
                println("SKIP  ${case.name}: ${skip.reason}")
            } catch (error: Throwable) {
                failed += 1
                println("FAIL  ${case.name}")
                println("      $error")
                error.stackTrace.take(6).forEach { println("        at $it") }
            }
        }
        println()
        val tally = StringBuilder("${passed}/${cases.size} passed")
        if (skipped > 0) {
            tally.append(" (${skipped} skipped)")
        }
        println(tally)
        return failed
    }
}

/**
 * Raised by a case whose prerequisite is missing (an unbuilt native library).
 * A bare checkout therefore stays green instead of pretending the case ran.
 */
internal class Skip(val reason: String) : Throwable(reason)

/** Turns a missing library into a skip, or into a failure when it is required. */
internal fun requireLibrary() {
    try {
        KylinDriverNative.ensureLoaded()
    } catch (error: Throwable) {
        if (System.getenv("KYLINDRIVER_REQUIRE_LIBRARY") == "1") {
            fail("KYLINDRIVER_REQUIRE_LIBRARY=1 but libkylindriver did not load: $error")
        }
        throw Skip("libkylindriver is not built in this checkout: $error")
    }
}

internal fun fail(message: String): Nothing = throw AssertionError(message)

internal fun assertTrue(condition: Boolean, message: String) {
    if (!condition) fail(message)
}

internal fun assertEquals(expected: Any?, actual: Any?, what: String = "") {
    if (expected != actual) {
        fail("expected <$expected> but was <$actual>${if (what.isEmpty()) "" else " ($what)"}")
    }
}

internal inline fun <reified E : Throwable> assertThrows(what: String, body: () -> Unit): E {
    try {
        body()
    } catch (error: Throwable) {
        if (error is E) {
            return error
        }
        throw AssertionError("$what: expected ${E::class.simpleName}, got $error", error)
    }
    fail("$what: expected ${E::class.simpleName}, but nothing was thrown")
}
