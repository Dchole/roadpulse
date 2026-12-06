package gh.roadpulse.core

import kotlin.math.max
import kotlin.math.roundToInt
import kotlin.math.sqrt

/**
 * Hears footsteps in the accelerometer: walking shakes the phone up and down in a steady
 * rhythm of about 1.5 to 3 steps a second, wherever it is carried. Road vibration in a vehicle
 * is irregular, so it has no such rhythm.
 *
 * Keeps the last [windowS] seconds of vertical acceleration (gravity removed, "up" tracked as
 * in [RoughnessMeter]), resamples it evenly and looks for a strong repeat (autocorrelation) at
 * a step period of 0.33-0.8 s.
 */
class StepDetector(
    private val windowS: Double = 6.0,
    private val rateHz: Double = 25.0,
) {
    private var gx = 0.0
    private var gy = 0.0
    private var gz = 0.0
    private var lastNs = 0L
    private var started = false
    private val samples = ArrayDeque<Pair<Long, Double>>() // time ns, vertical m/s²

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
        val a = dt / (1.0 + dt)
        gx += a * (x - gx); gy += a * (y - gy); gz += a * (z - gz)
        val g = sqrt(gx * gx + gy * gy + gz * gz)
        if (g < 5.0) return
        samples.addLast(timeNs to (x * gx + y * gy + z * gz) / g - g)
        val keepFrom = timeNs - (windowS * 1.2 * 1e9).toLong()
        while (samples.isNotEmpty() && samples.first().first < keepFrom) samples.removeFirst()
    }

    /** Footsteps in the last few seconds? Null if there isn't enough data to tell. */
    fun walking(): Boolean? {
        if (samples.size < 2) return null
        val end = samples.last().first
        val start = end - (windowS * 1e9).toLong()
        if (samples.first().first > start + (0.2 * windowS * 1e9).toLong()) return null
        // Even samples: average of the raw samples in each 1/rateHz slot (also smooths
        // vibration faster than footsteps), gaps filled from the previous slot.
        val n = (windowS * rateHz).roundToInt()
        val slotNs = 1e9 / rateHz
        val sum = DoubleArray(n)
        val cnt = IntArray(n)
        for ((t, v) in samples) {
            if (t < start) continue
            val i = ((t - start) / slotNs).toInt().coerceIn(0, n - 1)
            sum[i] += v; cnt[i]++
        }
        val sig = DoubleArray(n)
        var prev = 0.0
        var filled = 0
        for (i in 0 until n) {
            if (cnt[i] > 0) { prev = sum[i] / cnt[i]; filled++ }
            sig[i] = prev
        }
        if (filled < n * 0.6) return null
        val mean = sig.average()
        for (i in sig.indices) sig[i] -= mean
        val energy = sig.sumOf { it * it }
        val rms = sqrt(energy / n)
        if (rms < MIN_RMS) return false
        var best = 0.0
        for (lag in (0.33 * rateHz).roundToInt()..(0.8 * rateHz).roundToInt()) {
            var c = 0.0
            for (i in 0 until n - lag) c += sig[i] * sig[i + lag]
            best = max(best, c / energy * n / (n - lag))
        }
        return best >= MIN_REPEAT
    }

    fun reset() {
        started = false
        samples.clear()
    }

    companion object {
        /** Walking shakes a carried phone by 1-3 m/s² RMS; below this it's sitting still. */
        const val MIN_RMS = 0.6
        /** How strongly the motion must repeat at the step period (1 = perfectly). */
        const val MIN_REPEAT = 0.4
    }
}
