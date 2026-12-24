package dev.reyin.reyin

import kotlin.test.assertEquals
import kotlin.test.Test

/**
 * The Rust side parses this text as a JSON device address, so the plugin must send exactly
 * that. The same literal is parsed by a Rust test in the glue crate.
 */
class SppDescriptorTest {
    @Test
    fun sendsJsonInTheFormTheDiscoveryUses() {
        assertEquals(
            """{"kind":"bt-classic","address":"bt:AA:BB:CC:DD:EE:FF"}""",
            sppDescriptorText("AA:BB:CC:DD:EE:FF"),
        )
    }
}
