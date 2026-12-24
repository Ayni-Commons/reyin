// The one real `BleRadio` on Android: the platform's Bluetooth LE central. It translates calls and
// callbacks into the strings, bytes and `RadioEvent`s `BleHost` works with, and keeps nothing
// else: no policy. Its only state is the devices the last scans saw, the scan running for a
// search (`ScanStarts`), the open GATT sessions and their lines of operations (`RadioLine.kt`), all
// in memory.
//
// It is made the first time Rust asks for Bluetooth, which happens only after the person taps the
// search (or prints to a Bluetooth printer): that is when it asks for the two Bluetooth
// permissions. Nothing is asked, scanned or connected at launch.
//
// Threads: every call comes from the main looper, and every platform callback (scan results,
// GATT callbacks on a binder thread, the adapter's state broadcast) is posted back to it, in the
// order it came. A callback of a session that has ended is ignored: each session has its own
// callback object, and the session's line is closed when it ends.
//
// Everything it reports comes from a nearby device and is untrusted; `BleHost` bounds it.
package net.reyin.host

import android.Manifest
import android.app.Activity
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothDevice
import android.bluetooth.BluetoothGatt
import android.bluetooth.BluetoothGattCallback
import android.bluetooth.BluetoothGattCharacteristic
import android.bluetooth.BluetoothGattDescriptor
import android.bluetooth.BluetoothManager
import android.bluetooth.BluetoothProfile
import android.bluetooth.BluetoothStatusCodes
import android.bluetooth.le.ScanCallback
import android.bluetooth.le.ScanFilter
import android.bluetooth.le.ScanResult
import android.bluetooth.le.ScanSettings
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.os.Build
import android.os.ParcelUuid
import android.os.SystemClock
import androidx.activity.ComponentActivity
import androidx.activity.result.ActivityResultLauncher
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.ContextCompat
import java.util.UUID

/// The two permissions Bluetooth needs from API 31 on; the manifest declares the scan one
/// `neverForLocation`, so no location permission exists or is asked.
private val PERMISSIONS = arrayOf(Manifest.permission.BLUETOOTH_SCAN, Manifest.permission.BLUETOOTH_CONNECT)

/// The largest ATT MTU Android asks for; the device may grant less.
private const val ASK_MTU = 517
private const val DEFAULT_MTU = 23

/// The client characteristic configuration descriptor, which turns notifications on and off.
private val CCCD: UUID = UUID.fromString("00002902-0000-1000-8000-00805f9b34fb")

internal class AndroidRadio(activity: Activity?) : BleRadio {
    override var onEvent: ((RadioEvent) -> Unit)? = null

    private val app: Context? = activity?.applicationContext
    private val adapter: BluetoothAdapter? =
        app?.getSystemService(BluetoothManager::class.java)?.adapter

    /// The permission question is on screen; requests wait (`BleHost` defers them).
    private var asking = false

    /// The person said no (or closed the question). A later search asks again (`askAgain`);
    /// an allow given in the Settings app is seen at the next request.
    private var refused = false
    private var lastState: RadioState? = null

    /// Devices the scans saw, by address, at most `MAX_ITEMS`: only these can be connected.
    private val seen = LinkedHashMap<String, BluetoothDevice>()
    private val sessions = HashMap<String, Session>()

    /// The platform scan of the current search, kept a moment between its rounds.
    private val scans = ScanStarts(
        start = ::startPlatformScan,
        stop = ::stopPlatformScan,
        later = { ms, work -> mainLooper.postDelayed(work, ms) },
        clock = SystemClock::elapsedRealtime,
    )

    override val state: RadioState
        get() = when {
            !granted() -> when {
                asking -> RadioState.UNKNOWN
                refused -> RadioState.UNAUTHORIZED
                // The question could not be shown (no activity): nothing can be used.
                else -> RadioState.UNAVAILABLE
            }
            adapter?.isEnabled == true -> RadioState.POWERED_ON
            else -> RadioState.UNAVAILABLE
        }

    init {
        watchAdapter()
        lastState = state
        if (!granted()) ask(activity)
    }

