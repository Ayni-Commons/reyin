package dev.reyin.reyin

import android.annotation.SuppressLint
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothManager
import android.bluetooth.BluetoothSocket
import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.ParcelFileDescriptor
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap

/**
 * Android Bluetooth Classic (SPP/RFCOMM) host: opens a socket for each bonded
 * printer and hands the descriptor to Rust.
 *
 * The Kotlin caller checks BLUETOOTH_CONNECT and pairs the printer in system
 * settings; the plugin never stores link keys.
 */
class SppHost(
    private val context: Context,
    private val emit: (String, Map<String, Any?>) -> Unit,
) {
    private val handler = Handler(Looper.getMainLooper())
    private val manager =
        context.getSystemService(Context.BLUETOOTH_SERVICE) as? BluetoothManager
    private val sockets = ConcurrentHashMap<String, BluetoothSocket>()
    private var started = false

    @SuppressLint("MissingPermission")
    fun start() {
        if (started) return
        started = true
        if (!hasPermission()) {
            handler.post {
                emit(
                    "host.permission",
                    mapOf("kind" to "bluetooth", "missing" to true),
                )
            }
            return
        }
        val adapter: BluetoothAdapter = manager?.adapter ?: return
        val bonded = runCatching { adapter.bondedDevices }.getOrNull() ?: return
        for (device in bonded) {
            val address = sppDescriptorText(device.address)
            if (sockets.containsKey(address)) continue
            Thread {
                val socket = runCatching {
                    device.createRfcommSocketToServiceRecord(SPP_UUID)
                }.getOrNull() ?: return@Thread
                runCatching { socket.connect() }.onFailure {
                    runCatching { socket.close() }
                    return@Thread
                }
                val descriptor = socketFileDescriptor(socket)
                if (descriptor == null) {
                    runCatching { socket.close() }
                    return@Thread
                }
                sockets[address] = socket
                handler.post {
                    emit(
                        "spp.fd",
                        mapOf("fd" to descriptor, "address" to address),
                    )
                }
            }.start()
        }
    }

    fun stop() {
        started = false
        for (socket in sockets.values) runCatching { socket.close() }
        sockets.clear()
    }

    /**
     * The RFCOMM socket descriptor.
     *
     * Android's public BluetoothSocket API does not expose the descriptor, so the
     * platform field is read through the documented hidden accessor and duplicated;
     * the plugin keeps the socket object alive for the transport lifetime and Rust
     * owns the duplicated descriptor. Reflective access failures fall back to "no
     * SPP link" (E_UNSUPPORTED_OPTION on the Rust side) rather than guessed bytes.
     */
    private fun socketFileDescriptor(socket: BluetoothSocket): Int? = runCatching {
        val method = socket.javaClass.getDeclaredMethod("getFileDescriptor")
        method.isAccessible = true
        val fileDescriptor = method.invoke(socket) as java.io.FileDescriptor
        ParcelFileDescriptor.dup(fileDescriptor).detachFd()
    }.getOrNull()

    private fun hasPermission(): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return true
        return context.checkSelfPermission(android.Manifest.permission.BLUETOOTH_CONNECT) ==
            PackageManager.PERMISSION_GRANTED
    }

    private companion object {
        val SPP_UUID: UUID = UUID.fromString("00001101-0000-1000-8000-00805F9B34FB")
    }
}

/**
 * The address text sent with a socket descriptor: the JSON device address Rust parses, with
 * the `bt:` form the Bluetooth Classic discovery uses. Android prints the hardware address
 * as upper-case colon-separated hex, which is already that form's body.
 */
internal fun sppDescriptorText(mac: String): String =
    """{"kind":"bt-classic","address":"bt:$mac"}"""
