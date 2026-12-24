package dev.reyin.reyin

import android.app.Activity
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.hardware.usb.UsbDevice
import android.hardware.usb.UsbManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.ParcelFileDescriptor
import android.system.Os
import androidx.core.content.ContextCompat
import java.util.concurrent.ConcurrentHashMap

/**
 * Android USB host: requests access, opens the device and hands one duplicated file
 * descriptor to Rust for the transport.
 *
 * The native UsbDeviceConnection stays owned by the plugin (its descriptor is
 * duplicated with Os.dup); closing the Rust side then cannot tear down the Android
 * USB session while another printer may still enumerate it. Permission failures are
 * reported to the user flow and never guessed as link errors.
 */
class UsbHost(
    private val context: Context,
    private val emit: (String, Map<String, Any?>) -> Unit,
) {
    private val handler = Handler(Looper.getMainLooper())
    private val manager = context.getSystemService(Context.USB_SERVICE) as? UsbManager
    private val connections = ConcurrentHashMap<String, android.hardware.usb.UsbDeviceConnection>()
    private val descriptors = ConcurrentHashMap<String, ParcelFileDescriptor>()
    private var activity: Activity? = null
    private var receiver: BroadcastReceiver? = null
    private var started = false

    fun attachActivity(activity: Activity) {
        this.activity = activity
    }

    fun start() {
        if (started) return
        started = true
        val filter = IntentFilter(ACTION_USB_PERMISSION)
        val listener = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) {
                if (intent.action != ACTION_USB_PERMISSION) return
                val device: UsbDevice? = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    intent.getParcelableExtra(UsbManager.EXTRA_DEVICE, UsbDevice::class.java)
                } else {
                    @Suppress("DEPRECATION")
                    intent.getParcelableExtra(UsbManager.EXTRA_DEVICE)
                }
                val granted = intent.getBooleanExtra(UsbManager.EXTRA_PERMISSION_GRANTED, false)
                if (device != null && granted) register(device)
            }
        }
        receiver = listener
        runCatching {
            ContextCompat.registerReceiver(
                context,
                listener,
                filter,
                ContextCompat.RECEIVER_NOT_EXPORTED,
            )
        }
        enumerate()
    }

    fun stop() {
        started = false
        receiver?.let { runCatching { context.unregisterReceiver(it) } }
        receiver = null
        // Rust owns the duplicated descriptors; the plugin closes the originals and
        // the UsbDeviceConnection that anchors the Android USB session.
        for (descriptor in descriptors.values) runCatching { descriptor.close() }
        descriptors.clear()
        for (connection in connections.values) runCatching { connection.close() }
        connections.clear()
    }

    private fun enumerate() {
        val usb = manager ?: return
        for (device in usb.deviceList.values) {
            if (usb.hasPermission(device)) {
                register(device)
            } else if (activity != null) {
                requestPermission(device)
            }
        }
    }

    private fun requestPermission(device: UsbDevice) {
        val usb = manager ?: return
        val flags = PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_MUTABLE
        val intent = Intent(ACTION_USB_PERMISSION).setPackage(context.packageName)
        val pending = PendingIntent.getBroadcast(context, device.deviceId, intent, flags)
        runCatching { usb.requestPermission(device, pending) }
    }

    private fun register(device: UsbDevice) {
        val usb = manager ?: return
        val address = addressOf(device)
        if (connections.containsKey(address)) return
        val connection = usb.openDevice(device) ?: return
        // Dup the descriptor: Rust takes ownership of the duplicate and closes it when
        // the transport ends, while the plugin keeps the original (and the live USB
        // connection) open. ParcelFileDescriptor.fromFd adopts the original and
        // ParcelFileDescriptor.dup produces the duplicate without reflection.
        val original = runCatching {
            ParcelFileDescriptor.fromFd(connection.fileDescriptor)
        }.getOrNull()
        if (original == null) {
            runCatching { connection.close() }
            return
        }
        val duplicate = runCatching {
            ParcelFileDescriptor.dup(original.fileDescriptor)
        }.getOrNull()
        if (duplicate == null) {
            runCatching { original.close() }
            runCatching { connection.close() }
            return
        }
        val descriptor = duplicate.detachFd()
        connections[address] = connection
        descriptors[address] = original
        handler.post {
            emit(
                "usb.fd",
                mapOf(
                    "fd" to descriptor,
                    "address" to address,
                ),
            )
        }
    }

    private fun addressOf(device: UsbDevice): String {
        val serial = runCatching { device.serialNumber }.getOrNull()
        return usbDescriptorText(device.vendorId, device.productId, serial)
    }

    private companion object {
        const val ACTION_USB_PERMISSION = "dev.reyin.reyin.USB_PERMISSION"
    }
}

/**
 * The address text sent with a descriptor: the JSON device address Rust parses, in the
 * form its discovery uses for a device with a serial number (four hex digits per id, serial
 * percent-encoded). Without a serial, desktop discovery adds a bus and port suffix that is
 * not known here, so only the ids are sent; registration reads just the ids. The
 * encoding leaves only characters that need no JSON escaping.
 */
internal fun usbDescriptorText(vendorId: Int, productId: Int, serial: String?): String {
    val ids = "%04x:%04x".format(vendorId, productId)
    val identity = if (serial.isNullOrEmpty()) "" else ":" + percentEncode(serial)
    return """{"kind":"usb","address":"usb:$ids$identity"}"""
}

private fun percentEncode(value: String): String = buildString {
    for (byte in value.toByteArray(Charsets.UTF_8)) {
        val c = byte.toInt().toChar()
        if (c in 'a'..'z' || c in 'A'..'Z' || c in '0'..'9' || c == '-' || c == '_' || c == '.') {
            append(c)
        } else {
            append("%%%02X".format(byte.toInt() and 0xff))
        }
    }
}
