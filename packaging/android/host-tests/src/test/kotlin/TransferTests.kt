// Tests of the files side of the Android host (`Transfer.kt`: the one answer per request, the copy
// in and out, the discard of a document nobody waits for, the time limit). No Android object is
// created: streams, files and a recording scheduler stand in for the document provider.
package net.reyin.host

import org.json.JSONObject
import java.io.ByteArrayInputStream
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.nio.file.Files as NioFiles
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors

private class Sent(val status: Status, val body: JSONObject)

/// A request that records what it sends, in order, and runs its delayed actions only when told.
private class Harness {
    val events = ArrayList<String>()
    val sent = ArrayList<Sent>()
    val delayed = ArrayList<Pair<Long, () -> Unit>>()
    val reply = OneAnswer(
        deliver = { status, body ->
            synchronized(this) {
                events += "answer"
                sent += Sent(status, body)
            }
        },
        freeSlot = { synchronized(this) { events += "slot" } },
        later = { ms, action -> delayed += ms to action },
    )
    var discards = 0
    val discard = { discards += 1 }
}

private fun tempDir(): File = NioFiles.createTempDirectory("reyin-transfer").toFile()

private class Source(bytes: ByteArray) : InputStream() {
    private val inner = ByteArrayInputStream(bytes)
    var closed = false
    override fun read() = inner.read()
    override fun read(b: ByteArray, off: Int, len: Int) = inner.read(b, off, len)
    override fun close() {
        closed = true
    }
}

private class Sink(val fail: Boolean = false) : OutputStream() {
    val bytes = java.io.ByteArrayOutputStream()
    var closed = false
    override fun write(b: Int) {
        if (fail) throw IOException("provider failed")
        bytes.write(b)
    }

    override fun write(b: ByteArray, off: Int, len: Int) {
        if (fail) throw IOException("provider failed halfway")
        bytes.write(b, off, len)
    }

    override fun close() {
        closed = true
    }
}

class TransferTests {
    fun testTheLimitsArePinned() {
        expectEqual(Transfer.COPY_TIMEOUT_MS, 60_000L)
        expectEqual(Transfer.MAX_REPORTED_NAME_CHARS, 128)
    }

    fun testARequestIsAnsweredOnceAndTheSlotIsFreedFirst() {
        val h = Harness()
        expect(h.reply.answer(Status.OK), "the first answer counts")
        expect(!h.reply.answer(Status.CANCELLED), "a second answer is refused")
        expect(!h.reply.answer(Status.INTERNAL), "and a third")
        expectEqual(h.events, listOf("slot", "answer"))
        expectEqual(h.sent.single().status, Status.OK)
    }

    fun testRacingAnswersDeliverExactlyOne() {
        repeat(200) {
            val h = Harness()
            val pool = Executors.newFixedThreadPool(8)
            val go = CountDownLatch(1)
            val wins = (0 until 8).map { n ->
                pool.submit<Boolean> {
                    go.await()
                    h.reply.answer(if (n % 2 == 0) Status.OK else Status.CANCELLED)
                }
            }
            go.countDown()
            val won = wins.count { it.get() }
            pool.shutdown()
            expectEqual(won, 1, "one winner")
            expectEqual(h.sent.size, 1, "one delivery")
        }
    }

    fun testACopyInAnswersWithItsPathAndKeepsTheFile() {
        val h = Harness()
        val copy = File(tempDir(), "a.json")
        val source = Source("hello".toByteArray())
        Transfer.copyIn({ source }, copy, 1024, h.reply)
        expectEqual(h.sent.single().status, Status.OK)
        expectEqual(h.sent.single().body.getString("path"), copy.canonicalPath)
        expectEqual(copy.readText(), "hello")
        expect(source.closed, "the provider's stream is closed")
    }

    fun testACopyInStopsOneByteAfterTheLimit() {
        val h = Harness()
        val copy = File(tempDir(), "big")
        Transfer.copyIn({ Source(ByteArray(5000)) }, copy, 100, h.reply)
        expectEqual(copy.length(), 100L, "no byte past the limit is read")
    }

