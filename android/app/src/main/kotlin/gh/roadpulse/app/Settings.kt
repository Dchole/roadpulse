package gh.roadpulse.app

import android.content.Context
import androidx.core.content.edit
import gh.roadpulse.core.BatchQueue
import gh.roadpulse.core.TokenStore
import gh.roadpulse.core.VehicleType
import java.io.File
import java.util.UUID

/** What the app remembers. Nothing here identifies the person: the id is random per install. */
class Settings(context: Context) : TokenStore {
    private val prefs = context.applicationContext.getSharedPreferences("roadpulse", Context.MODE_PRIVATE)

    /** Random id for this install, sent with trips so the server can tell phones apart. */
    val deviceId: String
        get() = prefs.getString("device_id", null) ?: newDeviceId()

    /** Start over as a new, unconnected phone: past trips can no longer be linked to future ones. */
    fun newDeviceId(): String = UUID.randomUUID().toString().also { id ->
        prefs.edit { putString("device_id", id); remove("token") }
    }

    override var token: String?
        get() = prefs.getString("token", null)
        set(v) = prefs.edit { putString("token", v) }

    var consented: Boolean
        get() = prefs.getBoolean("consented", false)
        set(v) = prefs.edit { putBoolean("consented", v) }

    var vehicle: VehicleType
        get() = prefs.getString("vehicle", null)?.let { runCatching { VehicleType.valueOf(it) }.getOrNull() } ?: VehicleType.CAR
        set(v) = prefs.edit { putString("vehicle", v.name) }

    var wifiOnly: Boolean
        get() = prefs.getBoolean("wifi_only", false)
        set(v) = prefs.edit { putBoolean("wifi_only", v) }

    /** End the trip by itself after this long parked. */
    var autoStop: Boolean
        get() = prefs.getBoolean("auto_stop", true)
        set(v) = prefs.edit { putBoolean("auto_stop", v) }

    /** Ingest server; only changeable in debug builds. */
    var serverUrl: String
        get() = (if (BuildConfig.DEBUG) prefs.getString("server_url", null) else null) ?: BuildConfig.INGEST_URL
        set(v) = prefs.edit { putString("server_url", v.trim().ifEmpty { null }) }

    val tripsShared: Int get() = prefs.getInt("trips", 0)
    val kmShared: Double get() = prefs.getFloat("km", 0f).toDouble()

    fun addTrip(km: Double) = prefs.edit {
        putInt("trips", tripsShared + 1)
        putFloat("km", (kmShared + km).toFloat())
    }

    companion object {
        const val AUTO_STOP_MS = 10 * 60_000L
        fun queue(context: Context) = BatchQueue(File(context.filesDir, "queue"))
    }
}
