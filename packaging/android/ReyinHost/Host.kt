// The Android side of the Reyin native host. Rust (`reyin-mobile-host`, `android.rs`) calls
// `ReyinHost.request` with the activity, a request number and a small JSON text; this code answers
// once through `ReyinHost.complete`, from any thread.
//
// It holds no Reyin state beyond what it has on screen (an open picker or save window in
// `Files.kt`, an open alert here), keyed by Rust's request number, and the live Bluetooth sessions
// (`Ble.kt`, keyed by Rust's connection tokens), and decides nothing about printing, storage or
// the queue. It reads nothing from the intent that started the activity,
// opens no connection of its own and gives the page no way to call it.
//
// Threads: `paths` answers on the calling thread (Rust asks once at launch, before the main loop
// runs, and must not wait for the main looper); every other request is posted to the main looper,
// which is the only thread that touches the state below; file copies run on `Files`' own threads.
package net.reyin.host

import android.app.Activity
import android.app.AlertDialog
import android.content.ActivityNotFoundException
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.drawable.ColorDrawable
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.os.Message
import android.util.Log
import android.view.View
import android.view.ViewGroup
import android.webkit.ConsoleMessage
import android.webkit.GeolocationPermissions
import android.webkit.JsPromptResult
import android.webkit.JsResult
import android.webkit.PermissionRequest
import android.webkit.ValueCallback
import android.webkit.WebChromeClient
import android.webkit.WebView
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import org.json.JSONObject
import java.lang.ref.WeakReference
import java.util.concurrent.atomic.AtomicBoolean

/// The longest request text Rust sends (`MAX_REPLY_BYTES` on the Rust side bounds the answers).
private const val MAX_REQUEST_BYTES = 64 * 1024

internal val mainLooper = Handler(Looper.getMainLooper())

/// Answers request `id`. Only a success carries a body; any other status is a bare code.
internal fun finish(id: Long, status: Status, body: JSONObject = JSONObject()) {
    if (status != Status.OK) return ReyinHost.complete(id, status.code, null)
    ReyinHost.complete(id, Status.OK.code, body.toString().toByteArray(Charsets.UTF_8))
}

/// A text field of a request, or null when it is missing or not text.
internal fun JSONObject.text(key: String): String? = opt(key) as? String

/// An activity that can still show something, or null (the request is then answered `gone`).
internal fun usable(activity: Activity?): Activity? = activity?.takeUnless { it.isFinishing || it.isDestroyed }

object ReyinHost {
    /// Rust's answer entry (`Java_net_reyin_host_ReyinHost_complete` in `libmain.so`).
    @JvmStatic external fun complete(id: Long, status: Int, json: ByteArray?)

    /// The Back button, told to Rust (`Java_net_reyin_host_ReyinHost_back`). True when the editor
    /// has a listener: it then closes something or asks for `leave`.
    @JvmStatic external fun back(): Boolean

    /// A Bluetooth notification of connection `token` (`Java_net_reyin_host_ReyinHost_notify`).
    /// Rust drops one that is empty, longer than it takes or for a link it does not know.
    @JvmStatic external fun notify(token: Long, data: ByteArray)

    /// The link of connection `token` went down on its own (`Java_net_reyin_host_ReyinHost_linkDown`).
    @JvmStatic external fun linkDown(token: Long)

    /// Called by Rust with the activity, a request number and its JSON. Never throws back into
    /// Rust: a fault is answered `internal`.
    @JvmStatic
    fun request(activity: Activity, id: Long, json: ByteArray) {
        val body = try {
            if (json.size > MAX_REQUEST_BYTES) null else JSONObject(String(json, Charsets.UTF_8))
        } catch (e: Exception) {
            null
        }
        val op = body?.text("op") ?: return finish(id, Status.INTERNAL)
        PageGuard.watch(activity)
        BackButton.watch(activity)
        SystemBars.watch(activity)
        if (op == "paths") return Files.paths(activity, id)
        val current = WeakReference(activity)
        mainLooper.post {
            try {
                handle(current.get(), id, op, body)
            } catch (e: Exception) {
                finish(id, Status.INTERNAL)
            }
        }
    }

    private fun handle(activity: Activity?, id: Long, op: String, body: JSONObject) {
        when (op) {
            "pick_file" -> Files.pick(activity, id, body.optJSONArray("types"))
            "save_file" -> Files.save(activity, id, body.text("path"), body.text("name"))
            "confirm" -> Alert.show(activity, id, body)
            "cancel" -> {
                val target = body.opt("target") as? Number ?: return
                Files.cancel(target.toLong())
                Alert.cancel(target.toLong())
                Bluetooth.cancel(target.toLong())
            }
            "open_url" -> openUrl(activity, id, body.text("url"))
            // No answer: Rust registers no request for it.
            "leave" -> usable(activity)?.moveTaskToBack(true)
            // No answer either: the page's colour, for the bars around it.
            "bars" -> usable(activity)?.let { SystemBars.paint(it, body.opt("rgb")) }
            in Bluetooth.OPERATIONS -> Bluetooth.handle(activity, id, op, body)
            else -> finish(id, Status.INTERNAL)
        }
    }

