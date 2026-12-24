// The files side of the Android host: the app's folders, the document picker and the save window.
//
// What a document provider hands back (the document's bytes, its name and its size) is untrusted:
// the copy is bounded, the name is cleaned before it becomes part of a file name, and Rust checks
// and reads the copy again with its own bound.
package net.reyin.host

import android.app.Activity
import android.content.Context
import android.net.Uri
import android.provider.DocumentsContract
import android.provider.OpenableColumns
import androidx.activity.ComponentActivity
import androidx.activity.result.ActivityResultLauncher
import androidx.activity.result.contract.ActivityResultContracts
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.io.IOException
import java.util.UUID
import java.util.concurrent.Executors

internal object Files {
    /// Rust reads a picked file only up to 8 MiB. One byte more is copied, so Rust sees that the
    /// file is too big and refuses it; nothing past that byte is read.
    private const val MAX_PICK_BYTES = 8L * 1024 * 1024 + 1
    private const val MAX_NAME_CHARS = 64

    /// Copies run here, off the main looper, each on a thread of its own: a document provider
    /// that never finishes a copy holds only that thread. A new request is answered `busy` until
    /// the open one is answered, which the time limit makes certain.
    private val copier = Executors.newCachedThreadPool()

    /// The one system window (picker or save) a request has open, until it is answered. Main
    /// looper only.
    private var open: Window? = null

    /// `save` windows keep listening after Rust's cancel: the system makes the document before it
    /// hands the address over, so the late result must still arrive to be deleted.
    private class Window(val id: Long, val save: Boolean = false) {
        var launcher: ActivityResultLauncher<*>? = null

        /// One answer per request; the slot is freed on the main looper.
        val reply = OneAnswer(
            deliver = { status, body -> finish(id, status, body) },
            freeSlot = { mainLooper.post { if (open === this) open = null } },
            later = { ms, action -> mainLooper.postDelayed(action, ms) },
        )

        fun answer(status: Status, body: JSONObject = JSONObject()) = reply.answer(status, body)

        /// Stops listening for the system window's result. Main looper only.
        fun stopListening() {
            launcher?.unregister()
            launcher = null
        }
    }

    /// The app's folders. `documents` is the support folder: Android has no documents folder the
    /// person can reach, and nothing on Android writes labels there.
    fun paths(context: Context, id: Long) {
        try {
            val support = folder(File(context.filesDir, "Reyin")).path
            finish(
                id,
                Status.OK,
                JSONObject()
                    .put("support", support)
                    .put("documents", support)
                    .put("picks", folder(picks(context)).path),
            )
        } catch (e: Exception) {
            finish(id, Status.INTERNAL)
        }
    }

    private fun picks(context: Context) = File(context.cacheDir, "reyin-picks")

    private fun folder(dir: File): File {
        if (!dir.isDirectory && !dir.mkdirs()) throw IOException("cannot make a folder")
        return dir.canonicalFile
    }

    /// The system document picker. The chosen document is copied into the picks folder and the
    /// copy's path is the answer; a closed picker answers no path.
    fun pick(activity: Activity?, id: Long, types: JSONArray?) {
        val shown = usable(activity) ?: return finish(id, Status.GONE)
        val owner = shown as? ComponentActivity ?: return finish(id, Status.INTERNAL)
        if (open != null) return finish(id, Status.BUSY)
        val mimes = (0 until (types?.length() ?: 0)).flatMap { mimesOf(types?.opt(it) as? String) }.distinct()
        // Nothing is opened before the page guard stands: from then on only Rust can open a file.
        if (mimes.isEmpty() || !pageGuardInPlace(owner)) return finish(id, Status.INTERNAL)
        val window = Window(id)
        val app = owner.applicationContext
        val launcher = owner.activityResultRegistry.register(
            "reyin-pick-$id",
            ActivityResultContracts.OpenDocument(),
        ) { uri: Uri? ->
            window.stopListening()
            if (uri == null) {
                window.answer(Status.OK, JSONObject().put("path", JSONObject.NULL))
            } else {
                window.reply.watch()
                copier.execute { copyIn(app, uri, window) }
            }
        }
        window.launcher = launcher
        show(window) { launcher.launch(mimes.toTypedArray()) }
    }

    private fun mimesOf(type: String?) = when (type) {
        // Many providers label a saved label as plain text or as unknown data; the content decides.
        "label_json" -> listOf("application/json", "text/plain", "application/octet-stream")
        "csv" -> listOf("text/csv", "text/comma-separated-values")
        "png" -> listOf("image/png")
        "jpeg" -> listOf("image/jpeg")
        else -> emptyList()
    }

    private fun copyIn(context: Context, uri: Uri, window: Window) {
        val copy = File(picks(context), UUID.randomUUID().toString() + "-" + cleanName(displayName(context, uri)))
        Transfer.copyIn(
            open = {
                folder(picks(context))
                context.contentResolver.openInputStream(uri)
            },
            copy = copy,
            limit = MAX_PICK_BYTES,
            reply = window.reply,
        )
    }

