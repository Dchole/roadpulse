package gh.roadpulse.app

import android.Manifest
import android.annotation.SuppressLint
import android.app.Notification
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.hardware.Sensor
import android.hardware.SensorEvent
import android.hardware.SensorEventListener
import android.hardware.SensorManager
import android.location.Location
import android.location.LocationListener
import android.location.LocationManager
import android.os.Build
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import androidx.core.content.getSystemService
import androidx.lifecycle.LifecycleService
import androidx.lifecycle.lifecycleScope
import com.google.android.gms.common.ConnectionResult
import com.google.android.gms.common.GoogleApiAvailability
import com.google.android.gms.location.LocationCallback
import com.google.android.gms.location.LocationRequest
import com.google.android.gms.location.LocationResult
import com.google.android.gms.location.LocationServices
import com.google.android.gms.location.Priority
import gh.roadpulse.core.GpsFix
import gh.roadpulse.core.MotionTracker
import gh.roadpulse.core.RoughnessMeter
import gh.roadpulse.core.TripRecorder
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch

/**
 * Records one trip while the driver shares: GPS once a second, the accelerometer for road
 * roughness, privacy trimming and batching (in [TripRecorder]), and hands batches to the upload
 * queue. Runs as a foreground service with a notification, started only from the app's screen.
 *
 * While the vehicle has been still for two minutes, GPS slows to every 10 s and the
 * accelerometer and wake lock are released. After [Settings.AUTO_STOP_MS] still, the trip ends.
 */
class TripService : LifecycleService(), SensorEventListener {
    private lateinit var settings: Settings
    private var recorder: TripRecorder? = null
    private val motion = MotionTracker()
    private val rough = RoughnessMeter()
    private var highRate: Boolean? = null
    private var wakeLock: PowerManager.WakeLock? = null
    private var ticker: Job? = null
    private var lastNotifyMs = 0L
    private var lastRecordedMs: Long? = null

    private val useFused by lazy {
        GoogleApiAvailability.getInstance().isGooglePlayServicesAvailable(this) == ConnectionResult.SUCCESS
    }
    private val fused by lazy { LocationServices.getFusedLocationProviderClient(this) }
    private val fusedCallback = object : LocationCallback() {
        override fun onLocationResult(result: LocationResult) = result.locations.forEach(::onLocation)
    }
    private val platformListener = LocationListener { onLocation(it) }

    override fun onCreate() {
        super.onCreate()
        settings = Settings(this)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        super.onStartCommand(intent, flags, startId)
        when (intent?.action) {
            ACTION_START -> startTrip()
            ACTION_STOP -> stopTrip(auto = false)
            // Restarted by the system after being killed: don't resume recording on its own.
            else -> stopSelf()
        }
        return START_NOT_STICKY
    }

