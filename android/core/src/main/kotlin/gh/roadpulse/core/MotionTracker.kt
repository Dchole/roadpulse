package gh.roadpulse.core

/**
 * Is the vehicle moving? Used to save battery while parked or stuck (slower GPS, accelerometer
 * off) and to end a trip automatically after a long stop.
 *
 * Moving means a GPS speed of at least [movingSpeedMs], or having moved more than the GPS can
 * be wrong by since the last time it was moving.
 */
class MotionTracker(
    private val stationaryAfterMs: Long = 120_000,
    private val movingSpeedMs: Float = 2.5f,
    private val minMoveM: Double = 60.0,
) {
    private var anchor: GpsFix? = null
    private var lastMoveMs = Long.MIN_VALUE

    /** Feed every fix (also inaccurate ones). Returns true while moving. */
    fun update(fix: GpsFix): Boolean {
        val a = anchor
        val moved = a == null ||
            (fix.speedMs ?: 0f) >= movingSpeedMs ||
            Geo.distanceM(a, fix) > maxOf(minMoveM, 2.0 * (fix.accuracyM + a.accuracyM))
        if (moved) {
            anchor = fix
            lastMoveMs = fix.timeMs
        }
        return !isStationary(fix.timeMs)
    }

    fun isStationary(nowMs: Long) = lastMoveMs != Long.MIN_VALUE && nowMs - lastMoveMs >= stationaryAfterMs

    /** How long since the vehicle last moved, ms (0 before the first fix). */
    fun idleMs(nowMs: Long) = if (lastMoveMs == Long.MIN_VALUE) 0 else (nowMs - lastMoveMs).coerceAtLeast(0)
}
