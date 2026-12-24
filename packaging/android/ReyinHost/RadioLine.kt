// The parts of the Android radio (`AndroidRadio.kt`) that need no Android object, so the plain
// JVM tests in `packaging/android/host-tests` drive them: the line of GATT operations per link,
// the scans and their quota, and the reading and writing of the Bluetooth requests' JSON.
//
// Threads: like `BleHost`, none of this is thread-safe; the host calls it on the main looper only.
package net.reyin.host

import org.json.JSONArray
import org.json.JSONObject

/// Android lets an app start at most this many scans in `SCAN_QUOTA_WINDOW_MS`; the stack checks
/// every start against that window and treats an app past it as scanning too often. Defaults of the Bluetooth stack
/// (`AdapterService`, `DEFAULT_SCAN_QUOTA_COUNT` and `DEFAULT_SCAN_QUOTA_WINDOW_MILLIS`; a device
/// may set others).
const val SCAN_QUOTA_COUNT = 5
const val SCAN_QUOTA_WINDOW_MS = 30_000L

/// One GATT operation at a time on one link, in arrival order. Android's `BluetoothGatt` takes a
/// single operation at a time and refuses another while one is in flight, so every operation of a
/// link waits here until the callback of the one before it has come.
///
/// An operation is a `start`, which begins it on the radio and answers false when the radio
/// refused it, and a `fail`, which reports a refused start (the next one then goes on). Its
/// callback calls `done`. `onIdle` runs when the line has emptied.
class GattLine(private val onIdle: () -> Unit = {}) {
    private class Operation(val key: String, val start: () -> Boolean, val fail: () -> Unit)

    private val waiting = ArrayDeque<Operation>()
    private var running: Operation? = null

    /// True while a failure is reported, so an operation added from inside it waits its turn.
    private var pumping = false

    /// False once the link ended: nothing starts or fails after that, and a late callback of the
    /// ended link changes nothing.
    var open = true
        private set

    val idle: Boolean get() = running == null && waiting.isEmpty()

    /// Whether operation `key` is the one running.
    fun runs(key: String) = open && running?.key == key

    /// Adds an operation. `key` names it for its callback (`done`) and for `withdraw`.
    fun add(key: String, start: () -> Boolean, fail: () -> Unit) {
        if (!open) return
        waiting.addLast(Operation(key, start, fail))
        pump()
    }

    /// The callback of operation `key` came. Only the running operation's own callback frees the
    /// line: a stray or repeated one (a second MTU answer, say) must not let the next operation
    /// start while Android still has one in flight, because Android would refuse it. Answers
    /// whether it freed the line.
    fun done(key: String): Boolean {
        if (!runs(key)) return false
        running = null
        pump()
        if (open && idle) onIdle()
        return true
    }

    /// The waiting operation `key` will not start. One already running cannot be stopped: its
    /// callback still comes and frees the line.
    fun withdraw(key: String) {
        waiting.removeAll { it.key == key }
    }

    /// The link ended. What it still owed Rust is failed by `BleHost`, not here.
    fun close() {
        open = false
        waiting.clear()
        running = null
    }

    private fun pump() {
        if (pumping) return
        pumping = true
        try {
            while (open && running == null) {
                val next = waiting.removeFirstOrNull() ?: break
                running = next
                if (!next.start()) {
                    running = null
                    next.fail()
                }
            }
        } finally {
            pumping = false
        }
    }
}

/// Tells the answer to the permission question this run asked from one the system hands over by
/// itself. When the app's process ended with the question on screen, the system keeps that
/// answer and delivers it the moment the next run registers to receive answers, before this run
/// has asked anything: it must be ignored, or it is taken for the answer to the new question.
class OwnAnswer {
    private var waiting = false

    /// The question is about to be put to the person.
    fun asked() {
        waiting = true
    }

    /// Whether an answer that has just arrived is the one this run waits for (and so is used up).
    fun accept(): Boolean = waiting.also { waiting = false }
}

/// How long a scan whose request has ended keeps running, so that the next round of the same
/// search goes on with it instead of starting another.
const val SCAN_KEEP_MS = 1_000L

/// The platform scans of the searches. A search is several rounds, each its own scan request. So
/// that one search costs one of Android's few scan starts, a scan whose request ended keeps running
/// for `SCAN_KEEP_MS`, and the next request with the same filters goes on with it. A start past
/// the quota is answered `busy` at once (`full`), not left to come back empty.
///
/// `start` begins a platform scan and gives its handle (null when the system refused it); `stop`
/// ends one; `later` runs work after a delay; `clock` is a monotonic clock in milliseconds.
class ScanStarts<Scan : Any>(
    private val start: (services: List<String>) -> Scan?,
    private val stop: (Scan) -> Unit,
    private val later: (delayMs: Long, work: () -> Unit) -> Unit,
    private val clock: () -> Long,
) {
    private val starts = ArrayDeque<Long>()
    private var running: Scan? = null
    private var filters: List<String>? = null

    /// The running scan's request ended: it runs on only for the next round of the same search.
    private var kept = false

    /// Counts the changes, so that a timer set for an earlier keep stops nothing later.
    private var turn = 0

    /// The scan whose results go to a request, or null while none is asked for.
    val active: Scan? get() = running.takeUnless { kept }

    /// Whether a scan for `services` now would need a start past the quota.
    fun full(services: List<String>): Boolean =
        !continues(services) && starts.size >= SCAN_QUOTA_COUNT && clock() - starts.first() < SCAN_QUOTA_WINDOW_MS

    /// A request for a scan of `services`: the kept scan goes on when its filters are the same;
    /// otherwise it stops and a new one starts. Answers the scan, or null when none could start.
    fun begin(services: List<String>): Scan? {
        turn += 1
        if (continues(services)) {
            kept = false
            return running
        }
        end()
        val scan = start(services) ?: return null
        running = scan
        filters = services
        starts.addLast(clock())
        while (starts.size > SCAN_QUOTA_COUNT) starts.removeFirst()
        return scan
    }

    /// The request of the running scan ended.
    fun finish() {
        if (running == null || kept) return
        kept = true
        val mine = ++turn
        later(SCAN_KEEP_MS) { if (turn == mine) end() }
    }

    /// Stops any scan at once (Bluetooth went away).
    fun end() {
        turn += 1
        running?.let(stop)
        running = null
        filters = null
        kept = false
    }

    private fun continues(services: List<String>) = kept && running != null && filters == services
}

/// A request as the plain maps, lists and values `BleHost` reads. Android's own `org.json` has no
/// `toMap`, and its `NULL` marker must become null.
fun plainMap(json: JSONObject): Map<String, Any?> {
    val map = LinkedHashMap<String, Any?>()
    for (key in json.keys()) map[key] = plainValue(json.opt(key))
    return map
}

private fun plainValue(value: Any?): Any? = when (value) {
    is JSONObject -> plainMap(value)
    is JSONArray -> (0 until value.length()).map { plainValue(value.opt(it)) }
    JSONObject.NULL -> null
    else -> value
}

/// The JSON text of an answer `BleHost` gives (a map or a list of plain values).
fun wireText(body: Any): String = JSONObject.wrap(body)?.toString() ?: "{}"
