package dev.reyin.reyin

import io.flutter.plugin.common.MethodChannel

/** One native host backend group (BLE or DNS-SD) sharing the plugin's channel. */
interface HostHandler {
    /** Handle one host request; exactly one result call is made. */
    fun handle(method: String, args: Map<*, *>, result: MethodChannel.Result)
}
