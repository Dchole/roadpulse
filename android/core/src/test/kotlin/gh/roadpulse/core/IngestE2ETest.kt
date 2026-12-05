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

    /** CSV lines: time_ms,lat,lon,speed_ms,heading,accuracy_m,rough_ms2 */
    private fun readTrace(f: File) = f.readLines().filter { it.isNotBlank() && !it.startsWith("#") }.map { l ->
        val p = l.split(',')
        GpsFix(p[0].toLong(), p[1].toDouble(), p[2].toDouble(), p[3].toFloatOrNull(), p[4].toFloatOrNull(), p[5].toFloat(), p.getOrNull(6)?.toFloatOrNull())
    }
}
