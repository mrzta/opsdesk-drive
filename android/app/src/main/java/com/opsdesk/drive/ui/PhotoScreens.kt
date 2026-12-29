package com.opsdesk.drive.ui

import android.graphics.Bitmap
import android.graphics.SurfaceTexture
import android.media.AudioAttributes
import android.media.MediaPlayer
import android.text.format.DateUtils
import android.view.Surface
import android.view.TextureView
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.gestures.rememberTransformableState
import androidx.compose.foundation.gestures.transformable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.GridItemSpan
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.outlined.OpenInNew
import androidx.compose.material.icons.filled.CheckCircle
import androidx.compose.material.icons.filled.Image
import androidx.compose.material.icons.filled.Movie
import androidx.compose.material.icons.filled.Pause
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Slider
import androidx.compose.material3.SliderDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.lifecycle.compose.LifecycleResumeEffect
import com.opsdesk.drive.DriveModel
import com.opsdesk.drive.Gallery
import com.opsdesk.drive.decodePicture
import com.opsdesk.drive.ffi.NodeSummary
import com.opsdesk.drive.inPhotos
import com.opsdesk.drive.isVideo
import com.opsdesk.drive.photosOf
import java.time.LocalDate
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle
import kotlin.concurrent.thread
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext

/** Zoomed in further than this shows no more detail, and costs a lot of memory. */
private const val LARGEST_SHOWN = 3072

/** All pictures and videos by day. */
@Composable
fun PhotoGrid(
    model: DriveModel, selected: Set<String>, open: (NodeSummary) -> Unit, select: (NodeSummary) -> Unit,
    empty: @Composable () -> Unit,
) {
    val days = remember(model.nodes) { photosOf(model.nodes) }
    if (days.isEmpty()) return empty()
    LazyVerticalGrid(
        GridCells.Adaptive(108.dp), Modifier.fillMaxSize(),
        contentPadding = PaddingValues(bottom = 16.dp),
        horizontalArrangement = Arrangement.spacedBy(2.dp),
        verticalArrangement = Arrangement.spacedBy(2.dp),
    ) {
        days.forEach { (day, photos) ->
            item(day.toString(), { GridItemSpan(maxLineSpan) }, "day") {
                Text(
                    title(day), Modifier.padding(16.dp, 18.dp, 16.dp, 8.dp),
                    style = MaterialTheme.typography.titleSmall,
                )
            }
            items(photos, { it.nodeId }, contentType = { "photo" }) {
                PhotoTile(model, it, it.nodeId in selected, open, select)
            }
        }
    }
}

/**
 * Photos and videos that show what the words say, the best first. Empty for a moment, and while photo
 * search is off.
 */
@Composable
fun photosShowing(model: DriveModel, words: String): List<NodeSummary> {
    val wanted = words.trim()
    val found by produceState<Pair<String, List<NodeSummary>>>("" to emptyList(), wanted, model.nodes) {
        // Until there is a pause in the typing.
        delay(350)
        value = wanted to model.findPhotos(wanted)
    }
    return if (found.first == wanted) found.second else emptyList()
}

