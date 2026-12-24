// Tests of the Bluetooth logic of the Android host against a fake radio. No Android object is
// created here: `BleHost` only sees `BleRadio`. Each test before the hostile-input section is the
// twin of one test of the iOS host (`packaging/ios/ReyinHostTests/BleHostTests.swift`), with the
// same name; a change to one is made to the other.
package net.reyin.host

import org.json.JSONArray
import org.json.JSONObject
import java.io.File

/// The wire the Rust crates pin once (`reyin-transport-ble/host-wire.json`): the requests Rust
/// sends, the replies it accepts and the limits both sides keep. Parsed the way the Android host
/// parses Rust's requests, with `org.json`.
private val wire: Map<String, Any?> by lazy {
    val path = System.getProperty("reyin.wire") ?: error("the reyin.wire property names the wire file")
    JSONObject(File(path).readText()).toMap()
}

@Suppress("UNCHECKED_CAST")
private fun section(name: String) = wire[name] as Map<String, Any?>

@Suppress("UNCHECKED_CAST")
private fun wireRequest(name: String) = HashMap(section("requests")[name] as Map<String, Any?>)

private fun wireReply(name: String): Any? = section("replies")[name]

private const val NORDIC = "6e400001-b5a3-f393-e0a9-e50e24dcca9e"
private const val WRITE_UUID = "6e400002-b5a3-f393-e0a9-e50e24dcca9e"
private const val NOTIFY_UUID = "6e400003-b5a3-f393-e0a9-e50e24dcca9e"

private class Written(val characteristic: String, val data: List<Byte>, val withResponse: Boolean)

private class FakeRadio(override var state: RadioState) : BleRadio {
    override var onEvent: ((RadioEvent) -> Unit)? = null
    val calls = ArrayList<String>()
    val writes = ArrayList<Written>()
    var canSend = true
    var maxWrite = 182
    var known = setOf("P1", "P2")
    var disconnected = true

    /// Refuses every operation inside the call, as Android's radio does when the platform refuses
    /// to start one on an idle line: the failure event comes before the call returns.
    var refuseAtOnce = false

    fun emit(event: RadioEvent) = onEvent?.invoke(event)

    override fun startScan(services: List<String>) {
        calls.add("scan:${services.size}")
    }

    override fun stopScan() {
        calls.add("stopScan")
    }

    override fun connect(id: String): Boolean {
        calls.add("connect:$id")
        return id in known
    }

    override fun cancelConnection(id: String) {
        calls.add("cancelConnection:$id")
    }

    override fun isDisconnected(id: String) = disconnected

    override fun discoverServices(id: String) {
        calls.add("discover:$id")
    }

    override fun setNotify(id: String, characteristic: String, on: Boolean): Boolean {
        calls.add("notify:$on")
        if (refuseAtOnce) emit(RadioEvent.NotifyState(id, characteristic, false))
        return true
    }

    override fun write(id: String, characteristic: String, data: ByteArray, withResponse: Boolean): Boolean {
        writes.add(Written(characteristic, data.toList(), withResponse))
        if (refuseAtOnce) emit(if (withResponse) RadioEvent.Wrote(id, false) else RadioEvent.Disconnected(id))
        return true
    }

    override fun canSendWithoutResponse(id: String) = canSend

    override fun read(id: String, characteristic: String): Boolean {
        calls.add("read")
        if (refuseAtOnce) emit(RadioEvent.Value(id, characteristic, null))
        return true
    }

    override fun maxWriteLength(id: String) = maxWrite

    override fun requestHighPriority(id: String) {
        calls.add("highPriority:$id")
    }

    override fun withdraw(id: String, operation: String) {
        calls.add("withdraw:$id:$operation")
    }
}

private class Answer(val id: Long, val status: Status, val body: Any)

private class Rig(state: RadioState = RadioState.POWERED_ON) {
    val radio = FakeRadio(state)
    var made = 0
    val replies = ArrayList<Answer>()
    val notifications = ArrayList<Pair<Long, List<Byte>>>()
    val linksDown = ArrayList<Long>()
    val timers = ArrayList<() -> Unit>()
    val host = BleHost(
        makeRadio = {
            made += 1
            radio
        },
        reply = { id, status, body -> replies.add(Answer(id, status, body)) },
        notify = { token, data -> notifications.add(token to data.toList()) },
        linkDown = { linksDown.add(it) },
        after = { _, work -> timers.add(work) },
    )

    fun send(id: Long, body: Map<String, Any?>) = host.handle(id, body)

    fun status(id: Long) = replies.lastOrNull { it.id == id }?.status

    fun body(id: Long) = replies.lastOrNull { it.id == id }?.body

    fun answered(id: Long) = replies.any { it.id == id }

    fun answers(id: Long) = replies.count { it.id == id }

    /// Opens connection `token` to `device`.
    fun open(token: Long = 1, id: Long = 100, device: String = "P1") {
        send(id, mapOf("op" to "connect", "device_id" to device, "connection" to token))
        radio.emit(RadioEvent.Connected(device))
    }

    fun connectCount() = radio.calls.count { it == "connect:P1" }
}

