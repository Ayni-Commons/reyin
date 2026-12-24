// The copying and answering of the files side, apart from the Android SDK so that plain JVM tests
// (`host-tests`) run the very code the app runs. `Files.kt` only wires it to the system windows.
package net.reyin.host

import org.json.JSONObject
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.util.concurrent.atomic.AtomicBoolean

/// A request is answered once: the first of the result, Rust's cancel and the time limit wins and
/// every later answer is refused (and says so), from whatever thread it comes.
internal class OneAnswer(
    private val deliver: (Status, JSONObject) -> Unit,
    /// Frees the slot that answers a second request `busy`. It runs before the answer is sent, so
    /// whatever Rust asks next is never refused by a window that has already ended.
    private val freeSlot: () -> Unit,
    private val later: (delayMs: Long, action: () -> Unit) -> Unit,
) {
    private val answered = AtomicBoolean(false)

    val isAnswered get() = answered.get()

    fun answer(status: Status, body: JSONObject = JSONObject()): Boolean {
        if (!answered.compareAndSet(false, true)) return false
        freeSlot()
        deliver(status, body)
        return true
    }

    /// Gives up on a copy that has not ended in time: the request is answered as failed, and
    /// `onGiveUp` runs only if that answer was the one that counted.
    fun watch(onGiveUp: () -> Unit = {}) {
        later(Transfer.COPY_TIMEOUT_MS) { if (answer(Status.INTERNAL)) onGiveUp() }
    }
}

/// The deletion of the document the save window returned, allowed only for one made for this
/// save. The window also hands back an existing document when the person picks it and confirms
/// overwriting it, the usual way to update a saved label; that one is never deleted, whatever
/// happens to the save. Its size before the write tells them apart: a document made just now is
/// empty. A size the provider does not report counts as an existing document, since an empty file
/// left behind is the lesser harm. Called from the copy threads.
internal class SaveDiscard(private val delete: () -> Unit) : () -> Unit {
    @Volatile private var madeForThisSave = false

    /// Records the document's size, read before anything is written to it.
    fun measured(sizeBefore: Long?) {
        madeForThisSave = sizeBefore == 0L
    }

    /// Deletes the document if it was made for this save.
    override fun invoke() {
        if (madeForThisSave) delete()
    }
}

internal object Transfer {
    /// How long a copy may run after the person chose. A provider that stalls (a cloud folder
    /// with no network) must not keep the request open for ever.
    const val COPY_TIMEOUT_MS = 60_000L

    /// A name a provider reports for a document it made is passed on only up to this length (Rust
    /// refuses a longer one anyway); a longer one is "no name", never a cut one.
    const val MAX_REPORTED_NAME_CHARS = 128

    /// Copies a picked document into `copy`, at most `limit` bytes. A failed copy leaves no file,
    /// and so does one nobody waits for any more (Rust cancelled, or the time limit passed).
    fun copyIn(open: () -> InputStream?, copy: File, limit: Long, reply: OneAnswer) {
        try {
            val input = open() ?: throw IOException("no document")
            input.use { source -> copy.outputStream().use { copyAtMost(source, it, limit) } }
        } catch (e: Exception) {
            copy.delete()
            reply.answer(Status.INTERNAL)
            return
        }
        if (!reply.answer(Status.OK, JSONObject().put("path", copy.canonicalPath))) copy.delete()
    }

    /// Copies Rust's file to the document the person made. "Saved" is answered only after the
    /// stream closed without an error. A failed write is answered as an error, not as a closed
    /// window: nobody closed anything. Whenever the answer is not "saved", or came too late to
    /// count, `discard` runs: it deletes the document only if the system made it for this save
    /// (`SaveDiscard`).
    fun copyOut(
        source: File,
        open: () -> OutputStream?,
        nameAfterWrite: () -> String?,
        discard: () -> Unit,
        reply: OneAnswer,
    ) {
        // The label is opened for reading first: opening the document to write empties it, and a
        // document the person chose to overwrite must not be emptied for a label that cannot be read.
        val written = try {
            source.inputStream().use { input -> open()?.use { out -> input.copyTo(out) } } != null
        } catch (e: Exception) {
            false
        }
        if (!written) {
            discard()
            reply.answer(Status.INTERNAL)
            return
        }
        // Read after the write: the provider may have renamed the document. It is untrusted; Rust
        // checks it again.
        val name = nameAfterWrite()?.takeIf { it.length <= MAX_REPORTED_NAME_CHARS }
        val body = JSONObject().put("saved", true).put("name", name ?: JSONObject.NULL)
        // Answered already (Rust dropped the request, or the copy took too long): the person was
        // told "not saved", so the document goes.
        if (!reply.answer(Status.OK, body)) discard()
    }

    private fun copyAtMost(input: InputStream, output: OutputStream, limit: Long) {
        val buffer = ByteArray(64 * 1024)
        var left = limit
        while (left > 0) {
            val read = input.read(buffer, 0, minOf(buffer.size.toLong(), left).toInt())
            if (read < 0) break
            output.write(buffer, 0, read)
            left -= read
        }
    }
}
