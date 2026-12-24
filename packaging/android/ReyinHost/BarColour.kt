// The parts of the system bars' colouring (`SystemBars` in `Host.kt`) that need no Android object,
// so the plain JVM tests in `packaging/android/host-tests` drive them: which numbers from the page
// are accepted as a colour, and whether the bar icons should be dark or light on it.
package net.reyin.host

/// Dark icons read on a colour brighter than this (the weighted brightness, 0 to 255; the weights
/// are the usual ones for red, green and blue).
const val LIGHT_BACKGROUND_ABOVE = 127.5

/// The page's colour report, as one number (red, green and blue in the low three bytes), made into
/// an opaque colour. A report that is missing, is not a number, or is outside `0..0xFFFFFF` is
/// refused, so the bars keep what they have.
fun barColourFrom(report: Any?): Int? {
    val number = (report as? Number)?.toLong() ?: return null
    if (number !in 0..0xFFFFFF) return null
    return 0xFF000000.toInt() or number.toInt()
}

/// Whether the icons on this opaque colour should be dark (the colour is light).
fun lightBackground(colour: Int): Boolean {
    val red = (colour shr 16) and 0xFF
    val green = (colour shr 8) and 0xFF
    val blue = colour and 0xFF
    return 0.299 * red + 0.587 * green + 0.114 * blue > LIGHT_BACKGROUND_ABOVE
}