private fun bytes(vararg values: Int) = values.map { it.toByte() }

private fun write(token: Long, data: List<Any?>, withResponse: Boolean? = null): Map<String, Any?> {
    val body = mutableMapOf<String, Any?>("op" to "write", "connection" to token, "characteristic" to WRITE_UUID, "data" to data)
    if (withResponse != null) body["with_response"] = withResponse
    return body
}

private fun scanBody(services: List<String> = emptyList(), timeout: Any? = 1000) =
    mapOf("op" to "scan", "services" to services, "timeout_ms" to timeout)

@Suppress("UNCHECKED_CAST")
private fun Any?.asMaps() = this as List<Map<String, Any?>>

@Suppress("UNCHECKED_CAST")
private fun Any?.asMap() = this as Map<String, Any?>

class BleHostTests {
    fun testTheLimitsAreThePinnedOnes() {
        val limits = section("limits")
        expectEqual(limits["max_items"], MAX_ITEMS, "max_items")
        expectEqual(limits["max_payload"], MAX_PAYLOAD, "max_payload")
        expectEqual(limits["max_id_bytes"], MAX_ID_BYTES, "max_id_bytes")
        expectEqual(limits["max_name_chars"], MAX_NAME_CHARACTERS, "max_name_chars")
        expectEqual(limits["scan_max_ms"], MAX_SCAN_MS, "scan_max_ms")
    }

    fun testShortUUIDsAreExpandedAndJunkIsRefused() {
        expectEqual(canonicalUuid("180A"), "0000180a-0000-1000-8000-00805f9b34fb")
        expectEqual(canonicalUuid("0000180A"), "0000180a-0000-1000-8000-00805f9b34fb")
        expectEqual(canonicalUuid(NORDIC.uppercase()), NORDIC)
        for (bad in listOf("", "18", "zzzz", "6e400001-b5a3-f393-e0a9", "a".repeat(36), NORDIC + "0")) {
            expectEqual(canonicalUuid(bad), null, bad)
        }
    }

    fun testNothingTouchesTheRadioUntilBluetoothIsFirstAsked() {
        val rig = Rig()
        rig.host.cancel(99)
        expectEqual(rig.made, 0, "a cancel must not raise the permission question")
        rig.send(2, scanBody(listOf(NORDIC)))
        expectEqual(rig.made, 1)
    }

    fun testAnUnknownRadioWaitsAndThenAnswersWithItsState() {
        val rig = Rig(RadioState.UNKNOWN)
        rig.send(1, scanBody())
        rig.send(2, scanBody())
        expect(!rig.answered(1))
        rig.radio.state = RadioState.UNAUTHORIZED
        rig.radio.emit(RadioEvent.State(RadioState.UNAUTHORIZED))
        expectEqual(rig.status(1), Status.PERMISSION)
        expectEqual(rig.status(2), Status.PERMISSION)
        rig.send(3, scanBody())
        expectEqual(rig.status(3), Status.PERMISSION)
        rig.radio.state = RadioState.UNAVAILABLE
        rig.send(4, mapOf("op" to "connect", "device_id" to "P1", "connection" to 1))
        expectEqual(rig.status(4), Status.GONE)

        val ready = Rig(RadioState.UNKNOWN)
        ready.send(1, scanBody())
        ready.radio.state = RadioState.POWERED_ON
        ready.radio.emit(RadioEvent.State(RadioState.POWERED_ON))
        expectEqual(ready.radio.calls, listOf("scan:0"))
        // Rust giving up while the radio is still unknown removes the request.
        val slow = Rig(RadioState.UNKNOWN)
        slow.send(1, scanBody())
        slow.host.cancel(1)
        expectEqual(slow.status(1), Status.CANCELLED)
        slow.radio.state = RadioState.POWERED_ON
        slow.radio.emit(RadioEvent.State(RadioState.POWERED_ON))
        expectEqual(slow.radio.calls, emptyList<String>())
    }

    /// A printer chosen while Bluetooth was allowed, printed to after the permission was taken back
    /// in the Settings app, or refused again when the question shows: the connect is answered
    /// `permission` and the radio is never asked to connect.
    fun testAConnectToAChosenPrinterAfterARefusalIsAnsweredPermissionWithoutTheRadio() {
        val rig = Rig()
        rig.open(token = 1, id = 10)
        expectEqual(rig.status(10), Status.OK, "chosen and printed to while allowed")
        rig.send(11, mapOf("op" to "disconnect", "connection" to 1))
        rig.radio.emit(RadioEvent.Disconnected("P1"))
        val before = rig.connectCount()

        rig.radio.state = RadioState.UNAUTHORIZED
        rig.radio.emit(RadioEvent.State(RadioState.UNAUTHORIZED))
        rig.send(12, mapOf("op" to "connect", "device_id" to "P1", "connection" to 2))
        expectEqual(rig.status(12), Status.PERMISSION)

        // The question shows again and the person says no: the waiting connect gets the same answer.
        rig.radio.state = RadioState.UNKNOWN
        rig.send(13, mapOf("op" to "connect", "device_id" to "P1", "connection" to 3))
        expect(!rig.answered(13), "it waits for the answer")
        rig.radio.state = RadioState.UNAUTHORIZED
        rig.radio.emit(RadioEvent.State(RadioState.UNAUTHORIZED))
        expectEqual(rig.status(13), Status.PERMISSION)
        expectEqual(rig.connectCount(), before, "the radio is never asked to connect")
    }

