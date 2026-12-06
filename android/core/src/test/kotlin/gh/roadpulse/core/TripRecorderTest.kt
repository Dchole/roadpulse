package gh.roadpulse.core

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import roadpulse.v1.TelemetryBatch
import roadpulse.v1.Vehicle
import kotlin.math.abs

class TripRecorderTest {
    private fun decode(b: EncodedBatch) = TelemetryBatch.ADAPTER.decode(b.bytes)

    /** Undo the delta encoding, as the server does. */
    private fun absolute(b: TelemetryBatch): List<Triple<Long, Double, Double>> {
        var lat = 0L
        var lon = 0L
        return b.fixes.map { f ->
            lat += f.lat_e7; lon += f.lon_e7
            Triple(b.base_time_ms + f.dt_ms, lat / 1e7, lon / 1e7)
        }
    }

    @Test
    fun `batches decode back to the fixes that were sent`() {
        val r = TripRecorder("dev-1", VehicleType.MOTORBIKE, "0.1.0", tripId = "trip-1", maxFixes = 100)
        val trip = straightDrive(600)
        val batches = trip.flatMap { r.add(it) } + r.finish()
        assertTrue(batches.size >= 5)
        assertEquals(batches.indices.toList(), batches.map { it.seq })
        val decoded = batches.map(::decode)
        decoded.forEach {
            assertEquals("dev-1", it.device_id)
            assertEquals("trip-1", it.trip_id)
            assertEquals(Vehicle.VEHICLE_MOTORBIKE, it.vehicle)
            assertTrue(it.trimmed_on_device)
            assertEquals("0.1.0", it.app_version)
        }
        assertEquals(listOf(true), decoded.filter { it.trip_end }.map { it.trip_end })
        assertTrue(decoded.last().trip_end)

        val sent = decoded.flatMap(::absolute)
        val byTime = trip.associateBy { it.timeMs }
        for ((t, lat, lon) in sent) {
            val orig = byTime.getValue(t)
            assertTrue(abs(orig.lat - lat) < 1e-7 && abs(orig.lon - lon) < 1e-7)
        }
        // 6 km driven; 600 m of it stays on the phone.
        assertEquals(6000.0, r.distanceM, 20.0)
        assertEquals(sent.size, r.sharedFixes)
        assertEquals(5400.0, r.sharedDistanceM, 20.0)
        assertTrue(sent.size in 535..545, "sent ${sent.size}")
        val f = decoded.first().fixes.first()
        assertEquals(1000, f.speed_cms)
        assertEquals(50, f.accuracy_dm)
        assertEquals(800, f.rough_mms2)
    }

    @Test
    fun `batches are cut by time as well as by count`() {
        val r = TripRecorder("d", VehicleType.CAR, "x", maxFixes = 10_000, maxAgeMs = 60_000)
        val trip = straightDrive(500)
        val batches = trip.flatMap { r.add(it) }
        // Fixes are released from 30 s in and wait 2 minutes: 500 - 30 - 120 = 350 s ready,
        // so 5 full minutes.
        assertEquals(5, batches.size)
        val decoded = batches.map(::decode)
        decoded.forEach { assertTrue(it.fixes.last().dt_ms in 58_000..59_000) }
        val newestSent = decoded.last().let { it.base_time_ms + it.fixes.last().dt_ms }
        assertTrue(trip.last().timeMs - newestSent >= 120_000)
    }

    @Test
    fun `inaccurate, repeated and out-of-order fixes are ignored`() {
        val r = TripRecorder("d", VehicleType.CAR, "x", maxFixes = 1000)
        val trip = straightDrive(300)
        for (f in trip) {
            r.add(f)
            r.add(f) // duplicate
            r.add(f.copy(timeMs = f.timeMs - 500)) // older than the last
            r.add(f.copy(timeMs = f.timeMs + 1, accuracyM = 120f, lat = 7.0)) // poor accuracy, would jump
        }
        val last = r.finish().last()
        val all = absolute(decode(last))
        assertTrue(all.all { abs(it.second - 7.0) > 0.5 })
        assertEquals(3000.0, r.distanceM, 15.0)
    }

    @Test
    fun `an ending that curves back toward the road behind sends nothing near the end`() {
        // 2 km north, then a 600 m U-shaped loop (east 300 m, south 250 m), ending 300 m
        // east of road driven a minute earlier.
        val k = 1.0 / 111_195.0
        val north = straightDrive(200)
        var p = north.last()
        val loop = ArrayList<GpsFix>()
        repeat(30) { loop.add(p.copy(timeMs = p.timeMs + 1000, lon = p.lon + 10 * k).also { p = it }) }
        repeat(25) { loop.add(p.copy(timeMs = p.timeMs + 1000, lat = p.lat - 10 * k).also { p = it }) }
        val r = TripRecorder("d", VehicleType.CAR, "x", maxFixes = 1000)
        val batches = (north + loop).flatMap { r.add(it) } + r.finish()
        val end = loop.last()
        val sent = batches.map(::decode).flatMap(::absolute)
        assertTrue(sent.isNotEmpty())
        val closest = sent.minOf { Geo.distanceM(end.lat, end.lon, it.second, it.third) }
        assertTrue(closest >= 300.0, "closest sent fix $closest m from the end")
    }

    @Test
    fun `a trip that never left the start sends nothing`() {
        val r = TripRecorder("d", VehicleType.CAR, "x")
        straightDrive(20).forEach { r.add(it) }
        assertTrue(r.finish().isEmpty())
    }

    @Test
    fun `missing speed, heading and roughness are sent as zero`() {
        val r = TripRecorder("d", VehicleType.CAR, "x")
        straightDrive(120).map { it.copy(speedMs = null, headingDeg = null, roughMs2 = null) }.forEach { r.add(it) }
        val b = decode(r.finish().last())
        assertTrue(b.fixes.all { it.speed_cms == 0 && it.heading_deg == 0 && it.rough_mms2 == 0 })
    }

    @Test
    fun `footsteps and vehicle evidence travel with the batch`() {
        val r = TripRecorder("dev-1", VehicleType.CAR, "0.1.0", maxFixes = 1000)
        val trip = straightDrive(600).mapIndexed { i, f -> f.copy(steps = if (i < 300) null else i % 2 == 0) }
        val early = trip.take(500).flatMap { r.add(it) }.map(::decode)
        r.vehicleCheck = roadpulse.v1.VehicleCheck(turns = 7, lean_ratio_pct = 12)
        r.vehicle = VehicleType.MOTORBIKE
        val late = (trip.drop(500).flatMap { r.add(it) } + r.finish()).map(::decode)
        assertTrue(early.isNotEmpty() && early.all { it.vehicle == Vehicle.VEHICLE_CAR && it.vehicle_check == null })
        val b = late.last()
        assertEquals(Vehicle.VEHICLE_MOTORBIKE, b.vehicle)
        assertEquals(7, b.vehicle_check!!.turns)
        assertEquals(12, b.vehicle_check!!.lean_ratio_pct)
        val flags = (early + late).flatMap { it.fixes }.map { it.flags }.toSet()
        assertEquals(setOf(0, TripRecorder.FLAG_STEPS_CHECKED, TripRecorder.FLAG_STEPS_CHECKED or TripRecorder.FLAG_STEPS), flags)
    }
}
