package gh.roadpulse.core

/**
 * Keeps where a trip starts and ends on the phone.
 *
 * - Start: no fix within [radiusM] (straight line) of the trip's first fix is ever sent, even if
 *   the route comes back past it later.
 * - End: recent fixes are held back. A fix is released only once the driver is at least
 *   [radiusM] past it along the road *and* at least [radiusM] away from it in a straight line,
 *   so a winding last stretch doesn't give the destination away. When the trip ends, whatever is
 *   still held is discarded.
 *
 * So neither home nor destination is ever sent. The server trims too for clients that don't,
 * which is why batches from this trimmer set `trimmed_on_device`.
 */
class PrivacyTrimmer(private val radiusM: Double = 300.0) {
    private var first: GpsFix? = null
    private val held = ArrayDeque<GpsFix>()
    private val heldPath = ArrayDeque<Double>() // trip path length at each held fix
    private var last: GpsFix? = null
    private var pathM = 0.0 // since the start; fixes in the start circle count too

    /** Add a fix; returns the fixes that are now safe to send (possibly none). */
    fun add(fix: GpsFix): List<GpsFix> {
        val start = first ?: fix.also { first = it }
        last?.let { pathM += Geo.distanceM(it, fix) }
        last = fix
        if (Geo.distanceM(start, fix) >= radiusM) {
            held.addLast(fix)
            heldPath.addLast(pathM)
        }
        // Release the oldest held fix while the driver is far enough past it, both ways.
        val out = ArrayList<GpsFix>()
        while (held.isNotEmpty()) {
            val f = held.first()
            if (pathM - heldPath.first() < radiusM || Geo.distanceM(f, fix) < radiusM) break
            out.add(held.removeFirst())
            heldPath.removeFirst()
        }
        if (out.isNotEmpty()) sharing = true
        return out
    }

    /** The trip is over: whatever is held (the last stretch) is thrown away. */
    fun finish() {
        held.clear()
        heldPath.clear()
    }

    /** True once anything from this trip has been released for sending. */
    var sharing = false
        private set
}
