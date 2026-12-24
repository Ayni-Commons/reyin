// Tests of the bars' colouring (`../ReyinHost/BarColour.kt`): what the page may report, and which
// icons read on it.
package net.reyin.host

class BarColourTests {
    fun testAColourFromThePageBecomesAnOpaqueColour() {
        expectEqual(barColourFrom(0xF6F4ED), 0xFFF6F4ED.toInt(), "paper")
        expectEqual(barColourFrom(0x0B131CL), 0xFF0B131C.toInt(), "a long")
        expectEqual(barColourFrom(0), 0xFF000000.toInt(), "black")
        expectEqual(barColourFrom(0xFFFFFF), 0xFFFFFFFF.toInt(), "white")
    }

    fun testAReportThatIsNotAColourIsRefused() {
        expectEqual(barColourFrom(null), null, "nothing")
        expectEqual(barColourFrom("0xF6F4ED"), null, "text")
        expectEqual(barColourFrom(-1), null, "negative")
        expectEqual(barColourFrom(0x1000000), null, "one past white")
        expectEqual(barColourFrom(0xFFF6F4EDL), null, "an alpha byte is not part of the report")
        expectEqual(barColourFrom(Long.MAX_VALUE), null, "huge")
    }

    fun testDarkIconsReadOnALightColourAndLightIconsOnADarkOne() {
        expect(lightBackground(0xFFF6F4ED.toInt()), "the light paper")
        expect(lightBackground(0xFFFFFFFF.toInt()), "white")
        expect(!lightBackground(0xFF0B131C.toInt()), "the dark paper")
        expect(!lightBackground(0xFF000000.toInt()), "black")
        // The weights: a pure green is bright, a pure blue is not.
        expect(lightBackground(0xFF00FF00.toInt()), "green")
        expect(!lightBackground(0xFF0000FF.toInt()), "blue")
        // The threshold sits at 127.5: 127 grey is dark, 128 grey is light.
        expect(!lightBackground(0xFF7F7F7F.toInt()), "127 grey")
        expect(lightBackground(0xFF808080.toInt()), "128 grey")
    }
}
