package dev.reyin.reyin

import kotlin.test.assertEquals
import kotlin.test.Test

/**
 * The Rust side parses this text as a JSON device address, so the plugin must send
 * exactly that. The same literal is parsed by a Rust test in the glue crate.
 */
class UsbDescriptorTest {
    @Test
    fun sendsJsonInTheFormTheDiscoveryUses() {
        assertEquals(
            """{"kind":"usb","address":"usb:0a5f:0181:SN%3A1"}""",
            usbDescriptorText(0x0a5f, 0x0181, "SN:1"),
        )
    }

    @Test
    fun noSerialEndsAfterTheProductId() {
        assertEquals(
            """{"kind":"usb","address":"usb:0922:0020"}""",
            usbDescriptorText(0x0922, 0x0020, null),
        )
    }

    @Test
    fun aSerialCannotBreakOutOfTheJsonText() {
        val text = usbDescriptorText(1, 2, "a\"b\\c d")
        assertEquals("""{"kind":"usb","address":"usb:0001:0002:a%22b%5Cc%20d"}""", text)
    }
}
