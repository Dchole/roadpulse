package gh.roadpulse.core

/** Why a trip ended by itself. */
enum class StopReason { PARKED, WALKING, CYCLING }

/** What the phone's activity recognition thinks (Google Play Services), if available. */
enum class Activity { VEHICLE, FOOT, BICYCLE, STILL, UNKNOWN }

/**
 * Notices that the person has left the vehicle and is walking (or cycling) with sharing still
 * on, e.g. after a taxi ride. Decides over the last [windowMs]:
 * - walking: footsteps heard (or activity recognition says on foot) for at least 70% of it,
 *   and never faster than a run;
 * - cycling: activity recognition says bicycle for at least 80% of it, below 32 km/h.
 * If activity recognition says "in a vehicle" for half of it, neither.
 */
class OnFootMonitor(private val windowMs: Long = 60_000) {
    private data class Sample(val t: Long, val speed: Float?, val steps: Boolean?, val activity: Activity?)

    private val recent = ArrayDeque<Sample>()

    fun update(timeMs: Long, speedMs: Float?, steps: Boolean?, activity: Activity?): StopReason? {
        recent.addLast(Sample(timeMs, speedMs, steps, activity))
        while (recent.isNotEmpty() && recent.first().t < timeMs - windowMs) recent.removeFirst()
        if (recent.size < 5 || timeMs - recent.first().t < windowMs * 0.9) return null
        val n = recent.size.toDouble()
        if (recent.count { it.activity == Activity.VEHICLE } >= n * 0.5) return null
        val maxSpeed = recent.maxOf { it.speed ?: 0f }
        val foot = recent.count { it.steps == true || it.activity == Activity.FOOT }
        if (foot >= n * 0.7 && maxSpeed < 4.0f) return StopReason.WALKING
        val bike = recent.count { it.activity == Activity.BICYCLE }
        if (bike >= n * 0.8 && maxSpeed < 9.0f) return StopReason.CYCLING
        return null
    }

    fun reset() = recent.clear()
}