    fun testAScanAnswersWithBoundedCleanResultsWhenItsTimeIsUp() {
        val rig = Rig()
        rig.send(1, wireRequest("scan"))
        expectEqual(rig.radio.calls, listOf("scan:1"))
        val long = "n".repeat(200)
        rig.radio.emit(RadioEvent.Discovered("A", "First", -40, listOf(NORDIC)))
        rig.radio.emit(RadioEvent.Discovered("A", "Renamed", -42, listOf(NORDIC)))
        rig.radio.emit(RadioEvent.Discovered("B", long, null, emptyList()))
        for (n in 0 until 400) rig.radio.emit(RadioEvent.Discovered("id$n", null, -70, emptyList()))
        rig.send(2, scanBody())
        expectEqual(rig.status(2), Status.BUSY, "one scan at a time")
        expect(!rig.answered(1))
        rig.timers[0]()
        expectEqual(rig.radio.calls.last(), "stopScan")
        expectEqual(rig.status(1), Status.OK)
        val found = rig.body(1).asMaps()
        expectEqual(found.size, 256, "no more than the cap")
        val pinned = wireReply("scan").asMaps().first()
        expectEqual(found[0].keys, pinned.keys, "an entry has the pinned fields")
        expectEqual(found[0]["name"], "Renamed")
        expectEqual(found[0]["rssi"], -42)
        expectEqual((found[1]["name"] as String).length, 64)
        expect(!found[1].containsKey("rssi"), "no reading, no rssi")
        // The timer of an answered scan does nothing a second time.
        rig.timers[0]()
        expectEqual(rig.answers(1), 1)
    }

    fun testBadScanRequestsAreRefused() {
        val rig = Rig()
        rig.send(1, scanBody(listOf("nope")))
        rig.send(2, scanBody(timeout = 0))
        rig.send(3, scanBody(timeout = 30_001))
        rig.send(4, scanBody(List(257) { NORDIC }, 10))
        rig.send(5, mapOf("op" to "scan"))
        rig.send(6, mapOf("services" to emptyList<String>()))
        for (id in 1L..6L) expectEqual(rig.status(id), Status.INTERNAL, "$id")
        expectEqual(rig.radio.calls, emptyList<String>())
    }

    fun testConnectDiscoverSubscribeWriteReadAndMtu() {
        val rig = Rig()
        rig.send(100, wireRequest("connect"))
        expect(!rig.answered(100), "answered when the radio connects")
        rig.radio.emit(RadioEvent.Connected("P1"))
        expectEqual(rig.status(100), Status.OK)

        rig.send(101, wireRequest("discover"))
        rig.radio.emit(
            RadioEvent.Services(
                "P1",
                listOf(
                    RadioService(
                        NORDIC,
                        listOf(
                            RadioCharacteristic(WRITE_UUID, false, true, true, false, false),
                            RadioCharacteristic(NOTIFY_UUID, false, false, false, true, false),
                        ),
                    ),
                ),
            ),
        )
        val table = rig.body(101).asMaps()
        expectEqual(table[0]["uuid"], NORDIC)
        val characteristics = table[0]["characteristics"].asMaps()
        expectEqual(characteristics[0]["write_without_response"], true)
        expectEqual(characteristics[1]["notify"], true)
        val pinnedService = wireReply("discover").asMaps().first()
        val pinnedCharacteristic = pinnedService["characteristics"].asMaps().first()
        expectEqual(table[0].keys, pinnedService.keys)
        expectEqual(characteristics[0].keys, pinnedCharacteristic.keys)

        rig.send(102, wireRequest("subscribe"))
        expect(!rig.answered(102))
        rig.radio.emit(RadioEvent.NotifyState("P1", NOTIFY_UUID, true))
        expectEqual(rig.status(102), Status.OK)
        rig.radio.emit(RadioEvent.Value("P1", NOTIFY_UUID, byteArrayOf(1, 2, 3)))
        expectEqual(rig.notifications, listOf(7L to bytes(1, 2, 3)))

        rig.send(103, wireRequest("mtu"))
        expectEqual(rig.body(103).asMap()["mtu"], 185)
        expectEqual(rig.body(103).asMap().keys, wireReply("mtu").asMap().keys)

        rig.send(104, wireRequest("write"))
        expectEqual(rig.radio.writes.size, 1)
        expectEqual(rig.radio.writes[0].characteristic, WRITE_UUID)
        expectEqual(rig.radio.writes[0].data, bytes(0, 255))
        expect(rig.radio.writes[0].withResponse)
        expect(!rig.answered(104), "a write with response is answered by the peripheral")
        rig.radio.emit(RadioEvent.Wrote("P1", true))
        expectEqual(rig.status(104), Status.OK)

        rig.send(105, wireRequest("read"))
        rig.radio.emit(RadioEvent.Value("P1", WRITE_UUID, byteArrayOf(1, 2, 3)))
        expectEqual(rig.body(105), wireReply("read"))
        // A short UUID is expanded.
        val short = wireRequest("read")
        short["characteristic"] = "2A25"
        rig.send(108, short)
        rig.radio.emit(RadioEvent.Value("P1", "00002a25-0000-1000-8000-00805f9b34fb", byteArrayOf(65, 66)))
        expectEqual(rig.body(108).asMap()["data"], listOf(65, 66))
        expectEqual(rig.notifications.size, 1, "a read reply is not a notification")

        rig.send(106, wireRequest("disconnect"))
        expectEqual(rig.status(106), Status.OK)
        expectEqual(rig.radio.calls.last(), "cancelConnection:P1")
        expect(rig.linksDown.isEmpty(), "Rust asked for it and ends the link itself")
        rig.send(107, wireRequest("read"))
        expectEqual(rig.status(107), Status.GONE)
    }

