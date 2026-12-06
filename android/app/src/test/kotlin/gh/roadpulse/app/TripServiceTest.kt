package gh.roadpulse.app

import android.Manifest
import android.app.Application
import android.content.Intent
import android.location.Location
import android.location.LocationManager
import android.os.SystemClock
import androidx.test.core.app.ApplicationProvider
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.work.Configuration
import androidx.work.testing.SynchronousExecutor
import androidx.work.testing.WorkManagerTestInitHelper
import gh.roadpulse.core.Activity
import gh.roadpulse.core.Geo
import gh.roadpulse.core.StopReason
import gh.roadpulse.core.VehicleType
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.Shadows.shadowOf
import org.robolectric.android.controller.ServiceController
import org.robolectric.annotation.Config
import org.robolectric.shadows.ShadowLooper
import roadpulse.v1.TelemetryBatch
import roadpulse.v1.Vehicle
import java.util.concurrent.TimeUnit

/** Runs the real trip service on the JVM with simulated GPS (Robolectric). */
@RunWith(AndroidJUnit4::class)
@Config(sdk = [36])
class TripServiceTest {
    private val app: Application = ApplicationProvider.getApplicationContext()
    private val lm get() = shadowOf(app.getSystemService(LocationManager::class.java))

    /** time_ms, lat, lon, speed, heading, accuracy */
    private val trace: List<DoubleArray> by lazy {
        javaClass.classLoader!!.getResource("accra.csv")!!.readText().lines()
            .filter { it.isNotBlank() && !it.startsWith("#") }
            .map { l -> l.split(',').map(String::toDouble).toDoubleArray() }
    }

    @Before
    fun setUp() {
        // Uploads are queued but don't run: no network constraint is ever met in the test.
        WorkManagerTestInitHelper.initializeTestWorkManager(app, Configuration.Builder().setExecutor(SynchronousExecutor()).build())
        shadowOf(app).grantPermissions(Manifest.permission.ACCESS_FINE_LOCATION, Manifest.permission.ACCESS_COARSE_LOCATION)
        lm.setLocationEnabled(true)
        lm.setProviderEnabled(LocationManager.GPS_PROVIDER, true)
        Settings(app).apply { consented = true; vehicle = VehicleType.MOTORBIKE }
        Status.trip.value = TripState()
        Status.stopReason.value = null
        Status.vehicleQuestion.value = null
        Status.activity.value = null
    }

    private fun startService(): ServiceController<TripService> =
        Robolectric.buildService(TripService::class.java, Intent(app, TripService::class.java).setAction(TripService.ACTION_START))
            .create().startCommand(0, 1)

    private fun stopService(c: ServiceController<TripService>) {
        c.get().onStartCommand(Intent(app, TripService::class.java).setAction(TripService.ACTION_STOP), 0, 2)
    }

    private fun gps(row: DoubleArray, timeMs: Long = row[0].toLong(), speed: Float = row[3].toFloat()) {
        lm.simulateLocation(Location(LocationManager.GPS_PROVIDER).apply {
            time = timeMs
            elapsedRealtimeNanos = SystemClock.elapsedRealtimeNanos()
            latitude = row[1]; longitude = row[2]
            this.speed = speed
            bearing = row[4].toFloat()
            accuracy = row[5].toFloat()
        })
        ShadowLooper.idleMainLooper(1, TimeUnit.SECONDS)
    }

    /** Batches are written on a background thread: wait for the final one. */
    private fun queuedBatches(): List<TelemetryBatch> {
        val q = Settings.queue(app)
        repeat(100) {
            val batches = q.pending().map { TelemetryBatch.ADAPTER.decode(it.readBytes()) }
            if (batches.any { it.trip_end }) return batches.sortedBy { it.seq }
            Thread.sleep(50)
            ShadowLooper.idleMainLooper()
        }
        error("no final batch was queued")
    }

