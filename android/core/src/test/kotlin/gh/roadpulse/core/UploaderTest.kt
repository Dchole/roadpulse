package gh.roadpulse.core

import mockwebserver3.MockResponse
import mockwebserver3.MockWebServer
import okio.Buffer
import okio.GzipSource
import org.junit.jupiter.api.AfterEach
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.BeforeEach
import org.junit.jupiter.api.Test
import org.junit.jupiter.api.io.TempDir
import roadpulse.v1.TelemetryBatch
import java.io.File

class UploaderTest {
    private lateinit var server: MockWebServer
    private val store = object : TokenStore { override var token: String? = null }

    @BeforeEach fun start() { server = MockWebServer(); server.start() }
    @AfterEach fun stop() { server.close() }

    private fun uploader() = Uploader(server.url("/").toString(), "dev-1", store)
    private fun ok(body: String = """{"accepted":1}""", code: Int = 202) = MockResponse.Builder().code(code).body(body).build()
    private fun batches(n: Int): List<EncodedBatch> {
        val r = TripRecorder("dev-1", VehicleType.CAR, "t", tripId = "trip", maxFixes = 50)
        return (straightDrive(400).flatMap { r.add(it) } + r.finish()).take(n).also { check(it.size == n) }
    }

    @Test
    fun `registers once, then sends gzipped protobuf with the token`(@TempDir dir: File) {
        val q = BatchQueue(dir)
        batches(2).forEach(q::add)
        server.enqueue(ok("""{"token":"abc.123"}""", 200))
        server.enqueue(ok()); server.enqueue(ok())
        assertTrue(uploader().drain(q))
        assertEquals(0, q.size())

        val reg = server.takeRequest()
        assertEquals("/v1/devices/register", reg.url.encodedPath)
        assertTrue(reg.body!!.utf8().contains("\"dev-1\""))
        val up = server.takeRequest()
        assertEquals("/v1/telemetry", up.url.encodedPath)
        assertEquals("Bearer abc.123", up.headers["Authorization"])
        assertEquals("gzip", up.headers["Content-Encoding"])
        val raw = Buffer().also { it.writeAll(GzipSource(Buffer().write(up.body!!))) }.readByteArray()
        assertEquals("trip", TelemetryBatch.ADAPTER.decode(raw).trip_id)
        assertEquals("abc.123", store.token)
    }

    @Test
    fun `server trouble keeps the batch for later, in order`(@TempDir dir: File) {
        val q = BatchQueue(dir)
        batches(3).forEach(q::add)
        store.token = "t"
        server.enqueue(ok()); server.enqueue(ok(code = 503))
        assertFalse(uploader().drain(q))
        assertEquals(2, q.size())
        assertEquals(2, server.requestCount)
    }

    @Test
    fun `a rejected batch is dropped so it doesn't block the queue`(@TempDir dir: File) {
        val q = BatchQueue(dir)
        batches(2).forEach(q::add)
        store.token = "t"
        server.enqueue(ok("bad", 400)); server.enqueue(ok())
        assertTrue(uploader().drain(q))
        assertEquals(0, q.size())
    }

    @Test
    fun `an expired token is replaced once`(@TempDir dir: File) {
        val q = BatchQueue(dir)
        batches(1).forEach(q::add)
        store.token = "old"
        server.enqueue(ok("", 401))
        server.enqueue(ok("""{"token":"new"}""", 200))
        server.enqueue(ok())
        assertTrue(uploader().drain(q))
        assertEquals("new", store.token)
        server.takeRequest(); server.takeRequest()
        assertEquals("Bearer new", server.takeRequest().headers["Authorization"])
    }

    @Test
    fun `no network keeps everything`(@TempDir dir: File) {
        val q = BatchQueue(dir)
        batches(2).forEach(q::add)
        val u = Uploader("http://127.0.0.1:9", "dev-1", store)
        assertFalse(u.drain(q))
        assertEquals(2, q.size())
    }

    @Test
    fun `queue survives a restart and drops the oldest when full`(@TempDir dir: File) {
        val bs = batches(4)
        BatchQueue(dir).also { q -> bs.take(2).forEach(q::add) }
        val q2 = BatchQueue(dir)
        assertEquals(2, q2.size())
        check(bs.sumOf { it.bytes.size } > 3L * bs.maxOf { it.bytes.size })
        val small = BatchQueue(dir, maxBytes = 3L * bs.maxOf { it.bytes.size })
        bs.drop(2).forEach(small::add)
        assertEquals(3, small.size())
        assertTrue(small.pending().none { it.name.endsWith("-trip-000000.pb") })
    }
}
