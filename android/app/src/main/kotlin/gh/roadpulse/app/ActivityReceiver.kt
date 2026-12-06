package gh.roadpulse.app

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.os.SystemClock
import com.google.android.gms.location.ActivityRecognitionResult
import com.google.android.gms.location.DetectedActivity
import gh.roadpulse.core.Activity

/** Receives Google Play Services activity recognition while a trip is recorded. */
class ActivityReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val result = ActivityRecognitionResult.extractResult(intent) ?: return
        val a = result.mostProbableActivity
        Status.activity.value = SystemClock.elapsedRealtime() to toActivity(a.type, a.confidence)
    }

    companion object {
        fun toActivity(type: Int, confidence: Int): Activity = if (confidence < 60) Activity.UNKNOWN else when (type) {
            DetectedActivity.IN_VEHICLE -> Activity.VEHICLE
            DetectedActivity.ON_FOOT, DetectedActivity.WALKING, DetectedActivity.RUNNING -> Activity.FOOT
            DetectedActivity.ON_BICYCLE -> Activity.BICYCLE
            DetectedActivity.STILL -> Activity.STILL
            else -> Activity.UNKNOWN
        }
    }
}
