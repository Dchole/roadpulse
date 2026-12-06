package gh.roadpulse.app

import gh.roadpulse.core.Activity
import gh.roadpulse.core.StopReason
import gh.roadpulse.core.VehicleType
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
    /** Why the last trip ended by itself, shown once on the screen. */
    val stopReason = MutableStateFlow<StopReason?>(null)
    /** The trip moves like this vehicle, not the one picked: ask the driver. */
    val vehicleQuestion = MutableStateFlow<VehicleType?>(null)
    /** Latest from activity recognition: when (elapsedRealtime ms) and what. */
    val activity = MutableStateFlow<Pair<Long, Activity>?>(null)
}
