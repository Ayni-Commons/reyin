package dev.reyin.reyin

import android.app.Activity
import android.content.Context
import io.flutter.embedding.engine.plugins.FlutterPlugin
import io.flutter.embedding.engine.plugins.activity.ActivityAware
import io.flutter.embedding.engine.plugins.activity.ActivityPluginBinding
import io.flutter.plugin.common.MethodCall
import io.flutter.plugin.common.MethodChannel

/**
 * Flutter host backend for the Reyin Dart package.
 *
 * Rust calls a small JSON C ABI; the Dart side forwards host requests here over
 * MethodChannel("dev.reyin.reyin/host"):
 *
 *  - host.start / host.stop: register USB descriptors, open bonded SPP sockets
 *  - ble.scan/connect/discover/subscribe/unsubscribe/mtu/write/read/highPriority/disconnect
 *  - nsd.register/update/unregister: DNS-SD advertisement for the in-app IPP server
 *  - service.start/service.stop: foreground service for long jobs
 *
 * Native events (BLE notifications, USB/SPP file descriptors) are pushed to Dart on
 * MethodChannel("dev.reyin.reyin/host_events").
 *
 * There is no channel method that prints; all printing logic stays in Rust.
 */
class ReyinPlugin : FlutterPlugin, ActivityAware {
    private var channel: MethodChannel? = null
    private var events: MethodChannel? = null
    private var context: Context? = null
    private var activity: Activity? = null
    private var ble: BleHost? = null
    private var usb: UsbHost? = null
    private var spp: SppHost? = null
    private var nsd: NsdHost? = null

    override fun onAttachedToEngine(binding: FlutterPlugin.FlutterPluginBinding) {
        context = binding.applicationContext
        channel = MethodChannel(binding.binaryMessenger, "dev.reyin.reyin/host").also {
            it.setMethodCallHandler { call, result -> onMethodCall(call, result) }
        }
        events = MethodChannel(binding.binaryMessenger, "dev.reyin.reyin/host_events")
    }

    override fun onDetachedFromEngine(binding: FlutterPlugin.FlutterPluginBinding) {
        stopHost()
        channel?.setMethodCallHandler(null)
        channel = null
        events = null
        context = null
    }

    override fun onAttachedToActivity(binding: ActivityPluginBinding) {
        activity = binding.activity
        usb?.attachActivity(binding.activity)
    }

    override fun onDetachedFromActivityForConfigChanges() {
        activity = null
    }

    override fun onReattachedToActivityForConfigChanges(binding: ActivityPluginBinding) {
        activity = binding.activity
        usb?.attachActivity(binding.activity)
    }

    override fun onDetachedFromActivity() {
        activity = null
    }

    private fun onMethodCall(call: MethodCall, result: MethodChannel.Result) {
        val args = call.arguments as? Map<*, *> ?: emptyMap<Any, Any>()
        when (call.method) {
            "host.start" -> startHost(result)
            "host.stop" -> {
                stopHost()
                result.success(null)
            }
            "service.start" -> {
                val text = args["notification"] as? String ?: "Reyin is printing"
                HostForegroundService.start(requireContext(), text)
                result.success(null)
            }
            "service.stop" -> {
                HostForegroundService.stop(requireContext())
                result.success(null)
            }
            "host.cancel" -> {
                ble?.cancelAll()
                nsd?.cancelAll()
                result.success(null)
            }
            else -> {
                val target: HostHandler? = when {
                    call.method.startsWith("ble.") -> ble
                    call.method.startsWith("nsd.") -> nsd
                    else -> null
                }
                if (target == null) {
                    result.error("E_UNSUPPORTED_OPTION", "unknown host method " + call.method, null)
                } else {
                    target.handle(call.method, args, result)
                }
            }
        }
    }

    private fun startHost(result: MethodChannel.Result) {
        val ctx = context
        if (ctx == null) {
            result.error("E_INTERNAL", "plugin is not attached", null)
            return
        }
        if (ble == null) ble = BleHost(ctx) { method, payload -> emit(method, payload) }
        if (usb == null) usb = UsbHost(ctx) { method, payload -> emit(method, payload) }
        if (spp == null) spp = SppHost(ctx) { method, payload -> emit(method, payload) }
        if (nsd == null) nsd = NsdHost(ctx)
        activity?.let { usb?.attachActivity(it) }
        usb?.start()
        spp?.start()
        result.success(null)
    }

    private fun stopHost() {
        nsd?.stop()
        spp?.stop()
        usb?.stop()
        ble?.stop()
        nsd = null
        spp = null
        usb = null
        ble = null
    }

    private fun emit(method: String, payload: Map<String, Any?>) {
        activity?.runOnUiThread { events?.invokeMethod(method, payload) }
            ?: events?.invokeMethod(method, payload)
    }

    private fun requireContext(): Context =
        context ?: throw IllegalStateException("plugin is not attached")
}
