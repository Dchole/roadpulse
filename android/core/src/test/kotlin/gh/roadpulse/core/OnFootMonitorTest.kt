package gh.roadpulse.core

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Test

class OnFootMonitorTest {
    private fun run(seconds: Int, speed: Float?, steps: Boolean?, activity: Activity?): StopReason? {
        val m = OnFootMonitor()
        var r: StopReason? = null
        for (s in 0..seconds) r = m.update(s * 1000L, speed, steps, activity)
        return r
    }

    @Test
    fun `a minute of footsteps at walking speed stops the trip`() {
        assertNull(run(40, 1.3f, true, null), "not a full minute yet")
        assertEquals(StopReason.WALKING, run(65, 1.3f, true, null))
        assertEquals(StopReason.WALKING, run(65, 1.3f, null, Activity.FOOT))
    }

    @Test
    fun `cycling is recognised from activity recognition`() {
        assertEquals(StopReason.CYCLING, run(65, 4.5f, false, Activity.BICYCLE))
        assertNull(run(65, 12f, false, Activity.BICYCLE), "too fast for a bicycle")
    }

    @Test
    fun `sitting in traffic is not walking`() {
        assertNull(run(120, 1.0f, false, null))
        // Phone shaken in a slow vehicle, but activity recognition says vehicle.
        assertNull(run(120, 1.0f, true, Activity.VEHICLE))
        // Moving too fast to be on foot.
        assertNull(run(120, 8f, true, null))
    }

    @Test
    fun `a short walk inside the minute does not count`() {
        val m = OnFootMonitor()
        var r: StopReason? = null
        for (s in 0..90) r = r ?: m.update(s * 1000L, if (s < 50) 10f else 1.2f, s >= 50, null)
        assertNull(r)
    }
}
