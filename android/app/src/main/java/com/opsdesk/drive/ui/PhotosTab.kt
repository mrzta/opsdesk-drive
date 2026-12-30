package com.opsdesk.drive.ui

import android.view.accessibility.AccessibilityManager
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.awaitLongPressOrCancellation
import androidx.compose.foundation.gestures.calculateZoom
import androidx.compose.foundation.gestures.detectVerticalDragGestures
import androidx.compose.foundation.gestures.scrollBy
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.GridItemSpan
import androidx.compose.foundation.lazy.grid.LazyGridItemSpanScope
import androidx.compose.foundation.lazy.grid.LazyGridState
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.CheckCircle
import androidx.compose.material.icons.filled.UnfoldMore
import androidx.compose.material.icons.outlined.ErrorOutline
import androidx.compose.material.icons.outlined.PhotoAlbum
import androidx.compose.material.icons.outlined.RadioButtonUnchecked
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.semantics.ProgressBarRangeInfo
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.progressBarRangeInfo
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.setProgress
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import com.opsdesk.drive.Album
import com.opsdesk.drive.BackupState
import com.opsdesk.drive.Cell
import com.opsdesk.drive.Day
import com.opsdesk.drive.DayCell
import com.opsdesk.drive.DriveModel
import com.opsdesk.drive.Memory
import com.opsdesk.drive.MonthCell
import com.opsdesk.drive.OpenAlbum
import com.opsdesk.drive.Page
import com.opsdesk.drive.PhotoCell
import com.opsdesk.drive.PhotoView
import com.opsdesk.drive.cellsOf
import com.opsdesk.drive.daysOf
import com.opsdesk.drive.ffi.NodeSummary
import com.opsdesk.drive.isVideo
import com.opsdesk.drive.memoriesOf
import java.time.LocalDate
import java.time.YearMonth
import java.time.format.DateTimeFormatter
import kotlin.math.roundToInt
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/** From large to small. From the third on, there are only headings for months. */
val TILES = listOf(176.dp, 108.dp, 74.dp, 46.dp)
private const val ONLY_MONTHS = 2

private val MONTH = DateTimeFormatter.ofPattern("LLLL")
private val MONTH_AND_YEAR = DateTimeFormatter.ofPattern("LLLL yyyy")
private val DAY = DateTimeFormatter.ofPattern("EEE, d MMM")
private val DAY_AND_YEAR = DateTimeFormatter.ofPattern("EEE, d MMM yyyy")

private fun titleOf(month: YearMonth) = month.format(if (month.year == LocalDate.now().year) MONTH else MONTH_AND_YEAR)

private fun titleOf(day: LocalDate): String {
    val today = LocalDate.now()
    return when {
        day == today -> "Today"
        day == today.minusDays(1) -> "Yesterday"
        else -> day.format(if (day.year == today.year) DAY else DAY_AND_YEAR)
    }
}

/** All photos and videos, what the chips choose of them, or an album. */
@Composable
fun PhotosTab(
    model: DriveModel, selected: Set<String>, select: (Set<String>) -> Unit, empty: @Composable () -> Unit,
) {
    LaunchedEffect(model.days) { model.findDates() }
    if (model.days.isEmpty()) return Column {
        BackupLine(model, true)
        empty()
    }
    val open = model.album
    val albums = model.albums
    if (open != null) {
        val album = albums.find { it.name == open.name && it.own == open.own }
        // Its last photo was taken out, here or on another device.
        if (album == null) LaunchedEffect(open) { model.album = null }
        else Timeline(model, "album ${open.own} ${open.name}", remember(album) { daysOf(album.photos) }, selected, select)
        return
    }
    Column {
        Row(
            Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()).padding(horizontal = 16.dp, vertical = 4.dp),
            Arrangement.spacedBy(8.dp),
        ) {
            PhotoView.entries.forEach { view ->
                FilterChip(model.photoView == view, {
                    select(emptySet())
                    model.photoView = view
                }, { Text(view.title) })
            }
        }
        BackupLine(model, selected.isEmpty())
        if (model.offlineDays && model.loadError != null) Text(
            "No connection. These are the photos from the last time.",
            Modifier.padding(16.dp, 4.dp), MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodySmall,
        )
        when (val view = model.photoView) {
            PhotoView.All -> Timeline(model, view.name, model.days, selected, select, remember(model.days) { memoriesOf(model.days) })
            PhotoView.Albums -> Albums(model, albums)
            else -> {
                val days = remember(model.days, view) {
                    daysOf(model.days.flatMap { it.photos }.filter { if (view == PhotoView.Videos) isVideo(it) else it.starred })
                }
                if (days.isEmpty()) Nothing(if (view == PhotoView.Videos) "No videos yet" else "Star the photos you like most to find them here.")
                else Timeline(model, view.name, days, selected, select)
            }
        }
    }
}

