package io.kylinlab.kylindriver

import kotlin.system.exitProcess

/**
 * Entry point for `test.sh`.
 *
 * The cases that need no native library run first — the §4.1/§4.6 state and copy
 * rules and the registry's locking discipline — so a bare checkout still
 * exercises them and only the integration cases report a skip.
 */
fun main() {
    UiStateTests.define()
    SourceGuardTests.define()
    WrapperTests.define()
    val failed = Tests.run()
    exitProcess(if (failed == 0) 0 else 1)
}