    fun testTheOtherPinnedRequestsAreUnderstood() {
        val rig = Rig()
        rig.open(token = 7)
        for (name in listOf("unsubscribe", "high_priority")) {
            rig.send(200, wireRequest(name))
            expect(rig.status(200) != Status.INTERNAL, name)
        }
    }

    fun testAWriteWithoutResponseWaitsUntilTheRadioCanTakeIt() {
        val rig = Rig()
        rig.open(token = 3)
        rig.radio.canSend = false
        rig.send(10, write(3, listOf(1), withResponse = false))
        expect(rig.radio.writes.isEmpty(), "the radio would drop it")
        expect(!rig.answered(10))
        rig.send(11, write(3, listOf(2), withResponse = false))
        expectEqual(rig.status(11), Status.BUSY)
        rig.radio.canSend = true
        rig.radio.emit(RadioEvent.ReadyToWrite("P1"))
        expectEqual(rig.radio.writes.map { it.data }, listOf(bytes(1)))
        expectEqual(rig.status(10), Status.OK)
        rig.send(12, write(3, listOf(3), withResponse = false))
        expectEqual(rig.status(12), Status.OK, "answered at once when the radio is ready")
        expectEqual(rig.radio.writes.size, 2)
    }

    fun testADisconnectInTheMiddleOfAWriteFailsWhatIsOwedAndTellsRust() {
        val rig = Rig()
        rig.open(token = 5)
        rig.send(20, write(5, listOf(1), withResponse = true))
        rig.send(21, mapOf("op" to "discover", "connection" to 5))
        rig.radio.emit(RadioEvent.Disconnected("P1"))
        expectEqual(rig.status(20), Status.GONE)
        expectEqual(rig.status(21), Status.GONE)
        expectEqual(rig.linksDown, listOf(5L))
        // A late answer from the radio finds nothing.
        rig.radio.emit(RadioEvent.Wrote("P1", true))
        expectEqual(rig.answers(20), 1)
        rig.send(22, write(5, listOf(1), withResponse = true))
        expectEqual(rig.status(22), Status.GONE)
        expectEqual(rig.radio.writes.size, 1)
    }

    fun testALinkLostWhileConnectingIsAnsweredThroughTheConnect() {
        val rig = Rig()
        rig.send(30, mapOf("op" to "connect", "device_id" to "P1", "connection" to 9))
        rig.radio.emit(RadioEvent.ConnectFailed("P1"))
        expectEqual(rig.status(30), Status.GONE)
        expect(rig.linksDown.isEmpty())
        rig.send(31, mapOf("op" to "connect", "device_id" to "P1", "connection" to 10))
        rig.radio.emit(RadioEvent.Disconnected("P1"))
        expectEqual(rig.status(31), Status.GONE)
        expect(rig.linksDown.isEmpty())
    }

    fun testCancellingStopsTheNativeWorkAndLateAnswersAreIgnored() {
        val rig = Rig()
        rig.send(40, mapOf("op" to "connect", "device_id" to "P1", "connection" to 2))
        rig.host.cancel(40)
        expectEqual(rig.radio.calls.last(), "cancelConnection:P1")
        expectEqual(rig.status(40), Status.CANCELLED)
        rig.radio.emit(RadioEvent.Connected("P1"))
        expectEqual(rig.answers(40), 1)
        rig.send(42, mapOf("op" to "read", "connection" to 2, "characteristic" to WRITE_UUID))
        expectEqual(rig.status(42), Status.GONE, "the token ended with the cancel")

        rig.send(43, scanBody(timeout = 5000))
        rig.host.cancel(43)
        expectEqual(rig.radio.calls.last(), "stopScan")
        expectEqual(rig.status(43), Status.CANCELLED)
        rig.timers[0]()
        expectEqual(rig.answers(43), 1)
        rig.host.cancel(12345)
    }

    fun testACancelledWriteResetsTheLinkSoItsLateAnswerCannotMislead() {
        val rig = Rig()
        rig.open(token = 4)
        rig.send(50, write(4, listOf(1), withResponse = true))
        rig.host.cancel(50)
        expectEqual(rig.status(50), Status.CANCELLED)
        expectEqual(rig.radio.calls.last(), "cancelConnection:P1")
        expectEqual(rig.linksDown, listOf(4L), "Rust is told the link is gone")
        rig.send(52, write(4, listOf(2), withResponse = true))
        expectEqual(rig.status(52), Status.GONE)
        rig.radio.emit(RadioEvent.Wrote("P1", true))
        expectEqual(rig.answers(50), 1)
    }

