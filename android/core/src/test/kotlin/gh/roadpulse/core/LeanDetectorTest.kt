package gh.roadpulse.core

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import kotlin.math.PI
import kotlin.math.cos
import kotlin.math.sin
import kotlin.math.sqrt
import kotlin.random.Random

class LeanDetectorTest {
    /** Rotates vehicle axes (x right, y forward, z up) into phone axes. */
    private fun phone(v: DoubleArray, tiltDeg: Double, yawDeg: Double): FloatArray {
        val a = tiltDeg * PI / 180
        val b = yawDeg * PI / 180
        // Yaw about z, then tilt about x.
        val x1 = cos(b) * v[0] - sin(b) * v[1]
        val y1 = sin(b) * v[0] + cos(b) * v[1]
        val z1 = v[2]
        return floatArrayOf(x1.toFloat(), (cos(a) * y1 - sin(a) * z1).toFloat(), (sin(a) * y1 + cos(a) * z1).toFloat())
    }

    /**
     * A drive at 10 m/s: 20 s straight, then [turns] turns of 7 s each at 0.2 rad/s (2 m/s²
     * centripetal), 15 s straight between them, alternating left and right.
     */
    private fun drive(check: VehicleCheck, leans: Boolean, turns: Int, tilt: Double = 50.0, yaw: Double = 20.0) {
        val rnd = Random(7)
        val g = 9.81
        val speed = 10f
        var heading = 90.0
        var tMs = 0L
        val plan = buildList {
            add(20 to 0.0)
            repeat(turns) { add(7 to if (it % 2 == 0) 0.2 else -0.2); add(15 to 0.0) }
        }
        for ((secs, omega) in plan) repeat(secs) {
            repeat(50) {
                val ac = speed * omega
                val f = if (leans) doubleArrayOf(0.0, 0.0, sqrt(g * g + ac * ac)) else doubleArrayOf(ac, 0.0, g)
                for (i in 0..2) f[i] += rnd.nextDouble(-0.7, 0.7)
                val p = phone(f, tilt, yaw)
                check.onAccel(tMs * 1_000_000, p[0], p[1], p[2])
                tMs += 20
                heading += omega * 0.02 * 180 / PI
            }
            check.onFix(tMs, speed + rnd.nextDouble(-0.1, 0.1).toFloat(), (((heading % 360) + 360) % 360).toFloat())
        }
    }

    @Test
    fun `cars feel turns sideways, motorbikes don't`() {
        for ((tilt, yaw) in listOf(50.0 to 20.0, 85.0 to 0.0, 10.0 to 120.0)) {
            val car = VehicleCheck().also { drive(it, leans = false, turns = 7, tilt, yaw) }
            val bike = VehicleCheck().also { drive(it, leans = true, turns = 7, tilt, yaw) }
            assertEquals(7, car.lean.turns, "car turns at $tilt/$yaw")
            assertEquals(7, bike.lean.turns, "bike turns at $tilt/$yaw")
            assertTrue(car.lean.ratioPct()!! > 65, "car ${car.lean.ratioPct()} at $tilt/$yaw")
            assertTrue(bike.lean.ratioPct()!! < 35, "bike ${bike.lean.ratioPct()} at $tilt/$yaw")
        }
    }

    @Test
    fun `the app suggests a correction only with enough turns`() {
        val bike = VehicleCheck().also { drive(it, leans = true, turns = 7) }
        assertEquals(VehicleType.MOTORBIKE, bike.suggestion(VehicleType.CAR))
        assertNull(bike.suggestion(VehicleType.MOTORBIKE))
        val car = VehicleCheck().also { drive(it, leans = false, turns = 7) }
        assertEquals(VehicleType.CAR, car.suggestion(VehicleType.MOTORBIKE))
        assertNull(car.suggestion(VehicleType.VAN_TRUCK))
        val few = VehicleCheck().also { drive(it, leans = true, turns = 3) }
        assertNull(few.suggestion(VehicleType.CAR))
        bike.driverConfirmed = true
        assertNull(bike.suggestion(VehicleType.CAR), "the driver already answered")
        assertEquals(true, bike.proto()!!.driver_confirmed)
        assertEquals(7, bike.proto()!!.turns)
    }

    @Test
    fun `a tricycle doesn't do 80 km per hour`() {
        val c = VehicleCheck()
        for (s in 0..40) c.onFix(s * 1000L, 22.5f, 0f)
        assertEquals(VehicleType.CAR, c.suggestion(VehicleType.TRICYCLE))
        assertNull(c.suggestion(VehicleType.CAR))
    }
}