    fun testACopyInThatFailsLeavesNoFileAndAnswersAnError() {
        val failing = object : InputStream() {
            override fun read() = throw IOException("provider failed")
        }
        for (open in listOf<() -> InputStream?>({ failing }, { null }, { throw IOException("no folder") })) {
            val h = Harness()
            val copy = File(tempDir(), "gone")
            Transfer.copyIn(open, copy, 1024, h.reply)
            expectEqual(h.sent.single().status, Status.INTERNAL)
            expect(!copy.exists(), "a failed copy leaves no file")
        }
    }

    fun testACopyInThatEndsAfterTheCancelIsDeletedAndAnswersNothingMore() {
        val h = Harness()
        h.reply.answer(Status.CANCELLED)
        val copy = File(tempDir(), "late")
        Transfer.copyIn({ Source("x".toByteArray()) }, copy, 1024, h.reply)
        expect(!copy.exists(), "no copy is left for an answer nobody reads")
        expectEqual(h.sent.map { it.status }, listOf(Status.CANCELLED))
    }

    fun testACopyInThatStallsIsGivenUpAfterTheLimitAndItsLateCopyGoes() {
        val h = Harness()
        h.reply.watch()
        expectEqual(h.delayed.single().first, Transfer.COPY_TIMEOUT_MS)
        h.delayed.single().second()
        expectEqual(h.sent.map { it.status }, listOf(Status.INTERNAL))
        val copy = File(tempDir(), "stuck")
        Transfer.copyIn({ Source("x".toByteArray()) }, copy, 1024, h.reply)
        expect(!copy.exists(), "what the stuck copy makes late is deleted")
        expectEqual(h.sent.size, 1, "still one answer")
    }

    fun testASaveAnswersSavedOnlyAfterTheStreamClosedAndReadsTheNameAfterTheWrite() {
        val h = Harness()
        val source = File(tempDir(), "s.json").apply { writeText("label") }
        val sink = Sink()
        var nameReadWhenClosed: Boolean? = null
        Transfer.copyOut(source, { sink }, { nameReadWhenClosed = sink.closed; "renamed.json" }, h.discard, h.reply)
        expectEqual(String(sink.bytes.toByteArray()), "label")
        expectEqual(nameReadWhenClosed, true, "the name is read after the stream closed")
        val sent = h.sent.single()
        expectEqual(sent.status, Status.OK)
        expectEqual(sent.body.getBoolean("saved"), true)
        expectEqual(sent.body.getString("name"), "renamed.json")
        expectEqual(h.discards, 0, "a saved document stays")
    }

    fun testAnOddNameIsPassedOnAsNoName() {
        for (odd in listOf<String?>(null, "x".repeat(Transfer.MAX_REPORTED_NAME_CHARS + 1))) {
            val h = Harness()
            val source = File(tempDir(), "s.json").apply { writeText("label") }
            Transfer.copyOut(source, { Sink() }, { odd }, h.discard, h.reply)
            expect(h.sent.single().body.isNull("name"), "no name for <$odd>")
            expectEqual(h.sent.single().body.getBoolean("saved"), true)
        }
        val h = Harness()
        val source = File(tempDir(), "s.json").apply { writeText("label") }
        val longest = "x".repeat(Transfer.MAX_REPORTED_NAME_CHARS)
        Transfer.copyOut(source, { Sink() }, { longest }, h.discard, h.reply)
        expectEqual(h.sent.single().body.getString("name"), longest)
    }

    fun testAFailedWriteDeletesTheDocumentAndIsAnErrorNotAClosedWindow() {
        val source = File(tempDir(), "s.json").apply { writeText("label") }
        val opens = listOf<() -> OutputStream?>(
            { Sink(fail = true) },
            { null },
            { throw IOException("no provider") },
            { throw SecurityException("revoked") },
        )
        for (open in opens) {
            val h = Harness()
            Transfer.copyOut(source, open, { "x" }, h.discard, h.reply)
            expectEqual(h.discards, 1, "the empty document the system made goes")
            val sent = h.sent.single()
            expectEqual(sent.status, Status.INTERNAL)
            expect(!sent.body.has("saved"), "no answer says the window was closed")
        }
    }