    /// The system save window, then a copy of Rust's file (in the picks folder) to the document
    /// the person made there. `saved` is answered only after the document's stream closed without
    /// an error, with its name read after the write. A document the system made for a save that
    /// then failed, stalled or was dropped while the window was open is deleted, so a "not saved"
    /// answer never leaves an empty file where the person chose. An existing document the person
    /// chose to overwrite is never deleted.
    fun save(activity: Activity?, id: Long, path: String?, name: String?) {
        val shown = usable(activity) ?: return finish(id, Status.GONE)
        val owner = shown as? ComponentActivity ?: return finish(id, Status.INTERNAL)
        if (open != null) return finish(id, Status.BUSY)
        val source = path?.let(::File)?.takeIf { isPick(owner, it) }
        if (source == null || name.isNullOrEmpty()) return finish(id, Status.INTERNAL)
        val window = Window(id, save = true)
        val app = owner.applicationContext
        val launcher = owner.activityResultRegistry.register(
            "reyin-save-$id",
            ActivityResultContracts.CreateDocument("application/json"),
        ) { uri: Uri? ->
            window.stopListening()
            if (uri == null) {
                window.answer(Status.OK, JSONObject().put("saved", false))
                return@register
            }
            // Only a document made for this save may be deleted; one the person chose to
            // overwrite stays whatever happens. Its size is read on the copy thread, since a
            // provider may be slow to answer.
            val discard = SaveDiscard { discard(app, uri) }
            when {
                // Rust stopped waiting while the window was open, but the system has already made
                // the document: it is removed and nothing is written.
                window.reply.isAnswered -> copier.execute {
                    discard.measured(sizeOf(app, uri))
                    discard()
                }
                else -> {
                    // A copy still stuck after the time limit cannot be waited for: the document
                    // is deleted then, and again if the copy ever ends (deleting twice is harmless).
                    window.reply.watch { copier.execute(discard) }
                    copier.execute {
                        discard.measured(sizeOf(app, uri))
                        copyOut(app, source, uri, window, discard)
                    }
                }
            }
        }
        window.launcher = launcher
        show(window) { launcher.launch(name) }
    }

    /// Opens the system window for `window`. When it cannot be shown (no app on the device
    /// handles it), nothing stays open or registered, so the next request is not answered `busy`.
    private fun show(window: Window, start: () -> Unit) {
        open = window
        try {
            start()
        } catch (e: Exception) {
            window.stopListening()
            open = null
            window.answer(Status.INTERNAL)
        }
    }

    private fun copyOut(context: Context, source: File, uri: Uri, window: Window, discard: SaveDiscard) {
        Transfer.copyOut(
            source = source,
            open = { context.contentResolver.openOutputStream(uri, "wt") },
            nameAfterWrite = { displayName(context, uri) },
            discard = discard,
            reply = window.reply,
        )
    }

    /// The document's size as its provider reports it before the write, or null when it reports
    /// none.
    private fun sizeOf(context: Context, uri: Uri): Long? = try {
        context.contentResolver.query(uri, arrayOf(OpenableColumns.SIZE), null, null, null)?.use {
            if (it.moveToFirst() && !it.isNull(0)) it.getLong(0) else null
        }
    } catch (e: Exception) {
        null
    }

    /// Deletes a document this app made through the save window. A provider that refuses leaves
    /// an empty document the person can remove; nothing more can be done from here.
    private fun discard(context: Context, uri: Uri) {
        try {
            DocumentsContract.deleteDocument(context.contentResolver, uri)
        } catch (e: Exception) {
            // Nothing to do: see above.
        }
    }

    /// Rust's cancel of an open picker or save window. An app cannot close another app's window,
    /// so the system window stays until the person closes it. What they choose in a picker is no
    /// longer delivered; a save window keeps listening, to delete the document it makes. A copy
    /// already under way is deleted when it ends.
    fun cancel(target: Long) {
        val window = open ?: return
        if (window.id != target) return
        if (!window.save) window.stopListening()
        window.answer(Status.CANCELLED)
    }

    /// Whether `file` is a regular file directly inside the picks folder (Rust checked it too).
    private fun isPick(context: Context, file: File): Boolean = try {
        file.isFile && file.canonicalFile.parentFile == picks(context).canonicalFile
    } catch (e: Exception) {
        false
    }

    /// The document's name as its provider reports it: untrusted, and null when there is none.
    private fun displayName(context: Context, uri: Uri): String? = try {
        context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use {
            if (it.moveToFirst() && !it.isNull(0)) it.getString(0) else null
        }
    } catch (e: Exception) {
        null
    }

    /// A file name of ASCII letters, digits, `.`, `-` and `_` only (anything else becomes `_`),
    /// never starting with a dot, cut at 64 characters; "file" when nothing is left.
    private fun cleanName(name: String?): String {
        val kept = name.orEmpty().take(4 * MAX_NAME_CHARS).map { c ->
            if ((c in 'a'..'z') || (c in 'A'..'Z') || (c in '0'..'9') || c in ".-_") c else '_'
        }
        return kept.joinToString("").trimStart('.').take(MAX_NAME_CHARS).ifEmpty { "file" }
    }
}
