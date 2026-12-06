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
import com.google.android.gms.location.ActivityRecognition
import com.google.android.gms.location.LocationCallback
import com.google.android.gms.location.LocationRequest
import com.google.android.gms.location.LocationResult
import com.google.android.gms.location.LocationServices
import com.google.android.gms.location.Priority
import gh.roadpulse.core.GpsFix
import gh.roadpulse.core.MotionTracker
import gh.roadpulse.core.OnFootMonitor
import gh.roadpulse.core.RoughnessMeter
import gh.roadpulse.core.StepDetector
import gh.roadpulse.core.StopReason
import gh.roadpulse.core.TripRecorder
import gh.roadpulse.core.VehicleCheck
import gh.roadpulse.core.VehicleType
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
 *
 * Also ends the trip after a minute on foot or on a bicycle (sharing left on after a ride:
 * footsteps in the accelerometer, or activity recognition), and checks that the trip moves like
 * the vehicle picked ([VehicleCheck]), asking the driver when it clearly doesn't.
 */
class TripService : LifecycleService(), SensorEventListener {
    private lateinit var settings: Settings
    private var recorder: TripRecorder? = null
    private val motion = MotionTracker()
    private val rough = RoughnessMeter()
    private val steps = StepDetector()
    private val onFoot = OnFootMonitor()
    private var check = VehicleCheck()
    /** Footsteps heard since the last recorded fix (null: not listening). */
    private var stepsSince: Boolean? = null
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
            ACTION_STOP -> stopTrip(reason = null)
            ACTION_VEHICLE -> answerVehicle(intent.getStringExtra(EXTRA_VEHICLE)?.let { runCatching { VehicleType.valueOf(it) }.getOrNull() })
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
        Status.stopReason.value = null
        Status.vehicleQuestion.value = null
        Status.activity.value = null
        onFoot.reset()
        check = VehicleCheck()
        stepsSince = null
        Status.trip.value = TripState(recording = true, startedAtMs = now)
        ServiceCompat.startForeground(
            this, NOTIFICATION_ID, notification(Status.trip.value),
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) ServiceInfo.FOREGROUND_SERVICE_TYPE_LOCATION else 0,
        )
        recorder = TripRecorder(settings.deviceId, settings.vehicle, BuildConfig.VERSION_NAME)
        setRate(high = true)
        startActivityRecognition()
        ticker = lifecycleScope.launch {
            while (isActive) {
                delay(15_000)
                // Motion is timed on the monotonic clock: the phone's wall clock may be wrong.
                val t = SystemClock.elapsedRealtime()
                if (settings.autoStop && motion.idleMs(t) >= Settings.AUTO_STOP_MS) stopTrip(StopReason.PARKED)
                else if (motion.isStationary(t) && highRate == true) setRate(high = false)
            }
        }
    }

    private fun stopTrip(reason: StopReason?) {
        val r = recorder
        recorder = null
        ticker?.cancel()
        stopActivityRecognition()
        stopLocation()
        setSensors(false)
        setWakeLock(false)
        if (r != null) {
            r.vehicleCheck = check.proto()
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
        Status.stopReason.value = reason?.takeIf { r != null }
        Status.vehicleQuestion.value = null
        Status.trip.value = TripState()
        ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    override fun onDestroy() {
        if (recorder != null) stopTrip(reason = null)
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
        val mono = loc.elapsedRealtimeNanos / 1_000_000
        val moving = motion.update(fix.copy(timeMs = mono))
        if (moving && highRate != true) setRate(high = true)

        // Still in the vehicle? Footsteps are only listened for while the sensors run.
        val walkingNow = if (sensorsOn) steps.walking() else null
        if (walkingNow != null) stepsSince = (stepsSince ?: false) || walkingNow
        val act = Status.activity.value?.takeIf { mono - it.first <= 60_000 }?.second
        val onFootReason = onFoot.update(mono, fix.speedMs, walkingNow, act)
        if (onFootReason != null && settings.autoStop) {
            stopTrip(onFootReason)
            return
        }
        check.onFix(mono, fix.speedMs, fix.headingDeg)
        if (Status.vehicleQuestion.value == null) {
            check.suggestion(r.vehicle)?.let { Status.vehicleQuestion.value = it }
        }
        r.vehicleCheck = check.proto()

        // GPS runs at 1 Hz for motion and the speed shown; one fix per RECORD_EVERY_MS is
        // recorded, with the roughness measured over that whole interval.
        if (lastRecordedMs.let { it == null || fix.timeMs - it >= RECORD_EVERY_MS }) {
            lastRecordedMs = fix.timeMs
            val batches = r.add(fix.copy(roughMs2 = if (highRate == true) rough.takeRms() else null, steps = stepsSince))
            stepsSince = null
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

    /**
     * The driver answered "are you on a ...?": [vehicle] is what they're on (null: the one
     * picked is right). Later batches carry it, the server is told it was confirmed, and it
     * becomes the default for the next trip.
     */
    private fun answerVehicle(vehicle: VehicleType?) {
        val r = recorder ?: return
        if (vehicle != null && vehicle != r.vehicle) {
            r.vehicle = vehicle
            settings.vehicle = vehicle
        }
        check.driverConfirmed = true
        r.vehicleCheck = check.proto()
        Status.vehicleQuestion.value = null
    }

    private fun activityIntent() = PendingIntent.getBroadcast(
        this, 2, Intent(this, ActivityReceiver::class.java),
        // Play Services fills in the result, so it must be mutable; explicit, so that's safe.
        PendingIntent.FLAG_MUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )

    private fun canRecognizeActivity() = useFused && (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q ||
        ContextCompat.checkSelfPermission(this, Manifest.permission.ACTIVITY_RECOGNITION) == PackageManager.PERMISSION_GRANTED)

    /** Optional: without the permission or Play Services, footsteps alone detect walking. */
    @SuppressLint("MissingPermission") // checked in canRecognizeActivity
    private fun startActivityRecognition() {
        if (!canRecognizeActivity()) return
        runCatching { ActivityRecognition.getClient(this).requestActivityUpdates(10_000, activityIntent()) }
    }

    @SuppressLint("MissingPermission")
    private fun stopActivityRecognition() {
        if (!canRecognizeActivity()) return
        runCatching { ActivityRecognition.getClient(this).removeActivityUpdates(activityIntent()) }
        Status.activity.value = null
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
            steps.reset()
            sensorsOn = sm.registerListener(this, acc, SensorManager.SENSOR_DELAY_GAME)
        } else {
            sm.unregisterListener(this)
            sensorsOn = false
        }
    }

    override fun onSensorChanged(e: SensorEvent) {
        val (x, y, z) = Triple(e.values[0], e.values[1], e.values[2])
        rough.add(e.timestamp, x, y, z)
        steps.add(e.timestamp, x, y, z)
        check.onAccel(e.timestamp, x, y, z)
    }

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
        internal const val ACTION_VEHICLE = "gh.roadpulse.VEHICLE"
        internal const val EXTRA_VEHICLE = "vehicle"

        fun start(context: Context) =
            ContextCompat.startForegroundService(context, Intent(context, TripService::class.java).setAction(ACTION_START))

        /** The driver's answer to [Status.vehicleQuestion]; null keeps the vehicle picked. */
        fun answerVehicle(context: Context, vehicle: VehicleType?) {
            context.startService(Intent(context, TripService::class.java).setAction(ACTION_VEHICLE).putExtra(EXTRA_VEHICLE, vehicle?.name))
        }

        fun stop(context: Context) {
            context.startService(Intent(context, TripService::class.java).setAction(ACTION_STOP))
        }
    }
}