    fun testASourceThatCannotBeReadIsAFailedWrite() {
        val h = Harness()
        Transfer.copyOut(File(tempDir(), "missing"), { Sink() }, { "x" }, h.discard, h.reply)
        expectEqual(h.discards, 1)
        expectEqual(h.sent.single().status, Status.INTERNAL)
    }

    /// Opening a document to write truncates it, so a document the person chose to overwrite is
    /// emptied the moment it is opened. Nothing may open it until the label to write can be read.
    fun testASourceThatCannotBeReadNeverOpensTheDocumentSoAnOldOneKeepsItsContent() {
        val h = Harness()
        var opened = 0
        Transfer.copyOut(File(tempDir(), "missing"), { opened += 1; Sink() }, { "x" }, h.discard, h.reply)
        expectEqual(opened, 0, "the document is not opened, so not emptied")
        expectEqual(h.sent.single().status, Status.INTERNAL)
        expect(!h.sent.single().body.has("saved"), "answered not saved")
    }

    fun testASaveThatEndsAfterTheCancelDeletesTheDocumentAndAnswersNothingMore() {
        val h = Harness()
        h.reply.answer(Status.CANCELLED)
        val source = File(tempDir(), "s.json").apply { writeText("label") }
        Transfer.copyOut(source, { Sink() }, { "x" }, h.discard, h.reply)
        expectEqual(h.discards, 1, "the person was told nothing was saved, so nothing stays")
        expectEqual(h.sent.map { it.status }, listOf(Status.CANCELLED))
    }

    fun testAStalledSaveIsGivenUpAndItsDocumentIsDeletedTwiceOverHarmlessly() {
        val h = Harness()
        var givenUp = 0
        h.reply.watch { givenUp += 1; h.discard() }
        h.delayed.single().second()
        expectEqual(h.sent.map { it.status }, listOf(Status.INTERNAL), "answered as failed")
        expectEqual(givenUp, 1)
        expectEqual(h.discards, 1, "the document goes at the time limit")
        // The stuck write finally ends, successfully: still nothing more is answered, and the
        // document goes again.
        val source = File(tempDir(), "s.json").apply { writeText("label") }
        Transfer.copyOut(source, { Sink() }, { "x" }, h.discard, h.reply)
        expectEqual(h.sent.size, 1)
        expectEqual(h.discards, 2)
    }

    fun testAFailedSaveOverAnExistingDocumentNeverDeletesIt() {
        val source = File(tempDir(), "s.json").apply { writeText("label") }
        // The person picked an earlier label in the save window and confirmed overwriting it.
        for (sizeBefore in listOf<Long?>(120L, 1L, null)) {
            val h = Harness()
            var deleted = 0
            val discard = SaveDiscard { deleted += 1 }
            discard.measured(sizeBefore)
            Transfer.copyOut(source, { throw IOException("provider offline") }, { "x" }, discard, h.reply)
            expectEqual(h.sent.single().status, Status.INTERNAL, "answered not saved")
            expectEqual(deleted, 0, "the document that held $sizeBefore bytes stays")
        }
    }

    fun testOnlyAnEmptyDocumentMadeForTheSaveIsDeleted() {
        var deleted = 0
        val discard = SaveDiscard { deleted += 1 }
        discard()
        expectEqual(deleted, 0, "nothing is deleted before its size is known")
        discard.measured(0)
        discard()
        expectEqual(deleted, 1, "a document made just now goes")
    }

    fun testTheTimeLimitDoesNothingAfterTheResult() {
        val h = Harness()
        var givenUp = 0
        h.reply.watch { givenUp += 1 }
        h.reply.answer(Status.OK)
        h.delayed.single().second()
        expectEqual(givenUp, 0, "an answered request is not given up on")
        expectEqual(h.sent.map { it.status }, listOf(Status.OK))
    }
}
