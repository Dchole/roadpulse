package gh.roadpulse.app

import androidx.test.ext.junit.runners.AndroidJUnit4
import com.github.takahirom.roborazzi.RobolectricDeviceQualifiers
import com.github.takahirom.roborazzi.captureRoboImage
import gh.roadpulse.app.ui.Blocker
import gh.roadpulse.app.ui.ConsentScreen
import gh.roadpulse.app.ui.HomeActions
import gh.roadpulse.app.ui.HomeScreen
import gh.roadpulse.app.ui.HomeUi
import gh.roadpulse.app.ui.RoadPulseTheme
import gh.roadpulse.core.VehicleType
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/** Renders the screens to PNGs (./gradlew :app:recordRoborazziDebug). */
@RunWith(AndroidJUnit4::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [36], qualifiers = RobolectricDeviceQualifiers.Pixel7)
class ScreenshotTest {
    private val actions = HomeActions({}, {}, {}, {}, {}, {}, {}, {}, {}, {})
    private val idle = HomeUi(TripState(), VehicleType.CAR, 12, 84.3, 0, wifiOnly = false, autoStop = true)

    @Test
    fun consent() = captureRoboImage("screenshots/consent.png") { RoadPulseTheme { ConsentScreen {} } }

    @Test
    fun home() = captureRoboImage("screenshots/home.png") { RoadPulseTheme { HomeScreen(idle, actions) } }

    @Test
    fun recording() {
        val now = System.currentTimeMillis()
        val ui = idle.copy(
            trip = TripState(true, now - 754_000, 6_420.0, 5_810.0, 38f, 4f, now),
            vehicle = VehicleType.MOTORBIKE, queued = 3, wifiOnly = true,
        )
        captureRoboImage("screenshots/recording.png") { RoadPulseTheme { HomeScreen(ui, actions) } }
    }

    @Test
    fun vehicleQuestion() {
        val now = System.currentTimeMillis()
        val ui = idle.copy(
            trip = TripState(true, now - 754_000, 6_420.0, 5_810.0, 31f, 4f, now),
            vehicleQuestion = VehicleType.MOTORBIKE,
        )
        captureRoboImage("screenshots/vehicle-question.png") { RoadPulseTheme { HomeScreen(ui, actions) } }
    }

    @Test
    fun walkedOff() {
        val ui = idle.copy(stopReason = gh.roadpulse.core.StopReason.WALKING)
        captureRoboImage("screenshots/walked-off.png") { RoadPulseTheme { HomeScreen(ui, actions) } }
    }

    @Test
    fun locationOff() {
        val ui = idle.copy(blocker = Blocker("Location is turned off on this phone.", "Turn on", blocksStart = true) {})
        captureRoboImage("screenshots/location-off.png") { RoadPulseTheme { HomeScreen(ui, actions) } }
    }
}
