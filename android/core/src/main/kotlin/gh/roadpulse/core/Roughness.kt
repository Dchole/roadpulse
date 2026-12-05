package gh.roadpulse.core

import kotlin.math.sqrt

/**
 * How rough the road feels, from the accelerometer: RMS of vertical acceleration with gravity
 * removed, between two GPS fixes.
 *
 * The phone can sit at any angle (cup holder, dashboard, pocket), so "vertical" is the direction
 * of gravity, tracked with a slow low-pass filter of the raw accelerometer. Each sample's
 * component along gravity, minus gravity itself, is the up-and-down shaking the road causes.
 * A second filter removes slow changes (braking on a slope, turning) that aren't road surface.
 */
class RoughnessMeter(
    /** Time constant of the gravity estimate, seconds. */
    private val gravityTauS: Double = 1.0,
) {
    private var gx = 0.0
    private var gy = 0.0
    private var gz = 0.0
    private var lastNs = 0L
    private var started = false
    private var lowPassVertical = 0.0
    private var sumSq = 0.0
    private var n = 0

    /** Raw accelerometer sample (m/s², device axes, gravity included). */
    fun add(timeNs: Long, x: Float, y: Float, z: Float) {
        if (!started) {
            gx = x.toDouble(); gy = y.toDouble(); gz = z.toDouble()
            lastNs = timeNs
            started = true
            return
        }
        val dt = ((timeNs - lastNs) / 1e9).coerceIn(0.0, 0.5)
        lastNs = timeNs
        if (dt <= 0.0) return
        val a = dt / (gravityTauS + dt)
        gx += a * (x - gx); gy += a * (y - gy); gz += a * (z - gz)
        val g = sqrt(gx * gx + gy * gy + gz * gz)
        if (g < 5.0) return // free fall or bad sensor: skip
        val vertical = (x * gx + y * gy + z * gz) / g - g
        // Remove what's left of slow changes (0.3 s time constant): keeps bumps and potholes.
        val b = dt / (0.3 + dt)
        lowPassVertical += b * (vertical - lowPassVertical)
        val shake = vertical - lowPassVertical
        sumSq += shake * shake
        n++
    }

    /** RMS since the last call, m/s², or null with too few samples; then starts a new window. */
    fun takeRms(minSamples: Int = 10): Float? {
        val r = if (n >= minSamples) sqrt(sumSq / n).toFloat() else null
        sumSq = 0.0
        n = 0
        return r
    }

    /** Forget everything, e.g. after the sensor was paused. */
    fun reset() {
        started = false
        lowPassVertical = 0.0
        sumSq = 0.0
        n = 0
    }
}