    @Test
    fun `a shared trip is trimmed, batched and queued for upload`() {
        val c = startService()
        assertTrue(Status.trip.value.recording)
        val fg = shadowOf(c.get()).lastForegroundNotification
        assertEquals(app.getString(R.string.notif_title), fg.extras.getString("android.title"))

        trace.forEach { gps(it) }
        val live = Status.trip.value
        assertTrue("driven ${live.distanceM}", live.distanceM in 6_000.0..7_500.0)
        assertTrue(live.sharedM > 3_000)
        stopService(c)

        assertFalse(Status.trip.value.recording)
        val batches = queuedBatches()
        assertEquals(batches.indices.toList(), batches.map { it.seq })
        assertTrue(batches.last().trip_end)
        val tripIds = batches.map { it.trip_id }.toSet()
        assertEquals(1, tripIds.size)
        batches.forEach {
            assertTrue(it.trimmed_on_device)
            assertEquals(Vehicle.VEHICLE_MOTORBIKE, it.vehicle)
            assertEquals(Settings(app).deviceId, it.device_id)
        }
        // Nothing within 300 m of where the trip started or ended.
        val start = trace.first()
        val end = trace.last()
        val sent = batches.flatMap { b ->
            var lat = 0L
            var lon = 0L
            b.fixes.map { f -> lat += f.lat_e7; lon += f.lon_e7; lat / 1e7 to lon / 1e7 }
        }
        // One fix recorded every 2 s of the ~630 s drive, minus the trimmed ends.
        assertTrue("sent ${sent.size}", sent.size in 150..300)
        assertTrue(batches.all { b -> b.fixes.zipWithNext().all { (a, c) -> c.dt_ms - a.dt_ms >= 2_000 } })
        assertTrue(sent.all { Geo.distanceM(start[1], start[2], it.first, it.second) >= 300 })
        assertTrue(sent.all { Geo.distanceM(end[1], end[2], it.first, it.second) >= 300 })

        assertEquals(1, Settings(app).tripsShared)
        assertTrue(Settings(app).kmShared > 3.0)
        assertEquals(batches.size, Status.queued.value)
    }

    @Test
    fun `a trip ends by itself after 10 minutes parked`() {
        val c = startService()
        val drive = trace.take(150)
        drive.forEach { gps(it) }
        // Parked: the same spot every 5 s for 11 minutes.
        val p = drive.last()
        var t = p[0].toLong()
        repeat(11 * 12) {
            t += 5_000
            gps(p, timeMs = t, speed = 0f)
            ShadowLooper.idleMainLooper(4, TimeUnit.SECONDS)
            if (!Status.trip.value.recording) return@repeat
        }
        assertFalse(Status.trip.value.recording)
        assertEquals(StopReason.PARKED, Status.stopReason.value)
        assertTrue(shadowOf(c.get()).isStoppedBySelf)
    }

    @Test
    fun `a trip ends by itself when the driver walks off with sharing on`() {
        val c = startService()
        val drive = trace.take(150)
        drive.forEach { gps(it) }
        // Out of the taxi and walking north at 1.3 m/s; activity recognition says on foot.
        val p = drive.last()
        var t = p[0].toLong()
        for (s in 1..90) {
            t += 1_000
            Status.activity.value = SystemClock.elapsedRealtime() to Activity.FOOT
            gps(doubleArrayOf(t.toDouble(), p[1] + s * 1.3 / 111_195.0, p[2], 1.3, 0.0, 6.0), timeMs = t, speed = 1.3f)
            if (!Status.trip.value.recording) break
        }
        assertFalse(Status.trip.value.recording)
        assertEquals(StopReason.WALKING, Status.stopReason.value)
        assertTrue(shadowOf(c.get()).isStoppedBySelf)
        assertTrue(queuedBatches().last().trip_end)
    }

    @Test
    fun `the driver's answer about the vehicle goes into later batches`() {
        val c = startService()
        trace.take(200).forEach { gps(it) }
        c.get().onStartCommand(Intent(app, TripService::class.java).setAction(TripService.ACTION_VEHICLE).putExtra(TripService.EXTRA_VEHICLE, "CAR"), 0, 3)
        trace.drop(200).forEach { gps(it) }
        stopService(c)
        val batches = queuedBatches()
        // The answer is about the whole trip: everything not yet sent goes out as a car.
        assertEquals(Vehicle.VEHICLE_CAR, batches.last().vehicle)
        assertEquals(true, batches.last().vehicle_check?.driver_confirmed)
        assertEquals(VehicleType.CAR, Settings(app).vehicle)
    }

    @Test
    fun `without location permission nothing is recorded`() {
        shadowOf(app).denyPermissions(Manifest.permission.ACCESS_FINE_LOCATION)
        val c = startService()
        assertFalse(Status.trip.value.recording)
        assertTrue(shadowOf(c.get()).isStoppedBySelf)
    }
}