    fun testADisconnectWhileConnectingFailsTheConnectAndCancelsTheAttempt() {
        val rig = Rig()
        rig.send(110, mapOf("op" to "connect", "device_id" to "P1", "connection" to 11))
        rig.send(111, mapOf("op" to "disconnect", "connection" to 11))
        expectEqual(rig.status(110), Status.GONE)
        expectEqual(rig.status(111), Status.OK)
        expectEqual(rig.radio.calls.last(), "cancelConnection:P1")
        rig.radio.emit(RadioEvent.Connected("P1"))
        expectEqual(rig.answers(110), 1, "a late connect is ignored")
        rig.send(112, mapOf("op" to "read", "connection" to 11, "characteristic" to WRITE_UUID))
        expectEqual(rig.status(112), Status.GONE)
    }

    fun testALargeScanStaysUnderRustsReplyLimit() {
        val rig = Rig()
        rig.send(1, scanBody())
        val services = List(200) { NORDIC }
        val name = "\uD83D\uDE00".repeat(64)
        for (n in 0 until 300) {
            rig.radio.emit(RadioEvent.Discovered("peripheral-$n-" + "x".repeat(60), name, -50, services))
        }
        rig.timers[0]()
        expectEqual(rig.status(1), Status.OK)
        val found = rig.body(1).asMaps()
        expect(found.isNotEmpty())
        expect(found.size < 256, "the byte budget stops the list first")
        expectEqual((found[0]["services"] as List<*>).size, 32)
        expect(JSONArray(found).toString().toByteArray().size <= 64 * 1024, "fits Rust's reply limit")
    }

    fun testLosingTheRadioFailsEveryOpenLinkAndTellsRustForEach() {
        val rig = Rig()
        rig.radio.known = setOf("P1", "P2", "P3")
        rig.open(token = 1, id = 100, device = "P1")
        rig.open(token = 2, id = 101, device = "P2")
        rig.send(102, mapOf("op" to "connect", "device_id" to "P3", "connection" to 3))
        rig.send(103, mapOf("op" to "discover", "connection" to 1))
        rig.radio.state = RadioState.UNAVAILABLE
        rig.radio.emit(RadioEvent.State(RadioState.UNAVAILABLE))
        expectEqual(rig.status(103), Status.GONE)
        expectEqual(rig.status(102), Status.GONE, "the connect in flight fails through its answer")
        expectEqual(rig.linksDown.toSet(), setOf(1L, 2L))
        rig.send(104, mapOf("op" to "read", "connection" to 1, "characteristic" to WRITE_UUID))
        expectEqual(rig.status(104), Status.GONE)
    }

    fun testAReconnectWaitsForTheOldLinksDisconnectEvent() {
        val rig = Rig()
        rig.open(token = 1)
        rig.radio.disconnected = false
        rig.send(120, mapOf("op" to "disconnect", "connection" to 1))
        rig.send(121, mapOf("op" to "connect", "device_id" to "P1", "connection" to 2))
        expectEqual(rig.connectCount(), 1, "the second connect waits")
        // The old link's event arrives: it must not end the new link, and the connect goes on.
        rig.radio.emit(RadioEvent.Disconnected("P1"))
        expectEqual(rig.connectCount(), 2)
        expect(!rig.answered(121))
        expect(rig.linksDown.isEmpty())
        rig.radio.emit(RadioEvent.Connected("P1"))
        expectEqual(rig.status(121), Status.OK)
        // A real loss of the new link is told to Rust.
        rig.radio.emit(RadioEvent.Disconnected("P1"))
        expectEqual(rig.linksDown, listOf(2L))
        // If the radio is already disconnected, a connect does not wait.
        rig.radio.disconnected = true
        rig.send(122, mapOf("op" to "connect", "device_id" to "P1", "connection" to 3))
        expectEqual(rig.connectCount(), 3)
    }

    fun testAReconnectWaitingForTheOldLinkEndsWhenRustGivesUp() {
        // Rust bounds a connect at 30 s and then cancels it: a connect still waiting for the
        // old link's event must end there, and the late event must not start it again.
        val rig = Rig()
        rig.open(token = 1)
        rig.radio.disconnected = false
        rig.send(130, mapOf("op" to "disconnect", "connection" to 1))
        rig.send(131, mapOf("op" to "connect", "device_id" to "P1", "connection" to 2))
        expect(!rig.answered(131))
        rig.host.cancel(131)
        expectEqual(rig.status(131), Status.CANCELLED)
        rig.radio.emit(RadioEvent.Disconnected("P1"))
        expectEqual(rig.connectCount(), 1, "no connect after the cancel")
        expectEqual(rig.answers(131), 1)
        expect(rig.linksDown.isEmpty())
        rig.send(132, mapOf("op" to "read", "connection" to 2, "characteristic" to WRITE_UUID))
        expectEqual(rig.status(132), Status.GONE, "the waiting link's token ended with the cancel")
    }

