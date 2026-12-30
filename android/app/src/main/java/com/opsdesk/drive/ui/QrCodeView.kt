package com.opsdesk.drive.ui

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.size
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import com.opsdesk.drive.ffi.qrCodeFor
import kotlin.math.floor

/** The empty margin a camera needs around a code, in modules. */
private const val MARGIN = 4

/** A QR code for another device's camera: dark on white in every theme. Nothing if [text] is too long for one. */
@Composable
fun QrCodeView(text: String, name: String, modifier: Modifier = Modifier) {
    val code = remember(text) { runCatching { qrCodeFor(text) }.getOrNull() } ?: return
    val side = code.side.toInt()
    Canvas(modifier.size(240.dp).background(Color.White).semantics { contentDescription = name }) {
        // Whole pixels for each module, as lines would show between them otherwise.
        val cell = floor(size.minDimension / (side + 2 * MARGIN)).coerceAtLeast(1f)
        val edge = (size.minDimension - cell * side) / 2
        for (y in 0 until side) {
            var x = 0
            while (x < side) {
                val start = x
                while (x < side && code.modules[y * side + x].toInt() == 1) x++
                if (x > start) drawRect(Color.Black, Offset(edge + start * cell, edge + y * cell), Size((x - start) * cell, cell))
                x++
            }
        }
    }
}