/** Photos that fit a search, by their name and by what they show. */
@Composable
fun FoundPhotos(
    model: DriveModel, query: String, selected: Set<String>, open: (NodeSummary) -> Unit,
    select: (NodeSummary) -> Unit, turnOn: () -> Unit,
) {
    val words = query.trim()
    val showing = photosShowing(model, words)
    val named = remember(model.nodes, words) {
        if (words.isEmpty()) emptyList()
        else model.nodes.filter { inPhotos(it) && it.name.contains(words, ignoreCase = true) }
    }
    val all = remember(showing, named) { (named + showing).distinctBy { it.nodeId } }
    LazyVerticalGrid(
        GridCells.Adaptive(108.dp), Modifier.fillMaxSize(),
        contentPadding = PaddingValues(bottom = 16.dp),
        horizontalArrangement = Arrangement.spacedBy(2.dp),
        verticalArrangement = Arrangement.spacedBy(2.dp),
    ) {
        if (!model.finder.on) item("off", { GridItemSpan(maxLineSpan) }, "text") {
            Column(Modifier.padding(16.dp), Arrangement.spacedBy(8.dp)) {
                Text("This only looks at names. The phone can also find photos by what they show, such as \"dog on a beach\".")
                Button(turnOn) { Text("Turn it on") }
            }
        } else if (all.isEmpty()) item("none", { GridItemSpan(maxLineSpan) }, "text") {
            Text(
                when {
                    words.length < 2 -> "Say what the photo shows, such as \"dog on a beach\"."
                    !model.finder.ready -> "Photo search is still getting ready. See Account for how far it is."
                    else -> "Nothing found so far. Try other words."
                },
                Modifier.padding(16.dp), MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        items(all, { it.nodeId }, contentType = { "photo" }) {
            PhotoTile(model, it, it.nodeId in selected, open, select)
        }
    }
}

private fun title(day: LocalDate): String {
    val today = LocalDate.now()
    return when (day) {
        today -> "Today"
        today.minusDays(1) -> "Yesterday"
        else -> day.format(DateTimeFormatter.ofLocalizedDate(FormatStyle.LONG))
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun PhotoTile(
    model: DriveModel, node: NodeSummary, selected: Boolean,
    open: (NodeSummary) -> Unit, select: (NodeSummary) -> Unit,
) {
    Box(
        Modifier.aspectRatio(1f).background(MaterialTheme.colorScheme.surfaceContainerHigh)
            .combinedClickable(onLongClick = { select(node) }) { open(node) }
            .semantics {
                contentDescription = node.name
                this.selected = selected
            },
        Alignment.Center,
    ) {
        val inside = if (selected) Modifier.padding(12.dp).clip(RoundedCornerShape(12.dp)) else Modifier
        Preview(model, node, true, inside.fillMaxSize()) {
            Icon(
                if (isVideo(node)) Icons.Filled.Movie else Icons.Filled.Image, null, Modifier.size(28.dp),
                MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.5f),
            )
        }
        if (isVideo(node)) {
            Icon(
                Icons.Filled.PlayArrow, null,
                Modifier.align(Alignment.BottomEnd).padding(6.dp).size(22.dp)
                    .background(Color.Black.copy(alpha = 0.5f), CircleShape),
                Color.White,
            )
        }
        if (selected) {
            Icon(
                Icons.Filled.CheckCircle, null, Modifier.align(Alignment.TopStart).padding(4.dp),
                MaterialTheme.colorScheme.primary,
            )
        }
    }
}

/** A small copy of the picture. [fetch] allows making it from the file in the drive. */
@Composable
fun Preview(
    model: DriveModel, node: NodeSummary, fetch: Boolean, modifier: Modifier = Modifier,
    until: @Composable () -> Unit,
) {
    val small by produceState(model.previews.ready(node), node.nodeId, node.version) {
        if (value == null) value = model.previewOf(node, fetch)
    }
    val shown = small
    if (shown == null) until()
    else Image(shown.asImageBitmap(), null, modifier, contentScale = ContentScale.Crop)
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun GalleryScreen(model: DriveModel, gallery: Gallery) {
    BackHandler { model.closePreview() }
    val pages = rememberPagerState(gallery.start) { gallery.nodes.size }
    val now = gallery.nodes[pages.settledPage]
    var bars by remember { mutableStateOf(true) }
    var zoomed by remember { mutableStateOf(false) }
    Scaffold(
        containerColor = Color.Black,
        topBar = {
            if (bars) {
                TopAppBar(
                    title = { Text(now.name, maxLines = 1, overflow = TextOverflow.Ellipsis) },
                    navigationIcon = {
                        IconButton(model::closePreview) { Icon(Icons.AutoMirrored.Filled.ArrowBack, "Back") }
                    },
                    actions = {
                        IconButton({ model.openElsewhere(now) }) {
                            Icon(Icons.AutoMirrored.Outlined.OpenInNew, "Open in another app")
                        }
                    },
                    colors = TopAppBarDefaults.topAppBarColors(
                        Color.Black, titleContentColor = Color.White,
                        navigationIconContentColor = Color.White, actionIconContentColor = Color.White,
                    ),
                )
            }
        },
    ) { inside ->
        HorizontalPager(
            pages, Modifier.fillMaxSize().padding(inside), key = { gallery.nodes[it].nodeId },
            userScrollEnabled = !zoomed, beyondViewportPageCount = 1,
        ) { at ->
            val node = gallery.nodes[at]
            val front = pages.settledPage == at
            Box(Modifier.fillMaxSize(), Alignment.Center) {
                if (isVideo(node)) VideoPage(model, node, front, bars) { bars = !bars }
                else PicturePage(model, node, front, { zoomed = it }) { bars = !bars }
            }
        }
    }
}

@Composable
private fun Problem(text: String) =
    Text(text, Modifier.padding(32.dp), color = Color.White, textAlign = TextAlign.Center)

@Composable
private fun PicturePage(
    model: DriveModel, node: NodeSummary, front: Boolean, onZoom: (Boolean) -> Unit, onTap: () -> Unit,
) {
    var problem by remember { mutableStateOf<String?>(null) }
    val picture by produceState<Bitmap?>(null, node.nodeId, node.version) {
        model.contents(node).onSuccess { bytes ->
            value = withContext(Dispatchers.Default) { runCatching { decodePicture(bytes, LARGEST_SHOWN) }.getOrNull() }
            if (value == null) problem = "This picture can't be shown here."
        }.onFailure { problem = model.explain(it) }
    }
    var zoom by remember { mutableFloatStateOf(1f) }
    var at by remember { mutableStateOf(Offset.Zero) }
    val set = { to: Float, place: Offset ->
        zoom = to
        at = if (to == 1f) Offset.Zero else place
        onZoom(to > 1f)
    }
    LaunchedEffect(front) { if (!front && zoom > 1f) set(1f, Offset.Zero) }
    val change = rememberTransformableState { by, moved, _ -> set((zoom * by).coerceIn(1f, 8f), at + moved) }
    val shown = picture ?: model.previews.ready(node)
    val wrong = problem
    if (wrong != null) return Problem(wrong)
    if (shown != null) {
        Image(
            remember(shown) { shown.asImageBitmap() }, node.name,
            Modifier.fillMaxSize().clipToBounds()
                .pointerInput(Unit) {
                    detectTapGestures(
                        onTap = { onTap() },
                        onDoubleTap = { set(if (zoom > 1f) 1f else 3f, Offset.Zero) },
                    )
                }
                // At its normal size, one finger goes to the next picture.
                .transformable(change, canPan = { zoom > 1f })
                .graphicsLayer(scaleX = zoom, scaleY = zoom, translationX = at.x, translationY = at.y),
        )
    }
    if (picture == null) CircularProgressIndicator(color = Color.White)
}

private const val CANT_PLAY = "This video can't be played here. Try to open it in another app."

@Composable
private fun VideoPage(model: DriveModel, node: NodeSummary, front: Boolean, bars: Boolean, onTap: () -> Unit) {
    if (!front) {
        Preview(model, node, true, Modifier.fillMaxSize()) {}
        return
    }
    var player by remember { mutableStateOf<MediaPlayer?>(null) }
    var surface by remember { mutableStateOf<Surface?>(null) }
    var problem by remember { mutableStateOf<String?>(null) }
    var ready by remember { mutableStateOf(false) }
    var playing by remember { mutableStateOf(false) }
    var waiting by remember { mutableStateOf(false) }
    var position by remember { mutableIntStateOf(0) }
    var dragged by remember { mutableStateOf<Float?>(null) }
    var shape by remember { mutableFloatStateOf(16f / 9f) }

    LaunchedEffect(node.nodeId, node.version) {
        val source = model.video(node).getOrElse {
            problem = model.explain(it)
            return@LaunchedEffect
        }
        val made = MediaPlayer()
        player = made
        made.setAudioAttributes(
            AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA)
                .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE).build()
        )
        made.setOnPreparedListener {
            ready = true
            it.start()
            playing = true
        }
        made.setOnVideoSizeChangedListener { _, width, height ->
            if (width > 0 && height > 0) shape = width.toFloat() / height
        }
        made.setOnInfoListener { _, what, _ ->
            if (what == MediaPlayer.MEDIA_INFO_BUFFERING_START) waiting = true
            if (what == MediaPlayer.MEDIA_INFO_BUFFERING_END) waiting = false
            // Otherwise only the sound would play.
            if (what == MediaPlayer.MEDIA_INFO_VIDEO_NOT_PLAYING) {
                playing = false
                problem = CANT_PLAY
            }
            false
        }
        made.setOnCompletionListener { playing = false }
        made.setOnErrorListener { _, _, _ ->
            ready = false
            playing = false
            problem = CANT_PLAY
            true
        }
        runCatching {
            made.setDataSource(source)
            made.prepareAsync()
        }.onFailure { problem = CANT_PLAY }
    }
    // Letting go waits for a read that is still under way, which can take as long as the network does.
    DisposableEffect(Unit) { onDispose { player?.let { thread { it.release() } } } }
    LaunchedEffect(player, surface) { player?.let { runCatching { it.setSurface(surface) } } }
    LaunchedEffect(playing) {
        while (playing) {
            player?.let { position = it.currentPosition }
            delay(250)
        }
    }
    LifecycleResumeEffect(Unit) {
        onPauseOrDispose {
            if (playing) runCatching { player?.pause() }
            playing = false
        }
    }

    val wrong = problem
    if (wrong != null) return Problem(wrong)
    AndroidView(
        { context ->
            TextureView(context).apply {
                surfaceTextureListener = object : TextureView.SurfaceTextureListener {
                    override fun onSurfaceTextureAvailable(texture: SurfaceTexture, width: Int, height: Int) {
                        surface = Surface(texture)
                    }
                    override fun onSurfaceTextureSizeChanged(texture: SurfaceTexture, width: Int, height: Int) {}
                    override fun onSurfaceTextureUpdated(texture: SurfaceTexture) {}
                    override fun onSurfaceTextureDestroyed(texture: SurfaceTexture): Boolean {
                        surface = null
                        return true
                    }
                }
            }
        },
        Modifier.aspectRatio(shape),
        update = { it.keepScreenOn = playing },
    )
    Box(Modifier.fillMaxSize().clickable(remember { MutableInteractionSource() }, null, onClick = onTap))
    if (!ready || waiting) CircularProgressIndicator(color = Color.White)
    if (ready && bars) {
        val length = player?.duration?.coerceAtLeast(1) ?: 1
        Box(Modifier.fillMaxSize(), Alignment.BottomCenter) {
            Row(
                Modifier.fillMaxWidth().background(Color.Black.copy(alpha = 0.5f)).navigationBarsPadding().padding(8.dp),
                Arrangement.spacedBy(8.dp), Alignment.CenterVertically,
            ) {
                IconButton({
                    player?.let { if (playing) it.pause() else it.start() }
                    playing = !playing
                }) {
                    if (playing) Icon(Icons.Filled.Pause, "Pause", tint = Color.White)
                    else Icon(Icons.Filled.PlayArrow, "Play", tint = Color.White)
                }
                Time(dragged?.toInt() ?: position)
                Slider(
                    (dragged ?: position.toFloat()).coerceIn(0f, length.toFloat()), { dragged = it },
                    Modifier.weight(1f).semantics { contentDescription = "Place in the video" },
                    onValueChangeFinished = {
                        dragged?.let {
                            position = it.toInt()
                            player?.seekTo(it.toLong(), MediaPlayer.SEEK_CLOSEST)
                        }
                        dragged = null
                    },
                    valueRange = 0f..length.toFloat(),
                    colors = SliderDefaults.colors(Color.White, Color.White, inactiveTrackColor = Color.White.copy(alpha = 0.3f)),
                )
                Time(length)
            }
        }
    }
}

@Composable
private fun Time(milliseconds: Int) = Text(
    DateUtils.formatElapsedTime(milliseconds / 1000L), color = Color.White, style = MaterialTheme.typography.bodySmall,
)