    fun testHostileInputIsRefusedAndBounded() {
        val rig = Rig()
        rig.open(token = 6)
        rig.send(60, write(6, List(513) { 0 }))
        rig.send(61, write(6, listOf(256)))
        rig.send(62, write(6, listOf(-1)))
        rig.send(63, write(6, listOf(1)) + ("characteristic" to "zz"))
        rig.send(64, write(6, listOf(1, "x")))
        rig.send(65, write(6, List(183) { 0 }, withResponse = false))
        rig.send(66, mapOf("op" to "subscribe", "connection" to 6, "characteristic" to "not a uuid"))
        for (id in 60L..66L) expectEqual(rig.status(id), Status.INTERNAL, "$id")
        expect(rig.radio.writes.isEmpty())
        rig.send(67, mapOf("op" to "frobnicate", "connection" to 6))
        expectEqual(rig.status(67), Status.INTERNAL)
        rig.send(68, mapOf("op" to "read", "connection" to "six"))
        expectEqual(rig.status(68), Status.GONE)

        // Notifications only for a subscribed characteristic, never empty, never longer than 512.
        rig.send(69, mapOf("op" to "subscribe", "connection" to 6, "characteristic" to NOTIFY_UUID))
        rig.radio.emit(RadioEvent.NotifyState("P1", NOTIFY_UUID, true))
        rig.radio.emit(RadioEvent.Value("P1", NOTIFY_UUID, ByteArray(513) { 1 }))
        rig.radio.emit(RadioEvent.Value("P1", NOTIFY_UUID, ByteArray(0)))
        rig.radio.emit(RadioEvent.Value("P1", NOTIFY_UUID, null))
        rig.radio.emit(RadioEvent.Value("P1", WRITE_UUID, byteArrayOf(1)))
        expect(rig.notifications.isEmpty())
        rig.radio.emit(RadioEvent.Value("P1", NOTIFY_UUID, ByteArray(512) { 1 }))
        expectEqual(rig.notifications.size, 1)

        // A read that returns too much, or fails, is an error and not data.
        rig.send(70, mapOf("op" to "read", "connection" to 6, "characteristic" to WRITE_UUID))
        rig.radio.emit(RadioEvent.Value("P1", WRITE_UUID, ByteArray(513) { 1 }))
        expectEqual(rig.status(70), Status.INTERNAL)
        rig.send(71, mapOf("op" to "read", "connection" to 6, "characteristic" to WRITE_UUID))
        rig.radio.emit(RadioEvent.Value("P1", WRITE_UUID, null))
        expectEqual(rig.status(71), Status.INTERNAL)
    }

    fun testAServiceTableLongerThanRustTakesIsAnErrorAndLimitsHold() {
        val rig = Rig()
        rig.open(token = 8)
        rig.send(80, mapOf("op" to "discover", "connection" to 8))
        val service = RadioService(NORDIC, emptyList())
        rig.radio.emit(RadioEvent.Services("P1", List(257) { service }))
        expectEqual(rig.status(80), Status.INTERNAL)
        rig.send(81, mapOf("op" to "discover", "connection" to 8))
        rig.radio.emit(RadioEvent.Services("P1", null))
        expectEqual(rig.status(81), Status.INTERNAL)

        // The same token, the same peripheral twice, an unknown peripheral, and the ninth link.
        rig.send(82, mapOf("op" to "connect", "device_id" to "P2", "connection" to 8))
        expectEqual(rig.status(82), Status.INTERNAL)
        rig.send(83, mapOf("op" to "connect", "device_id" to "P1", "connection" to 9))
        expectEqual(rig.status(83), Status.BUSY)
        rig.send(84, mapOf("op" to "connect", "device_id" to "unseen", "connection" to 9))
        expectEqual(rig.status(84), Status.GONE)
        rig.radio.known = (0 until 10).map { "Q$it" }.toSet()
        for (n in 0 until 7) {
            rig.send(90L + n, mapOf("op" to "connect", "device_id" to "Q$n", "connection" to 20 + n))
        }
        rig.send(98, mapOf("op" to "connect", "device_id" to "Q8", "connection" to 40))
        expectEqual(rig.status(98), Status.BUSY, "eight links at most")
    }

    // Hostile and odd radio input, beyond the iOS twins: the radio and the air are untrusted.

    fun testNullAndEmptyNamesAndIdsAreHandled() {
        val rig = Rig()
        rig.send(1, scanBody())
        rig.radio.emit(RadioEvent.Discovered("A", null, -40, emptyList()))
        rig.radio.emit(RadioEvent.Discovered("B", "", -40, emptyList()))
        rig.radio.emit(RadioEvent.Discovered("", "no id", -40, emptyList()))
        rig.radio.emit(RadioEvent.Discovered("x".repeat(MAX_ID_BYTES + 1), "long id", -40, emptyList()))
        // 43 three-byte characters: 129 bytes, though only 43 characters.
        rig.radio.emit(RadioEvent.Discovered("\u20AC".repeat(43), "wide id", -40, emptyList()))
        rig.timers[0]()
        val found = rig.body(1).asMaps()
        expectEqual(found.map { it["id"] }, listOf("A", "B"))
        expect(found.none { it.containsKey("name") }, "a missing or empty name is left out")
    }

