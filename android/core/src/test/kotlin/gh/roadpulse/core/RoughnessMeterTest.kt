package gh.roadpulse.core

import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import kotlin.math.PI
import kotlin.math.cos
import kotlin.math.sin
import kotlin.random.Random

class RoughnessMeterTest {
    /** 10 s at 50 Hz with the phone tilted, vertical shaking of the given RMS. */
    private fun feed(m: RoughnessMeter, shakeRms: Double, tiltDeg: Double, seed: Int = 1): Float? {
        val rnd = Random(seed)
        val tilt = tiltDeg * PI / 180
        // Gravity points along the tilted phone's axes.
        val ux = 0.0; val uy = sin(tilt); val uz = cos(tilt)
        repeat(500) { i ->
            val v = 9.81 + rnd.nextDouble(-1.0, 1.0) * shakeRms * 1.732
            // Some sideways noise that should not count.
            val side = rnd.nextDouble(-0.3, 0.3)
            m.add(i * 20_000_000L, (ux * v + side).toFloat(), (uy * v).toFloat(), (uz * v).toFloat())
        }
        return m.takeRms()
    }

    @Test
    fun `smooth road reads low, rough road reads high, whatever the phone angle`() {
        for (tilt in listOf(0.0, 35.0, 70.0)) {
            val smooth = feed(RoughnessMeter(), 0.2, tilt)!!
            val rough = feed(RoughnessMeter(), 2.5, tilt)!!
            assertTrue(smooth < 0.4, "smooth $smooth at $tilt°")
            assertTrue(rough in 1.8..3.2, "rough $rough at $tilt°")
        }
    }

    @Test
    fun `too few samples gives no reading`() {
        val m = RoughnessMeter()
        repeat(5) { m.add(it * 20_000_000L, 0f, 0f, 9.81f) }
        assertNull(m.takeRms())
    }
}
