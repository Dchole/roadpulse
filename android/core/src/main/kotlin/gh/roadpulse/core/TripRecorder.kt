package gh.roadpulse.core

import roadpulse.v1.Fix
import roadpulse.v1.TelemetryBatch
import roadpulse.v1.Vehicle
import java.util.UUID
import kotlin.math.roundToInt
import kotlin.math.roundToLong

/** Vehicle types the app offers; values match the server's protobuf enum. */
enum class VehicleType(val proto: Vehicle) {
    CAR(Vehicle.VEHICLE_CAR),
    MOTORBIKE(Vehicle.VEHICLE_MOTORBIKE),
    TRICYCLE(Vehicle.VEHICLE_TRICYCLE),
    VAN_TRUCK(Vehicle.VEHICLE_VAN_TRUCK),
}

/**
 * One shared trip: takes GPS fixes, applies the privacy trim, and cuts what's left into
 * protobuf batches ready to upload (every [maxFixes] fixes or [maxAgeMs] of driving).
 *
 * Fixes wait [sendDelayMs] on the phone before they go into a batch. When the trip ends, any
 * still waiting within [privacyRadiusM] of where it ended are dropped: the road may curve back
 * toward fixes the trimmer already released, and this covers the last few minutes of driving.
 */
class TripRecorder(
    private val deviceId: String,
    /** Can change during the trip (the driver corrected it); every batch not yet made carries the new one. */
    var vehicle: VehicleType,
    private val appVersion: String,
    val tripId: String = UUID.randomUUID().toString(),
    private val maxFixes: Int = 300,
    private val maxAgeMs: Long = 60_000,
    /** Fixes less accurate than this are not used. */
    private val maxAccuracyM: Float = 50f,
    /** Nothing within this distance of the trip's start or end is sent. */
    private val privacyRadiusM: Double = 300.0,
    private val sendDelayMs: Long = 120_000,
) {
    private val trimmer = PrivacyTrimmer(privacyRadiusM)
    private val pending = ArrayList<GpsFix>()
    private var seq = 0
    private var lastTimeMs = Long.MIN_VALUE
    private var last: GpsFix? = null

    /** Distance driven so far, metres (all of it, including the parts kept on the phone). */
    var distanceM = 0.0
        private set
    /** Fixes sent or queued to send. */
    var sharedFixes = 0
        private set
    /** Length of the driving that was shared, metres. */
    var sharedDistanceM = 0.0
        private set
    private var lastShared: GpsFix? = null
    /** Vehicle evidence to send with the next batches. */
    var vehicleCheck: roadpulse.v1.VehicleCheck? = null

    /** Add a GPS fix; returns encoded batches that are ready to upload (usually none). */
    fun add(fix: GpsFix): List<EncodedBatch> {
        if (fix.timeMs <= lastTimeMs || fix.accuracyM > maxAccuracyM || !fix.lat.isFinite() || !fix.lon.isFinite()) {
            return emptyList()
        }
        lastTimeMs = fix.timeMs
        last?.let { distanceM += Geo.distanceM(it, fix) }
        last = fix
        val out = ArrayList<EncodedBatch>()
        pending.addAll(trimmer.add(fix))
        // Batch the fixes that have waited long enough, a full batch at a time: maxFixes of
        // them, or as many as span maxAgeMs.
        val cutoff = fix.timeMs - sendDelayMs
        while (pending.isNotEmpty()) {
            val ready = pending.indexOfFirst { it.timeMs > cutoff }.let { if (it < 0) pending.size else it }
            val first = pending[0].timeMs
            val spanEnd = pending.indexOfFirst { it.timeMs - first >= maxAgeMs }
            when {
                ready >= maxFixes -> out.add(flush(maxFixes, tripEnd = false))
                spanEnd in 1 until ready -> out.add(flush(spanEnd, tripEnd = false))
                else -> break
            }
        }
        return out
    }

    /**
     * The driver stopped sharing. The last stretch stays on the phone; returns the remaining
     * batches, the last of which tells the server the trip is over (none if nothing was shared).
     */
    fun finish(): List<EncodedBatch> {
        trimmer.finish()
        // The road may have curved back toward fixes released earlier; those not yet sent
        // (the last batch, up to [maxAgeMs] of driving) are dropped if they are near the end.
        last?.let { end -> pending.removeAll { Geo.distanceM(it, end) < privacyRadiusM } }
        if (seq == 0 && pending.isEmpty()) return emptyList()
        val out = ArrayList<EncodedBatch>()
        while (pending.size > maxFixes) out.add(flush(maxFixes, tripEnd = false))
        out.add(flush(pending.size, tripEnd = true))
        return out
    }

    private fun flush(n: Int, tripEnd: Boolean): EncodedBatch {
        val fixes = pending.subList(0, n).toList()
        pending.subList(0, n).clear()
        sharedFixes += fixes.size
        for (f in fixes) {
            lastShared?.let { sharedDistanceM += Geo.distanceM(it, f) }
            lastShared = f
        }
        val batch = encode(fixes, tripEnd)
        return EncodedBatch(tripId, seq++, batch.encode())
    }

    private fun encode(fixes: List<GpsFix>, tripEnd: Boolean): TelemetryBatch {
        val base = fixes.firstOrNull()?.timeMs ?: 0L
        var pLat = 0L
        var pLon = 0L
        val out = fixes.map { f ->
            val lat = (f.lat * 1e7).roundToLong()
            val lon = (f.lon * 1e7).roundToLong()
            Fix(
                dt_ms = (f.timeMs - base).toInt(),
                lat_e7 = (lat - pLat).toInt(),
                lon_e7 = (lon - pLon).toInt(),
                speed_cms = f.speedMs?.let { (it * 100).roundToInt().coerceAtLeast(1) } ?: 0,
                heading_deg = f.headingDeg?.let { ((it.roundToInt() % 360) + 360) % 360 } ?: 0,
                accuracy_dm = (f.accuracyM * 10).roundToInt().coerceAtLeast(0),
                rough_mms2 = f.roughMs2?.let { (it * 1000).roundToInt().coerceAtLeast(1) } ?: 0,
                flags = when (f.steps) {
                    null -> 0
                    false -> FLAG_STEPS_CHECKED
                    true -> FLAG_STEPS_CHECKED or FLAG_STEPS
                },
            ).also { pLat = lat; pLon = lon }
        }
        return TelemetryBatch(
            device_id = deviceId,
            trip_id = tripId,
            seq = seq,
            trip_end = tripEnd,
            base_time_ms = base,
            fixes = out,
            app_version = appVersion,
            vehicle = vehicle.proto,
            trimmed_on_device = true,
            vehicle_check = vehicleCheck,
        )
    }

    companion object {
        const val FLAG_STEPS_CHECKED = 1
        const val FLAG_STEPS = 2
    }
}

/** A batch ready to upload. [seq] orders batches within a trip; the server drops duplicates. */
class EncodedBatch(val tripId: String, val seq: Int, val bytes: ByteArray)