    fun testANameIsCutAtCharactersNeverInsideOne() {
        val rig = Rig()
        rig.send(1, scanBody())
        // Each emoji is two UTF-16 units: a cut by units would leave half of one.
        rig.radio.emit(RadioEvent.Discovered("A", "\uD83D\uDE00".repeat(65), null, emptyList()))
        rig.timers[0]()
        val name = rig.body(1).asMaps()[0]["name"] as String
        expectEqual(name.codePointCount(0, name.length), MAX_NAME_CHARACTERS)
        expect(!Character.isHighSurrogate(name.last()), "no lone surrogate at the end")
    }

    fun testAdvertisedServicesThatAreNotUuidsAreDropped() {
        val rig = Rig()
        rig.send(1, scanBody())
        rig.radio.emit(RadioEvent.Discovered("A", "QL", -40, listOf("junk", "180A", NORDIC.uppercase())))
        rig.timers[0]()
        expectEqual(
            rig.body(1).asMaps()[0]["services"],
            listOf("0000180a-0000-1000-8000-00805f9b34fb", NORDIC),
        )
    }

    fun testAFloodOfAdvertsStaysBoundedAndKeepsTheFirstOnes() {
        val rig = Rig()
        rig.send(1, scanBody())
        // The same peripheral again and again updates one entry; new ones stop at the cap.
        repeat(10_000) { rig.radio.emit(RadioEvent.Discovered("same", "n$it", -it % 100, listOf(NORDIC))) }
        repeat(50_000) { rig.radio.emit(RadioEvent.Discovered("new$it", null, null, emptyList())) }
        rig.timers[0]()
        val found = rig.body(1).asMaps()
        expectEqual(found.size, MAX_ITEMS)
        expectEqual(found[0]["name"], "n9999")
        expectEqual(found[1]["id"], "new0")
        expect(JSONArray(found).toString().toByteArray().size <= 64 * 1024)
        // Adverts after the scan ended reach nobody.
        rig.radio.emit(RadioEvent.Discovered("late", null, null, emptyList()))
        expectEqual(rig.answers(1), 1)
    }

    fun testRepeatedRadioEventsAnswerEachRequestOnce() {
        val rig = Rig()
        rig.send(100, mapOf("op" to "connect", "device_id" to "P1", "connection" to 1))
        rig.radio.emit(RadioEvent.Connected("P1"))
        rig.radio.emit(RadioEvent.Connected("P1"))
        rig.radio.emit(RadioEvent.ConnectFailed("P1"))
        expectEqual(rig.answers(100), 1)
        expectEqual(rig.status(100), Status.OK)
        expect(rig.linksDown.isEmpty(), "a late connect failure does not end an open link")

        rig.send(101, mapOf("op" to "discover", "connection" to 1))
        rig.radio.emit(RadioEvent.Services("P1", emptyList()))
        rig.radio.emit(RadioEvent.Services("P1", null))
        expectEqual(rig.answers(101), 1)
        expectEqual(rig.status(101), Status.OK)

        rig.send(102, write(1, listOf(1), withResponse = true))
        rig.radio.emit(RadioEvent.Wrote("P1", true))
        rig.radio.emit(RadioEvent.Wrote("P1", false))
        expectEqual(rig.answers(102), 1)
        expectEqual(rig.status(102), Status.OK)

        rig.send(103, mapOf("op" to "subscribe", "connection" to 1, "characteristic" to NOTIFY_UUID))
        rig.radio.emit(RadioEvent.NotifyState("P1", NOTIFY_UUID, true))
        rig.radio.emit(RadioEvent.NotifyState("P1", NOTIFY_UUID, false))
        expectEqual(rig.answers(103), 1)
        rig.radio.emit(RadioEvent.Value("P1", NOTIFY_UUID, byteArrayOf(9)))
        expectEqual(rig.notifications.size, 1, "the stray failure did not unsubscribe")

        // No parked write: a ready signal writes nothing.
        rig.radio.emit(RadioEvent.ReadyToWrite("P1"))
        expectEqual(rig.radio.writes.size, 1)
    }

    fun testEventsForAnEndedOrUnknownLinkAreIgnored() {
        val rig = Rig()
        rig.open(token = 1)
        rig.send(101, mapOf("op" to "subscribe", "connection" to 1, "characteristic" to NOTIFY_UUID))
        rig.radio.emit(RadioEvent.NotifyState("P1", NOTIFY_UUID, true))
        rig.radio.emit(RadioEvent.Disconnected("P1"))
        expectEqual(rig.linksDown, listOf(1L))
        val before = rig.replies.size
        for (id in listOf("P1", "P9")) {
            rig.radio.emit(RadioEvent.Connected(id))
            rig.radio.emit(RadioEvent.ConnectFailed(id))
            rig.radio.emit(RadioEvent.Disconnected(id))
            rig.radio.emit(RadioEvent.Services(id, emptyList()))
            rig.radio.emit(RadioEvent.Wrote(id, true))
            rig.radio.emit(RadioEvent.NotifyState(id, NOTIFY_UUID, true))
            rig.radio.emit(RadioEvent.Value(id, NOTIFY_UUID, byteArrayOf(1)))
            rig.radio.emit(RadioEvent.ReadyToWrite(id))
        }
        expectEqual(rig.replies.size, before, "nothing is answered twice or out of nowhere")
        expect(rig.notifications.isEmpty(), "no notification for an ended link")
        expectEqual(rig.linksDown, listOf(1L), "an ended link is told once")
        expect(rig.radio.writes.isEmpty())
    }

