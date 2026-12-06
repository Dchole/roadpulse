package gh.roadpulse.core

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import org.junit.jupiter.api.condition.EnabledIfEnvironmentVariable
import org.junit.jupiter.api.io.TempDir
import java.io.File
import java.util.UUID

/** Sends a recorded trip to a real ingest server. Runs only with ROADPULSE_INGEST_URL set. */
@EnabledIfEnvironmentVariable(named = "ROADPULSE_INGEST_URL", matches = "https?://.+")
class IngestE2ETest {
    @Test
    fun `a trip is accepted by the ingest server`(@TempDir dir: File) {
        val url = System.getenv("ROADPULSE_INGEST_URL")
        val trace = System.getenv("ROADPULSE_TRACE")?.let(::File)
        val device = "e2e-" + UUID.randomUUID()
        val r = TripRecorder(device, VehicleType.CAR, "e2e", maxFixes = 120)
        val q = BatchQueue(dir)
        val fixes = trace?.let(::readTrace) ?: straightDrive(900, lat0 = 5.55, lon0 = -0.2, t0 = System.currentTimeMillis() - 900_000)
        fixes.forEach { f -> r.add(f).forEach(q::add) }
        r.finish().forEach(q::add)
        val n = q.size()
        assertTrue(n > 0)
        val store = object : TokenStore { override var token: String? = null }
        assertTrue(Uploader(url, device, store).drain(q), "upload failed")
        assertEquals(0, q.size())
        println("E2E device=$device trip=${r.tripId} batches=$n fixes=${r.sharedFixes} km=${"%.1f".format(r.distanceM / 1000)}")
    }

    /**
     * A taxi passenger's trip with sharing left on, labelled "car": rides on a motorbike (the lean
     * check says so) and walks three minutes in the middle with footsteps heard. The server
     * should drop the walk and keep the trip out of car stats. Needs ROADPULSE_TRACE.
     */
    @Test
    @EnabledIfEnvironmentVariable(named = "ROADPULSE_TRACE", matches = ".+")
    fun `a mislabelled trip with a walk in it is accepted`(@TempDir dir: File) {
        val url = System.getenv("ROADPULSE_INGEST_URL")
        val trace = readTrace(File(System.getenv("ROADPULSE_TRACE")))
        val shift = System.currentTimeMillis() - 1_800_000 - trace.first().timeMs
        val ride = trace.map { it.copy(timeMs = it.timeMs + shift, steps = false) }
        val half = ride.size / 2
        // Walk on along the same road at 1.3 m/s for 180 s, then ride on from where the walk ended.
        val dist = ride.runningFold(0.0) { _, _ -> 0.0 }.toMutableList()
        for (k in 1 until ride.size) dist[k] = dist[k - 1] + Geo.distanceM(ride[k - 1], ride[k])
        val walk = (1..180).map { s ->
            val d = dist[half] + s * 1.3
            val k = (half until ride.size - 1).first { dist[it + 1] >= d }
            val f = ((d - dist[k]) / (dist[k + 1] - dist[k])).coerceIn(0.0, 1.0)
            val a = ride[k]; val b = ride[k + 1]
            GpsFix(ride[half].timeMs + s * 1000L, a.lat + (b.lat - a.lat) * f, a.lon + (b.lon - a.lon) * f, 1.3f, a.headingDeg, 6f, null, steps = true)
        }
        val resume = (half until ride.size).first { dist[it] >= dist[half] + 180 * 1.3 }
        val after = ride.drop(resume).map { it.copy(timeMs = it.timeMs + 180_000 + (ride[half].timeMs - ride[resume].timeMs)) }
        val fixes = ride.take(half + 1) + walk + after

        val device = "e2e-" + UUID.randomUUID()
        val r = TripRecorder(device, VehicleType.CAR, "e2e", maxFixes = 60)
        r.vehicleCheck = roadpulse.v1.VehicleCheck(turns = 9, lean_ratio_pct = 14)
        val q = BatchQueue(dir)
        fixes.forEach { f -> r.add(f).forEach(q::add) }
        r.finish().forEach(q::add)
        val store = object : TokenStore { override var token: String? = null }
        assertTrue(Uploader(url, device, store).drain(q), "upload failed")
        println("E2E-QUALITY device=$device trip=${r.tripId} fixes=${r.sharedFixes} walk_from=${walk.first().timeMs} walk_to=${walk.last().timeMs}")
    }

    /** CSV lines: time_ms,lat,lon,speed_ms,heading,accuracy_m,rough_ms2 */
    private fun readTrace(f: File) = f.readLines().filter { it.isNotBlank() && !it.startsWith("#") }.map { l ->
        val p = l.split(',')
        GpsFix(p[0].toLong(), p[1].toDouble(), p[2].toDouble(), p[3].toFloatOrNull(), p[4].toFloatOrNull(), p[5].toFloat(), p.getOrNull(6)?.toFloatOrNull())
    }
}
