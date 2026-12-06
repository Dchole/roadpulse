package gh.roadpulse.app.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import gh.roadpulse.app.TripState
import gh.roadpulse.core.StopReason
import gh.roadpulse.core.VehicleType
import kotlinx.coroutines.delay

/** Everything the home screen shows and can change; the activity fills it in. */
data class HomeUi(
    val trip: TripState,
    val vehicle: VehicleType,
    val tripsShared: Int,
    val kmShared: Double,
    val queued: Int,
    val wifiOnly: Boolean,
    val autoStop: Boolean,
    /** Why the last trip ended by itself, if it did. */
    val stopReason: StopReason? = null,
    /** The trip moves like this vehicle, not the one picked: ask. */
    val vehicleQuestion: VehicleType? = null,
    /** A problem to fix before sharing (permission, location off), with a button. */
    val blocker: Blocker? = null,
    val serverUrl: String? = null, // debug builds only
)

data class Blocker(val message: String, val action: String, val blocksStart: Boolean, val onAction: () -> Unit)

class HomeActions(
    val start: () -> Unit,
    val stop: () -> Unit,
    val vehicle: (VehicleType) -> Unit,
    val wifiOnly: (Boolean) -> Unit,
    val autoStop: (Boolean) -> Unit,
    val openMap: () -> Unit,
    val newId: () -> Unit,
    val serverUrl: (String) -> Unit,
    val dismissStopReason: () -> Unit,
    /** The driver's answer: the vehicle they're on, or null if the one picked is right. */
    val answerVehicle: (VehicleType?) -> Unit,
)

@Composable
fun HomeScreen(ui: HomeUi, act: HomeActions) {
    Column(
        Modifier
            .fillMaxSize()
            // Opaque, so the screen looks the same wherever it's drawn (screenshots too).
            .background(MaterialTheme.colorScheme.background)
            .safeDrawingPadding()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 20.dp, vertical = 16.dp),
        verticalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f)) {
                Text("RoadPulse", fontWeight = FontWeight.Bold, fontSize = 22.sp)
                Text("Road speeds and bumps, never who you are", color = Muted, fontSize = 13.sp)
            }
            TextButton(onClick = act.openMap) { Text("Live map") }
        }

        ui.stopReason?.let { Note(stopText(it), "OK", act.dismissStopReason) }
        ui.vehicleQuestion?.let { VehicleQuestion(it, ui.vehicle, act.answerVehicle) }
        ui.blocker?.let { Note(it.message, it.action, it.onAction) }

        TripCard(ui, act)

        Panel {
            Text("Your sharing", fontWeight = FontWeight.SemiBold)
            Spacer(Modifier.height(10.dp))
            Row {
                Stat("Trips", "${ui.tripsShared}", Modifier.weight(1f))
                Stat("Shared", km(ui.kmShared * 1000), Modifier.weight(1f))
                Stat("To upload", if (ui.queued == 0) "None" else "${ui.queued}", Modifier.weight(1f))
            }
            if (ui.queued > 0) {
                Spacer(Modifier.height(8.dp))
                Text(
                    if (ui.wifiOnly) "Waiting for Wi-Fi. Saved on the phone until then." else "Uploads when there's a connection.",
                    color = Muted, fontSize = 13.sp,
                )
            }
        }

        Settings(ui, act)
    }
}

@Composable
private fun TripCard(ui: HomeUi, act: HomeActions) {
    val t = ui.trip
    Panel {
        Text("Vehicle", color = Muted, fontSize = 13.sp)
        Spacer(Modifier.height(6.dp))
        Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            VehicleType.entries.forEach { v ->
                FilterChip(
                    selected = ui.vehicle == v,
                    onClick = { act.vehicle(v) },
                    enabled = !t.recording,
                    label = { Text(vehicleName(v), fontSize = 13.sp) },
                )
            }
        }
        Spacer(Modifier.height(16.dp))
        if (t.recording) {
            LiveStats(t)
            Spacer(Modifier.height(16.dp))
            Button(
                onClick = act.stop,
                modifier = Modifier.fillMaxWidth().height(56.dp),
                colors = ButtonDefaults.buttonColors(containerColor = StopRed),
            ) { Text("Stop sharing", fontSize = 17.sp) }
            Spacer(Modifier.height(8.dp))
            Text("The first and last 300 m of the trip stay on this phone.", color = Muted, fontSize = 12.sp)
        } else {
            Button(
                onClick = act.start,
                modifier = Modifier.fillMaxWidth().height(56.dp),
                enabled = ui.blocker?.blocksStart != true,
            ) { Text("Start sharing", fontSize = 17.sp) }
            Spacer(Modifier.height(8.dp))
            Text("Keep the phone in a holder if you can: it measures bumps better.", color = Muted, fontSize = 12.sp)
        }
    }
}