    fun testAFullWaitingLineIsAnsweredBusy() {
        val rig = Rig(RadioState.UNKNOWN)
        for (id in 1L..MAX_DEFERRED.toLong()) rig.send(id, scanBody())
        rig.send(99, scanBody())
        expectEqual(rig.status(99), Status.BUSY)
        expectEqual(rig.replies.size, 1, "the sixteen that fit still wait")
    }

    fun testOddNumbersInRequestsAreRefused() {
        val rig = Rig()
        rig.send(1, scanBody(timeout = 1000.5))
        rig.send(2, scanBody(timeout = "1000"))
        rig.send(3, mapOf("op" to "connect", "device_id" to "P1", "connection" to -1))
        rig.send(4, mapOf("op" to "connect", "device_id" to "P1", "connection" to 1.0))
        rig.send(5, mapOf("op" to "connect", "device_id" to "x".repeat(MAX_ID_BYTES + 1), "connection" to 1))
        rig.send(6, mapOf("op" to "connect", "device_id" to null, "connection" to 1))
        rig.send(7, mapOf("op" to null))
        for (id in 1L..7L) expectEqual(rig.status(id), Status.INTERNAL, "$id")
        expectEqual(rig.radio.calls, emptyList<String>())
        // A token past Int still works: Rust's tokens are 64-bit.
        rig.send(8, mapOf("op" to "connect", "device_id" to "P1", "connection" to 5_000_000_000L))
        rig.radio.emit(RadioEvent.Connected("P1"))
        expectEqual(rig.status(8), Status.OK)
        rig.send(9, mapOf("op" to "mtu", "connection" to 5_000_000_000L))
        expectEqual(rig.status(9), Status.OK)
    }

    // Android only (no iOS twin): Android's radio keeps a line of operations per link, so a
    // request Rust gave up on is taken off that line and never starts.
    fun testACancelledRequestIsWithdrawnFromTheRadio() {
        val rig = Rig()
        rig.open()
        rig.send(1, mapOf("op" to "read", "connection" to 1L, "characteristic" to NOTIFY_UUID))
        rig.send(2, mapOf("op" to "subscribe", "connection" to 1L, "characteristic" to NOTIFY_UUID))
        rig.send(3, mapOf("op" to "discover", "connection" to 1L))
        rig.host.cancel(1)
        rig.host.cancel(2)
        rig.host.cancel(3)
        for (id in 1L..3L) expectEqual(rig.status(id), Status.CANCELLED, "$id")
        val withdrawn = rig.radio.calls.filter { it.startsWith("withdraw:") }
        expectEqual(withdrawn, listOf("withdraw:P1:read:$NOTIFY_UUID", "withdraw:P1:notify:$NOTIFY_UUID", "withdraw:P1:discover"))
    }

    fun testHighPriorityAsksTheRadioForTheFastConnection() {
        val rig = Rig()
        rig.open()
        rig.send(1, mapOf("op" to "high_priority", "connection" to 1L))
        expectEqual(rig.status(1), Status.OK)
        expectEqual(rig.radio.calls.last(), "highPriority:P1")
    }

    // Android only: its radio may report a refused start inside the call itself, so each request
    // must already be waiting for that answer when the radio is called.
    fun testAnOperationTheRadioRefusesAtOnceIsAnswered() {
        val rig = Rig()
        rig.open()
        rig.radio.refuseAtOnce = true
        rig.send(1, mapOf("op" to "subscribe", "connection" to 1L, "characteristic" to NOTIFY_UUID))
        rig.send(2, mapOf("op" to "read", "connection" to 1L, "characteristic" to NOTIFY_UUID))
        rig.send(3, write(1, listOf(1), withResponse = true))
        for (id in 1L..3L) {
            expectEqual(rig.answers(id), 1, "request $id")
            expectEqual(rig.status(id), Status.INTERNAL, "request $id")
        }
        // No read stays registered to take the next notification as its reply.
        rig.radio.refuseAtOnce = false
        rig.send(4, mapOf("op" to "read", "connection" to 1L, "characteristic" to NOTIFY_UUID))
        expect(!rig.answered(4), "the new read waits for its own value")
        // A refused write without response ends the link: it is not answered as sent.
        rig.radio.refuseAtOnce = true
        rig.send(5, write(1, listOf(1), withResponse = false))
        expectEqual(rig.answers(5), 1)
        expectEqual(rig.status(5), Status.GONE)
        expectEqual(rig.linksDown, listOf(1L))
    }
}
