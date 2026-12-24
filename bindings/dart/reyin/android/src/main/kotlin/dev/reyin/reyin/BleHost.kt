package dev.reyin.reyin

import android.annotation.SuppressLint
import android.bluetooth.BluetoothDevice
import android.bluetooth.BluetoothGatt
import android.bluetooth.BluetoothGattCallback
import android.bluetooth.BluetoothGattCharacteristic
import android.bluetooth.BluetoothGattDescriptor
import android.bluetooth.BluetoothManager
import android.bluetooth.BluetoothProfile
import android.bluetooth.BluetoothStatusCodes
import android.bluetooth.le.ScanCallback
import android.bluetooth.le.ScanResult
import android.content.Context
import android.content.pm.PackageManager
import androidx.core.content.ContextCompat
import android.os.Build
import android.os.Handler
import android.os.Looper
import io.flutter.plugin.common.MethodChannel
import java.util.Base64
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap

/**
 * Host-app BLE backend: scan, connect and GATT operations through the Android stack.
 *
 * The Rust transport performs all chunking, pacing and buffering; this class only moves
 * bytes and reports notifications. Permission failures surface as
 * E_PERMISSION_REQUIRED and never as guessed link errors.
 */
@SuppressLint("MissingPermission")
class BleHost(
    private val context: Context,
    private val emit: (String, Map<String, Any?>) -> Unit,
) : HostHandler {
    private val handler = Handler(Looper.getMainLooper())
    private val devices = ConcurrentHashMap<String, BluetoothDevice>()
    private val connections = ConcurrentHashMap<Long, GattConnection>()
    private var scanCallback: ScanCallback? = null
    private val manager =
        context.getSystemService(Context.BLUETOOTH_SERVICE) as? BluetoothManager
    private val adapter get() = manager?.adapter

    private class GattConnection(
        val id: Long,
        val gatt: BluetoothGatt,
        val pendingCharacteristic: MutableMap<String, BluetoothGattCharacteristic> =
            ConcurrentHashMap(),
    )

    override fun handle(method: String, args: Map<*, *>, result: MethodChannel.Result) {
        try {
            when (method) {
                "ble.scan" -> scan(args, result)
                "ble.connect" -> connect(args, result)
                "ble.discover" -> withConnection(args, result) { discover(it) }
                "ble.subscribe" -> withConnection(args, result) { subscribe(it, args) }
                "ble.unsubscribe" -> withConnection(args, result) { unsubscribe(it, args) }
                "ble.mtu" -> withConnection(args, result) { mtu(it, args) }
                "ble.write" -> withConnection(args, result) { write(it, args) }
                "ble.read" -> withConnection(args, result) { read(it, args) }
                "ble.highPriority" -> withConnection(args, result) { highPriority(it) }
                "ble.disconnect" -> withConnection(args, result) { disconnect(it) }
                else -> result.error("E_UNSUPPORTED_OPTION", "unknown BLE method " + method, null)
            }
        } catch (error: SecurityException) {
            result.error("E_PERMISSION_REQUIRED", "Bluetooth permission is missing", null)
        } catch (error: Exception) {
            result.error("E_TRANSPORT_GONE", "BLE operation failed", null)
        }
    }

    private fun hasPermission(permission: String): Boolean =
        ContextCompat.checkSelfPermission(context, permission) ==
            PackageManager.PERMISSION_GRANTED

    private fun ensureScanPermission(): Boolean {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            return hasPermission(android.Manifest.permission.BLUETOOTH_SCAN)
        }
        @Suppress("DEPRECATION")
        return hasPermission(android.Manifest.permission.ACCESS_FINE_LOCATION)
    }

    private fun ensureConnectPermission(): Boolean {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            return hasPermission(android.Manifest.permission.BLUETOOTH_CONNECT)
        }
        return true
    }

    private fun scan(args: Map<*, *>, result: MethodChannel.Result) {
        val scanner = adapter?.bluetoothLeScanner
        if (scanner == null) {
            result.error("E_UNSUPPORTED_OPTION", "BLE is not available", null)
            return
        }
        if (!ensureScanPermission()) {
            result.error("E_PERMISSION_REQUIRED", "BLUETOOTH_SCAN", null)
            return
        }
        val filters = (args["services"] as? List<*>)?.mapNotNull {
            runCatching { UUID.fromString(it as String) }.getOrNull()
        } ?: emptyList()
        val timeoutMs = (args["timeoutMs"] as? Number)?.toLong()?.coerceIn(1, 30_000) ?: 5_000
        val seen = LinkedHashMap<String, MutableMap<String, Any?>>()
        var settled = false
        val callback = object : ScanCallback() {
            override fun onScanResult(callbackType: Int, found: ScanResult) {
                val record = found.scanRecord
                val services = record?.serviceUuids?.map { it.uuid.toString() } ?: emptyList()
                if (filters.isNotEmpty() &&
                    services.none { text -> filters.any { it.toString().equals(text, true) } }
                ) {
                    return
                }
                val id = found.device.address ?: found.device.name ?: return
                devices[id] = found.device
                seen[id] = mutableMapOf(
                    "id" to id,
                    "name" to (record?.deviceName ?: runCatching { found.device.name }.getOrNull()),
                    "rssi" to found.rssi,
                    "services" to services,
                )
            }

            override fun onScanFailed(errorCode: Int) {
                handler.post {
                    runCatching { scanner.stopScan(this) }
                    if (!settled) {
                        settled = true
                        result.error("E_TRANSPORT_GONE", "BLE scan failed", null)
                    }
                }
            }
        }
        scanCallback = callback
        scanner.startScan(callback)
        handler.postDelayed({
            runCatching { scanner.stopScan(callback) }
            if (scanCallback === callback) scanCallback = null
            if (!settled) {
                settled = true
                result.success(seen.values.map { it.toMap() })
            }
        }, timeoutMs)
    }

    private fun connect(args: Map<*, *>, result: MethodChannel.Result) {
        if (!ensureConnectPermission()) {
            result.error("E_PERMISSION_REQUIRED", "BLUETOOTH_CONNECT", null)
            return
        }
        val id = args["deviceId"] as? String
        val connection = (args["connection"] as? Number)?.toLong()
        val device = id?.let { devices[it] }
        if (device == null || connection == null) {
            result.error("E_TRANSPORT_GONE", "unknown BLE device", null)
            return
        }
        var settled = false
        val callback = object : BluetoothGattCallback() {
            override fun onConnectionStateChange(gatt: BluetoothGatt, status: Int, newState: Int) {
                if (newState == BluetoothProfile.STATE_CONNECTED && status == BluetoothGatt.GATT_SUCCESS) {
                    connections[connection] = GattConnection(connection, gatt)
                    if (!settled) {
                        settled = true
                        handler.post { result.success(emptyMap<String, Any?>()) }
                    }
                } else if (newState == BluetoothProfile.STATE_DISCONNECTED) {
                    runCatching { gatt.close() }
                    connections.remove(connection)
                    if (!settled) {
                        settled = true
                        handler.post {
                            result.error("E_TRANSPORT_GONE", "BLE connection failed", null)
                        }
                    }
                    emit("ble.disconnect", mapOf("connection" to connection))
                }
            }

            override fun onServicesDiscovered(gatt: BluetoothGatt, status: Int) {
                val connectionId = findConnection(gatt) ?: return
                val services = gatt.services.map { service ->
                    mapOf(
                        "uuid" to service.uuid.toString(),
                        "characteristics" to service.characteristics.map { characteristic ->
                            mapOf(
                                "uuid" to characteristic.uuid.toString(),
                                "read" to hasProperty(characteristic, BluetoothGattCharacteristic.PROPERTY_READ),
                                "write" to hasProperty(characteristic, BluetoothGattCharacteristic.PROPERTY_WRITE),
                                "writeWithoutResponse" to hasProperty(
                                    characteristic,
                                    BluetoothGattCharacteristic.PROPERTY_WRITE_NO_RESPONSE,
                                ),
                                "notify" to hasProperty(characteristic, BluetoothGattCharacteristic.PROPERTY_NOTIFY),
                                "indicate" to hasProperty(characteristic, BluetoothGattCharacteristic.PROPERTY_INDICATE),
                            )
                        },
                    )
                }
                val target = pendingOperation.remove(connectionId)
                handler.post { target?.success(services) }
            }

            override fun onDescriptorWrite(
                gatt: BluetoothGatt,
                descriptor: BluetoothGattDescriptor,
                status: Int,
            ) {
                val connectionId = findConnection(gatt) ?: return
                val target = pendingOperation.remove(connectionId)
                handler.post {
                    if (status == BluetoothGatt.GATT_SUCCESS) {
                        target?.success(emptyMap<String, Any?>())
                    } else {
                        target?.error("E_TRANSPORT_PIPE", "GATT descriptor write failed", null)
                    }
                }
            }

            override fun onMtuChanged(gatt: BluetoothGatt, mtu: Int, status: Int) {
                val connectionId = findConnection(gatt) ?: return
                val target = pendingOperation.remove(connectionId)
                handler.post {
                    if (status == BluetoothGatt.GATT_SUCCESS) {
                        target?.success(mapOf("mtu" to mtu))
                    } else {
                        target?.error("E_TRANSPORT_GONE", "MTU negotiation failed", null)
                    }
                }
            }

            override fun onCharacteristicWrite(
                gatt: BluetoothGatt,
                characteristic: BluetoothGattCharacteristic,
                status: Int,
            ) {
                val connectionId = findConnection(gatt) ?: return
                val target = pendingOperation.remove(connectionId)
                handler.post {
                    if (status == BluetoothGatt.GATT_SUCCESS) {
                        target?.success(emptyMap<String, Any?>())
                    } else {
                        target?.error("E_TRANSPORT_PIPE", "GATT write failed", null)
                    }
                }
            }

            override fun onCharacteristicRead(
                gatt: BluetoothGatt,
                characteristic: BluetoothGattCharacteristic,
                value: ByteArray,
                status: Int,
            ) {
                val connectionId = findConnection(gatt) ?: return
                val target = pendingOperation.remove(connectionId)
                handler.post {
                    if (status == BluetoothGatt.GATT_SUCCESS) {
                        target?.success(mapOf("data" to Base64.getEncoder().encodeToString(value)))
                    } else {
                        target?.error("E_TRANSPORT_PIPE", "GATT read failed", null)
                    }
                }
            }

            override fun onCharacteristicChanged(
                gatt: BluetoothGatt,
                characteristic: BluetoothGattCharacteristic,
                value: ByteArray,
            ) {
                noteNotification(gatt, value)
            }

            @Deprecated("Deprecated in Java")
            override fun onCharacteristicChanged(
                gatt: BluetoothGatt,
                characteristic: BluetoothGattCharacteristic,
            ) {
                @Suppress("DEPRECATION")
                noteNotification(gatt, characteristic.value ?: ByteArray(0))
            }

            @Deprecated("Deprecated in Java")
            override fun onCharacteristicRead(
                gatt: BluetoothGatt,
                characteristic: BluetoothGattCharacteristic,
                status: Int,
            ) {
                @Suppress("DEPRECATION")
                noteRead(gatt, characteristic.value ?: ByteArray(0), status)
            }
        }
        val gatt = device.connectGatt(context, false, callback, BluetoothDevice.TRANSPORT_LE)
        if (gatt == null) {
            result.error("E_TRANSPORT_GONE", "connectGatt failed", null)
            return
        }
        connections[connection] = GattConnection(connection, gatt)
    }

    private val pendingOperation = ConcurrentHashMap<Long, MethodChannel.Result>()

    private fun noteNotification(gatt: BluetoothGatt, value: ByteArray) {
        val connectionId = findConnection(gatt) ?: return
        emit(
            "ble.notify",
            mapOf(
                "connection" to connectionId,
                "data" to Base64.getEncoder().encodeToString(value),
            ),
        )
    }

    private fun noteRead(gatt: BluetoothGatt, value: ByteArray, status: Int) {
        val connectionId = findConnection(gatt) ?: return
        val target = pendingOperation.remove(connectionId)
        handler.post {
            if (status == BluetoothGatt.GATT_SUCCESS) {
                target?.success(mapOf("data" to Base64.getEncoder().encodeToString(value)))
            } else {
                target?.error("E_TRANSPORT_PIPE", "GATT read failed", null)
            }
        }
    }

    /// Fail every pending platform result after a Rust-side timeout (M3).
    fun cancelAll() {
        scanCallback?.let { runCatching { adapter?.bluetoothLeScanner?.stopScan(it) } }
        scanCallback = null
        failPending(pendingOperation, "E_TRANSPORT_TIMEOUT", "Host request timed out") {
            handler.post(it)
        }
    }

    private fun findConnection(gatt: BluetoothGatt): Long? =
        connections.entries.firstOrNull { it.value.gatt === gatt }?.key

    private fun withConnection(
        args: Map<*, *>,
        result: MethodChannel.Result,
        action: (GattConnection) -> Unit,
    ) {
        val connection = (args["connection"] as? Number)?.toLong()
        val state = connection?.let { connections[it] }
        if (connection == null || state == null) {
            result.error("E_TRANSPORT_GONE", "no live BLE connection", null)
            return
        }
        pendingOperation[connection] = result
        action(state)
    }

    private fun discover(state: GattConnection) {
        if (!state.gatt.discoverServices()) {
            pendingOperation.remove(state.id)
            throw IllegalStateException("discoverServices rejected")
        }
    }

    private fun characteristic(state: GattConnection, args: Map<*, *>): BluetoothGattCharacteristic? {
        val uuid = args["characteristic"] as? String ?: return null
        return state.gatt.services
            .flatMap { it.characteristics }
            .firstOrNull { it.uuid.toString().equals(uuid, true) }
    }

    private fun subscribe(state: GattConnection, args: Map<*, *>) {
        val characteristic = characteristic(state, args) ?: run {
            pendingOperation.remove(state.id)
            throw IllegalArgumentException("no such characteristic")
        }
        if (!state.gatt.setCharacteristicNotification(characteristic, true)) {
            pendingOperation.remove(state.id)
            throw IllegalStateException("setCharacteristicNotification rejected")
        }
        val descriptor = characteristic.getDescriptor(CCCD)
        if (descriptor == null) {
            pendingOperation.remove(state.id)
            throw IllegalStateException("characteristic has no CCCD")
        }
        val value = if (hasProperty(characteristic, BluetoothGattCharacteristic.PROPERTY_NOTIFY)) {
            BluetoothGattDescriptor.ENABLE_NOTIFICATION_VALUE
        } else {
            BluetoothGattDescriptor.ENABLE_INDICATION_VALUE
        }
        writeDescriptor(state, descriptor, value)
    }

    private fun unsubscribe(state: GattConnection, args: Map<*, *>) {
        val characteristic = characteristic(state, args) ?: run {
            pendingOperation.remove(state.id)
            throw IllegalArgumentException("no such characteristic")
        }
        state.gatt.setCharacteristicNotification(characteristic, false)
        val descriptor = characteristic.getDescriptor(CCCD) ?: run {
            val target = pendingOperation.remove(state.id)
            handler.post { target?.success(emptyMap<String, Any?>()) }
            return
        }
        writeDescriptor(state, descriptor, BluetoothGattDescriptor.DISABLE_NOTIFICATION_VALUE)
    }

    private fun writeDescriptor(
        state: GattConnection,
        descriptor: BluetoothGattDescriptor,
        value: ByteArray,
    ) {
        descriptor.value = value
        if (!state.gatt.writeDescriptor(descriptor)) {
            pendingOperation.remove(state.id)
            throw IllegalStateException("writeDescriptor rejected")
        }
    }

    private fun mtu(state: GattConnection, args: Map<*, *>) {
        val target = (args["target"] as? Number)?.toInt()?.coerceIn(23, 517) ?: 247
        if (!state.gatt.requestMtu(target)) {
            pendingOperation.remove(state.id)
            throw IllegalStateException("requestMtu rejected")
        }
    }

    private fun write(state: GattConnection, args: Map<*, *>) {
        val characteristic = characteristic(state, args) ?: run {
            pendingOperation.remove(state.id)
            throw IllegalArgumentException("no such characteristic")
        }
        val data = Base64.getDecoder().decode(args["data"] as? String ?: "")
        val withResponse = args["withResponse"] as? Boolean ?: true
        characteristic.writeType = if (withResponse) {
            BluetoothGattCharacteristic.WRITE_TYPE_DEFAULT
        } else {
            BluetoothGattCharacteristic.WRITE_TYPE_NO_RESPONSE
        }
        characteristic.value = data
        if (!state.gatt.writeCharacteristic(characteristic)) {
            pendingOperation.remove(state.id)
            throw IllegalStateException("writeCharacteristic rejected")
        }
    }

    private fun read(state: GattConnection, args: Map<*, *>) {
        val characteristic = characteristic(state, args) ?: run {
            pendingOperation.remove(state.id)
            throw IllegalArgumentException("no such characteristic")
        }
        if (!state.gatt.readCharacteristic(characteristic)) {
            pendingOperation.remove(state.id)
            throw IllegalStateException("readCharacteristic rejected")
        }
    }

    private fun highPriority(state: GattConnection) {
        state.gatt.requestConnectionPriority(BluetoothGatt.CONNECTION_PRIORITY_HIGH)
        val target = pendingOperation.remove(state.id)
        handler.post { target?.success(emptyMap<String, Any?>()) }
    }

    private fun disconnect(state: GattConnection) {
        endLink(
            pendingOperation,
            state.id,
            teardown = {
                runCatching { state.gatt.disconnect() }
                runCatching { state.gatt.close() }
                connections.remove(state.id)
            },
            tellRust = { emit("ble.disconnect", mapOf("connection" to state.id)) },
        )
    }

    private fun hasProperty(
        characteristic: BluetoothGattCharacteristic,
        property: Int,
    ): Boolean = characteristic.properties and property != 0

    fun stop() {
        scanCallback?.let { runCatching { adapter?.bluetoothLeScanner?.stopScan(it) } }
        scanCallback = null
        for (state in connections.values) {
            runCatching { state.gatt.disconnect() }
            runCatching { state.gatt.close() }
        }
        connections.clear()
        failPending(pendingOperation, "E_TRANSPORT_GONE", "BLE stopped") { handler.post(it) }
    }

    private companion object {
        val CCCD: UUID = UUID.fromString("00002902-0000-1000-8000-00805f9b34fb")
    }
}

/**
 * Ends one link on request: tears it down, tells Rust the link is down and settles the
 * request that asked for it. Kept apart from the Bluetooth stack so it can be tested.
 */
internal fun endLink(
    pending: MutableMap<Long, MethodChannel.Result>,
    id: Long,
    teardown: () -> Unit,
    tellRust: () -> Unit,
) {
    val request = pending.remove(id)
    teardown()
    tellRust()
    // Rust waits for this answer: without it a disconnect only ends by timeout.
    request?.success(emptyMap<String, Any?>())
}

/**
 * Answers every waiting request once with an error and forgets it. Rust waits for each
 * answer, so clearing the map without this leaves them to end only by timeout.
 */
internal fun failPending(
    pending: MutableMap<Long, MethodChannel.Result>,
    code: String,
    message: String,
    post: (() -> Unit) -> Unit,
) {
    for (key in pending.keys.toList()) {
        // remove() hands each request to exactly one caller, so none is answered twice.
        val target = pending.remove(key) ?: continue
        post { target.error(code, message, null) }
    }
}
