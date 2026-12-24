// Tests of the Android radio's own logic (`../ReyinHost/RadioLine.kt`): the line of GATT
// operations per link, the scans and their quota, and the reading and writing of the Bluetooth JSON. They have
// no iOS twin: CoreBluetooth queues operations itself, Android does not.
package net.reyin.host

import org.json.JSONArray
import org.json.JSONObject

class RadioLineTests {
    private val log = ArrayList<String>()

    /// An operation that logs its start and its failure, and starts as `starts` says.
    private fun GattLine.op(name: String, key: String = name, starts: Boolean = true) =
        add(key, start = { log.add("start $name"); starts }, fail = { log.add("fail $name") })

    fun testOneOperationRunsAtATimeInArrivalOrder() {
        val line = GattLine()
        line.op("a")
        line.op("b")
        line.op("c")
        expectEqual(log, listOf("start a"), "only the first starts")
        line.done("a")
        expectEqual(log, listOf("start a", "start b"), "the next starts when the first is done")
        line.done("b")
        line.done("c")
        expectEqual(log, listOf("start a", "start b", "start c"))
        expect(line.idle, "nothing left")
        line.done("c")
        expectEqual(log.size, 3, "a stray callback starts nothing")
    }

    fun testAWithdrawnOperationDoesNotStart() {
        val line = GattLine()
        line.op("write")
        line.op("read", key = "read:x")
        line.op("discover", key = "discover")
        line.withdraw("read:x")
        line.done("write")
        expectEqual(log, listOf("start write", "start discover"), "the withdrawn read never started")
        // A running operation cannot be withdrawn: its callback still comes and frees the line.
        line.withdraw("discover")
        line.op("next")
        line.done("discover")
        expectEqual(log.last(), "start next")
    }

    fun testARefusedStartFailsThatOperationAndTheNextGoesOn() {
        val line = GattLine()
        line.op("a", starts = false)
        line.op("b")
        // `a` was refused at once, so `b` is already running.
        expectEqual(log, listOf("start a", "fail a", "start b"))
    }

    fun testAnOperationAddedWhileAFailureIsReportedWaitsItsTurn() {
        val line = GattLine()
        line.add("a", start = { log.add("start a"); false }, fail = {
            log.add("fail a")
            line.op("added")
        })
        line.op("b")
        expectEqual(log, listOf("start a", "fail a", "start added"), "the one added during the failure is next")
        line.done("added")
        expectEqual(log.last(), "start b")
    }

    fun testALateCallbackForAClosedLinkIsIgnored() {
        val line = GattLine()
        line.op("a")
        line.op("b")
        line.close()
        expect(!line.open, "closed")
        line.done("a")
        line.op("c")
        expectEqual(log, listOf("start a"), "nothing starts or fails after the link ended")
    }

    fun testTheLineSaysWhenItBecomesIdle() {
        var idle = 0
        val line = GattLine(onIdle = { idle += 1 })
        line.op("a")
        line.op("b")
        expect(!line.idle)
        line.done("a")
        expectEqual(idle, 0, "b still runs")
        line.done("b")
        expectEqual(idle, 1)
        expect(line.idle)
    }

    fun testACallbackOfAnotherOperationDoesNotFreeTheLine() {
        val line = GattLine()
        line.op("mtu")
        expect(line.done("mtu"))
        line.op("write")
        line.op("next")
        // A second MTU answer while the write is in flight: Android still runs the write.
        expect(!line.done("mtu"), "a stray callback frees nothing")
        expectEqual(log, listOf("start mtu", "start write"), "the next waits for the write's own callback")
        expect(line.done("write"))
        expectEqual(log.last(), "start next")
    }

    /// A rig of `ScanStarts` over a fake platform: a clock, timers and the starts and stops made.
    private class Scans {
        var now = 0L
        var started = 0
        val stopped = ArrayList<Int>()
        private val timers = ArrayList<Pair<Long, () -> Unit>>()
        val scans = ScanStarts(
            start = { started += 1; started },
            stop = { stopped.add(it) },
            later = { ms, work -> timers.add(now + ms to work) },
            clock = { now },
        )

        /// Moves the clock to `time`, running the timers due by then.
        fun at(time: Long) {
            now = time
            val due = timers.filter { it.first <= time }
            timers.removeAll(due)
            due.forEach { it.second() }
        }

        /// One search of three rounds of four seconds from `time`, as the editor makes it; answers
        /// whether every round got a scan.
        fun search(time: Long, services: List<String> = emptyList()): Boolean {
            var all = true
            for (round in 0 until 3) {
                at(time + round * 4_000L)
                if (scans.full(services) || scans.begin(services) == null) all = false
                at(time + round * 4_000L + 4_000L)
                scans.finish()
            }
            return all
        }
    }

