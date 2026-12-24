// The Bluetooth LE side of the Android host. Rust sends scan, connect, discover, subscribe, read,
// write and disconnect requests (the shapes pinned in `reyin-transport-ble/host-wire.json`); this
// code drives the radio and answers each request exactly once.
//
// It holds no Reyin state beyond the live radio sessions, keyed by the connection tokens Rust
// reserved, and the requests in flight, keyed by Rust's request numbers. It decides nothing about
// printing, chunking or pacing: the transport core in Rust does all of that.
//
// The logic is written against `BleRadio`, a small face of the platform radio made of strings and
// bytes, and imports nothing from Android, so plain JVM tests drive it with a fake radio
// (`packaging/android/host-tests`). It is a port of the iOS host's `Ble.swift`, and a change to
// the shared logic is made to both. Three things are Android's own and have no iOS twin: the
// fast-connection request (`requestHighPriority`), the withdrawal of a cancelled request from the
// radio's line of operations (`withdraw`), and each request being recorded before the radio is
// called, because Android's radio may answer a refused start inside the call.
//
// Threads: `BleHost` is not thread-safe, on purpose. Every call into it (requests, cancels, timer
// work and radio events) must come from one thread, the Android main looper, which the host posts
// everything to. The iOS twin gets the same guarantee from `@MainActor`.
package net.reyin.host

/// The answer codes Rust reads (`reyin-mobile-host`, `bridge.rs`).
enum class Status(val code: Int) { OK(0), TIMEOUT(1), GONE(2), BUSY(3), PERMISSION(4), CANCELLED(5), INTERNAL(6) }

enum class RadioState { UNKNOWN, POWERED_ON, UNAUTHORIZED, UNAVAILABLE }

data class RadioCharacteristic(
    val uuid: String,
    val read: Boolean,
    val write: Boolean,
    val writeWithoutResponse: Boolean,
    val notify: Boolean,
    val indicate: Boolean,
)

data class RadioService(val uuid: String, val characteristics: List<RadioCharacteristic>)

/// What the radio reports. Peripherals are named by their platform id (the device address on
/// Android); UUIDs are canonical (see `canonicalUuid`). Everything here comes from the air or the
/// system and is treated as untrusted.
sealed interface RadioEvent {
    data class State(val state: RadioState) : RadioEvent

    /// `rssi` is null when the platform has no reading.
    data class Discovered(val id: String, val name: String?, val rssi: Int?, val services: List<String>) : RadioEvent

    data class Connected(val id: String) : RadioEvent

    data class ConnectFailed(val id: String) : RadioEvent

    data class Disconnected(val id: String) : RadioEvent

    /// `services` is null when discovery failed.
    data class Services(val id: String, val services: List<RadioService>?) : RadioEvent

    data class Wrote(val id: String, val ok: Boolean) : RadioEvent

    data class NotifyState(val id: String, val characteristic: String, val ok: Boolean) : RadioEvent

    /// A read reply or a notification; `data` is null when the read failed.
    class Value(val id: String, val characteristic: String, val data: ByteArray?) : RadioEvent

    data class ReadyToWrite(val id: String) : RadioEvent
}

interface BleRadio {
    val state: RadioState
    var onEvent: ((RadioEvent) -> Unit)?

    fun startScan(services: List<String>)

    fun stopScan()

    /// False when the peripheral was not seen by a scan.
    fun connect(id: String): Boolean

    fun cancelConnection(id: String)

    /// Whether the peripheral is already disconnected (so no `Disconnected` event is still due).
    fun isDisconnected(id: String): Boolean

    fun discoverServices(id: String)

    /// False when the peripheral or characteristic is unknown.
    fun setNotify(id: String, characteristic: String, on: Boolean): Boolean

    fun write(id: String, characteristic: String, data: ByteArray, withResponse: Boolean): Boolean

    fun canSendWithoutResponse(id: String): Boolean

    fun read(id: String, characteristic: String): Boolean

    /// The longest write without response the link takes (the ATT MTU minus 3).
    fun maxWriteLength(id: String): Int

