package com.romanzavada.cargodispatch.driver

import android.content.Context
import com.romanzavada.cargodispatch.driver.core.Navigator

/** The chosen navigator, kept apart from the trip session so that disconnecting leaves it. */
object NavigatorPreference {
    private const val NAME = "cargo-dispatch-settings"
    private const val KEY = "navigator"

    fun load(context: Context): Navigator =
        Navigator.of(context.getSharedPreferences(NAME, Context.MODE_PRIVATE).getString(KEY, null))

    fun save(context: Context, navigator: Navigator) {
        context.getSharedPreferences(NAME, Context.MODE_PRIVATE)
            .edit()
            .putString(KEY, navigator.key)
            .apply()
    }
}
