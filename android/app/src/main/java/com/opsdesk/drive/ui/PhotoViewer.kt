package com.opsdesk.drive.ui

import android.app.Activity
import android.content.Context
import android.content.ContextWrapper
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.ImageDecoder
import android.graphics.SurfaceTexture
import android.graphics.drawable.Animatable
import android.graphics.drawable.AnimatedImageDrawable
import android.graphics.drawable.Drawable
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.media.MediaPlayer
import android.net.Uri
import android.os.Build
import android.text.format.DateUtils
import android.view.Surface
import android.view.TextureView
import android.widget.ImageView
import androidx.activity.compose.BackHandler
import androidx.activity.compose.LocalActivity
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.animate
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.Orientation
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.calculateCentroid
import androidx.compose.foundation.gestures.calculatePan
import androidx.compose.foundation.gestures.calculateZoom
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.gestures.draggable
import androidx.compose.foundation.gestures.rememberDraggableState
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.VolumeOff
import androidx.compose.material.icons.automirrored.filled.VolumeUp
import androidx.compose.material.icons.filled.Forward10
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.Pause
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.Repeat
import androidx.compose.material.icons.filled.RepeatOn
import androidx.compose.material.icons.filled.Replay10
import androidx.compose.material.icons.filled.Star
import androidx.compose.material.icons.outlined.CalendarMonth
import androidx.compose.material.icons.outlined.Delete
import androidx.compose.material.icons.outlined.Folder
import androidx.compose.material.icons.outlined.Info
import androidx.compose.material.icons.outlined.InsertDriveFile
import androidx.compose.material.icons.outlined.PhotoAlbum
import androidx.compose.material.icons.outlined.PhotoCamera
import androidx.compose.material.icons.outlined.Place
import androidx.compose.material.icons.outlined.Share
import androidx.compose.material.icons.outlined.StarOutline
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DatePicker
import androidx.compose.material3.DatePickerDialog
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ListItem
import androidx.compose.material3.ListItemDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Slider
import androidx.compose.material3.SliderDefaults
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TimePicker
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.material3.rememberDatePickerState
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.material3.rememberTimePickerState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.positionChanged
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.toSize
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.view.WindowCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleResumeEffect
import com.opsdesk.drive.DriveModel
import com.opsdesk.drive.Gallery
import com.opsdesk.drive.RemoteVideo
import com.opsdesk.drive.decodePicture
import com.opsdesk.drive.ffi.NodeSummary
import com.opsdesk.drive.ffi.PhotoDetails
import com.opsdesk.drive.isVideo
import java.nio.ByteBuffer
import java.time.Instant
import java.time.LocalDate
import java.time.LocalDateTime
import java.time.ZoneId
import java.time.ZoneOffset
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle
import java.util.Locale
import kotlin.concurrent.thread
import kotlin.math.abs
import kotlin.math.roundToInt
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/** Zoomed in further than this shows no more detail, and costs a lot of memory. */
private const val LARGEST_SHOWN = 3072
private const val CANT_PLAY = "This video can't be played here. Try to open it in another app."
private val SHADE = Color.Black.copy(alpha = 0.6f)

