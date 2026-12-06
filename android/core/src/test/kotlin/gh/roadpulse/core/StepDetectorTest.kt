package gh.roadpulse.core

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Test
import kotlin.math.PI
import kotlin.math.cos
import kotlin.math.exp
import kotlin.math.sin
import kotlin.random.Random

class StepDetectorTest {
    /** [seconds] at 50 Hz with the phone tilted by [tiltDeg]; [vertical] gives the up-down shake at t (s). */
    private fun feed(seconds: Int, tiltDeg: Double, vertical: (Double) -> Double): StepDetector {
        val d = StepDetector()
        val tilt = tiltDeg * PI / 180
        repeat(seconds * 50) { i ->
            val t = i / 50.0
            val v = 9.81 + vertical(t)
            d.add(i * 20_000_000L, 0.2f, (sin(tilt) * v).toFloat(), (cos(tilt) * v).toFloat())
        }
        return d
    }

    @Test
    fun `walking is heard at any pace and phone angle`() {
        for (hz in listOf(1.6, 1.9, 2.4)) for (tilt in listOf(10.0, 60.0, 85.0)) {
            val rnd = Random(3)
            // Each step a sharp-ish bump, slightly irregular, plus noise.
            val d = feed(10, tilt) { t ->
                val ph = 2 * PI * hz * t
                2.0 * sin(ph) + 0.8 * sin(2 * ph + 0.5) + rnd.nextDouble(-0.6, 0.6)
            }
            assertEquals(true, d.walking(), "$hz Hz at $tilt°")
        }
    }

    @Test
    fun `road vibration and potholes are not footsteps`() {
        val rnd = Random(5)
        // Irregular road noise plus a suspension bounce after random bumps.
        val bumps = generateSequence(0.5) { it + rnd.nextDouble(0.6, 3.0) }.takeWhile { it < 12 }.toList()
        val d = feed(12, 40.0) { t ->
            var v = rnd.nextDouble(-1.5, 1.5)
            for (b in bumps) if (t >= b) v += 3.0 * exp(-(t - b) * 4) * sin(2 * PI * 1.4 * (t - b))
            v
        }
        assertEquals(false, d.walking())
    }

    @Test
    fun `a phone lying still is not walking, and too little data says nothing`() {
        assertEquals(false, feed(10, 0.0) { Random.nextDouble(-0.05, 0.05) }.walking())
        assertNull(feed(2, 0.0) { 0.0 }.walking())
    }
}
