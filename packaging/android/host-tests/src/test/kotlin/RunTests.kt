// A small test runner: every public method of `BleHostTests` and `TransferTests` whose name starts
// with `test` runs on a fresh instance, and any failure makes the program, and so the Gradle build, fail.
package net.reyin.host

import java.lang.reflect.InvocationTargetException
import kotlin.system.exitProcess

fun main() {
    val tests = listOf(BleHostTests::class.java, TransferTests::class.java, RadioLineTests::class.java, BarColourTests::class.java).flatMap { suite ->
        suite.methods
            .filter { it.name.startsWith("test") && it.parameterCount == 0 }
            .sortedBy { it.name }
    }
    check(tests.isNotEmpty()) { "no tests found" }
    var failed = 0
    for (test in tests) {
        try {
            test.invoke(test.declaringClass.getDeclaredConstructor().newInstance())
            println("ok    ${test.name}")
        } catch (error: InvocationTargetException) {
            failed += 1
            println("FAIL  ${test.name}: ${error.targetException}")
            error.targetException.stackTrace.take(4).forEach { println("        at $it") }
        }
    }
    println("${tests.size - failed} passed, $failed failed")
    if (failed > 0) exitProcess(1)
}

fun expect(condition: Boolean, message: String = "expectation failed") {
    if (!condition) throw AssertionError(message)
}

fun <T> expectEqual(actual: T, expected: T, message: String = "") {
    if (actual != expected) throw AssertionError("$message: expected <$expected>, got <$actual>")
}
