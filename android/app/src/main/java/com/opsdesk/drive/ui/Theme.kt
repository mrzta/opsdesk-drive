package com.opsdesk.drive.ui

import android.os.Build
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.material3.dynamicLightColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext

private val Light = lightColorScheme(
    primary = Color(0xFF2B5BD7),
    onPrimary = Color.White,
    primaryContainer = Color(0xFFDCE4FF),
    onPrimaryContainer = Color(0xFF001A52),
    secondaryContainer = Color(0xFFDDE4F8),
    onSecondaryContainer = Color(0xFF151C2C),
)

private val Dark = darkColorScheme(
    primary = Color(0xFFB5C6FF),
    onPrimary = Color(0xFF002A7F),
    primaryContainer = Color(0xFF0B41B2),
    onPrimaryContainer = Color(0xFFDCE4FF),
    secondaryContainer = Color(0xFF3F475A),
    onSecondaryContainer = Color(0xFFDDE4F8),
)

/** The colours of the person's wallpaper where Android offers them, otherwise the app's own blue. */
@Composable
fun DriveTheme(content: @Composable () -> Unit) {
    val dark = isSystemInDarkTheme()
    val context = LocalContext.current
    val colors = when {
        Build.VERSION.SDK_INT >= 31 && dark -> dynamicDarkColorScheme(context)
        Build.VERSION.SDK_INT >= 31 -> dynamicLightColorScheme(context)
        dark -> Dark
        else -> Light
    }
    MaterialTheme(colorScheme = colors, content = content)
}