    fun testMoreThanFiveScanStartsInThirtySecondsAreRefused() {
        expectEqual(SCAN_QUOTA_COUNT, 5)
        expectEqual(SCAN_QUOTA_WINDOW_MS, 30_000L)
        val rig = Scans()
        // Different filters each time: no scan goes on, so each one is a start.
        for (t in 0L until 5L) {
            rig.at(t * 1000)
            expect(!rig.scans.full(listOf("s$t")), "start ${t + 1} is allowed")
            rig.scans.begin(listOf("s$t"))
        }
        rig.at(5_000)
        expect(rig.scans.full(listOf("s9")), "a sixth start within 30 s")
        rig.at(29_999)
        expect(rig.scans.full(listOf("s9")), "still within 30 s of the first")
        rig.at(30_000)
        expect(!rig.scans.full(listOf("s9")), "30 s after the first start")
        rig.scans.begin(listOf("s9"))
        rig.at(30_500)
        expect(rig.scans.full(listOf("s8")), "the window slides: five starts since 1 s")
        rig.at(31_000)
        expect(!rig.scans.full(listOf("s8")))
    }

    fun testASearchOfThreeRoundsIsOneScanStart() {
        val rig = Scans()
        expect(rig.search(0), "the first search")
        expectEqual(rig.started, 1, "the rounds of one search share one scan")
        // The person taps the search again soon after, then again and again.
        expect(rig.search(15_000), "a second search within 30 s is not refused")
        expect(rig.search(28_000), "a third")
        expectEqual(rig.started, 3)
    }

    fun testAKeptScanStopsSoonAndOnlyServesTheSameFilters() {
        val rig = Scans()
        rig.scans.begin(listOf("a"))
        rig.scans.finish()
        expect(rig.scans.active == null, "no request: its results go nowhere")
        expect(rig.stopped.isEmpty(), "kept running for the next round")
        rig.at(SCAN_KEEP_MS)
        expectEqual(rig.stopped, listOf(1), "stopped once nobody asked for it again")

        rig.scans.begin(listOf("a"))
        rig.scans.finish()
        rig.scans.begin(listOf("b"))
        expectEqual(rig.stopped, listOf(1, 2), "other filters: the kept scan stops, a new one starts")
        expectEqual(rig.scans.active, 3)

        // A timer of an earlier keep stops nothing later.
        rig.scans.finish()
        rig.at(SCAN_KEEP_MS + 500)
        rig.scans.begin(listOf("b"))
        rig.at(2 * SCAN_KEEP_MS + 100)
        expectEqual(rig.scans.active, 3, "still running for its request")
        rig.scans.end()
        expectEqual(rig.stopped, listOf(1, 2, 3), "Bluetooth went away: stopped at once")
    }

    /// After the app's process ended with the permission question on screen, the system keeps that
    /// answer and hands it over the moment the next run registers for answers. It answers a
    /// question this run has not asked, so it must be ignored (and the next question still asked).
    fun testAnAnswerHandedOverAtRegistrationIsNotTheAnswerToAQuestionNotYetAsked() {
        val own = OwnAnswer()
        expect(!own.accept(), "nothing was asked yet: the answer is an old one")
        own.asked()
        expect(own.accept(), "the answer to the question just asked counts")
        expect(!own.accept(), "and only once")
    }

    fun testRequestsAreReadAsPlainValues() {
        val body = JSONObject("""{"op":"write","connection":7,"data":[1,255],"with_response":false,"x":null,"n":{"k":[{"a":1}]}}""")
        val plain = plainMap(body)
        expectEqual(plain["op"], "write")
        expectEqual((plain["connection"] as Number).toLong(), 7L)
        expectEqual((plain["data"] as List<*>).map { (it as Number).toInt() }, listOf(1, 255))
        expectEqual(plain["with_response"], false)
        expect(plain.containsKey("x") && plain["x"] == null, "JSON null is null, not a marker object")
        val nested = (plain["n"] as Map<*, *>)["k"] as List<*>
        expectEqual(((nested[0] as Map<*, *>)["a"] as Number).toInt(), 1)
    }

    fun testRepliesAreWrittenAsJson() {
        val scan = listOf(mapOf("id" to "AA:BB", "services" to listOf("u"), "rssi" to -40))
        expectEqual(JSONArray(wireText(scan)).getJSONObject(0).getInt("rssi"), -40)
        expectEqual(JSONArray(wireText(scan)).getJSONObject(0).getJSONArray("services").getString(0), "u")
        val read = mapOf("data" to listOf(1, 2, 255))
        expectEqual(JSONObject(wireText(read)).getJSONArray("data").getInt(2), 255)
        expectEqual(wireText(emptyMap<String, Any>()), "{}")
        // A device name with quotes and control characters stays one JSON string.
        val name = "a\"b\u0001"
        expectEqual(JSONArray(wireText(listOf(mapOf("name" to name)))).getJSONObject(0).getString("name"), name)
    }
}
