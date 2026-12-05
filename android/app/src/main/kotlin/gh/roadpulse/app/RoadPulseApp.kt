package gh.roadpulse.app

import android.app.Application
import android.app.NotificationChannel
import android.app.NotificationManager
import androidx.core.content.getSystemService

class RoadPulseApp : Application() {
    override fun onCreate() {
        super.onCreate()
        getSystemService<NotificationManager>()?.createNotificationChannel(
            NotificationChannel(TripService.CHANNEL, getString(R.string.channel_trip), NotificationManager.IMPORTANCE_LOW).apply {
                description = getString(R.string.channel_trip_desc)
                setShowBadge(false)
            },
        )
        Status.queued.value = Settings.queue(this).size()
        // Trips recorded while offline: try again now.
        if (Status.queued.value > 0) UploadWorker.enqueue(this, Settings(this).wifiOnly)
    }
}
