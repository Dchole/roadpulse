package gh.roadpulse.core

import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.util.concurrent.TimeUnit
import java.util.zip.GZIPOutputStream

/** Where the device token is kept between runs (SharedPreferences on Android). */
interface TokenStore {
    var token: String?
}

/**
 * Sends queued batches to the ingest API. Registers the install once to get its device token
 * (stateless HMAC, no account), gzips each batch and posts it.
 */
class Uploader(
    baseUrl: String,
    private val deviceId: String,
    private val tokens: TokenStore,
    private val http: OkHttpClient = defaultClient(),
) {
    private val base = baseUrl.trimEnd('/')

    enum class Result {
        /** Accepted, or rejected for good (bad data): remove from the queue either way. */
        DONE,
        /** Network or server trouble: keep it and try again later. */
        RETRY,
    }

    /**
     * Upload everything in the queue, oldest first, including batches added meanwhile.
     * Stops at the first batch that must wait; returns true when the queue is empty.
     */
    fun drain(queue: BatchQueue): Boolean {
        while (true) {
            val files = queue.pending()
            if (files.isEmpty()) return true
            for (f in files) {
                val bytes = try { f.readBytes() } catch (e: IOException) { continue } // removed meanwhile
                when (upload(bytes)) {
                    Result.DONE -> queue.remove(f)
                    Result.RETRY -> return false
                }
            }
        }
    }

    fun upload(batch: ByteArray, retriedAuth: Boolean = false): Result {
        val token = tokens.token ?: register() ?: return Result.RETRY
        val req = Request.Builder()
            .url("$base/v1/telemetry")
            .header("Authorization", "Bearer $token")
            .header("Content-Encoding", "gzip")
            .post(gzip(batch).toRequestBody(PROTOBUF))
            .build()
        return try {
            http.newCall(req).execute().use { r ->
                when {
                    r.isSuccessful -> Result.DONE
                    r.code == 401 && !retriedAuth -> {
                        // Token no longer valid (e.g. the server's secret changed): get a new one.
                        tokens.token = null
                        upload(batch, retriedAuth = true)
                    }
                    r.code == 429 || r.code >= 500 || r.code == 401 -> Result.RETRY
                    // 400 and other client errors: this batch will never be accepted.
                    else -> Result.DONE
                }
            }
        } catch (e: IOException) {
            Result.RETRY
        }
    }

    private fun register(): String? {
        val body = """{"device_id":"$deviceId"}""".toRequestBody(JSON)
        val req = Request.Builder().url("$base/v1/devices/register").post(body).build()
        return try {
            http.newCall(req).execute().use { r ->
                if (!r.isSuccessful) return null
                val text = r.body.string()
                Regex("\"token\"\\s*:\\s*\"([^\"]+)\"").find(text)?.groupValues?.get(1)?.also { tokens.token = it }
            }
        } catch (e: IOException) {
            null
        }
    }

    companion object {
        private val PROTOBUF = "application/x-protobuf".toMediaType()
        private val JSON = "application/json".toMediaType()

        fun defaultClient(): OkHttpClient = OkHttpClient.Builder()
            .connectTimeout(15, TimeUnit.SECONDS)
            .readTimeout(20, TimeUnit.SECONDS)
            .writeTimeout(20, TimeUnit.SECONDS)
            .build()

        fun gzip(b: ByteArray): ByteArray = ByteArrayOutputStream().also { o -> GZIPOutputStream(o).use { it.write(b) } }.toByteArray()
    }
}