    /// Asks for the fast connection interval. Android only: iOS has no such call, and the Swift
    /// host answers `high_priority` without touching the radio.
    fun requestHighPriority(id: String) {}

    /// Rust gave up on `operation` (`discover`, `read:<uuid>` or `notify:<uuid>`) of `id`: if it
    /// has not started yet, it never does. Android only: its radio keeps a line of operations per
    /// link (`RadioLine.kt`), CoreBluetooth keeps its own.
    fun withdraw(id: String, operation: String) {}
}

private const val BASE_UUID_TAIL = "-0000-1000-8000-00805f9b34fb"

/// The canonical text of a UUID: 128 bits, lowercase, hyphenated. The 16 and 32 bit forms are
/// expanded with the Bluetooth base UUID. Anything else is null.
fun canonicalUuid(text: String): String? {
    val lower = text.lowercase()
    if (!lower.all { it in '0'..'9' || it in 'a'..'f' || it == '-' }) return null
    return when (lower.length) {
        4 -> "0000$lower$BASE_UUID_TAIL"
        8 -> "$lower$BASE_UUID_TAIL"
        36 -> lower.takeIf { it.split('-').map(String::length) == listOf(8, 4, 4, 4, 12) }
        else -> null
    }
}

const val MAX_ITEMS = 256
const val MAX_SCAN_MS = 30_000
const val MAX_PAYLOAD = 512
const val MAX_NAME_CHARACTERS = 64
const val MAX_ID_BYTES = 128
const val MAX_LINKS = 8
const val MAX_DEFERRED = 16

/// A scan answer must fit Rust's 64 KiB reply limit: entries are counted generously (JSON escapes
/// and quotes included) against this budget, and each peripheral lists at most this many services.
const val MAX_SCAN_BYTES = 60_000
const val MAX_SERVICES_PER_PERIPHERAL = 32

typealias Reply = (id: Long, status: Status, body: Any) -> Unit