    /// The system browser, for `http` and `https` addresses with a host only (Rust checked the
    /// text first; this checks it again).
    private fun openUrl(activity: Activity?, id: Long, text: String?) {
        val shown = usable(activity) ?: return finish(id, Status.GONE)
        val link = text?.let(Uri::parse)
        val scheme = link?.scheme?.lowercase()
        if (link == null || (scheme != "http" && scheme != "https") || link.host.isNullOrEmpty()) {
            return finish(id, Status.INTERNAL)
        }
        try {
            shown.startActivity(Intent(Intent.ACTION_VIEW, link).addCategory(Intent.CATEGORY_BROWSABLE))
            finish(id, Status.OK)
        } catch (e: ActivityNotFoundException) {
            finish(id, Status.INTERNAL)
        }
    }
}

/// The Bluetooth side, over the platform radio (`AndroidRadio.kt`). Its radio, and with it the
/// permission question, is made at the first Bluetooth request. Main looper only.
private object Bluetooth {
    val OPERATIONS = setOf(
        "scan", "connect", "discover", "subscribe", "unsubscribe", "mtu", "write", "read",
        "high_priority", "disconnect",
    )

    /// The activity of the latest request: the permission question is shown over it.
    private var current = WeakReference<Activity>(null)
    private var radio: AndroidRadio? = null

    private val host by lazy {
        BleHost(
            makeRadio = { AndroidRadio(current.get()).also { radio = it } },
            reply = { id, status, body ->
                if (status != Status.OK) {
                    ReyinHost.complete(id, status.code, null)
                } else {
                    ReyinHost.complete(id, status.code, wireText(body).toByteArray(Charsets.UTF_8))
                }
            },
            notify = { token, data -> ReyinHost.notify(token, data) },
            linkDown = { ReyinHost.linkDown(it) },
            after = { millis, work -> mainLooper.postDelayed(work, millis) },
        )
    }

    fun handle(activity: Activity?, id: Long, op: String, body: JSONObject) {
        current = WeakReference(activity)
        if (op == "scan") {
            // Android treats a scan start past its quota as scanning too often: say busy at once
            // rather than search with a scan that may give nothing. The rounds of one search
            // share one start, so only many searches in a row reach it.
            val services = body.optJSONArray("services")
                ?.let { list -> (0 until list.length()).map { canonicalUuid(list.optString(it)) ?: "" } }
                .orEmpty()
            if (radio?.scanFull(services) == true) return finish(id, Status.BUSY)
            // A search is the person's own action: after a refusal it may ask again.
            radio?.askAgain(activity)
        }
        host.handle(id, plainMap(body))
    }

    fun cancel(target: Long) = host.cancel(target)
}

/// The system Back button and gesture. Without this the activity finishes, and the framework ends
/// the whole process when its activity is destroyed. With it, Back goes to Rust, which closes the
/// topmost dialog or sheet, goes from a side screen to Design, or asks for `leave`. When Rust has no
/// listener, Back moves the app to the background here. Nothing ever calls `finish()`.
///
/// It goes through the activity's own back dispatcher, which the system reaches by key event on
/// older Android and by the back-invoked callback on newer, so one callback covers both.
private object BackButton {
    private val watching = AtomicBoolean(false)

    /// Registers the callback once, on the main looper. An alert or a picker is another window or
    /// activity and takes its own Back first. When there is nothing to register on (the activity
    /// is gone, or a framework upgrade made it another kind of activity) the flag is cleared, so
    /// the next request tries again, and the log says why: without the callback Back would end
    /// the activity and with it the whole process.
    fun watch(activity: Activity) {
        if (!watching.compareAndSet(false, true)) return
        val current = WeakReference(activity)
        mainLooper.post {
            val shown = usable(current.get()) as? ComponentActivity
            if (shown == null) {
                watching.set(false)
                Log.e("Reyin","Back is not handled: no usable ComponentActivity to register on")
                return@post
            }
            shown.onBackPressedDispatcher.addCallback(shown, object : OnBackPressedCallback(true) {
                override fun handleOnBackPressed() {
                    if (!ReyinHost.back()) shown.moveTaskToBack(true)
                }
            })
        }
    }
}