@Composable
private fun Nothing(text: String) = Box(Modifier.fillMaxSize().padding(32.dp), Alignment.Center) {
    Text(text, textAlign = TextAlign.Center, color = MaterialTheme.colorScheme.onSurfaceVariant)
}

/** While photos are on their way into the drive, or when that needs somebody's help. */
@Composable
private fun BackupLine(model: DriveModel, mayRefresh: Boolean) {
    if (!model.backup.on) return
    val state by produceState(BackupState("")) {
        while (isActive) {
            value = withContext(Dispatchers.IO) { model.backup.state }
            delay(1500)
        }
    }
    // New ones show up while it works, though not all the time, and at the end. Not while somebody selects.
    val may by rememberUpdatedState(mayRefresh)
    LaunchedEffect(state.working) {
        if (!state.working) return@LaunchedEffect
        try {
            while (true) {
                delay(if (model.days.isEmpty()) 4_000 else 45_000)
                if (may) model.refresh()
            }
        } finally {
            if (may) model.refresh()
        }
    }
    if (!state.working && !state.trouble) return
    Column(
        Modifier.fillMaxWidth().clickable { model.page = Page.Backup }.padding(16.dp, 4.dp, 16.dp, 8.dp),
        Arrangement.spacedBy(6.dp),
    ) {
        if (state.working) {
            Text("${state.text} photos and videos", style = MaterialTheme.typography.bodySmall)
            LinearProgressIndicator({ (state.at - 1f) / state.all }, Modifier.fillMaxWidth())
        } else Row(Modifier, Arrangement.spacedBy(10.dp), Alignment.CenterVertically) {
            Icon(Icons.Outlined.ErrorOutline, null, Modifier.size(20.dp), MaterialTheme.colorScheme.error)
            Text(state.text, style = MaterialTheme.typography.bodySmall)
        }
    }
}

/** Photos by month and day. Two fingers make them larger or smaller. */
@Composable
private fun Timeline(
    model: DriveModel, place: String, days: List<Day>, selected: Set<String>, select: (Set<String>) -> Unit,
    memories: List<Memory> = emptyList(),
) {
    val onlyMonths = model.tiles >= ONLY_MONTHS
    val cells = remember(days, onlyMonths) { cellsOf(days, onlyMonths) }
    val state = model.places.getOrPut(place) { LazyGridState() }
    val before = if (memories.isEmpty()) 0 else 1
    var anchor by remember { mutableStateOf<String?>(null) }

    // To the photo that was looked at last, and to the same place after a change of the size.
    LaunchedEffect(cells, model.tiles) {
        val to = model.lastSeen ?: anchor ?: return@LaunchedEffect
        val back = model.lastSeen != null
        model.lastSeen = null
        anchor = null
        val index = cells.indexOfFirst { it.key == to } + before
        if (index < before || back && state.layoutInfo.visibleItemsInfo.any { it.index == index }) return@LaunchedEffect
        state.scrollToItem(index, if (back) -state.layoutInfo.viewportSize.height / 3 else 0)
    }
    val resize = { by: Int ->
        val to = (model.tiles + by).coerceIn(TILES.indices)
        if (to != model.tiles) {
            // At the very top it stays there.
            anchor = if (state.firstVisibleItemIndex == 0) null else state.layoutInfo.visibleItemsInfo.firstNotNullOfOrNull { (cells.getOrNull(it.index - before) as? PhotoCell)?.key }
            model.showTiles(to)
        }
    }
    val selecting = selected.isNotEmpty() || model.selecting
    val open = { node: NodeSummary ->
        if (selecting) select(if (node.nodeId in selected) selected - node.nodeId else selected + node.nodeId)
        else model.showPhotos(days.flatMap { it.photos }, node)
    }

    Box(Modifier.fillMaxSize()) {
        LazyVerticalGrid(
            GridCells.Adaptive(TILES[model.tiles]),
            Modifier.fillMaxSize().pinch(resize).selectByDragging(state, cells, before, selected, select),
            state, contentPadding = PaddingValues(bottom = 16.dp),
            horizontalArrangement = Arrangement.spacedBy(2.dp), verticalArrangement = Arrangement.spacedBy(2.dp),
        ) {
            if (memories.isNotEmpty()) item("memories", { GridItemSpan(maxLineSpan) }, "memories") { Memories(model, memories) }
            items(
                cells.size, { cells[it].key }, { if (cells[it] is PhotoCell) GridItemSpan(1) else GridItemSpan(maxLineSpan) },
                { cells[it].javaClass },
            ) {
                when (val cell = cells[it]) {
                    is MonthCell -> Text(
                        titleOf(cell.month), Modifier.padding(16.dp, 24.dp, 16.dp, 4.dp),
                        style = MaterialTheme.typography.headlineSmall, fontWeight = FontWeight.SemiBold,
                    )
                    is DayCell -> DayLine(cell.day, selecting, selected, select)
                    is PhotoCell -> PhotoTile(
                        model, cell.node, cell.node.nodeId in selected, open, { node -> select(selected + node.nodeId) },
                        small = onlyMonths,
                    )
                }
            }
        }
        FastScroller(state, cells.size + before) { index ->
            when (val cell = cells.getOrNull(index - before)) {
                is MonthCell -> cell.month
                is DayCell -> YearMonth.from(cell.day.date)
                is PhotoCell -> YearMonth.from(cell.date)
                null -> null
            }?.format(MONTH_AND_YEAR)
        }
    }
}