class BleHost(
    private val makeRadio: () -> BleRadio,
    private val reply: Reply,
    private val notify: (token: Long, data: ByteArray) -> Unit,
    private val linkDown: (token: Long) -> Unit,
    private val after: (millis: Long, work: () -> Unit) -> Unit,
) {
    /// One connection. The request numbers are the answers still owed to Rust.
    private class Link(val token: Long, val peripheral: String, var connect: Long?) {
        /// The connect waits for the `Disconnected` event of an earlier link to the same peripheral.
        var connectWaits = false
        var discover: Long? = null
        val notify = LinkedHashMap<String, Pending>()
        val reads = LinkedHashMap<String, Long>()

        /// The write with response in flight. Cancelling it fails the whole link: its late answer
        /// could otherwise be given to the next write.
        var write: Long? = null

        /// A write without response waiting until the radio can take it.
        var parked: Parked? = null
        val subscribed = HashSet<String>()
    }

    private class Pending(val id: Long, val on: Boolean)

    private class Parked(val id: Long, val characteristic: String, val data: ByteArray)

    private class Scan(val id: Long) {
        val found = HashMap<String, Map<String, Any>>()
        val order = ArrayList<String>()
        val sizes = HashMap<String, Int>()
        var bytes = 0
    }

    private class Deferred(val id: Long, val body: Map<String, Any?>)

    private var radio: BleRadio? = null
    private var scan: Scan? = null
    private val deferred = ArrayList<Deferred>()

    // Insertion-ordered, so every walk over the links is deterministic.
    private val links = LinkedHashMap<Long, Link>()

    /// Peripherals this host asked to disconnect whose `Disconnected` event has not come yet: the
    /// event belongs to the old link and must not end a new one to the same peripheral.
    private val awaitingDisconnect = HashSet<String>()

    // region requests

    fun handle(id: Long, body: Map<String, Any?>) {
        val op = body["op"] as? String ?: return reply(id, Status.INTERNAL, empty())
        // The radio (and with it the system's Bluetooth permission question) exists only once
        // Rust first asks for Bluetooth.
        val radio = ensureRadio()
        when (radio.state) {
            RadioState.UNKNOWN -> {
                if (deferred.size >= MAX_DEFERRED) return reply(id, Status.BUSY, empty())
                deferred.add(Deferred(id, body))
            }
            RadioState.UNAUTHORIZED -> reply(id, Status.PERMISSION, empty())
            RadioState.UNAVAILABLE -> reply(id, Status.GONE, empty())
            RadioState.POWERED_ON -> run(id, op, body, radio)
        }
    }

    private fun ensureRadio(): BleRadio {
        radio?.let { return it }
        val made = makeRadio()
        made.onEvent = { event(it) }
        radio = made
        return made
    }

    private fun run(id: Long, op: String, body: Map<String, Any?>, radio: BleRadio) {
        when (op) {
            "scan" -> startScan(id, body, radio)
            "connect" -> connect(id, body, radio)
            else -> onLink(id, op, body, radio)
        }
    }

    private fun startScan(id: Long, body: Map<String, Any?>, radio: BleRadio) {
        if (scan != null) return reply(id, Status.BUSY, empty())
        val raw = body["services"] as? List<*>
        val millis = whole(body["timeout_ms"])
        if (raw == null || raw.size > MAX_ITEMS || millis == null || millis !in 1..MAX_SCAN_MS.toLong()) {
            return reply(id, Status.INTERNAL, empty())
        }
        val services = raw.mapNotNull { (it as? String)?.let(::canonicalUuid) }
        if (services.size != raw.size) return reply(id, Status.INTERNAL, empty())
        scan = Scan(id)
        radio.startScan(services)
        after(millis) { finishScan(id) }
    }

    private fun finishScan(id: Long) {
        val current = scan?.takeIf { it.id == id } ?: return
        scan = null
        radio?.stopScan()
        reply(id, Status.OK, current.order.mapNotNull { current.found[it] })
    }

    private fun connect(id: Long, body: Map<String, Any?>, radio: BleRadio) {
        val device = body["device_id"] as? String
        val token = whole(body["connection"])
        if (device == null || device.isEmpty() || device.toByteArray().size > MAX_ID_BYTES ||
            token == null || links.containsKey(token)
        ) {
            return reply(id, Status.INTERNAL, empty())
        }
        if (links.size >= MAX_LINKS || links.values.any { it.peripheral == device }) {
            return reply(id, Status.BUSY, empty())
        }
        // A connect right after a disconnect waits for the old link's event (see `awaitingDisconnect`).
        val waits = device in awaitingDisconnect && !radio.isDisconnected(device)
        if (!waits) {
            awaitingDisconnect.remove(device)
            if (!radio.connect(device)) return reply(id, Status.GONE, empty())
        }
        links[token] = Link(token, device, id).also { it.connectWaits = waits }
    }

    /// The operations on an open connection.
    private fun onLink(id: Long, op: String, body: Map<String, Any?>, radio: BleRadio) {
        val token = whole(body["connection"])
        val link = token?.let { links[it] } ?: return reply(id, Status.GONE, empty())
        if (op == "disconnect") {
            // Also while connecting: the connect fails and the attempt is cancelled, so Rust
            // giving up on a connect never leaves a link held for nobody.
            links.remove(link.token)
            fail(link, Status.GONE)
            if (!link.connectWaits) release(link)
            return reply(id, Status.OK, empty())
        }
        if (link.connect != null) return reply(id, Status.GONE, empty())
        val characteristic = (body["characteristic"] as? String)?.let(::canonicalUuid)
        val peripheral = link.peripheral
        when (op) {
            "discover" -> {
                if (link.discover != null) return reply(id, Status.BUSY, empty())
                link.discover = id
                radio.discoverServices(peripheral)
            }
            "subscribe", "unsubscribe" -> {
                if (characteristic == null) return reply(id, Status.INTERNAL, empty())
                if (link.notify.containsKey(characteristic)) return reply(id, Status.BUSY, empty())
                val on = op == "subscribe"
                // Registered before the radio is called: Android's radio may answer inside the
                // call (a start the platform refused), as for every operation below.
                link.notify[characteristic] = Pending(id, on)
                if (!radio.setNotify(peripheral, characteristic, on) && link.notify[characteristic]?.id == id) {
                    link.notify.remove(characteristic)
                    reply(id, Status.GONE, empty())
                }
            }
            "read" -> {
                if (characteristic == null) return reply(id, Status.INTERNAL, empty())
                if (link.reads.containsKey(characteristic)) return reply(id, Status.BUSY, empty())
                link.reads[characteristic] = id
                if (!radio.read(peripheral, characteristic) && link.reads[characteristic] == id) {
                    link.reads.remove(characteristic)
                    reply(id, Status.GONE, empty())
                }
            }
            "write" -> write(id, body, characteristic, link, radio)
            "mtu" -> {
                val mtu = minOf(MAX_PAYLOAD, maxOf(23, radio.maxWriteLength(peripheral) + 3))
                reply(id, Status.OK, mapOf("mtu" to mtu))
            }
            "high_priority" -> {
                radio.requestHighPriority(peripheral)
                reply(id, Status.OK, empty())
            }
            else -> reply(id, Status.INTERNAL, empty())
        }
    }

    private fun write(id: Long, body: Map<String, Any?>, characteristic: String?, link: Link, radio: BleRadio) {
        val numbers = body["data"] as? List<*>
        val bytes = numbers?.map { whole(it)?.takeIf { n -> n in 0..255 } }
        if (characteristic == null || bytes == null || bytes.size > MAX_PAYLOAD || bytes.any { it == null }) {
            return reply(id, Status.INTERNAL, empty())
        }
        val data = ByteArray(bytes.size) { bytes[it]!!.toByte() }
        val peripheral = link.peripheral
        if (body["with_response"] as? Boolean ?: true) {
            if (link.write != null) return reply(id, Status.BUSY, empty())
            link.write = id
            if (!radio.write(peripheral, characteristic, data, withResponse = true) && link.write == id) {
                link.write = null
                reply(id, Status.GONE, empty())
            }
            return
        }
        if (link.parked != null) return reply(id, Status.BUSY, empty())
        if (data.size > radio.maxWriteLength(peripheral)) return reply(id, Status.INTERNAL, empty())
        // Without response the radio drops what it cannot send yet: wait until it can.
        if (!radio.canSendWithoutResponse(peripheral)) {
            link.parked = Parked(id, characteristic, data)
            return
        }
        sendWithoutResponse(id, link, characteristic, data, radio)
    }

    /// A write without response, answered sent only if the link is still up after the call: a
    /// write the platform refuses ends the link inside the call (Android).
    private fun sendWithoutResponse(id: Long, link: Link, characteristic: String, data: ByteArray, radio: BleRadio) {
        val sent = radio.write(link.peripheral, characteristic, data, withResponse = false)
        reply(id, if (sent && links[link.token] === link) Status.OK else Status.GONE, empty())
    }

    /// Closes the radio link of `link` and remembers that its `Disconnected` event is still due.
    private fun release(link: Link) {
        awaitingDisconnect.add(link.peripheral)
        radio?.cancelConnection(link.peripheral)
    }

    // endregion

    // region cancel

    /// Rust gave up on request `target`: nothing is left running for it.
    fun cancel(target: Long) {
        scan?.takeIf { it.id == target }?.let {
            scan = null
            radio?.stopScan()
            return reply(target, Status.CANCELLED, empty())
        }
        if (deferred.removeIf { it.id == target }) return reply(target, Status.CANCELLED, empty())
        // A copy: the walk may end a link.
        for (link in links.values.toList()) {
            if (link.connect == target) {
                links.remove(link.token)
                if (!link.connectWaits) release(link)
                return reply(target, Status.CANCELLED, empty())
            }
            var found = false
            // What has not started yet on the radio's own line never does (Android only).
            val withdrawn = when {
                link.discover == target -> "discover"
                else -> link.notify.entries.firstOrNull { it.value.id == target }?.let { "notify:${it.key}" }
                    ?: link.reads.entries.firstOrNull { it.value == target }?.let { "read:${it.key}" }
            }
            withdrawn?.let { radio?.withdraw(link.peripheral, it) }
            if (link.discover == target) {
                link.discover = null
                found = true
            }
            if (link.notify.values.removeIf { it.id == target }) found = true
            if (link.reads.values.removeIf { it == target }) found = true
            if (link.write == target) {
                // The radio may still answer this write later: the link is reset instead.
                links.remove(link.token)
                link.write = null
                fail(link, Status.GONE)
                release(link)
                linkDown(link.token)
                return reply(target, Status.CANCELLED, empty())
            }
            if (link.parked?.id == target) {
                link.parked = null
                found = true
            }
            if (found) return reply(target, Status.CANCELLED, empty())
        }
    }

    // endregion

    // region radio events

    private fun event(event: RadioEvent) {
        when (event) {
            is RadioEvent.State -> stateChanged(event.state)
            is RadioEvent.Discovered -> discovered(event.id, event.name, event.rssi, event.services)
            is RadioEvent.Connected -> {
                val link = linkFor(event.id) ?: return
                val request = link.connect ?: return
                link.connect = null
                reply(request, Status.OK, empty())
            }
            is RadioEvent.ConnectFailed -> {
                val link = linkFor(event.id) ?: return
                val request = link.connect ?: return
                links.remove(link.token)
                reply(request, Status.GONE, empty())
            }
            is RadioEvent.Disconnected -> disconnected(event.id)
            is RadioEvent.Services -> {
                val link = linkFor(event.id) ?: return
                val request = link.discover ?: return
                link.discover = null
                val table = event.services?.let(::table)
                if (table == null) reply(request, Status.INTERNAL, empty()) else reply(request, Status.OK, table)
            }
            is RadioEvent.Wrote -> {
                val link = linkFor(event.id) ?: return
                val request = link.write ?: return
                link.write = null
                reply(request, if (event.ok) Status.OK else Status.INTERNAL, empty())
            }
            is RadioEvent.NotifyState -> {
                val link = linkFor(event.id) ?: return
                val pending = link.notify.remove(event.characteristic) ?: return
                if (event.ok) {
                    if (pending.on) link.subscribed.add(event.characteristic) else link.subscribed.remove(event.characteristic)
                }
                reply(pending.id, if (event.ok) Status.OK else Status.INTERNAL, empty())
            }
            is RadioEvent.Value -> value(event.id, event.characteristic, event.data)
            is RadioEvent.ReadyToWrite -> {
                val link = linkFor(event.id) ?: return
                val parked = link.parked ?: return
                val radio = radio ?: return
                link.parked = null
                sendWithoutResponse(parked.id, link, parked.characteristic, parked.data, radio)
            }
        }
    }

    private fun disconnected(id: String) {
        if (awaitingDisconnect.remove(id)) {
            // The echo of a disconnect Rust asked for. A connect that waited for it goes on.
            val link = linkFor(id)
            val radio = radio
            if (link != null && link.connectWaits && radio != null) {
                link.connectWaits = false
                val request = link.connect
                if (!radio.connect(id) && request != null) {
                    links.remove(link.token)
                    reply(request, Status.GONE, empty())
                }
            }
            return
        }
        val link = linkFor(id) ?: return
        links.remove(link.token)
        val connecting = link.connect != null
        fail(link, Status.GONE)
        // A link that was still connecting is told through its connect answer.
        if (!connecting) linkDown(link.token)
    }

    private fun linkFor(peripheral: String): Link? = links.values.firstOrNull { it.peripheral == peripheral }

    private fun stateChanged(state: RadioState) {
        when (state) {
            RadioState.UNKNOWN -> return
            RadioState.POWERED_ON -> {
                val waiting = deferred.toList()
                deferred.clear()
                for (item in waiting) handle(item.id, item.body)
            }
            RadioState.UNAUTHORIZED, RadioState.UNAVAILABLE -> {
                val status = if (state == RadioState.UNAUTHORIZED) Status.PERMISSION else Status.GONE
                val waiting = deferred.toList()
                deferred.clear()
                for (item in waiting) reply(item.id, status, empty())
                // Every open link is lost with the radio: Rust is told for each, none is kept.
                val open = links.values.toList()
                links.clear()
                awaitingDisconnect.clear()
                for (link in open) {
                    val connecting = link.connect != null
                    fail(link, status)
                    if (!connecting) linkDown(link.token)
                }
                scan?.let {
                    scan = null
                    radio?.stopScan()
                    reply(it.id, status, empty())
                }
            }
        }
    }

    private fun discovered(id: String, name: String?, rssi: Int?, services: List<String>) {
        val current = scan ?: return
        val idBytes = id.toByteArray().size
        if (id.isEmpty() || idBytes > MAX_ID_BYTES) return
        // Android parses advertised UUIDs itself; a text that is not one is dropped, not passed on.
        val listed = services.asSequence().mapNotNull(::canonicalUuid).take(MAX_SERVICES_PER_PERIPHERAL).toList()
        val shown = name?.takeIf { it.isNotEmpty() }?.let(::firstCharacters)
        // Generous: every byte may need a six byte JSON escape, a UUID text is 36 bytes plus
        // quotes and a comma, and an entry has its keys and braces.
        val size = 64 + idBytes * 6 + (shown?.toByteArray()?.size ?: 0) * 6 + listed.size * 40
        val before = current.sizes[id] ?: 0
        if (before == 0 && current.order.size >= MAX_ITEMS) return
        // A full budget drops this peripheral and every later new one (those already listed keep
        // being updated): the scan answers with what fit, and Rust never sees the rest.
        if (current.bytes - before + size > MAX_SCAN_BYTES) return
        if (before == 0) current.order.add(id)
        val entry = LinkedHashMap<String, Any>()
        entry["id"] = id
        entry["services"] = listed
        if (shown != null) entry["name"] = shown
        if (rssi != null) entry["rssi"] = rssi
        current.found[id] = entry
        current.sizes[id] = size
        current.bytes += size - before
    }

    private fun value(id: String, characteristic: String, data: ByteArray?) {
        val link = linkFor(id) ?: return
        // A read reply and a notification arrive through the same event: while a read of this
        // characteristic is pending, the next value is taken as its reply.
        link.reads.remove(characteristic)?.let { request ->
            if (data == null || data.size > MAX_PAYLOAD) return reply(request, Status.INTERNAL, empty())
            return reply(request, Status.OK, mapOf("data" to data.map { it.toInt() and 0xff }))
        }
        // A notification: only for a characteristic Rust subscribed to, and bounded.
        if (characteristic !in link.subscribed || data == null || data.isEmpty() || data.size > MAX_PAYLOAD) return
        notify(link.token, data.copyOf())
    }

    /// The service table, or null when it is longer than Rust takes.
    private fun table(services: List<RadioService>): List<Map<String, Any>>? {
        if (services.size > MAX_ITEMS || services.any { it.characteristics.size > MAX_ITEMS }) return null
        return services.map { service ->
            mapOf(
                "uuid" to service.uuid,
                "characteristics" to service.characteristics.map {
                    mapOf(
                        "uuid" to it.uuid,
                        "read" to it.read,
                        "write" to it.write,
                        "write_without_response" to it.writeWithoutResponse,
                        "notify" to it.notify,
                        "indicate" to it.indicate,
                    )
                },
            )
        }
    }

    /// Fails everything a link still owes Rust.
    private fun fail(link: Link, status: Status) {
        val owed = listOfNotNull(link.connect, link.discover, link.parked?.id) +
            link.notify.values.map { it.id } + link.reads.values + listOfNotNull(link.write)
        for (request in owed) reply(request, status, empty())
    }

    // endregion
}

private fun empty(): Map<String, Any> = emptyMap()

/// A whole number from a parsed request (the JSON reader gives `Int` or `Long`), or null. Rust's
/// numbers here are counts, times and tokens, never negative.
private fun whole(value: Any?): Long? =
    when (value) {
        is Int -> value.toLong()
        is Long -> value
        else -> null
    }?.takeIf { it >= 0 }

/// At most the first `MAX_NAME_CHARACTERS` code points of `text`, never half a surrogate pair.
private fun firstCharacters(text: String): String {
    val count = text.codePointCount(0, text.length)
    if (count <= MAX_NAME_CHARACTERS) return text
    return text.substring(0, text.offsetByCodePoints(0, MAX_NAME_CHARACTERS))
}
