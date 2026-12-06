package gh.roadpulse.app.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/** Shown once, before anything is recorded: what is shared and what never is. */
@Composable
fun ConsentScreen(onAgree: () -> Unit) {
    Column(
        Modifier
            .fillMaxSize()
            // Opaque, so the screen looks the same wherever it's drawn (screenshots too).
            .background(MaterialTheme.colorScheme.background)
            .safeDrawingPadding()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 24.dp, vertical = 28.dp),
    ) {
        Text("RoadPulse", color = Teal, fontWeight = FontWeight.Bold, fontSize = 15.sp)
        Spacer(Modifier.height(6.dp))
        Text("Help everyone know the roads", style = MaterialTheme.typography.headlineMedium, fontWeight = FontWeight.SemiBold)
        Spacer(Modifier.height(10.dp))
        Text(
            "While you share a trip, your phone measures how fast traffic moves and how rough the road is. " +
                "Put together with other drivers, it shows which roads are slow, which are bad, and roads missing from the map.",
            color = Muted,
        )
        Spacer(Modifier.height(24.dp))
        Section("Shared while you drive", listOf(
            "Position and speed, once a second",
            "Phone shaking, to measure bumps and potholes",
            "Your vehicle type",
        ))
        Section("Never shared", listOf(
            "Your name, number or contacts. There is no account",
            "Where you start and where you stop: the first and last 300 m of every trip stay on this phone",
            "Anything when you're not sharing. Sharing only starts when you press Start",
        ))
        Section("How it's used", listOf(
            "The public map shows roads, never drivers or trips",
            "Speeds per stretch of road are the median across many drivers",
            "Companies such as ride-hailing apps can buy the same road-level data",
        ))
        Spacer(Modifier.height(12.dp))
        Button(onClick = onAgree, modifier = Modifier.fillMaxWidth().height(52.dp)) {
            Text("I agree, continue", fontSize = 16.sp)
        }
        Spacer(Modifier.height(8.dp))
        Text("You can stop any time, and start over with a new anonymous ID in settings.", color = Muted, fontSize = 13.sp)
    }
}

@Composable
private fun Section(title: String, points: List<String>) {
    Text(title, fontWeight = FontWeight.SemiBold, fontSize = 15.sp)
    Spacer(Modifier.height(6.dp))
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        points.forEach { p ->
            Row {
                Text("•", color = Teal, fontWeight = FontWeight.Bold)
                Spacer(Modifier.width(10.dp))
                Text(p, fontSize = 14.sp)
            }
        }
    }
    Spacer(Modifier.height(20.dp))
}

@Preview(showBackground = true, heightDp = 900)
@Composable
private fun ConsentPreview() = RoadPulseTheme { ConsentScreen {} }
