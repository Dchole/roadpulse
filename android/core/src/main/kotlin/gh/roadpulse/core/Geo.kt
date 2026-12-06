package gh.roadpulse.core

import kotlin.math.asin
import kotlin.math.cos
import kotlin.math.sin
import kotlin.math.sqrt

/** One GPS reading, as the phone reports it. */
data class GpsFix(
    val timeMs: Long,
    val lat: Double,
    val lon: Double,
    /** Doppler speed from the GPS chip, m/s; null if the phone didn't give one. */
    val speedMs: Float? = null,
    /** Direction of travel, degrees 0-359; null if unknown. */
    val headingDeg: Float? = null,
    /** Horizontal accuracy, metres. */
    val accuracyM: Float,
    /** RMS vertical acceleration since the previous fix, m/s²; null if not measured. */
    val roughMs2: Float? = null,
    /** Footsteps heard since the previous fix; null if not checked. */
    val steps: Boolean? = null,
)

object Geo {
    private const val R = 6_371_008.8

    /** Great-circle distance in metres. */
    fun distanceM(lat1: Double, lon1: Double, lat2: Double, lon2: Double): Double {
        val p1 = Math.toRadians(lat1)
        val p2 = Math.toRadians(lat2)
        val dp = p2 - p1
        val dl = Math.toRadians(lon2 - lon1)
        val a = sin(dp / 2) * sin(dp / 2) + cos(p1) * cos(p2) * sin(dl / 2) * sin(dl / 2)
        return 2 * R * asin(sqrt(a.coerceIn(0.0, 1.0)))
    }

    fun distanceM(a: GpsFix, b: GpsFix) = distanceM(a.lat, a.lon, b.lat, b.lon)

    /** Ghana and a margin around it; the server rejects batches with no fix inside. */
    fun inGhana(lat: Double, lon: Double) = lat in 4.4..11.4 && lon in -3.6..1.5
}
