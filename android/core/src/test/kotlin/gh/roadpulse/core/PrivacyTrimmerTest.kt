package gh.roadpulse.core

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test

class PrivacyTrimmerTest {
    @Test
    fun `nothing within 300 m of the start or the last 300 m is ever released`() {
        val trip = straightDrive(200) // 2 km
        val t = PrivacyTrimmer(300.0)
        val out = trip.flatMap { t.add(it) }
        t.finish()
        val start = trip.first()
        val end = trip.last()
        assertTrue(out.isNotEmpty())
        assertTrue(out.all { Geo.distanceM(start, it) >= 300.0 }, "a fix near the start was sent")
        assertTrue(out.all { Geo.distanceM(end, it) >= 300.0 }, "a fix near the end was sent")
        // Everything else was sent: roughly 2000 - 300 - 300 m of the 2 km.
        val kept = Geo.distanceM(out.first(), out.last())
        assertTrue(kept in 1350.0..1420.0, "kept $kept m")
    }

    @Test
    fun `a trip that stays near home shares nothing`() {
        // Drives in a circle 222 m across, starting on it.
        val t = PrivacyTrimmer(300.0)
        val fixes = (0 until 300).map { i ->
            val a = i / 20.0
            GpsFix(i * 1000L, 6.0 + 0.001 * Math.sin(a), -1.0 + 0.001 * Math.cos(a), accuracyM = 5f)
        }
        val out = fixes.flatMap { t.add(it) }
        assertEquals(0, out.size)
        assertTrue(!t.sharing)
    }

    @Test
    fun `a short trip just past the circle shares nothing`() {
        val t = PrivacyTrimmer(300.0)
        val out = straightDrive(55).flatMap { t.add(it) } // 540 m
        t.finish()
        assertEquals(0, out.size)
    }

    @Test
    fun `coming back past the start later still shares nothing near it`() {
        // North 1 km, east 200 m, then back south past the start and on for another km.
        val north = straightDrive(100)
        val k = 1.0 / 111_195.0
        val top = north.last()
        val east = (1..20).map { i -> top.copy(timeMs = top.timeMs + i * 1000L, lon = top.lon + i * 10 * k) }
        val corner = east.last()
        val south = (1..200).map { i -> corner.copy(timeMs = corner.timeMs + i * 1000L, lat = corner.lat - i * 10 * k) }
        val t = PrivacyTrimmer(300.0)
        val out = (north + east + south).flatMap { t.add(it) }
        val start = north.first()
        assertTrue(out.isNotEmpty())
        assertTrue(out.all { Geo.distanceM(start, it) >= 300.0 }, "a fix near the start was sent on the way back")
    }

    @Test
    fun `a winding last stretch doesn't give the destination away`() {
        // 2 km north, then a tight zigzag: 4 x 150 m east-west legs 30 m apart, ending there.
        val k = 1.0 / 111_195.0
        val north = straightDrive(200)
        var p = north.last()
        val zig = ArrayList<GpsFix>()
        for (leg in 0 until 4) {
            val dir = if (leg % 2 == 0) 1 else -1
            repeat(15) { zig.add(p.copy(timeMs = p.timeMs + 1000, lon = p.lon + dir * 10 * k).also { p = it }) }
            repeat(3) { zig.add(p.copy(timeMs = p.timeMs + 1000, lat = p.lat + 10 * k).also { p = it }) }
        }
        val t = PrivacyTrimmer(300.0)
        val out = (north + zig).flatMap { t.add(it) }
        t.finish()
        val end = zig.last()
        assertTrue(out.isNotEmpty())
        assertTrue(out.all { Geo.distanceM(end, it) >= 300.0 }, "closest sent: ${out.minOf { Geo.distanceM(end, it) }} m")
    }

    @Test
    fun `fixes come out in order`() {
        val t = PrivacyTrimmer(300.0)
        val out = straightDrive(500).flatMap { t.add(it) }
        assertEquals(out.sortedBy { it.timeMs }, out)
    }
}
