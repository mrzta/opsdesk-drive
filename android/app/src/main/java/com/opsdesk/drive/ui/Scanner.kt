package com.opsdesk.drive.ui

import android.Manifest
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.provider.Settings
import androidx.activity.compose.LocalActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts.RequestPermission
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import androidx.camera.view.CameraController
import androidx.camera.view.LifecycleCameraController
import androidx.camera.view.PreviewView
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.LocalLifecycleOwner
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.ReaderException
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeReader
import java.util.concurrent.Executors

@Composable
fun hasCamera() = LocalContext.current.let { remember(it) { it.packageManager.hasSystemFeature(PackageManager.FEATURE_CAMERA_ANY) } }

/**
 * The camera, until [read] is happy with a QR code. It gets each one once, and says what is wrong with it.
 * [beforeLeaving] is called before Android's settings open.
 */
@Composable
fun Scanner(beforeLeaving: () -> Unit, read: (String) -> String?) {
    val context = LocalContext.current
    val activity = LocalActivity.current
    val isAllowed = { context.checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED }
    var allowed by remember { mutableStateOf(isAllowed()) }
    // Nobody tells the app when it was allowed in Android's settings.
    LifecycleResumeEffect(Unit) {
        allowed = isAllowed()
        onPauseOrDispose {}
    }
    // Android does not ask again after somebody said no twice.
    var inSettings by remember { mutableStateOf(false) }
    val ask = rememberLauncherForActivityResult(RequestPermission()) {
        allowed = it
        inSettings = !it && activity?.shouldShowRequestPermissionRationale(Manifest.permission.CAMERA) == false
    }
    LaunchedEffect(Unit) { if (!allowed) ask.launch(Manifest.permission.CAMERA) }
    Column(
        Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(12.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        if (allowed) return@Column Camera(read)
        Text("The camera is only used for this code. Nothing is recorded or sent.", textAlign = TextAlign.Center)
        Button({
            if (inSettings) {
                beforeLeaving()
                openSettings(context)
            } else ask.launch(Manifest.permission.CAMERA)
        }) {
            Text(if (inSettings) "Allow it in Android's settings" else "Allow the camera")
        }
    }
}

private fun openSettings(context: Context) = context.startActivity(
    Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", context.packageName, null))
)

@Composable
private fun Camera(read: (String) -> String?) {
    val owner = LocalLifecycleOwner.current
    val latest by rememberUpdatedState(read)
    var problem by remember { mutableStateOf<String?>(null) }
    val worker = remember { Executors.newSingleThreadExecutor() }
    AndroidView(
        factory = { context ->
            PreviewView(context).apply {
                // The other way of drawing ignores the round corners.
                implementationMode = PreviewView.ImplementationMode.COMPATIBLE
                controller = LifecycleCameraController(context).apply {
                    setEnabledUseCases(CameraController.IMAGE_ANALYSIS)
                    setImageAnalysisAnalyzer(worker, QrReader { text -> post { problem = latest(text) } })
                    bindToLifecycle(owner)
                }
            }
        },
        modifier = Modifier.fillMaxWidth().aspectRatio(1f).clip(MaterialTheme.shapes.large)
            .semantics { contentDescription = "Camera picture. Hold it up to the code on the other device." },
        onRelease = {
            (it.controller as LifecycleCameraController).unbind()
            worker.shutdown()
        },
    )
    Text(
        problem ?: "Hold the phone so that the whole code is in the picture.",
        Modifier.semantics { liveRegion = LiveRegionMode.Polite }, textAlign = TextAlign.Center,
        color = if (problem == null) MaterialTheme.colorScheme.onSurfaceVariant else MaterialTheme.colorScheme.error,
    )
}

/** Looks for a QR code in each picture of the camera, on this phone alone. */
private class QrReader(private val found: (String) -> Unit) : ImageAnalysis.Analyzer {
    private val reader = QRCodeReader()
    private var last: String? = null

    override fun analyze(image: ImageProxy) = image.use {
        // Only how bright it is, which comes first in every picture.
        val plane = image.planes[0]
        val bytes = ByteArray(plane.buffer.remaining()).also(plane.buffer::get)
        val text = readQrCode(reader, bytes, plane.rowStride, image.width, image.height)
        if (text != null && text != last) {
            last = text
            found(text)
        }
    }
}

internal fun readQrCode(reader: QRCodeReader, bytes: ByteArray, rowLength: Int, width: Int, height: Int): String? = try {
    // The last row may end where the picture does.
    val full = if (bytes.size < rowLength * height) bytes.copyOf(rowLength * height) else bytes
    val light = PlanarYUVLuminanceSource(full, rowLength, height, 0, 0, width, height, false)
    reader.decode(BinaryBitmap(HybridBinarizer(light)), mapOf(DecodeHintType.TRY_HARDER to true)).text
} catch (_: ReaderException) {
    null
}
