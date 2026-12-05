package gh.roadpulse.app

import kotlinx.coroutines.flow.MutableStateFlow

/** What the trip service is doing, for the screen and the notification. */
data class TripState(
    val recording: Boolean = false,
    val startedAtMs: Long = 0,
    val distanceM: Double = 0.0,
    val sharedM: Double = 0.0,
    val speedKmh: Float? = null,
    val accuracyM: Float? = null,
    val lastFixAtMs: Long = 0,
    /** Parked or stuck for a while: GPS slowed down to save battery. */
    val stationary: Boolean = false,
)

object Status {
    val trip = MutableStateFlow(TripState())
    /** Batches waiting to upload. */
    val queued = MutableStateFlow(0)
    /** Set when a trip ended by itself, shown once on the screen. */
    val autoStopped = MutableStateFlow(false)
}