    /// Asks again after a refusal, for a new search the person started. Android itself stops
    /// showing the question after repeated refusals and answers no at once.
    fun askAgain(activity: Activity?) {
        if (refused && !asking && !granted()) ask(activity)
    }

    private fun granted(): Boolean {
        val context = app ?: return false
        return PERMISSIONS.all { context.checkSelfPermission(it) == PackageManager.PERMISSION_GRANTED }
    }

    private fun ask(activity: Activity?) {
        val owner = usable(activity) as? ComponentActivity ?: return
        lateinit var launcher: ActivityResultLauncher<Array<String>>
        val own = OwnAnswer()
        launcher = owner.activityResultRegistry.register(
            "reyin-bluetooth-permission",
            ActivityResultContracts.RequestMultiplePermissions(),
        ) { _ ->
            // Called during `register` itself with the answer to a question an earlier run left
            // on screen: not ours, and `launcher` is not assigned yet.
            if (!own.accept()) return@register
            launcher.unregister()
            asking = false
            refused = !granted()
            stateMayHaveChanged()
        }
        asking = true
        // Requests now wait for the answer; whatever it is, it is a change to report.
        lastState = RadioState.UNKNOWN
        own.asked()
        try {
            launcher.launch(PERMISSIONS)
        } catch (e: RuntimeException) {
            launcher.unregister()
            asking = false
            stateMayHaveChanged()
        }
    }

