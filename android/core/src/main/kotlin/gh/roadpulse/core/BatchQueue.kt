package gh.roadpulse.core

import java.io.File

/**
 * Batches waiting to upload, one file each, so nothing is lost if the phone has no signal,
 * the app is killed or the phone restarts. Files are written atomically (temp file + rename).
 */
class BatchQueue(private val dir: File, private val maxBytes: Long = 20L * 1024 * 1024) {
    init {
        dir.mkdirs()
    }

    fun add(batch: EncodedBatch) {
        // Time first so files sort oldest first across trips.
        val name = "%013d-%s-%06d.pb".format(System.currentTimeMillis(), batch.tripId, batch.seq)
        val tmp = File(dir, "$name.tmp")
        tmp.writeBytes(batch.bytes)
        tmp.renameTo(File(dir, name))
        trim()
    }

    /** Waiting batches, oldest first. */
    fun pending(): List<File> = dir.listFiles { f -> f.name.endsWith(".pb") }?.sortedBy { it.name } ?: emptyList()

    fun size(): Int = pending().size

    fun remove(f: File) {
        f.delete()
    }

    /** If the phone has been offline for very long, drop the oldest batches past [maxBytes]. */
    private fun trim() {
        val files = pending()
        var total = files.sumOf { it.length() }
        for (f in files) {
            if (total <= maxBytes) break
            total -= f.length()
            f.delete()
        }
    }
}
