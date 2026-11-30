package com.romanzavada.cargodispatch.driver.core

import java.net.URLEncoder
import java.util.Locale

/** The navigator the driver chose in advance. */
enum class Navigator(val key: String) {
    SYSTEM("system"),
    GOOGLE("google"),
    WAZE("waze"),
    ;

    companion object {
        fun of(key: String?): Navigator = values().firstOrNull { it.key == key } ?: SYSTEM
    }
}

/** Links that hand a destination over to a navigation application. */
object NavigationLinks {
    /** `geo:` lets the driver choose any installed navigator. */
    fun geo(latitude: Double, longitude: Double, title: String): String {
        val position = position(latitude, longitude)
        val label = URLEncoder.encode(title, "UTF-8").replace("+", "%20")
        return "geo:$position?q=$position($label)"
    }

    /** Browser fallback, the same destination link the driver page uses. */
    fun web(latitude: Double, longitude: Double): String =
        "https://www.google.com/maps/dir/?api=1&destination=" +
            position(latitude, longitude).replace(",", "%2C")

    /** Opens Waze when it is installed, otherwise its page in the browser. */
    fun waze(latitude: Double, longitude: Double): String =
        "https://waze.com/ul?ll=" +
            position(latitude, longitude).replace(",", "%2C") +
            "&navigate=yes"

    /** The links to try in order; the browser form is the last resort. */
    fun links(navigator: Navigator, latitude: Double, longitude: Double, title: String): List<String> =
        when (navigator) {
            Navigator.SYSTEM -> listOf(geo(latitude, longitude, title), web(latitude, longitude))
            Navigator.GOOGLE -> listOf(web(latitude, longitude))
            Navigator.WAZE -> listOf(waze(latitude, longitude), web(latitude, longitude))
        }

    private fun position(latitude: Double, longitude: Double): String =
        String.format(Locale.ROOT, "%.7f,%.7f", latitude, longitude)
}