    /// Bluetooth switched on or off. The receiver is registered at run time, not exported, and is
    /// never declared in the manifest; it reads nothing from the broadcast but its arrival.
    private fun watchAdapter() {
        val context = app ?: return
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context?, broadcast: Intent?) {
                mainLooper.post { stateMayHaveChanged() }
            }
        }
        ContextCompat.registerReceiver(
            context,
            receiver,
            IntentFilter(BluetoothAdapter.ACTION_STATE_CHANGED),
            ContextCompat.RECEIVER_NOT_EXPORTED,
        )
    }

    private fun stateMayHaveChanged() {
        val now = state
        if (now == lastState) return
        lastState = now
        if (now != RadioState.POWERED_ON) {
            // Every link is lost with the radio. `BleHost` fails what they owed when it reads the
            // state event below; here every session is closed without an event of its own.
            scans.end()
            for (session in sessions.values.toList()) session.end()
            sessions.clear()
        }
        emit(RadioEvent.State(now))
    }

    private fun emit(event: RadioEvent) {
        onEvent?.invoke(event)
    }

    // region BleRadio

    override fun startScan(services: List<String>) {
        // Forget what was seen before, except the devices still in use.
        seen.keys.retainAll(sessions.keys)
        // A start the system refused answers with no device, as the scan's timer ends it.
        scans.begin(services)
    }

    /// The request ended; the scan runs on a moment for the next round of the same search.
    override fun stopScan() = scans.finish()

    /// Whether a scan for `services` now would be past Android's scan quota (`ScanStarts`).
    fun scanFull(services: List<String>) = scans.full(services)

    private fun startPlatformScan(services: List<String>): ScanCallback? {
        val scanner = adapter?.bluetoothLeScanner ?: return null
        val filters = services.map { ScanFilter.Builder().setServiceUuid(ParcelUuid.fromString(it)).build() }
        val settings = ScanSettings.Builder().setScanMode(ScanSettings.SCAN_MODE_LOW_LATENCY).build()
        val callback = object : ScanCallback() {
            override fun onScanResult(callbackType: Int, result: ScanResult?) {
                result ?: return
                // Only while a request asks for it: results of a kept scan between rounds go nowhere.
                mainLooper.post { if (scans.active === this) found(result) }
            }
        }
        return try {
            scanner.startScan(filters.ifEmpty { null }, settings, callback)
            callback
        } catch (e: RuntimeException) {
            // Refused by the system (a security or state error).
            null
        }
    }

    private fun stopPlatformScan(callback: ScanCallback) {
        try {
            adapter?.bluetoothLeScanner?.stopScan(callback)
        } catch (e: RuntimeException) {
            // Bluetooth already off: nothing is scanning.
        }
    }

    private fun found(result: ScanResult) {
        val device = result.device ?: return
        val id = device.address ?: return
        // Bounded: a crowd of advertisers cannot grow the table without end.
        if (id !in seen && seen.size >= MAX_ITEMS) return
        seen[id] = device
        val record = result.scanRecord
        val name = record?.deviceName ?: safeName(device)
        val services = record?.serviceUuids.orEmpty().take(MAX_ITEMS).map { it.uuid.toString() }
        emit(RadioEvent.Discovered(id, name, result.rssi, services))
    }

    private fun safeName(device: BluetoothDevice): String? = try {
        device.name
    } catch (e: SecurityException) {
        null
    }

    override fun connect(id: String): Boolean {
        val device = seen[id] ?: return false
        val context = app ?: return false
        val session = Session(id)
        val gatt = try {
            device.connectGatt(context, false, session.callback, BluetoothDevice.TRANSPORT_LE)
        } catch (e: SecurityException) {
            null
        } ?: return false
        session.gatt = gatt
        sessions[id] = session
        return true
    }

    override fun cancelConnection(id: String) {
        // Closed at once: no callback of this session comes after this, and `isDisconnected`
        // tells `BleHost` that no `Disconnected` event is still due.
        sessions.remove(id)?.end()
    }

    override fun isDisconnected(id: String) = id !in sessions

    override fun discoverServices(id: String) {
        val session = sessions[id] ?: return emit(RadioEvent.Services(id, null))
        session.line.add(
            "discover",
            start = { session.gatt?.discoverServices() == true },
            fail = { emit(RadioEvent.Services(id, null)) },
        )
    }

    override fun setNotify(id: String, characteristic: String, on: Boolean): Boolean {
        val session = sessions[id] ?: return false
        val found = session.characteristic(characteristic) ?: return false
        session.line.add(
            "notify:$characteristic",
            start = { session.writeNotify(found, on) },
            fail = { emit(RadioEvent.NotifyState(id, characteristic, false)) },
        )
        return true
    }

    override fun write(id: String, characteristic: String, data: ByteArray, withResponse: Boolean): Boolean {
        val session = sessions[id] ?: return false
        val found = session.characteristic(characteristic) ?: return false
        val copy = data.copyOf()
        session.line.add(
            "write",
            start = { session.writeValue(found, copy, withResponse) },
            fail = {
                if (withResponse) {
                    emit(RadioEvent.Wrote(id, false))
                } else {
                    // Already answered sent: a lost packet would print a broken label, so the
                    // link ends and Rust is told it went down.
                    sessions.remove(id)?.end()
                    emit(RadioEvent.Disconnected(id))
                }
            },
        )
        return true
    }

    /// A write without response may go when nothing else waits on the line: Android takes one
    /// operation at a time, and the line says when it is free again (`ReadyToWrite`).
    override fun canSendWithoutResponse(id: String) = sessions[id]?.line?.idle == true

    override fun read(id: String, characteristic: String): Boolean {
        val session = sessions[id] ?: return false
        val found = session.characteristic(characteristic) ?: return false
        session.line.add(
            "read:$characteristic",
            start = { session.gatt?.readCharacteristic(found) == true },
            fail = { emit(RadioEvent.Value(id, characteristic, null)) },
        )
        return true
    }

    override fun maxWriteLength(id: String) = (sessions[id]?.mtu ?: DEFAULT_MTU) - 3

    override fun requestHighPriority(id: String) {
        sessions[id]?.gatt?.requestConnectionPriority(BluetoothGatt.CONNECTION_PRIORITY_HIGH)
    }

    override fun withdraw(id: String, operation: String) {
        sessions[id]?.line?.withdraw(operation)
    }

    // endregion

    /// One GATT connection to device `id`, from `connectGatt` until it ends.
    private inner class Session(val id: String) {
        var gatt: BluetoothGatt? = null
        var mtu = DEFAULT_MTU

        /// Whether the write running on the line wants an answer (one operation runs at a time).
        var writeWithResponse = false

        /// The MTU step was started for this connection.
        var mtuAsked = false

        /// `Connected` was reported (the MTU step is done): a later loss is a `Disconnected`.
        var reported = false
        val line = GattLine(onIdle = { emit(RadioEvent.ReadyToWrite(id)) })
        val callback = Callback()

        /// Closes the GATT client: every `BluetoothGatt` is closed on every end, once.
        fun end() {
            line.close()
            val closing = gatt ?: return
            gatt = null
            try {
                closing.disconnect()
                closing.close()
            } catch (e: SecurityException) {
                // The permission is gone; the system has dropped the link with it.
            }
        }

        fun characteristic(text: String): BluetoothGattCharacteristic? =
            gatt?.services.orEmpty().asSequence()
                .flatMap { it.characteristics.orEmpty().asSequence() }
                .firstOrNull { canonicalUuid(it.uuid.toString()) == text }

        @Suppress("DEPRECATION")
        fun writeValue(found: BluetoothGattCharacteristic, data: ByteArray, withResponse: Boolean): Boolean {
            val gatt = gatt ?: return false
            val type = if (withResponse) {
                BluetoothGattCharacteristic.WRITE_TYPE_DEFAULT
            } else {
                BluetoothGattCharacteristic.WRITE_TYPE_NO_RESPONSE
            }
            writeWithResponse = withResponse
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                return gatt.writeCharacteristic(found, data, type) == BluetoothStatusCodes.SUCCESS
            }
            found.writeType = type
            found.value = data
            return gatt.writeCharacteristic(found)
        }

        @Suppress("DEPRECATION")
        fun writeNotify(found: BluetoothGattCharacteristic, on: Boolean): Boolean {
            val gatt = gatt ?: return false
            val descriptor = found.getDescriptor(CCCD) ?: return false
            if (!gatt.setCharacteristicNotification(found, on)) return false
            val indicateOnly = found.properties and BluetoothGattCharacteristic.PROPERTY_NOTIFY == 0 &&
                found.properties and BluetoothGattCharacteristic.PROPERTY_INDICATE != 0
            val value = when {
                !on -> BluetoothGattDescriptor.DISABLE_NOTIFICATION_VALUE
                indicateOnly -> BluetoothGattDescriptor.ENABLE_INDICATION_VALUE
                else -> BluetoothGattDescriptor.ENABLE_NOTIFICATION_VALUE
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                return gatt.writeDescriptor(descriptor, value) == BluetoothStatusCodes.SUCCESS
            }
            descriptor.value = value
            return gatt.writeDescriptor(descriptor)
        }

        /// Runs `work` on the main looper if this is still the live session of its device.
        private fun later(work: () -> Unit) {
            mainLooper.post { if (line.open && sessions[id] === this) work() }
        }

        /// The end of operation `key`: its event first, then the next operation. A callback that
        /// answers no running operation of ours (a repeat, or one the device started) is ignored.
        private fun finished(key: String, event: RadioEvent) {
            if (!line.runs(key)) return
            emit(event)
            line.done(key)
        }

        private fun table(): List<RadioService> = gatt?.services.orEmpty().map { service ->
            RadioService(
                uuid = canonicalUuid(service.uuid.toString()) ?: service.uuid.toString(),
                characteristics = service.characteristics.orEmpty().map {
                    val p = it.properties
                    RadioCharacteristic(
                        uuid = canonicalUuid(it.uuid.toString()) ?: it.uuid.toString(),
                        read = p and BluetoothGattCharacteristic.PROPERTY_READ != 0,
                        write = p and BluetoothGattCharacteristic.PROPERTY_WRITE != 0,
                        writeWithoutResponse = p and BluetoothGattCharacteristic.PROPERTY_WRITE_NO_RESPONSE != 0,
                        notify = p and BluetoothGattCharacteristic.PROPERTY_NOTIFY != 0,
                        indicate = p and BluetoothGattCharacteristic.PROPERTY_INDICATE != 0,
                    )
                },
            )
        }

        private fun uuidOf(found: BluetoothGattCharacteristic) =
            canonicalUuid(found.uuid.toString()) ?: found.uuid.toString()

        /// The platform's callbacks, on a binder thread: each is posted to the main looper.
        inner class Callback : BluetoothGattCallback() {
            override fun onConnectionStateChange(gatt: BluetoothGatt?, status: Int, newState: Int) {
                later {
                    if (newState == BluetoothProfile.STATE_CONNECTED && status == BluetoothGatt.GATT_SUCCESS) {
                        if (mtuAsked) return@later
                        mtuAsked = true
                        // The MTU first, so Rust's first `mtu` question gets the real one.
                        line.add("mtu", start = { this@Session.gatt?.requestMtu(ASK_MTU) == true }, fail = { connected() })
                        return@later
                    }
                    sessions.remove(id)
                    val wasReported = reported
                    end()
                    emit(if (wasReported) RadioEvent.Disconnected(id) else RadioEvent.ConnectFailed(id))
                }
            }

            override fun onMtuChanged(gatt: BluetoothGatt?, mtu: Int, status: Int) {
                later {
                    // Only the answer to our own MTU step counts; a later one the device starts
                    // must not free the line while another operation is in flight.
                    if (!line.runs("mtu")) return@later
                    if (status == BluetoothGatt.GATT_SUCCESS && mtu >= DEFAULT_MTU) this@Session.mtu = mtu
                    line.done("mtu")
                    connected()
                }
            }

            override fun onServicesDiscovered(gatt: BluetoothGatt?, status: Int) {
                later {
                    finished("discover", RadioEvent.Services(id, if (status == BluetoothGatt.GATT_SUCCESS) table() else null))
                }
            }

            override fun onDescriptorWrite(gatt: BluetoothGatt?, descriptor: BluetoothGattDescriptor?, status: Int) {
                val found = descriptor?.characteristic ?: return
                val text = uuidOf(found)
                later { finished("notify:$text", RadioEvent.NotifyState(id, text, status == BluetoothGatt.GATT_SUCCESS)) }
            }

            override fun onCharacteristicWrite(
                gatt: BluetoothGatt?,
                characteristic: BluetoothGattCharacteristic?,
                status: Int,
            ) {
                later {
                    if (!line.runs("write")) return@later
                    // A write without response was answered when it was taken: only the line moves.
                    if (writeWithResponse) emit(RadioEvent.Wrote(id, status == BluetoothGatt.GATT_SUCCESS))
                    line.done("write")
                }
            }

            // API 33 and later.
            override fun onCharacteristicRead(
                gatt: BluetoothGatt,
                characteristic: BluetoothGattCharacteristic,
                value: ByteArray,
                status: Int,
            ) {
                val text = uuidOf(characteristic)
                val data = if (status == BluetoothGatt.GATT_SUCCESS) value.copyOf() else null
                later { finished("read:$text", RadioEvent.Value(id, text, data)) }
            }

            // API 31 and 32 (the value lives on the characteristic there).
            @Deprecated("Android 13 passes the value itself")
            @Suppress("DEPRECATION")
            override fun onCharacteristicRead(
                gatt: BluetoothGatt?,
                characteristic: BluetoothGattCharacteristic?,
                status: Int,
            ) {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU || characteristic == null) return
                val text = uuidOf(characteristic)
                val data = if (status == BluetoothGatt.GATT_SUCCESS) characteristic.value?.copyOf() else null
                later { finished("read:$text", RadioEvent.Value(id, text, data)) }
            }

            // API 33 and later. A notification is no operation of the line.
            override fun onCharacteristicChanged(
                gatt: BluetoothGatt,
                characteristic: BluetoothGattCharacteristic,
                value: ByteArray,
            ) {
                val text = uuidOf(characteristic)
                val data = value.copyOf()
                later { emit(RadioEvent.Value(id, text, data)) }
            }

            @Deprecated("Android 13 passes the value itself")
            @Suppress("DEPRECATION")
            override fun onCharacteristicChanged(gatt: BluetoothGatt?, characteristic: BluetoothGattCharacteristic?) {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU || characteristic == null) return
                val text = uuidOf(characteristic)
                val data = characteristic.value?.copyOf() ?: return
                later { emit(RadioEvent.Value(id, text, data)) }
            }
        }

        private fun connected() {
            if (reported) return
            reported = true
            emit(RadioEvent.Connected(id))
        }
    }
}