@Composable
private fun LiveStats(t: TripState) {
    var now by remember { mutableLongStateOf(System.currentTimeMillis()) }
    LaunchedEffect(Unit) { while (true) { delay(1000); now = System.currentTimeMillis() } }
    val gpsOk = t.lastFixAtMs > 0 && now - t.lastFixAtMs < 15_000
    Row(verticalAlignment = Alignment.CenterVertically) {
        Box(Modifier.size(10.dp).padding(1.dp)) {
            Card(shape = CircleShape, colors = CardDefaults.cardColors(containerColor = if (gpsOk) Color(0xFF16A34A) else Color(0xFFF59E0B)), modifier = Modifier.fillMaxSize()) {}
        }
        Spacer(Modifier.width(8.dp))
        Text(
            when {
                t.stationary -> "Stopped. GPS slowed down to save battery"
                gpsOk -> "Sharing · GPS ±%.0f m".format(t.accuracyM ?: 0f)
                else -> "Waiting for GPS…"
            },
            fontSize = 14.sp,
        )
    }
    Spacer(Modifier.height(12.dp))
    Row {
        Stat("Time", duration(now - t.startedAtMs), Modifier.weight(1f))
        Stat("Driven", km(t.distanceM), Modifier.weight(1f))
        Stat("Shared", km(t.sharedM), Modifier.weight(1f))
        Stat("Speed", t.speedKmh?.takeIf { gpsOk }?.let { "%.0f km/h".format(it) } ?: "—", Modifier.weight(1f))
    }
}

@Composable
private fun Settings(ui: HomeUi, act: HomeActions) {
    Panel {
        Text("Settings", fontWeight = FontWeight.SemiBold)
        Toggle("Upload on Wi-Fi only", "Saves mobile data. Trips wait on the phone.", ui.wifiOnly, act.wifiOnly)
        HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
        Toggle("Stop automatically", "End the trip after 10 minutes parked, or when you walk or cycle off.", ui.autoStop, act.autoStop)
        HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
        var confirm by remember { mutableStateOf(false) }
        Row(Modifier.padding(vertical = 10.dp), verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f)) {
                Text("New anonymous ID", fontSize = 15.sp)
                Text("Future trips can't be linked to past ones.", color = Muted, fontSize = 12.sp)
            }
            OutlinedButton(onClick = { if (confirm) { act.newId(); confirm = false } else confirm = true }, enabled = !ui.trip.recording) {
                Text(if (confirm) "Confirm" else "Reset")
            }
        }
        ui.serverUrl?.let { url ->
            HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
            var text by remember(url) { mutableStateOf(url) }
            Spacer(Modifier.height(10.dp))
            OutlinedTextField(
                value = text,
                onValueChange = { text = it },
                label = { Text("Server (debug build)") },
                singleLine = true,
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri),
                modifier = Modifier.fillMaxWidth(),
                trailingIcon = { if (text != url) TextButton(onClick = { act.serverUrl(text) }) { Text("Save") } },
            )
        }
    }
}

@Composable
private fun Toggle(title: String, sub: String, value: Boolean, onChange: (Boolean) -> Unit) {
    Row(Modifier.padding(vertical = 10.dp), verticalAlignment = Alignment.CenterVertically) {
        Column(Modifier.weight(1f)) {
            Text(title, fontSize = 15.sp)
            Text(sub, color = Muted, fontSize = 12.sp)
        }
        Switch(checked = value, onCheckedChange = onChange)
    }
}

