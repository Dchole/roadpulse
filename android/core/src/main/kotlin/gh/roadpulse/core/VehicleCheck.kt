package gh.roadpulse.core

/**
 * Does the vehicle the driver picked fit how the trip moves? Uses cornering ([LeanDetector])
 * and top speed. When they clearly disagree, [suggestion] says what it looks like instead, so
 * the app can ask the driver. The evidence also goes to the server with each batch.
 */
class VehicleCheck {
    val lean = LeanDetector()
    /** The driver answered the question: don't ask again this trip. */
    var driverConfirmed = false
    private val speeds = ArrayDeque<Pair<Long, Float>>()
    /** Highest speed held for 30 s, km/h. */
    var peakKmh = 0.0
        private set

    fun onAccel(timeNs: Long, x: Float, y: Float, z: Float) = lean.add(timeNs, x, y, z)

    /** Every GPS fix; [timeMs] monotonic. */
    fun onFix(timeMs: Long, speedMs: Float?, headingDeg: Float?) {
        lean.onFix(timeMs, speedMs, headingDeg)
        if (speedMs == null) return
        speeds.addLast(timeMs to speedMs)
        while (speeds.isNotEmpty() && speeds.first().first < timeMs - 30_000) speeds.removeFirst()
        if (timeMs - speeds.first().first >= 29_000) {
            peakKmh = maxOf(peakKmh, speeds.map { it.second }.average() * 3.6)
        }
    }

    /** What the trip looks like when it clearly isn't [selected]; null if it fits or unsure. */
    fun suggestion(selected: VehicleType): VehicleType? {
        if (driverConfirmed) return null
        if (selected == VehicleType.TRICYCLE && peakKmh > 70) return VehicleType.CAR
        val r = lean.ratioPct() ?: return null
        if (lean.turns < MIN_TURNS) return null
        if (r < 35 && selected != VehicleType.MOTORBIKE) return VehicleType.MOTORBIKE
        if (r > 65 && selected == VehicleType.MOTORBIKE) return VehicleType.CAR
        return null
    }

    /** For the batch: what has been measured so far (null if nothing). */
    fun proto(): roadpulse.v1.VehicleCheck? {
        if (lean.turns == 0 && !driverConfirmed) return null
        return roadpulse.v1.VehicleCheck(
            turns = lean.turns,
            lean_ratio_pct = lean.ratioPct() ?: 0,
            driver_confirmed = driverConfirmed,
        )
    }

    companion object {
        const val MIN_TURNS = 6
    }
}
