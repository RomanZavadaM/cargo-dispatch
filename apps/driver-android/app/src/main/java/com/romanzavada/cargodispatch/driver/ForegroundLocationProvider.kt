package com.romanzavada.cargodispatch.driver

import android.Manifest
import android.annotation.SuppressLint
import android.content.Context
import android.content.pm.PackageManager
import android.location.Location
import android.location.LocationListener
import android.location.LocationManager
import android.os.Build
import android.os.Bundle
import android.os.Looper
import androidx.core.content.ContextCompat
import com.romanzavada.cargodispatch.driver.model.LocationUpdate

/**
 * The best enabled source of positions this application may use. GPS needs the
 * precise permission: with the approximate one alone the system throws.
 */
internal fun usableLocationProvider(context: Context, manager: LocationManager): String? {
    val precise = ContextCompat.checkSelfPermission(
        context,
        Manifest.permission.ACCESS_FINE_LOCATION,
    ) == PackageManager.PERMISSION_GRANTED
    return listOf(LocationManager.GPS_PROVIDER, LocationManager.NETWORK_PROVIDER)
        .filter { precise || it != LocationManager.GPS_PROVIDER }
        .firstOrNull { provider ->
            runCatching { manager.isProviderEnabled(provider) }.getOrDefault(false)
        }
}

class ForegroundLocationProvider(private val context: Context) {
    private val manager = context.getSystemService(LocationManager::class.java)

    @SuppressLint("MissingPermission")
    fun current(onResult: (Result<LocationUpdate>) -> Unit) {
        val provider = usableLocationProvider(context, manager)
        if (provider == null) {
            onResult(Result.failure(IllegalStateException("No enabled location provider")))
            return
        }

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            manager.getCurrentLocation(provider, null, Runnable::run) { location ->
                onResult(
                    location?.let { Result.success(it.toUpdate()) }
                        ?: Result.failure(IllegalStateException("Location unavailable")),
                )
            }
            return
        }

        @Suppress("DEPRECATION")
        manager.requestSingleUpdate(
            provider,
            object : LocationListener {
                override fun onLocationChanged(location: Location) {
                    onResult(Result.success(location.toUpdate()))
                }

                @Deprecated("Deprecated in Android")
                override fun onStatusChanged(provider: String?, status: Int, extras: Bundle?) = Unit

                override fun onProviderEnabled(provider: String) = Unit

                override fun onProviderDisabled(provider: String) {
                    onResult(Result.failure(IllegalStateException("Location provider disabled")))
                }
            },
            Looper.getMainLooper(),
        )
    }

    private fun Location.toUpdate(): LocationUpdate =
        LocationUpdate(
            latitude = latitude,
            longitude = longitude,
            accuracyM = if (hasAccuracy()) accuracy.toDouble() else null,
            observedAtUnixMs = time.takeIf { it > 0 } ?: System.currentTimeMillis(),
        )
}