    private fun startTrip() {
        if (recorder != null) return
        if (ContextCompat.checkSelfPermission(this, Manifest.permission.ACCESS_FINE_LOCATION) != PackageManager.PERMISSION_GRANTED) {
            stopSelf()
            return
        }
        val now = System.currentTimeMillis()
        Status.autoStopped.value = false
        Status.trip.value = TripState(recording = true, startedAtMs = now)
        ServiceCompat.startForeground(
            this, NOTIFICATION_ID, notification(Status.trip.value),
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) ServiceInfo.FOREGROUND_SERVICE_TYPE_LOCATION else 0,
        )
        recorder = TripRecorder(settings.deviceId, settings.vehicle, BuildConfig.VERSION_NAME)
        setRate(high = true)
        ticker = lifecycleScope.launch {
            while (isActive) {
                delay(15_000)
                // Motion is timed on the monotonic clock: the phone's wall clock may be wrong.
                val t = SystemClock.elapsedRealtime()
                if (settings.autoStop && motion.idleMs(t) >= Settings.AUTO_STOP_MS) stopTrip(auto = true)
                else if (motion.isStationary(t) && highRate == true) setRate(high = false)
            }
        }
    }

    private fun stopTrip(auto: Boolean) {
        val r = recorder
        recorder = null
        ticker?.cancel()
        stopLocation()
        setSensors(false)
        setWakeLock(false)
        if (r != null) {
            val batches = r.finish()
            if (batches.isNotEmpty()) {
                lifecycleScope.launch(Dispatchers.IO) {
                    val q = Settings.queue(this@TripService)
                    batches.forEach(q::add)
                    Status.queued.value = q.size()
                    UploadWorker.enqueue(this@TripService, settings.wifiOnly)
                }
            }
            if (r.sharedDistanceM > 0) settings.addTrip(r.sharedDistanceM / 1000)
        }
        Status.autoStopped.value = auto && r != null
        Status.trip.value = TripState()
        ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    override fun onDestroy() {
        if (recorder != null) stopTrip(auto = false)
        super.onDestroy()
    }

    private fun onLocation(loc: Location) {
        val r = recorder ?: return
        // Ignore made-up positions from mock-location apps, except while developing.
        if (!BuildConfig.DEBUG && isMock(loc)) return
        val fix = GpsFix(
            timeMs = loc.time,
            lat = loc.latitude,
            lon = loc.longitude,
            speedMs = if (loc.hasSpeed()) loc.speed else null,
            headingDeg = if (loc.hasBearing() && loc.hasSpeed() && loc.speed > 1f) loc.bearing else null,
            accuracyM = if (loc.hasAccuracy()) loc.accuracy else 999f,
        )
        val moving = motion.update(fix.copy(timeMs = loc.elapsedRealtimeNanos / 1_000_000))
        if (moving && highRate != true) setRate(high = true)
        // GPS runs at 1 Hz for motion and the speed shown; one fix per RECORD_EVERY_MS is
        // recorded, with the roughness measured over that whole interval.
        if (lastRecordedMs.let { it == null || fix.timeMs - it >= RECORD_EVERY_MS }) {
            lastRecordedMs = fix.timeMs
            val batches = r.add(fix.copy(roughMs2 = if (highRate == true) rough.takeRms() else null))
            if (batches.isNotEmpty()) {
                lifecycleScope.launch(Dispatchers.IO) {
                    val q = Settings.queue(this@TripService)
                    batches.forEach(q::add)
                    Status.queued.value = q.size()
                    UploadWorker.enqueue(this@TripService, settings.wifiOnly)
                }
            }
        }
        val state = Status.trip.value.copy(
            distanceM = r.distanceM,
            sharedM = r.sharedDistanceM,
            speedKmh = fix.speedMs?.times(3.6f),
            accuracyM = fix.accuracyM,
            lastFixAtMs = System.currentTimeMillis(),
            stationary = !moving,
        )
        Status.trip.value = state
        if (state.lastFixAtMs - lastNotifyMs > 5_000) {
            lastNotifyMs = state.lastFixAtMs
            getSystemService<NotificationManager>()?.notify(NOTIFICATION_ID, notification(state))
        }
    }

    @Suppress("DEPRECATION")
    private fun isMock(loc: Location) =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) loc.isMock else loc.isFromMockProvider

    /** Fast, precise GPS while moving; slow and light while parked or stuck. */
    @SuppressLint("MissingPermission") // checked in startTrip; the service never runs without it
    private fun setRate(high: Boolean) {
        if (highRate == high) return
        highRate = high
        stopLocation()
        val interval = if (high) 1_000L else 10_000L
        if (useFused) {
            val req = LocationRequest.Builder(if (high) Priority.PRIORITY_HIGH_ACCURACY else Priority.PRIORITY_BALANCED_POWER_ACCURACY, interval)
                .setMinUpdateIntervalMillis(interval)
                .setWaitForAccurateLocation(false)
                .build()
            fused.requestLocationUpdates(req, fusedCallback, Looper.getMainLooper())
        } else {
            val lm = getSystemService<LocationManager>() ?: return
            val provider = if (!high && lm.isProviderEnabled(LocationManager.NETWORK_PROVIDER)) LocationManager.NETWORK_PROVIDER else LocationManager.GPS_PROVIDER
            lm.requestLocationUpdates(provider, interval, 0f, platformListener, Looper.getMainLooper())
        }
        setSensors(high)
        setWakeLock(high)
    }

    private fun stopLocation() {
        if (useFused) fused.removeLocationUpdates(fusedCallback)
        else getSystemService<LocationManager>()?.removeUpdates(platformListener)
    }

    private var sensorsOn = false

    private fun setSensors(on: Boolean) {
        if (on == sensorsOn) return
        val sm = getSystemService<SensorManager>() ?: return
        if (on) {
            val acc = sm.getDefaultSensor(Sensor.TYPE_ACCELEROMETER) ?: return
            rough.reset()
            sensorsOn = sm.registerListener(this, acc, SensorManager.SENSOR_DELAY_GAME)
        } else {
            sm.unregisterListener(this)
            sensorsOn = false
        }
    }

    override fun onSensorChanged(e: SensorEvent) = rough.add(e.timestamp, e.values[0], e.values[1], e.values[2])

    override fun onAccuracyChanged(sensor: Sensor?, accuracy: Int) = Unit

    /** Keeps the accelerometer running with the screen off, only while moving. */
    private fun setWakeLock(on: Boolean) {
        if (on) {
            val wl = wakeLock ?: getSystemService<PowerManager>()?.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "roadpulse:trip")?.also {
                it.setReferenceCounted(false)
                wakeLock = it
            }
            wl?.acquire(4 * 60 * 60_000L)
        } else {
            wakeLock?.takeIf { it.isHeld }?.release()
        }
    }

    private fun notification(s: TripState): Notification {
        val open = PendingIntent.getActivity(
            this, 0, Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val stop = PendingIntent.getService(
            this, 1, Intent(this, TripService::class.java).setAction(ACTION_STOP),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val text = when {
            s.lastFixAtMs == 0L -> "Waiting for GPS…"
            s.stationary -> "Stopped · %.1f km shared".format(s.sharedM / 1000)
            else -> "%.1f km shared%s".format(s.sharedM / 1000, s.speedKmh?.let { " · %.0f km/h".format(it) } ?: "")
        }
        return NotificationCompat.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(getString(R.string.notif_title))
            .setContentText(text)
            .setContentIntent(open)
            .addAction(0, getString(R.string.notif_stop), stop)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setSilent(true)
            .setCategory(NotificationCompat.CATEGORY_SERVICE)
            .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
            .build()
    }

    companion object {
        const val CHANNEL = "trip"
        /** What the server is sized for: a fix every 2–3 s is plenty for map matching. */
        private const val RECORD_EVERY_MS = 2_000L
        private const val NOTIFICATION_ID = 1
        internal const val ACTION_START = "gh.roadpulse.START"
        internal const val ACTION_STOP = "gh.roadpulse.STOP"

        fun start(context: Context) =
            ContextCompat.startForegroundService(context, Intent(context, TripService::class.java).setAction(ACTION_START))

        fun stop(context: Context) {
            context.startService(Intent(context, TripService::class.java).setAction(ACTION_STOP))
        }
    }
}