/** On the clock of the place where it was taken, which is how it was noted. */
private fun whenTaken(node: NodeSummary): LocalDateTime? =
    node.datedAt?.let { LocalDateTime.ofEpochSecond(it, 0, ZoneOffset.UTC) }

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun GalleryScreen(model: DriveModel, gallery: Gallery) {
    if (gallery.nodes.isEmpty()) {
        LaunchedEffect(Unit) { model.closePreview() }
        return
    }
    LightStatusBar()
    val pages = rememberPagerState(gallery.start) { gallery.nodes.size }
    val there = if (gallery.inShared) model.shared?.nodes.orEmpty() else model.nodes
    val byId = remember(there) { there.associateBy { it.nodeId } }
    // As it is now, as its star or albums may have changed since the gallery opened.
    val current = { at: Int -> gallery.nodes[at.coerceIn(gallery.nodes.indices)].let { byId[it.nodeId] ?: it } }
    val now = current(pages.settledPage)
    var bars by remember { mutableStateOf(true) }
    var zoomed by remember { mutableStateOf(false) }
    var details by remember { mutableStateOf(false) }
    var album by remember { mutableStateOf(false) }
    var link by remember { mutableStateOf(false) }
    var more by remember { mutableStateOf(false) }
    var slides by remember { mutableStateOf(false) }
    var pulled by remember { mutableFloatStateOf(0f) }
    val scope = rememberCoroutineScope()
    val close = {
        model.lastSeen = now.nodeId
        model.closePreview()
    }
    BackHandler { if (slides) slides = false else close() }
    // The photo that was zoomed may be gone.
    LaunchedEffect(now.nodeId) { zoomed = false }
    val view = LocalView.current
    DisposableEffect(slides) {
        view.keepScreenOn = slides
        onDispose { view.keepScreenOn = false }
    }
    val snackbars = Messages(model)
    LaunchedEffect(slides, pages.settledPage) {
        if (!slides) return@LaunchedEffect
        bars = false
        // A video goes on to the next by itself when it ends.
        if (isVideo(now)) return@LaunchedEffect
        delay(4000)
        if (pages.settledPage < gallery.nodes.lastIndex) pages.animateScrollToPage(pages.settledPage + 1) else slides = false
    }

    Box(Modifier.fillMaxSize().background(Color.Black.copy(alpha = (1f - abs(pulled) / 1600f).coerceIn(0.4f, 1f)))) {
        HorizontalPager(
            pages,
            Modifier.fillMaxSize().graphicsLayer { translationY = pulled }.draggable(
                rememberDraggableState { pulled += it }, Orientation.Vertical, enabled = !zoomed,
                onDragStopped = { speed ->
                    when {
                        pulled > 260 || pulled > 40 && speed > 1800 -> close()
                        else -> {
                            if (pulled < -160 || pulled < -40 && speed < -1800) details = true
                            animate(pulled, 0f) { value, _ -> pulled = value }
                        }
                    }
                },
            ),
            key = { gallery.nodes[it].nodeId }, userScrollEnabled = !zoomed, beyondViewportPageCount = 1, pageSpacing = 16.dp,
        ) { at ->
            val node = current(at)
            val front = pages.settledPage == at
            val tap = {
                bars = !bars
                slides = false
            }
            Box(Modifier.fillMaxSize(), Alignment.Center) {
                if (isVideo(node)) VideoPage(model, node, front, bars, tap) {
                    if (slides && at < gallery.nodes.lastIndex) scope.launch { pages.animateScrollToPage(at + 1) }
                    else slides = false
                } else PicturePage(model, node, front, { zoomed = it }, tap)
            }
        }
        AnimatedVisibility(bars, Modifier.align(Alignment.TopCenter), enter = fadeIn(), exit = fadeOut()) {
            TopAppBar(
                title = {
                    val taken = whenTaken(now)
                    if (taken == null) Text(now.name, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    else Column {
                        Text(taken.format(DateTimeFormatter.ofLocalizedDate(FormatStyle.MEDIUM)), maxLines = 1)
                        Text(
                            taken.format(DateTimeFormatter.ofLocalizedTime(FormatStyle.SHORT)), maxLines = 1,
                            style = MaterialTheme.typography.bodySmall,
                        )
                    }
                },
                navigationIcon = { IconButton(close) { Icon(Icons.AutoMirrored.Filled.ArrowBack, "Back") } },
                actions = {
                    if (!gallery.inShared) IconButton({ model.star(now) }) {
                        if (now.starred) Icon(Icons.Filled.Star, "Remove from Starred")
                        else Icon(Icons.Outlined.StarOutline, "Add to Starred")
                    }
                    Box {
                        IconButton({ more = true }) { Icon(Icons.Filled.MoreVert, "More") }
                        DropdownMenu(more, { more = false }) {
                            val item = @Composable { text: String, work: () -> Unit ->
                                DropdownMenuItem({ Text(text) }, {
                                    more = false
                                    work()
                                })
                            }
                            if (gallery.nodes.size > 1) item("Slideshow") { slides = true }
                            if (!gallery.inShared) item("Share a link") { link = true }
                            item("Save to this phone") { model.saveToPhone(listOf(now)) }
                            item("Open in another app") { model.openElsewhere(now) }
                            if (!gallery.inShared) item("Show in Files") { model.showInFiles(now) }
                        }
                    }
                },
                colors = TopAppBarDefaults.topAppBarColors(
                    SHADE, titleContentColor = Color.White,
                    navigationIconContentColor = Color.White, actionIconContentColor = Color.White,
                ),
            )
        }
        AnimatedVisibility(bars, Modifier.align(Alignment.BottomCenter), enter = fadeIn(), exit = fadeOut()) {
            Row(Modifier.fillMaxWidth().background(SHADE).navigationBarsPadding().height(ACTIONS)) {
                Tool(Icons.Outlined.Share, "Share") { model.sendFiles(listOf(now)) }
                if (!gallery.inShared) Tool(Icons.Outlined.PhotoAlbum, "Album") { album = true }
                Tool(Icons.Outlined.Info, "Details") { details = true }
                // In a shared folder that is done from its list, where it is clear whose files these are.
                if (!gallery.inShared) Tool(Icons.Outlined.Delete, "Delete") {
                    val id = now.nodeId
                    if (gallery.take(id)) model.moveToTrash(setOf(id)) {
                        // Undone, or it did not work.
                        val at = gallery.back(id)
                        if (at >= 0) pages.requestScrollToPage(at)
                    }
                }
            }
        }
    }
    Box(Modifier.fillMaxSize().navigationBarsPadding().padding(bottom = ACTIONS), Alignment.BottomCenter) {
        Column {
            SnackbarHost(snackbars)
            TransferBar(model.transfers)
        }
    }
    if (details) Details(model, now, gallery.inShared) { details = false }
    if (link) ShareDialog(now, { link = false }) { days, password -> model.share(now, days, password) }
    if (album) AlbumDialog(model, { album = false }) { model.addToAlbum(setOf(now.nodeId), it) }
}

/** The clock and the battery in white, as the viewer is black in every theme. */
@Composable
private fun LightStatusBar() {
    val window = LocalActivity.current?.window ?: return
    DisposableEffect(window) {
        val icons = WindowCompat.getInsetsController(window, window.decorView)
        val before = icons.isAppearanceLightStatusBars to icons.isAppearanceLightNavigationBars
        icons.isAppearanceLightStatusBars = false
        icons.isAppearanceLightNavigationBars = false
        onDispose {
            icons.isAppearanceLightStatusBars = before.first
            icons.isAppearanceLightNavigationBars = before.second
        }
    }
}

private val ACTIONS = 64.dp

@Composable
private fun RowScope.Tool(icon: ImageVector, text: String, onClick: () -> Unit) = Column(
    Modifier.weight(1f).height(ACTIONS).clickable(onClick = onClick), Arrangement.Center, Alignment.CenterHorizontally,
) {
    Icon(icon, null, tint = Color.White)
    Text(text, color = Color.White, style = MaterialTheme.typography.labelSmall)
}

@Composable
private fun Problem(text: String, again: (() -> Unit)? = null) = Column(
    Modifier.padding(32.dp).background(SHADE, RoundedCornerShape(16.dp)).padding(16.dp),
    horizontalAlignment = Alignment.CenterHorizontally,
) {
    Text(text, color = Color.White, textAlign = TextAlign.Center)
    if (again != null) TextButton(again) { Text("Try again", color = Color.White) }
}

@Composable
private fun PicturePage(
    model: DriveModel, node: NodeSummary, front: Boolean, onZoom: (Boolean) -> Unit, onTap: () -> Unit,
) {
    var problem by remember { mutableStateOf<String?>(null) }
    var tries by remember { mutableIntStateOf(0) }
    var moving by remember(node.contentId) { mutableStateOf<Drawable?>(null) }
    // Another star or album does not change the picture.
    val picture by produceState(model.whole[node.contentId], node.nodeId, node.contentId, tries) {
        if (value != null) return@produceState
        problem = null
        model.contents(node).onSuccess { bytes ->
            // Shown as a picture until it moves.
            if (node.mimeType in MOVING && Build.VERSION.SDK_INT >= 28) moving = withContext(Dispatchers.Default) {
                runCatching { ImageDecoder.decodeDrawable(ImageDecoder.createSource(ByteBuffer.wrap(bytes))) }.getOrNull()
            } as? AnimatedImageDrawable
            value = withContext(Dispatchers.Default) { runCatching { decodePicture(bytes, LARGEST_SHOWN) }.getOrNull() }
            value?.let {
                // One that moves has to be read again the next time.
                if (node.contentId.isNotEmpty() && moving == null) model.whole.put(node.contentId, it)
                model.keepPreview(node, it)
            }
            if (value == null) problem = "This phone can't show this kind of picture. Another app may."
        }.onFailure { problem = model.explain(it) }
    }
    val small by produceState(model.previews.ready(node), node.contentId) {
        if (value == null) value = model.previewOf(node, false)
    }
    var zoom by remember { mutableFloatStateOf(1f) }
    var at by remember { mutableStateOf(Offset.Zero) }
    var room by remember { mutableStateOf(IntSize.Zero) }
    /** So that the place [about], as seen from the middle, stays under the fingers. */
    val set = { to: Float, about: Offset, moved: Offset ->
        val next = to.coerceIn(1f, 8f)
        val edge = room.toSize() * ((next - 1) / 2)
        val place = (at - about) * (next / zoom) + about + moved
        at = Offset(place.x.coerceIn(-edge.width, edge.width), place.y.coerceIn(-edge.height, edge.height))
        zoom = next
        onZoom(next > 1f)
    }
    LaunchedEffect(front) { if (!front && zoom > 1f) set(1f, Offset.Zero, Offset.Zero) }
    val shown = picture ?: small
    val wrong = problem
    val drawable = moving
    if (drawable != null && zoom == 1f) return AndroidView(
        { ImageView(it).apply { scaleType = ImageView.ScaleType.FIT_CENTER } },
        Modifier.fillMaxSize().clickable(remember { MutableInteractionSource() }, null, onClick = onTap),
        update = {
            it.setImageDrawable(drawable)
            (drawable as? Animatable)?.let { moves -> if (front) moves.start() else moves.stop() }
        },
        onRelease = { (drawable as? Animatable)?.stop() },
    )
    if (shown != null) {
        Image(
            remember(shown) { shown.asImageBitmap() }, node.name,
            Modifier.fillMaxSize().clipToBounds().onSizeChanged { room = it }
                .pointerInput(Unit) {
                    val middle = { place: Offset -> place - Offset(size.width / 2f, size.height / 2f) }
                    detectTapGestures(
                        onTap = { onTap() },
                        onDoubleTap = { set(if (zoom > 1f) 1f else 3f, middle(it), Offset.Zero) },
                    )
                }
                .pointerInput(Unit) {
                    awaitEachGesture {
                        awaitFirstDown(requireUnconsumed = false)
                        do {
                            val event = awaitPointerEvent()
                            // At its normal size, one finger goes to the next picture.
                            if (zoom > 1f || event.changes.count { it.pressed } > 1) {
                                val about = event.calculateCentroid(useCurrent = false)
                                if (about != Offset.Unspecified) {
                                    val middle = Offset(size.width / 2f, size.height / 2f)
                                    set(zoom * event.calculateZoom(), about - middle, event.calculatePan())
                                    event.changes.forEach { if (it.positionChanged()) it.consume() }
                                }
                            }
                        } while (event.changes.any { it.pressed })
                    }
                }
                .graphicsLayer(scaleX = zoom, scaleY = zoom, translationX = at.x, translationY = at.y),
        )
    }
    if (picture == null && wrong == null) CircularProgressIndicator(color = Color.White)
    // The small picture stays, so that there is something to see at least.
    val again: () -> Unit = { tries++ }
    if (wrong != null) Problem(wrong, again.takeIf { picture == null })
}

/** Formats that can move. */
private val MOVING = setOf("image/gif", "image/webp")

/** Whether the screen only goes away to come back in another shape. */
fun turning(context: Context): Boolean {
    var at = context
    while (at is ContextWrapper && at !is Activity) at = at.baseContext
    return (at as? Activity)?.isChangingConfigurations == true
}

private val SPEEDS = listOf(1f, 1.5f, 2f, 0.5f)

@Composable
private fun VideoPage(
    model: DriveModel, node: NodeSummary, front: Boolean, bars: Boolean, onTap: () -> Unit, onEnd: () -> Unit,
) {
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
    var speed by remember { mutableFloatStateOf(1f) }
    // Only while the app is in front. A video that is still loading must not start in somebody's pocket.
    var inFront by remember { mutableStateOf(true) }
    val sound = LocalContext.current.getSystemService(AudioManager::class.java)
    val focus = remember {
        AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).build())
            .setOnAudioFocusChangeListener {
                // Such as a call. Somebody who wants to go on presses play.
                if (it == AudioManager.AUDIOFOCUS_LOSS || it == AudioManager.AUDIOFOCUS_LOSS_TRANSIENT) {
                    runCatching { player?.pause() }
                    playing = false
                }
            }.build()
    }
    val play = { on: Boolean ->
        player?.let {
            if (on && !model.muteVideos) sound.requestAudioFocus(focus)
            runCatching { if (on) it.start() else it.pause() }
            playing = on
        }
        Unit
    }

    var tries by remember { mutableIntStateOf(0) }
    var offline by remember { mutableStateOf(false) }

    LaunchedEffect(node.nodeId, node.contentId, tries) {
        problem = null
        offline = false
        ready = false
        player?.let { before -> thread { before.release() } }
        player = null
        // Whoever goes on to the next one meanwhile must not leave it open.
        val source = withContext(NonCancellable) { model.video(node) }.getOrElse {
            problem = model.explain(it)
            offline = true
            return@LaunchedEffect
        }
        if (!isActive) return@LaunchedEffect source.close()
        val made = MediaPlayer()
        player = made
        made.setAudioAttributes(
            AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA)
                .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE).build()
        )
        made.setOnPreparedListener {
            ready = true
            it.isLooping = model.loopVideos
            if (model.muteVideos) it.setVolume(0f, 0f)
            // The phone was turned: goes on where it was.
            val before = model.watched?.takeIf { (file, _, _) -> file == node.nodeId }
            model.watched = null
            if (before != null) {
                position = before.second
                it.seekTo(before.second.toLong(), MediaPlayer.SEEK_CLOSEST)
            }
            if (inFront && before?.third != false) play(true)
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
        made.setOnCompletionListener {
            playing = false
            onEnd()
        }
        made.setOnErrorListener { _, _, _ ->
            ready = false
            playing = false
            // Without the connection it cannot go on, whatever kind of video it is.
            val lost = (source as? RemoteVideo)?.problem
            problem = lost?.let(model::explain) ?: CANT_PLAY
            offline = lost != null
            true
        }
        runCatching {
            made.setDataSource(source)
            made.prepareAsync()
        }.onFailure { problem = CANT_PLAY }
    }
    // Letting go waits for a read that is still under way, which can take as long as the network does.
    DisposableEffect(Unit) {
        onDispose {
            sound.abandonAudioFocusRequest(focus)
            player?.let { thread { it.release() } }
        }
    }
    LaunchedEffect(player, surface) { player?.let { runCatching { it.setSurface(surface) } } }
    LaunchedEffect(playing) {
        while (playing) {
            player?.let { position = it.currentPosition }
            delay(250)
        }
    }
    val context = LocalContext.current
    LifecycleResumeEffect(Unit) {
        inFront = true
        if (ready) model.watched = null
        onPauseOrDispose {
            inFront = false
            // The app goes away or the phone is turned, so that it goes on where it was. Opened again, it starts
            // at the beginning. One that is still loading keeps what was noted before.
            val leaves = turning(context) || !lifecycle.currentState.isAtLeast(Lifecycle.State.RESUMED)
            if (ready && leaves) model.watched = Triple(node.nodeId, position, playing && turning(context))
            if (playing) runCatching { player?.pause() }
            playing = false
        }
    }

    val wrong = problem
    if (wrong != null) {
        Preview(model, node, false, Modifier.fillMaxSize()) {}
        val again: () -> Unit = { tries++ }
        return Problem(wrong, again.takeIf { offline })
    }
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
    val length = if (ready) player?.duration?.coerceAtLeast(1) ?: 1 else 1
    val go = { to: Int ->
        position = to.coerceIn(0, length)
        player?.seekTo(position.toLong(), MediaPlayer.SEEK_CLOSEST)
    }
    Box(
        Modifier.fillMaxSize().pointerInput(ready, length) {
            detectTapGestures(
                onTap = { onTap() },
                // As in other players: on the right side ahead, on the left side back.
                onDoubleTap = { if (ready) go(position + if (it.x > size.width / 2) 10_000 else -10_000) },
            )
        },
    )
    if (!ready || waiting) CircularProgressIndicator(color = Color.White)
    if (!ready || !bars) return
    Box(Modifier.fillMaxSize().navigationBarsPadding().padding(bottom = ACTIONS), Alignment.BottomCenter) {
        Column(Modifier.fillMaxWidth().background(SHADE).padding(horizontal = 8.dp)) {
            Row(Modifier.padding(horizontal = 8.dp), Arrangement.spacedBy(8.dp), Alignment.CenterVertically) {
                Time(dragged?.toInt() ?: position)
                Slider(
                    (dragged ?: position.toFloat()).coerceIn(0f, length.toFloat()), { dragged = it },
                    Modifier.weight(1f).semantics { contentDescription = "Place in the video" },
                    onValueChangeFinished = {
                        dragged?.let { go(it.toInt()) }
                        dragged = null
                    },
                    valueRange = 0f..length.toFloat(),
                    colors = SliderDefaults.colors(Color.White, Color.White, inactiveTrackColor = Color.White.copy(alpha = 0.3f)),
                )
                Time(length)
            }
            Row(Modifier.fillMaxWidth(), Arrangement.SpaceEvenly, Alignment.CenterVertically) {
                val button = @Composable { icon: ImageVector, text: String, work: () -> Unit ->
                    IconButton(work) { Icon(icon, text, tint = Color.White) }
                }
                if (model.muteVideos) button(Icons.AutoMirrored.Filled.VolumeOff, "Turn the sound on") {
                    model.muteVideos(false)
                    if (playing) sound.requestAudioFocus(focus)
                    player?.setVolume(1f, 1f)
                } else button(Icons.AutoMirrored.Filled.VolumeUp, "Turn the sound off") {
                    model.muteVideos(true)
                    player?.setVolume(0f, 0f)
                }
                button(Icons.Filled.Replay10, "10 seconds back") { go(position - 10_000) }
                button(if (playing) Icons.Filled.Pause else Icons.Filled.PlayArrow, if (playing) "Pause" else "Play") {
                    play(!playing)
                }
                button(Icons.Filled.Forward10, "10 seconds ahead") { go(position + 10_000) }
                button(if (model.loopVideos) Icons.Filled.RepeatOn else Icons.Filled.Repeat, "Play again and again") {
                    model.loopVideos = !model.loopVideos
                    player?.isLooping = model.loopVideos
                }
                TextButton({
                    speed = SPEEDS[(SPEEDS.indexOf(speed) + 1) % SPEEDS.size]
                    // This also starts a player that is paused.
                    runCatching { player?.let { it.playbackParams = it.playbackParams.setSpeed(speed) } }
                    playing = true
                }) { Text((if (speed % 1f == 0f) speed.roundToInt().toString() else speed.toString()) + "×", color = Color.White) }
            }
        }
    }
}