/// The page, the system bars and the keyboard. The activity draws edge to edge, so without this the
/// page runs under the status bar, the navigation bar and the keyboard (the page cannot see the
/// keyboard: its viewport does not change). The activity's content frame takes the size of each of
/// them as padding and consumes the insets, so the web view is smaller and its own viewport follows
/// the keyboard. Nothing about the sizes goes to the page, by script or otherwise.
///
/// The padding shows the window's own background. It starts as the page's paper colour with dark bar
/// icons (what the light theme draws), and `paint` changes it to the colour the page reports when
/// its theme is another one: light icons on a dark colour, dark icons on a light one. The page says
/// only its background colour, as a number that `barColourFrom` checks again; no script runs in the page for this.
/// Main looper only.
private object SystemBars {
    /// The page's `--p-paper` colour; `tests/safe_area_css.rs` fails when the two differ.
    private const val PAPER = 0xFFF6F4ED.toInt()
    /// The colour behind the bars: the paper colour until the page reports another.
    private var colour = PAPER
    /// The polling interval while the content frame is not there yet.
    private const val RETRY_MS = 20L
    private val watching = AtomicBoolean(false)

    /// Takes the content frame's insets once. The first request (`paths`, at launch) can come before
    /// the window has its content frame, and nothing sends another request until the person opens or
    /// saves something, so this looks on the main looper by itself until the frame is there. When
    /// the activity is gone the flag is cleared, so the next activity starts a new watch.
    fun watch(activity: Activity) {
        if (!watching.compareAndSet(false, true)) return
        val current = WeakReference(activity)
        fun look() {
            val shown = usable(current.get())
            if (shown == null) {
                watching.set(false)
                return
            }
            val frame = shown.findViewById<View>(android.R.id.content)
            if (frame == null) {
                mainLooper.postDelayed({ look() }, RETRY_MS)
                return
            }
            install(shown, frame)
        }
        mainLooper.post { look() }
    }

    /// The page's background colour, red, green and blue in one number: the bars take it, and their
    /// icons turn dark on a light colour and light on a dark one. Anything else is ignored.
    fun paint(shown: Activity, rgb: Any?) {
        colour = barColourFrom(rgb) ?: return
        apply(shown)
    }

    private fun apply(shown: Activity) {
        shown.window.setBackgroundDrawable(ColorDrawable(colour))
        val light = lightBackground(colour)
        WindowCompat.getInsetsController(shown.window, shown.window.decorView).run {
            isAppearanceLightStatusBars = light
            isAppearanceLightNavigationBars = light
        }
    }

    private fun install(shown: Activity, frame: View) {
        apply(shown)
        ViewCompat.setOnApplyWindowInsetsListener(frame) { view, insets ->
            val bars = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout())
            val keyboard = insets.getInsets(WindowInsetsCompat.Type.ime())
            view.setPadding(bars.left, bars.top, bars.right, maxOf(bars.bottom, keyboard.bottom))
            WindowInsetsCompat.CONSUMED
        }
        ViewCompat.requestApplyInsets(frame)
    }
}

/// The confirmation window. Main looper only.
private object Alert {
    private var open: Pair<Long, AlertDialog>? = null

    fun show(activity: Activity?, id: Long, body: JSONObject) {
        val shown = usable(activity) ?: return finish(id, Status.GONE)
        if (open != null) return finish(id, Status.BUSY)
        val title = body.text("title")
        val text = body.text("text")
        val yes = body.text("confirm")
        val no = body.text("cancel")
        if (title == null || text == null || yes == null || no == null) return finish(id, Status.INTERNAL)
        val answered = AtomicBoolean(false)
        val reply = { value: Boolean ->
            if (answered.compareAndSet(false, true)) {
                open = null
                finish(id, Status.OK, JSONObject().put("yes", value))
            }
        }
        val dialog = AlertDialog.Builder(shown)
            .setTitle(title)
            .setMessage(text)
            .setPositiveButton(yes) { _, _ -> reply(true) }
            .setNegativeButton(no) { _, _ -> reply(false) }
            // Back or a tap outside the window is "no".
            .setOnCancelListener { reply(false) }
            .create()
        dialog.setCanceledOnTouchOutside(true)
        // Rust's cancel dismisses it without an answer of "no": it is answered `cancelled` below.
        dialog.setOnDismissListener { if (open?.first == id) open = null }
        open = id to dialog
        try {
            dialog.show()
        } catch (e: RuntimeException) {
            // Not shown (the window token is gone): nothing stays open, so the next confirm is
            // not answered `busy`. `handle` answers this one `internal`.
            open = null
            throw e
        }
    }

    fun cancel(target: Long) {
        val (id, dialog) = open ?: return
        if (id != target) return
        open = null
        dialog.dismiss()
        finish(target, Status.CANCELLED)
    }
}

