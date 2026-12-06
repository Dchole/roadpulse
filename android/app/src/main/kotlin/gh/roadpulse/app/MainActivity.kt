package gh.roadpulse.app

import android.Manifest
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.pm.PackageManager
import android.location.LocationManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.Settings as AndroidSettings
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.content.ContextCompat
import androidx.core.content.getSystemService
import androidx.core.location.LocationManagerCompat
import androidx.core.net.toUri
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import gh.roadpulse.app.ui.Blocker
import gh.roadpulse.app.ui.ConsentScreen
import gh.roadpulse.app.ui.HomeActions
import gh.roadpulse.app.ui.HomeScreen
import gh.roadpulse.app.ui.HomeUi
import gh.roadpulse.app.ui.RoadPulseTheme

class MainActivity : ComponentActivity() {
    private lateinit var settings: Settings
    /** Bumped whenever settings or permissions may have changed, to redraw. */
    private var tick by mutableIntStateOf(0)
    private var askedOnce by mutableStateOf(false)

    private val permissions = registerForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) { granted ->
        askedOnce = true
        tick++
        if (granted[Manifest.permission.ACCESS_FINE_LOCATION] == true && locationOn()) TripService.start(this)
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        settings = Settings(this)
        setContent {
            RoadPulseTheme {
                val trip by Status.trip.collectAsStateWithLifecycle()
                val queued by Status.queued.collectAsStateWithLifecycle()
                val stopReason by Status.stopReason.collectAsStateWithLifecycle()
                val vehicleQuestion by Status.vehicleQuestion.collectAsStateWithLifecycle()
                @Suppress("UNUSED_EXPRESSION") tick // read so changes redraw
                if (!settings.consented) {
                    ConsentScreen { settings.consented = true; tick++ }
                } else {
                    HomeScreen(
                        HomeUi(
                            trip = trip,
                            vehicle = settings.vehicle,
                            tripsShared = settings.tripsShared,
                            kmShared = settings.kmShared,
                            queued = queued,
                            wifiOnly = settings.wifiOnly,
                            autoStop = settings.autoStop,
                            stopReason = stopReason,
                            vehicleQuestion = vehicleQuestion.takeIf { trip.recording },
                            blocker = if (trip.recording) null else blocker(),
                            serverUrl = if (BuildConfig.DEBUG) settings.serverUrl else null,
                        ),
                        actions,
                    )
                }
            }
        }
    }

    override fun onResume() {
        super.onResume()
        tick++
    }

    private val actions = HomeActions(
        start = ::start,
        stop = { TripService.stop(this) },
        vehicle = { settings.vehicle = it; tick++ },
        wifiOnly = {
            settings.wifiOnly = it
            tick++
            if (Status.queued.value > 0) UploadWorker.enqueue(this, it, replace = true)
        },
        autoStop = { settings.autoStop = it; tick++ },
        openMap = { open(Intent(Intent.ACTION_VIEW, BuildConfig.MAP_URL.toUri())) },
        newId = { settings.newDeviceId(); tick++ },
        serverUrl = { settings.serverUrl = it; tick++ },
        dismissStopReason = { Status.stopReason.value = null },
        answerVehicle = { TripService.answerVehicle(this, it); tick++ },
    )

    private fun start() {
        if (!locationOn()) return
        if (has(Manifest.permission.ACCESS_FINE_LOCATION)) {
            // Notifications (to see the trip) and activity recognition (to end it when you walk
            // off) are optional: ask once, then share either way.
            val optional = optionalPermissions().filterNot(::has)
            if (optional.isNotEmpty() && !askedOnce) {
                permissions.launch((optional + Manifest.permission.ACCESS_FINE_LOCATION).toTypedArray())
            } else {
                TripService.start(this)
            }
            return
        }
        val wanted = buildList {
            add(Manifest.permission.ACCESS_FINE_LOCATION)
            add(Manifest.permission.ACCESS_COARSE_LOCATION)
            addAll(optionalPermissions())
        }
        permissions.launch(wanted.toTypedArray())
    }

    private fun optionalPermissions() = buildList {
        if (Build.VERSION.SDK_INT >= 33) add(Manifest.permission.POST_NOTIFICATIONS)
        if (Build.VERSION.SDK_INT >= 29) add(Manifest.permission.ACTIVITY_RECOGNITION)
    }

    /** Something to fix before a trip can be shared, if any. */
    private fun blocker(): Blocker? = when {
        !locationOn() -> Blocker("Location is turned off on this phone.", "Turn on", blocksStart = true) {
            open(Intent(AndroidSettings.ACTION_LOCATION_SOURCE_SETTINGS))
        }
        has(Manifest.permission.ACCESS_FINE_LOCATION) -> null
        has(Manifest.permission.ACCESS_COARSE_LOCATION) ->
            Blocker("RoadPulse needs precise location to tell roads apart.", "Allow", blocksStart = false, ::openAppSettings)
        askedOnce && !shouldShowRequestPermissionRationale(Manifest.permission.ACCESS_FINE_LOCATION) ->
            Blocker("Location permission is off for RoadPulse.", "Settings", blocksStart = true, ::openAppSettings)
        else -> null
    }

    private fun locationOn() = getSystemService<LocationManager>()?.let(LocationManagerCompat::isLocationEnabled) ?: false

    private fun has(permission: String) = ContextCompat.checkSelfPermission(this, permission) == PackageManager.PERMISSION_GRANTED

    private fun openAppSettings() = open(Intent(AndroidSettings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", packageName, null)))

    private fun open(intent: Intent) {
        try {
            startActivity(intent)
        } catch (_: ActivityNotFoundException) {
            // No app for it on this phone (e.g. no browser); nothing useful to do.
        }
    }
}