@Composable
private fun Time(milliseconds: Int) = Text(
    DateUtils.formatElapsedTime(milliseconds / 1000L), color = Color.White,
    style = MaterialTheme.typography.bodySmall,
)

/** What the photo says about itself, and where it is in the drive. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun Details(model: DriveModel, node: NodeSummary, inShared: Boolean, close: () -> Unit) {
    val found by produceState<PhotoDetails?>(null, node.contentId) { model.photoDetails(node).onSuccess { value = it } }
    val context = LocalContext.current
    var picking by remember { mutableStateOf(false) }
    var picked by remember { mutableStateOf<LocalDate?>(null) }
    ModalBottomSheet(close, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)) {
        Column(Modifier.verticalScroll(rememberScrollState())) {
            val taken = whenTaken(node)
            Line(
                Icons.Outlined.CalendarMonth,
                taken?.format(DateTimeFormatter.ofLocalizedDate(FormatStyle.FULL)) ?: "No date",
                taken?.format(DateTimeFormatter.ofLocalizedTime(FormatStyle.SHORT))
                    ?: "Added on ${Instant.ofEpochSecond(node.addedAt).atZone(ZoneId.systemDefault()).toLocalDate()
                        .format(DateTimeFormatter.ofLocalizedDate(FormatStyle.LONG))}",
                if (inShared) null else "Change",
            ) { picking = true }
            found?.let { photo ->
                val numbers = listOfNotNull(
                    photo.aperture?.let { "ƒ/" + "%.1f".format(Locale.getDefault(), it) },
                    photo.exposure?.let { if (it >= 0.5) "%.1f s".format(Locale.getDefault(), it) else "1/${(1 / it).roundToInt()} s" },
                    photo.focalLength?.let { "%.1f mm".format(Locale.getDefault(), it) },
                    photo.iso?.let { "ISO $it" },
                )
                if (photo.camera != null || numbers.isNotEmpty()) {
                    Line(Icons.Outlined.PhotoCamera, photo.camera ?: "Camera", numbers.joinToString(" · "))
                }
                val (north, east) = photo.latitude to photo.longitude
                if (north != null && east != null) {
                    val place = "%.5f, %.5f".format(Locale.ROOT, north, east)
                    Line(Icons.Outlined.Place, "Where it was taken", place, "Map") {
                        // Only now does another app hear of the place.
                        val map = Intent(Intent.ACTION_VIEW, Uri.parse("geo:0,0?q=" + place.replace(" ", "")))
                        runCatching { context.startActivity(map) }.onFailure { model.say("There is no map app on this phone.") }
                    }
                }
            }
            Line(Icons.Outlined.InsertDriveFile, node.name, size(node.sizeBytes))
            Line(Icons.Outlined.Folder, node.path.trim('/').substringBeforeLast('/', "").ifEmpty { if (inShared) "Shared folder" else "Files" }, "Folder", if (inShared) null else "Show") {
                model.showInFiles(node)
            }
            if (!inShared) node.albums.forEach { album ->
                Line(Icons.Outlined.PhotoAlbum, album, "Album", "Take out") { model.removeFromAlbum(setOf(node.nodeId), album) }
            }
            Spacer(Modifier.height(24.dp))
        }
    }
    if (picking) {
        val day = (whenTaken(node)?.toLocalDate() ?: LocalDate.now()).toEpochDay() * 86_400_000
        val state = rememberDatePickerState(day)
        DatePickerDialog({ picking = false }, {
            TextButton({
                picking = false
                picked = state.selectedDateMillis?.let { LocalDate.ofEpochDay(it / 86_400_000) }
            }) { Text("Next") }
        }, dismissButton = { TextButton({ picking = false }) { Text("Cancel") } }) { DatePicker(state) }
    }
    picked?.let { day ->
        val before = whenTaken(node)
        val state = rememberTimePickerState(before?.hour ?: 12, before?.minute ?: 0)
        AlertDialog(
            { picked = null }, title = { Text("At what time?") }, text = { TimePicker(state) },
            confirmButton = {
                TextButton({
                    picked = null
                    // The order of two of the same minute stays.
                    model.changeDate(node, day.atTime(state.hour, state.minute, before?.second ?: 0))
                }) { Text("Save") }
            },
            dismissButton = { TextButton({ picked = null }) { Text("Cancel") } },
        )
    }
}

@Composable
private fun Line(icon: ImageVector, title: String, detail: String, action: String? = null, onAction: () -> Unit = {}) = ListItem(
    headlineContent = { Text(title) },
    supportingContent = { if (detail.isNotEmpty()) Text(detail) },
    leadingContent = { Icon(icon, null) },
    trailingContent = { if (action != null) TextButton(onAction) { Text(action) } },
    colors = ListItemDefaults.colors(containerColor = Color.Transparent),
)

/** Choose one of the own albums, or name a new one. */
@Composable
fun AlbumDialog(model: DriveModel, close: () -> Unit, onChosen: (String) -> Unit) {
    val own = model.albums.filter { it.own }
    var name by remember { mutableStateOf("") }
    val choose = { album: String ->
        close()
        onChosen(album)
    }
    AlertDialog(
        close,
        title = { Text("Add to an album") },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), Arrangement.spacedBy(4.dp)) {
                OutlinedTextField(name, { name = it.take(100) }, Modifier.fillMaxWidth(), label = { Text("New album") }, singleLine = true)
                own.forEach { album ->
                    ListItem(
                        headlineContent = { Text(album.name, maxLines = 1, overflow = TextOverflow.Ellipsis) },
                        supportingContent = { Text(album.photos.size.toString()) },
                        leadingContent = { Cover(model, album, Modifier.size(48.dp).clip(RoundedCornerShape(8.dp))) },
                        colors = ListItemDefaults.colors(containerColor = Color.Transparent),
                        modifier = Modifier.clip(RoundedCornerShape(12.dp)).clickable { choose(album.name) },
                    )
                }
            }
        },
        confirmButton = { TextButton({ choose(name.trim()) }, enabled = name.isNotBlank()) { Text("Create") } },
        dismissButton = { TextButton(close) { Text("Cancel") } },
    )
}
