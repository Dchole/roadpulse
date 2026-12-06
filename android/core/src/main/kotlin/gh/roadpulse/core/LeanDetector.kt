package gh.roadpulse.core

import kotlin.math.PI
import kotlin.math.abs
import kotlin.math.acos
import kotlin.math.sqrt

/**
 * Tells motorbikes from cars by how a turn feels to the phone.
 *
 * In a car (also a tricycle or truck) the vehicle stays level, so a turn pushes everything
 * sideways: the phone feels a sideways force equal to the turn's centripetal acceleration
 * (speed × turn rate, both known from GPS). A motorbike leans into the turn so that the force
 * stays aligned with the bike: the phone, carried by the rider or fixed to the bike, feels
 * almost nothing sideways.
 *
 * "Sideways" is measured against the phone's own "up" while driving straight at a steady speed,
 * so it works however the phone is held, as long as it doesn't move around. If it does (picked
 * up, slid), "up" is learned again.
 *
 * For each turn taken at a steady speed with enough centripetal acceleration for at least 3 s,
 * records sideways force / centripetal acceleration: ~1 for cars, ~0 for motorbikes.
 */
class LeanDetector {
    // Smoothed specific force in phone axes (time constant 0.5 s).
    private var fx = 0.0
    private var fy = 0.0
    private var fz = 0.0
    private var lastNs = 0L
    private var forceReady = false

    // Learned "up" in phone axes, and how many seconds of straight driving it's based on.
    private var ux = 0.0
    private var uy = 0.0
    private var uz = 0.0
    private var upS = 0.0

    private var prev: Triple<Long, Float, Float>? = null // time ms, speed, heading
    private var segMs = 0L
    private var segLat = 0.0
    private var segAc = 0.0
    private val ratios = ArrayList<Double>()

    /** Raw accelerometer sample (m/s², device axes, gravity included). */
    fun add(timeNs: Long, x: Float, y: Float, z: Float) {
        if (!forceReady) {
            fx = x.toDouble(); fy = y.toDouble(); fz = z.toDouble()
            lastNs = timeNs
            forceReady = true
            return
        }
        val dt = ((timeNs - lastNs) / 1e9).coerceIn(0.0, 0.5)
        lastNs = timeNs
        val a = dt / (0.5 + dt)
        fx += a * (x - fx); fy += a * (y - fy); fz += a * (z - fz)
    }

    /** A GPS fix (1 per second works best). [timeMs] must be monotonic. */
    fun onFix(timeMs: Long, speedMs: Float?, headingDeg: Float?) {
        val p = prev
        if (speedMs == null || headingDeg == null || speedMs < 4f) {
            endTurn()
            prev = null
            return
        }
        prev = Triple(timeMs, speedMs, headingDeg)
        if (p == null || !forceReady) return
        val dt = (timeMs - p.first) / 1000.0
        if (dt < 0.5 || dt > 3.0) { endTurn(); return }
        var dh = (headingDeg - p.third).toDouble()
        while (dh > 180) dh -= 360
        while (dh < -180) dh += 360
        val omega = dh * PI / 180 / dt
        val dv = (speedMs - p.second) / dt
        val ac = abs((speedMs + p.second) / 2.0 * omega)
        val fm = sqrt(fx * fx + fy * fy + fz * fz)
        if (fm < 5.0) return

        if (abs(omega) < 0.035 && abs(dv) < 0.3) {
            // Straight and steady: the force is "up". Learn it (time constant ~20 s).
            if (upS > 5.0 && angleDeg(fx / fm, fy / fm, fz / fm) > 25.0) upS = 0.0 // phone moved
            if (upS == 0.0) {
                ux = fx / fm; uy = fy / fm; uz = fz / fm
            } else {
                val k = dt / (20.0 + dt)
                ux += k * (fx / fm - ux); uy += k * (fy / fm - uy); uz += k * (fz / fm - uz)
                val un = sqrt(ux * ux + uy * uy + uz * uz)
                ux /= un; uy /= un; uz /= un
            }
            upS += dt
            endTurn()
            return
        }
        if (upS >= 10.0 && ac >= 1.5 && abs(dv) <= 1.0) {
            val along = fx * ux + fy * uy + fz * uz
            val sx = fx - along * ux
            val sy = fy - along * uy
            val sz = fz - along * uz
            segLat += sqrt(sx * sx + sy * sy + sz * sz) * dt
            segAc += ac * dt
            segMs += (dt * 1000).toLong()
        } else {
            endTurn()
        }
    }

    private fun angleDeg(x: Double, y: Double, z: Double) =
        acos((x * ux + y * uy + z * uz).coerceIn(-1.0, 1.0)) * 180 / PI

    private fun endTurn() {
        if (segMs >= 3000 && segAc > 0) ratios.add(segLat / segAc)
        segMs = 0; segLat = 0.0; segAc = 0.0
    }

    /** Turns measured so far. */
    val turns: Int get() = ratios.size

    /** Median sideways force / centripetal acceleration over the turns, in percent. */
    fun ratioPct(): Int? {
        if (ratios.isEmpty()) return null
        val s = ratios.sorted()
        val m = if (s.size % 2 == 1) s[s.size / 2] else (s[s.size / 2 - 1] + s[s.size / 2]) / 2
        return (m * 100).toInt().coerceIn(0, 300)
    }
}
