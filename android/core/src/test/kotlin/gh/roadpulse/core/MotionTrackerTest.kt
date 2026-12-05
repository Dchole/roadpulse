package gh.roadpulse.core

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import kotlin.random.Random

class MotionTrackerTest {
    @Test
    fun `parked with GPS drift becomes stationary, driving off wakes it`() {
        val m = MotionTracker(stationaryAfterMs = 120_000)
        val drive = straightDrive(60)
        drive.forEach { assertTrue(m.update(it)) }
        val p = drive.last()
        val rnd = Random(3)
        // Parked 5 minutes, GPS wandering ±15 m and reporting small speeds.
        var t = p.timeMs
        var last = true
        repeat(300) {
            t += 1000
            last = m.update(p.copy(timeMs = t, lat = p.lat + rnd.nextDouble(-15.0, 15.0) / 111_195, speedMs = rnd.nextFloat(), accuracyM = 12f))
        }
        assertFalse(last)
        assertTrue(m.isStationary(t))
        assertEquals(300_000L, m.idleMs(t))
        // Drives off.
        assertTrue(m.update(p.copy(timeMs = t + 1000, speedMs = 8f)))
        assertEquals(0L, m.idleMs(t + 1000))
    }

    @Test
    fun `slow traffic without speed readings still counts as moving`() {
        val m = MotionTracker(stationaryAfterMs = 120_000)
        // 1 m/s crawl, no Doppler speed, for 10 minutes.
        val crawl = straightDrive(600, speedMs = 1.0).map { it.copy(speedMs = null) }
        assertTrue(crawl.all { m.update(it) })
    }
}