/// Stands in front of the framework's web chrome client and refuses what the page could otherwise
/// ask of the system on its own: a file chooser (which opens the system picker, or the camera app
/// for a capture input), a permission or location request, and the `alert`, `confirm`, `prompt`
/// and leave-page dialogs. Reyin needs none of them on a phone: files come through `Files.pick`,
/// asked by Rust, and the confirmation is `Alert`. Everything else goes to the framework's client
/// unchanged.
private class PageGuard(private val inner: WebChromeClient?) : WebChromeClient() {
    override fun onShowFileChooser(
        view: WebView?,
        callback: ValueCallback<Array<Uri>?>?,
        params: FileChooserParams?,
    ): Boolean {
        callback?.onReceiveValue(null)
        return true
    }

    override fun onPermissionRequest(request: PermissionRequest?) {
        request?.deny()
    }

    override fun onGeolocationPermissionsShowPrompt(origin: String?, callback: GeolocationPermissions.Callback?) {
        callback?.invoke(origin, false, false)
    }

    override fun onJsAlert(view: WebView?, url: String?, message: String?, result: JsResult?) = refuse(result)

    override fun onJsConfirm(view: WebView?, url: String?, message: String?, result: JsResult?) = refuse(result)

    override fun onJsPrompt(
        view: WebView?,
        url: String?,
        message: String?,
        defaultValue: String?,
        result: JsPromptResult?,
    ) = refuse(result)

    override fun onJsBeforeUnload(view: WebView?, url: String?, message: String?, result: JsResult?) = refuse(result)

    /// The page gets "cancelled" (false, or null for a prompt) and no window is drawn.
    private fun refuse(result: JsResult?): Boolean {
        result?.cancel()
        return true
    }

    // Passed on unchanged.
    override fun onProgressChanged(view: WebView?, newProgress: Int) {
        inner?.onProgressChanged(view, newProgress)
    }

    override fun onReceivedTitle(view: WebView?, title: String?) {
        inner?.onReceivedTitle(view, title)
    }

    override fun onReceivedIcon(view: WebView?, icon: Bitmap?) {
        inner?.onReceivedIcon(view, icon)
    }

    override fun onShowCustomView(view: View?, callback: CustomViewCallback?) {
        inner?.onShowCustomView(view, callback)
    }

    override fun onHideCustomView() {
        inner?.onHideCustomView()
    }

    override fun onCreateWindow(view: WebView?, dialog: Boolean, userGesture: Boolean, resultMsg: Message?) =
        inner?.onCreateWindow(view, dialog, userGesture, resultMsg) ?: false

    override fun onRequestFocus(view: WebView?) {
        inner?.onRequestFocus(view)
    }

    override fun onCloseWindow(window: WebView?) {
        inner?.onCloseWindow(window)
    }

    override fun onPermissionRequestCanceled(request: PermissionRequest?) {
        inner?.onPermissionRequestCanceled(request)
    }

    override fun onGeolocationPermissionsHidePrompt() {
        inner?.onGeolocationPermissionsHidePrompt()
    }

    override fun onConsoleMessage(consoleMessage: ConsoleMessage?) =
        inner?.onConsoleMessage(consoleMessage) ?: false

    companion object {
        /// The polling interval while the web view is not there yet.
        private const val RETRY_MS = 20L
        private val watching = AtomicBoolean(false)

        /// Puts the guard in place as soon as the framework has made its web view. The first
        /// request (`paths`, at launch, before the window) starts the watch; it looks on the main
        /// looper until the web view is in the activity, then stops.
        fun watch(activity: Activity) {
            if (!watching.compareAndSet(false, true)) return
            val current = WeakReference(activity)
            fun look() {
                val shown = usable(current.get()) ?: return
                if (!inPlace(shown)) mainLooper.postDelayed({ look() }, RETRY_MS)
            }
            mainLooper.post { look() }
        }

        /// Whether the guard stands in front of the page's client, putting it there if the web
        /// view exists. Main looper only. `Files.pick` refuses to open anything until it does.
        fun inPlace(activity: Activity): Boolean {
            val web = findWebView(activity.findViewById(android.R.id.content)) ?: return false
            val client = web.webChromeClient
            if (client is PageGuard) return true
            // The framework sets its client before it shows the web view, so it is there now.
            web.webChromeClient = PageGuard(client)
            return true
        }

        private fun findWebView(view: View?): WebView? = when (view) {
            is WebView -> view
            is ViewGroup -> (0 until view.childCount).firstNotNullOfOrNull { findWebView(view.getChildAt(it)) }
            else -> null
        }
    }
}

/// Used by `Files` before it opens the picker.
internal fun pageGuardInPlace(activity: Activity): Boolean = PageGuard.inPlace(activity)