@Composable
private fun Note(text: String, action: String, onAction: () -> Unit) {
    Card(colors = CardDefaults.cardColors(containerColor = Color(0xFFFFFBEB)), modifier = Modifier.fillMaxWidth()) {
        Row(Modifier.padding(start = 16.dp, end = 8.dp, top = 6.dp, bottom = 6.dp), verticalAlignment = Alignment.CenterVertically) {
            Text(text, Modifier.weight(1f), fontSize = 14.sp, color = Color(0xFF78350F))
            TextButton(onClick = onAction) { Text(action) }
        }
    }
}

private fun stopText(r: StopReason) = when (r) {
    StopReason.PARKED -> "Your last trip ended by itself after 10 minutes parked."
    StopReason.WALKING -> "Your last trip ended by itself: you seemed to be walking. The walk wasn't shared."
    StopReason.CYCLING -> "Your last trip ended by itself: you seemed to be on a bicycle."
}

/** "This trip moves like a motorbike. Are you on one?" */
@Composable
private fun VehicleQuestion(suggested: VehicleType, picked: VehicleType, answer: (VehicleType?) -> Unit) {
    Card(colors = CardDefaults.cardColors(containerColor = Color(0xFFEFF6FF)), modifier = Modifier.fillMaxWidth()) {
        Column(Modifier.padding(16.dp)) {
            val looks = when (suggested) {
                VehicleType.MOTORBIKE -> "This trip leans into turns like a motorbike."
                else -> "This trip moves like a ${vehicleName(suggested).lowercase()}, not a ${vehicleName(picked).lowercase()}."
            }
            Text(looks, fontSize = 14.sp, color = Color(0xFF1E3A8A))
            Text("Speeds are kept per vehicle type, so this matters. What are you on?", fontSize = 13.sp, color = Muted)
            Spacer(Modifier.height(8.dp))
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Button(onClick = { answer(suggested) }) { Text(vehicleName(suggested)) }
                OutlinedButton(onClick = { answer(null) }) { Text(vehicleName(picked)) }
            }
        }
    }
}

@Composable
private fun Panel(content: @Composable () -> Unit) {
    Card(
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surface),
        elevation = CardDefaults.cardElevation(defaultElevation = 1.dp),
        modifier = Modifier.fillMaxWidth(),
    ) { Column(Modifier.padding(16.dp)) { content() } }
}

@Composable
private fun Stat(label: String, value: String, modifier: Modifier = Modifier) {
    Column(modifier) {
        Text(label, color = Muted, fontSize = 12.sp)
        Text(value, fontWeight = FontWeight.SemiBold, fontSize = 17.sp)
    }
}

private fun vehicleName(v: VehicleType) = when (v) {
    VehicleType.CAR -> "Car"
    VehicleType.MOTORBIKE -> "Motorbike"
    VehicleType.TRICYCLE -> "Tricycle"
    VehicleType.VAN_TRUCK -> "Van/truck"
}

private fun km(m: Double) = if (m < 1000) "%.0f m".format(m) else "%.1f km".format(m / 1000)

private fun duration(ms: Long): String {
    val s = (ms / 1000).coerceAtLeast(0)
    return if (s >= 3600) "%d:%02d:%02d".format(s / 3600, s / 60 % 60, s % 60) else "%d:%02d".format(s / 60, s % 60)
}

private val previewActions = HomeActions({}, {}, {}, {}, {}, {}, {}, {}, {}, {})

@Preview(showBackground = true, heightDp = 900)
@Composable
private fun HomeIdlePreview() = RoadPulseTheme {
    HomeScreen(HomeUi(TripState(), VehicleType.CAR, 12, 84.3, 0, wifiOnly = false, autoStop = true), previewActions)
}

@Preview(showBackground = true, heightDp = 900)
@Composable
private fun HomeRecordingPreview() = RoadPulseTheme {
    val now = System.currentTimeMillis()
    HomeScreen(
        HomeUi(
            TripState(true, now - 754_000, 6_420.0, 5_800.0, 38f, 4f, now),
            VehicleType.MOTORBIKE, 12, 84.3, 3, wifiOnly = true, autoStop = true,
        ),
        previewActions,
    )
}
