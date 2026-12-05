package gh.roadpulse.core

/** A straight drive north at [speedMs], one fix per second, starting at a made-up point. */
fun straightDrive(
    seconds: Int,
    speedMs: Double = 10.0,
    lat0: Double = 6.0,
    lon0: Double = -1.0,
    t0: Long = 1_700_000_000_000,
    accuracyM: Float = 5f,
): List<GpsFix> {
    val degPerM = 1.0 / 111_195.0
    return (0 until seconds).map { i ->
        GpsFix(t0 + i * 1000L, lat0 + i * speedMs * degPerM, lon0, speedMs.toFloat(), 0f, accuracyM, 0.8f)
    }
}
