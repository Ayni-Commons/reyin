package dev.reyin.reyin

import io.flutter.plugin.common.MethodChannel
import java.util.concurrent.ConcurrentHashMap
import kotlin.test.assertEquals
import kotlin.test.assertTrue
import kotlin.test.Test

/** Counts how the platform answered one request. */
private class FakeResult : MethodChannel.Result {
    val successes = mutableListOf<Any?>()
    val errors = mutableListOf<String>()

    override fun success(result: Any?) {
        successes.add(result)
    }

    override fun error(errorCode: String, errorMessage: String?, errorDetails: Any?) {
        errors.add(errorCode)
    }

    override fun notImplemented() {
        errors.add("not implemented")
    }
}

class BleLinkTest {
    @Test
    fun disconnectAnswersItsRequestExactlyOnce() {
        val result = FakeResult()
        val pending = ConcurrentHashMap<Long, MethodChannel.Result>()
        pending[7L] = result
        val steps = mutableListOf<String>()

        endLink(pending, 7L, { steps.add("teardown") }, { steps.add("tell") })

        assertEquals(listOf<Any?>(emptyMap<String, Any?>()), result.successes)
        assertTrue(result.errors.isEmpty())
        assertTrue(pending.isEmpty())
        assertEquals(listOf("teardown", "tell"), steps)
    }

    @Test
    fun disconnectOfAnUnknownLinkAnswersNothing() {
        val other = FakeResult()
        val pending = ConcurrentHashMap<Long, MethodChannel.Result>()
        pending[1L] = other

        endLink(pending, 2L, {}, {})

        assertTrue(other.successes.isEmpty())
        assertEquals(1, pending.size)
    }

    @Test
    fun stoppingAnswersEveryWaitingRequestOnceWithAnError() {
        val first = FakeResult()
        val second = FakeResult()
        val pending = ConcurrentHashMap<Long, MethodChannel.Result>()
        pending[1L] = first
        pending[2L] = second

        failPending(pending, "E_TRANSPORT_GONE", "stopped") { it() }

        assertEquals(listOf("E_TRANSPORT_GONE"), first.errors)
        assertEquals(listOf("E_TRANSPORT_GONE"), second.errors)
        assertTrue(first.successes.isEmpty() && second.successes.isEmpty())
        assertTrue(pending.isEmpty())
        // A second stop finds nothing left to answer.
        failPending(pending, "E_TRANSPORT_GONE", "stopped") { it() }
        assertEquals(1, first.errors.size)
    }
}