@Composable
private fun DayLine(day: Day, selecting: Boolean, selected: Set<String>, select: (Set<String>) -> Unit) = Row(
    Modifier.fillMaxWidth().padding(start = 16.dp, end = 4.dp), Arrangement.SpaceBetween, Alignment.CenterVertically,
) {
    Text(titleOf(day.date), Modifier.padding(vertical = 12.dp), style = MaterialTheme.typography.titleSmall)
    if (selecting) {
        val ids = remember(day) { day.photos.map { it.nodeId }.toSet() }
        val all = selected.containsAll(ids)
        IconButton({ select(if (all) selected - ids else selected + ids) }) {
            Icon(
                if (all) Icons.Filled.CheckCircle else Icons.Outlined.RadioButtonUnchecked,
                if (all) "Deselect this day" else "Select this day",
                tint = if (all) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}

@Composable
private fun Memories(model: DriveModel, memories: List<Memory>) = LazyRow(
    contentPadding = PaddingValues(16.dp, 8.dp), horizontalArrangement = Arrangement.spacedBy(8.dp),
) {
    items(memories, { it.years }) { memory ->
        Box(
            Modifier.size(132.dp, 176.dp).clip(RoundedCornerShape(16.dp))
                .background(MaterialTheme.colorScheme.surfaceContainerHigh)
                .clickable { model.showPhotos(memory.photos, memory.photos[0]) },
        ) {
            Preview(model, memory.photos[0], true, Modifier.fillMaxSize()) {}
            Box(
                Modifier.fillMaxWidth().align(Alignment.BottomStart)
                    .background(Brush.verticalGradient(listOf(Color.Transparent, Color.Black.copy(alpha = 0.7f))))
                    .padding(12.dp, 24.dp, 12.dp, 12.dp),
            ) { Text(memory.title, color = Color.White, style = MaterialTheme.typography.titleSmall) }
        }
    }
}

@Composable
private fun Albums(model: DriveModel, albums: List<Album>) {
    val (own, found) = remember(albums) { albums.partition { it.own } }
    val whole: LazyGridItemSpanScope.() -> GridItemSpan = { GridItemSpan(maxLineSpan) }
    LazyVerticalGrid(
        GridCells.Adaptive(150.dp), Modifier.fillMaxSize(), model.places.getOrPut("albums") { LazyGridState() },
        contentPadding = PaddingValues(16.dp, 8.dp, 16.dp, 16.dp),
        horizontalArrangement = Arrangement.spacedBy(12.dp), verticalArrangement = Arrangement.spacedBy(16.dp),
    ) {
        // What the app finds by itself.
        item("found", whole) {
            LazyRow(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                items(found, { it.name }) { AlbumTile(model, it, Modifier.width(96.dp)) }
            }
        }
        item("own", whole) {
            Text("Your albums", Modifier.padding(top = 8.dp), style = MaterialTheme.typography.titleMedium)
        }
        items(own, { "own ${it.name}" }) { AlbumTile(model, it, Modifier) }
        if (own.isEmpty()) item("hint", whole) {
            Text(
                "To make one, hold a photo, choose more if you like, and tap the album button at the top.",
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}

@Composable
private fun AlbumTile(model: DriveModel, album: Album, modifier: Modifier) = Column(
    modifier.clip(RoundedCornerShape(16.dp)).clickable { model.album = OpenAlbum(album.name, album.own) },
    Arrangement.spacedBy(2.dp),
) {
    Cover(model, album, Modifier.fillMaxWidth().aspectRatio(1f).clip(RoundedCornerShape(16.dp)))
    Text(
        album.name, Modifier.padding(4.dp, 6.dp, 4.dp, 0.dp), maxLines = 1, overflow = TextOverflow.Ellipsis,
        style = MaterialTheme.typography.titleSmall,
    )
    Text(
        album.photos.size.toString(), Modifier.padding(horizontal = 4.dp),
        MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodySmall,
    )
}

@Composable
fun Cover(model: DriveModel, album: Album, modifier: Modifier) =
    Box(modifier.background(MaterialTheme.colorScheme.surfaceContainerHigh), Alignment.Center) {
        // A photo is there at once, while a video may first have to be opened.
        val cover = remember(album) { album.photos.firstOrNull { !isVideo(it) } ?: album.photos[0] }
        Preview(model, cover, true, Modifier.fillMaxSize()) {
            Icon(Icons.Outlined.PhotoAlbum, null, tint = MaterialTheme.colorScheme.onSurfaceVariant)
        }
    }

/** Calls [step] with -1 for larger and 1 for smaller, once for each clear move of two fingers. */
@Composable
private fun Modifier.pinch(step: (Int) -> Unit): Modifier {
    val now by rememberUpdatedState(step)
    return pointerInput(Unit) { awaitEachGesture {
        awaitFirstDown(requireUnconsumed = false, pass = PointerEventPass.Initial)
        var zoom = 1f
        do {
            // Before the list sees it, which would scroll otherwise.
            val event = awaitPointerEvent(PointerEventPass.Initial)
            if (event.changes.count { it.pressed } > 1) {
                zoom *= event.calculateZoom()
                event.changes.forEach { it.consume() }
                if (zoom > 1.35f || zoom < 0.74f) {
                    now(if (zoom > 1f) -1 else 1)
                    zoom = 1f
                }
            }
        } while (event.changes.any { it.pressed })
    } }
}

/** Hold a photo to select it, and go on over others to select all up to there. */
@Composable
private fun Modifier.selectByDragging(
    state: LazyGridState, cells: List<Cell>, before: Int, selected: Set<String>, select: (Set<String>) -> Unit,
): Modifier {
    val scope = rememberCoroutineScope()
    val touch = LocalHapticFeedback.current
    val nowSelected by rememberUpdatedState(selected)
    val nowSelect by rememberUpdatedState(select)
    return pointerInput(state, cells, before) {
        fun at(place: Offset): Int? = state.layoutInfo.visibleItemsInfo.find {
            place.x >= it.offset.x && place.x < it.offset.x + it.size.width &&
                place.y >= it.offset.y && place.y < it.offset.y + it.size.height
        }?.let { it.index - before }?.takeIf { it in cells.indices }

        awaitEachGesture {
            val down = awaitFirstDown(requireUnconsumed = false)
            val held = awaitLongPressOrCancellation(down.id) ?: return@awaitEachGesture
            val first = at(held.position)?.takeIf { cells[it] is PhotoCell } ?: return@awaitEachGesture
            val already = nowSelected
            var last = first
            var finger = held.position
            val reach = {
                last = at(finger) ?: last
                val chosen = (minOf(first, last)..maxOf(first, last)).mapNotNullTo(HashSet()) { (cells[it] as? PhotoCell)?.key }
                if (nowSelected != already + chosen) nowSelect(already + chosen)
            }
            touch.performHapticFeedback(HapticFeedbackType.LongPress)
            reach()
            // Goes on by itself near the edges.
            val scrolling = scope.launch {
                while (isActive) {
                    val edge = size.height / 7f
                    val by = when {
                        finger.y < edge -> (finger.y - edge) / 4
                        finger.y > size.height - edge -> (finger.y - size.height + edge) / 4
                        else -> 0f
                    }
                    if (by != 0f && last != first) {
                        state.scrollBy(by)
                        reach()
                    }
                    delay(16)
                }
            }
            try {
                do {
                    // Before the list and the photos see it, for which this is no scrolling and no tap.
                    val event = awaitPointerEvent(PointerEventPass.Initial)
                    event.changes.find { it.id == held.id }?.let { finger = it.position }
                    event.changes.forEach { it.consume() }
                    reach()
                } while (event.changes.any { it.pressed })
            } finally {
                scrolling.cancel()
            }
        }
    }
}

/** A handle at the edge that gets through years in one move, and says where it is. */
@Composable
private fun BoxScope.FastScroller(state: LazyGridState, count: Int, label: (Int) -> String?) {
    val shown by remember(state) { derivedStateOf { state.layoutInfo.visibleItemsInfo.size } }
    if (count < 80 || shown == 0) return
    val scope = rememberCoroutineScope()
    var height by remember { mutableIntStateOf(1) }
    var held by remember { mutableStateOf(false) }
    var heldAt by remember { mutableFloatStateOf(0f) }
    var visible by remember { mutableStateOf(false) }
    val handle = with(LocalDensity.current) { 56.dp.toPx() }
    val room = (height - handle).coerceAtLeast(1f)
    val part by remember(state, count) {
        derivedStateOf { state.firstVisibleItemIndex / (count - state.layoutInfo.visibleItemsInfo.size).coerceAtLeast(1).toFloat() }
    }
    val context = LocalContext.current
    // Somebody who hears the screen has to find it first.
    val always = remember { context.getSystemService(AccessibilityManager::class.java).isTouchExplorationEnabled }
    LaunchedEffect(state.isScrollInProgress, held) {
        if (state.isScrollInProgress || held || always) visible = true
        else {
            delay(1500)
            visible = false
        }
    }
    var job by remember { mutableStateOf<Job?>(null) }
    val y = if (held) heldAt else part.coerceIn(0f, 1f) * room
    Box(Modifier.align(Alignment.CenterEnd).fillMaxHeight().padding(vertical = 8.dp).onSizeChanged { height = it.height }) {
        AnimatedVisibility(
            visible, Modifier.align(Alignment.TopEnd).offset { IntOffset(0, y.roundToInt()) }, enter = fadeIn(), exit = fadeOut(),
        ) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                val here = if (held) label(state.firstVisibleItemIndex.coerceAtLeast(1)) else null
                if (here != null) {
                    Surface(
                        Modifier.padding(end = 24.dp), CircleShape, MaterialTheme.colorScheme.inverseSurface, shadowElevation = 4.dp,
                    ) { Text(here, Modifier.padding(16.dp, 10.dp), style = MaterialTheme.typography.titleSmall) }
                }
                Surface(
                    Modifier.size(width = 36.dp, height = 56.dp).semantics {
                        contentDescription = "Scroll through the months"
                        progressBarRangeInfo = ProgressBarRangeInfo(part.coerceIn(0f, 1f), 0f..1f)
                        setProgress { to ->
                            scope.launch { state.scrollToItem((to.coerceIn(0f, 1f) * (count - 1)).roundToInt()) }
                            true
                        }
                    }
                        .pointerInput(state, count, room) {
                            detectVerticalDragGestures(
                                onDragStart = {
                                    heldAt = part.coerceIn(0f, 1f) * room
                                    held = true
                                },
                                onDragEnd = { held = false }, onDragCancel = { held = false },
                            ) { change, by ->
                                change.consume()
                                heldAt = (heldAt + by).coerceIn(0f, room)
                                job?.cancel()
                                job = scope.launch { state.scrollToItem((heldAt / room * (count - 1)).roundToInt()) }
                            }
                        },
                    RoundedCornerShape(topStart = 28.dp, bottomStart = 28.dp), MaterialTheme.colorScheme.secondaryContainer,
                    shadowElevation = 3.dp,
                ) { Box(contentAlignment = Alignment.Center) { Icon(Icons.Filled.UnfoldMore, null, Modifier.width(20.dp)) } }
            }
        }
    }
}
