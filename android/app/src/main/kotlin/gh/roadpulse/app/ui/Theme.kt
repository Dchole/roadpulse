package gh.roadpulse.app.ui

import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color

val Teal = Color(0xFF0F766E)
val Ink = Color(0xFF0F172A)
val Muted = Color(0xFF64748B)
val StopRed = Color(0xFFDC2626)

private val colors = lightColorScheme(
    primary = Teal,
    onPrimary = Color.White,
    primaryContainer = Color(0xFFCCFBF1),
    onPrimaryContainer = Color(0xFF134E4A),
    secondaryContainer = Color(0xFFCCFBF1),
    onSecondaryContainer = Color(0xFF134E4A),
    background = Color(0xFFF8FAFC),
    surface = Color.White,
    onSurface = Ink,
    onSurfaceVariant = Muted,
    surfaceContainerLow = Color.White,
    outlineVariant = Color(0xFFE2E8F0),
    error = StopRed,
)

@Composable
fun RoadPulseTheme(content: @Composable () -> Unit) = MaterialTheme(colorScheme = colors, content = content)
