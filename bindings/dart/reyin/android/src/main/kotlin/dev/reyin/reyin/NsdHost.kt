package dev.reyin.reyin

import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import io.flutter.plugin.common.MethodChannel
import java.util.concurrent.ConcurrentHashMap

/**
 * Android NSD registrar: advertises the in-app IPP queues over DNS-SD.
 *
 * Android has no in-place TXT update, so an update waits for the registration to be
 * torn down and then re-registers with the cached identity plus the new TXT record.
 * Every pending MethodChannel.Result is tracked so a Rust-side timeout (host.cancel)
 * can complete it instead of leaving it pending forever.
 */
class NsdHost(private val context: Context) : HostHandler {
    private val manager =
        context.getSystemService(Context.NSD_SERVICE) as? NsdManager
    private val registrations = ConcurrentHashMap<Long, NsdServiceInfo>()
    private val listeners = ConcurrentHashMap<Long, NsdManager.RegistrationListener>()
    private val records = ConcurrentHashMap<Long, Map<*, *>>()
    private val pendingResults = ConcurrentHashMap<Long, MethodChannel.Result>()
    private val pendingUpdates = ConcurrentHashMap<Long, Map<*, *>>()

    override fun handle(method: String, args: Map<*, *>, result: MethodChannel.Result) {
        val nsd = manager
        if (nsd == null) {
            result.error("E_UNSUPPORTED_OPTION", "NSD is not available", null)
            return
        }
        val id = (args["registrationId"] as? Number)?.toLong() ?: 0
        when (method) {
            "nsd.register" -> register(nsd, id, args, result)
            "nsd.update" -> update(nsd, id, args, result)
            "nsd.unregister" -> unregister(nsd, id, result)
            else -> result.error("E_UNSUPPORTED_OPTION", "unknown NSD method", null)
        }
    }

    private fun infoOf(args: Map<*, *>): NsdServiceInfo {
        val info = NsdServiceInfo()
        info.serviceName = args["instance"] as? String ?: "Reyin"
        info.serviceType = (args["serviceType"] as? String ?: "_ipp._tcp.local.")
            .removeSuffix(".local.")
            .removeSuffix(".")
        info.port = (args["port"] as? Number)?.toInt() ?: 0
        val txt = args["txt"] as? List<*> ?: emptyList<Any>()
        for (entry in txt) {
            val pair = entry as? List<*> ?: continue
            val key = pair.getOrNull(0) as? String ?: continue
            val value = pair.getOrNull(1) as? String ?: continue
            info.setAttribute(key, value)
        }
        return info
    }

    private fun listenerFor(id: Long): NsdManager.RegistrationListener =
        object : NsdManager.RegistrationListener {
            override fun onServiceRegistered(registered: NsdServiceInfo) {
                registrations[id] = registered
                pendingResults.remove(id)?.success(emptyMap<String, Any?>())
            }

            override fun onRegistrationFailed(failed: NsdServiceInfo, errorCode: Int) {
                pendingUpdates.remove(id)
                listeners.remove(id)
                records.remove(id)
                pendingResults.remove(id)?.error(
                    "E_INTERNAL",
                    "DNS-SD registration failed",
                    null,
                )
            }

            override fun onServiceUnregistered(unregistered: NsdServiceInfo) {
                registrations.remove(id)
                val update = pendingUpdates.remove(id)
                if (update != null) {
                    // The update result stays pending until the re-registration
                    // callback arrives; the listener completion does that.
                    registerInternal(id, update)
                } else {
                    listeners.remove(id)
                    records.remove(id)
                    pendingResults.remove(id)?.success(emptyMap<String, Any?>())
                }
            }

            override fun onUnregistrationFailed(serviceInfo: NsdServiceInfo, errorCode: Int) {
                pendingUpdates.remove(id)
                listeners.remove(id)
                pendingResults.remove(id)?.error(
                    "E_INTERNAL",
                    "DNS-SD unregistration failed",
                    null,
                )
            }
        }

    private fun registerInternal(id: Long, args: Map<*, *>) {
        val nsd = manager ?: return
        val listener = listenerFor(id)
        listeners[id] = listener
        records[id] = args
        runCatching { nsd.registerService(infoOf(args), NsdManager.PROTOCOL_DNS_SD, listener) }
            .onFailure {
                listeners.remove(id)
                pendingResults.remove(id)?.error(
                    "E_INTERNAL",
                    "DNS-SD registration rejected",
                    null,
                )
            }
    }

    private fun register(
        nsd: NsdManager,
        id: Long,
        args: Map<*, *>,
        result: MethodChannel.Result,
    ) {
        pendingResults.put(id, result)?.success(emptyMap<String, Any?>())
        registerInternal(id, args)
    }

    private fun update(
        nsd: NsdManager,
        id: Long,
        args: Map<*, *>,
        result: MethodChannel.Result,
    ) {
        // Android has no in-place TXT update. Keep the original record and only
        // replace the TXT entries so a re-register keeps the service identity.
        val cached = records[id]
        val merged = LinkedHashMap<Any?, Any?>()
        if (cached != null) merged.putAll(cached)
        merged.putAll(args)
        pendingResults.put(id, result)?.success(emptyMap<String, Any?>())
        val previous = listeners.remove(id)
        if (previous == null) {
            registerInternal(id, merged)
        } else {
            pendingUpdates[id] = merged
            runCatching { nsd.unregisterService(previous) }
                .onFailure {
                    pendingUpdates.remove(id)
                    pendingResults.remove(id)?.error(
                        "E_INTERNAL",
                        "DNS-SD unregistration failed",
                        null,
                    )
                }
        }
    }

    private fun unregister(nsd: NsdManager, id: Long, result: MethodChannel.Result) {
        val listener = listeners.remove(id)
        records.remove(id)
        registrations.remove(id)
        pendingUpdates.remove(id)
        pendingResults.put(id, result)?.success(emptyMap<String, Any?>())
        if (listener == null) {
            pendingResults.remove(id)?.success(emptyMap<String, Any?>())
            return
        }
        runCatching { nsd.unregisterService(listener) }
            .onFailure {
                pendingResults.remove(id)?.error(
                    "E_INTERNAL",
                    "DNS-SD unregistration failed",
                    null,
                )
            }
    }

    /** Complete every pending result after a Rust timeout (host.cancel, M3). */
    fun cancelAll() {
        // Drop queued TXT updates first so a late onServiceUnregistered callback
        // cannot start a new registration after the request was cancelled.
        pendingUpdates.clear()
        for ((id, pending) in pendingResults) {
            pendingResults.remove(id)
            pending.error("E_TRANSPORT_TIMEOUT", "Host request timed out", null)
        }
        for (listener in listeners.values) {
            runCatching { manager?.unregisterService(listener) }
        }
        listeners.clear()
        registrations.clear()
        records.clear()
    }

    /** Unregister every service at plugin teardown. */
    fun stop() {
        cancelAll()
    }
}
