package com.opsdesk.drive.ui

import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.awaitLongPressOrCancellation
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.GridItemSpan
import androidx.compose.foundation.lazy.grid.LazyGridState
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.CheckCircle
import androidx.compose.material.icons.filled.Image
import androidx.compose.material.icons.filled.Movie
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material3.Button
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.onLongClick
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import com.opsdesk.drive.DriveModel
import com.opsdesk.drive.describe
import com.opsdesk.drive.ffi.NodeSummary
import com.opsdesk.drive.inPhotos
import com.opsdesk.drive.isVideo
import kotlinx.coroutines.delay

/**
 * Photos and videos that show what the words say, the best first. None until it has looked, and empty while
 * photo search is off.
 */
@Composable
fun photosShowing(model: DriveModel, words: String): List<NodeSummary>? {
    val wanted = words.trim()
    val found by produceState<Pair<String, List<NodeSummary>>>("" to emptyList(), wanted, model.nodes) {
        // Until there is a pause in the typing.
        delay(350)
        value = wanted to model.findPhotos(wanted)
    }
    return found.second.takeIf { found.first == wanted }
}

/** Photos that fit a search, by their name and by what they show. */
@Composable
fun FoundPhotos(
    model: DriveModel, query: String, selected: Set<String>, open: (List<NodeSummary>, NodeSummary) -> Unit,
    select: (NodeSummary) -> Unit, turnOn: () -> Unit,
) {
    val words = query.trim()
    val looked = photosShowing(model, words)
    val showing = looked.orEmpty()
    val state = model.places.getOrPut("search $words") { LazyGridState() }
    val named = remember(model.nodes, words) {
        if (words.isEmpty()) emptyList()
        else model.days.flatMap { it.photos }.filter { photo ->
            photo.name.contains(words, ignoreCase = true) || photo.albums.any { it.contains(words, ignoreCase = true) }
        }
    }
    val all = remember(showing, named) { (named + showing).distinctBy { it.nodeId } }
    // Somebody comes back from a photo. With nothing to show for a moment, the grid would forget its place.
    if (looked == null && words.length > 1 && state.firstVisibleItemIndex > 0) return
    LazyVerticalGrid(
        GridCells.Adaptive(108.dp), Modifier.fillMaxSize(), state,
        contentPadding = PaddingValues(bottom = 16.dp),
        horizontalArrangement = Arrangement.spacedBy(2.dp),
        verticalArrangement = Arrangement.spacedBy(2.dp),
    ) {
        if (!model.finder.on) item("off", { GridItemSpan(maxLineSpan) }, "text") {
            Column(Modifier.padding(16.dp), Arrangement.spacedBy(8.dp)) {
                Text("This only looks at names. The phone can also find photos by what they show, such as \"dog on a beach\".")
                Button(turnOn) { Text("Turn it on") }
            }
        } else if (all.isEmpty() && (looked != null || words.length < 2)) item("none", { GridItemSpan(maxLineSpan) }, "text") {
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
            PhotoTile(model, it, it.nodeId in selected, { node -> open(all, node) }, select, Modifier.holdToSelect(it, select))
        }
    }
}

private fun Modifier.holdToSelect(node: NodeSummary, select: (NodeSummary) -> Unit) = pointerInput(node.nodeId) {
    awaitEachGesture {
        val down = awaitFirstDown(requireUnconsumed = false)
        if (awaitLongPressOrCancellation(down.id) != null) {
            select(node)
            // Letting go is no tap then.
            do {
                val event = awaitPointerEvent(PointerEventPass.Initial)
                event.changes.forEach { it.consume() }
            } while (event.changes.any { it.pressed })
        }
    }
}

@Composable
fun PhotoTile(
    model: DriveModel, node: NodeSummary, selected: Boolean,
    open: (NodeSummary) -> Unit, select: (NodeSummary) -> Unit, modifier: Modifier = Modifier,
    small: Boolean = false,
) {
    Box(
        modifier.aspectRatio(1f).background(MaterialTheme.colorScheme.surfaceContainerHigh)
            // Holding it is for the list, which also selects what the finger goes over next.
            .clickable { open(node) }
            .semantics {
                contentDescription = describe(node)
                this.selected = selected
                onLongClick("Select") {
                    select(node)
                    true
                }
            },
        Alignment.Center,
    ) {
        val inside = if (selected) Modifier.padding(if (small) 6.dp else 12.dp).clip(RoundedCornerShape(12.dp)) else Modifier
        Preview(model, node, true, inside.fillMaxSize(), small) {
            Icon(
                if (isVideo(node)) Icons.Filled.Movie else Icons.Filled.Image, null, Modifier.size(28.dp),
                MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.5f),
            )
        }
        if (isVideo(node)) {
            Icon(
                Icons.Filled.PlayArrow, null,
                Modifier.align(Alignment.BottomEnd).padding(if (small) 2.dp else 6.dp).size(if (small) 14.dp else 22.dp)
                    .background(Color.Black.copy(alpha = 0.5f), CircleShape),
                Color.White,
            )
        }
        if (selected) {
            Icon(
                Icons.Filled.CheckCircle, null,
                Modifier.align(Alignment.TopStart).padding(4.dp).background(MaterialTheme.colorScheme.onPrimary, CircleShape),
                MaterialTheme.colorScheme.primary,
            )
        }
    }
}

/** A small copy of the picture. [fetch] allows making it from the file in the drive. */
@Composable
fun Preview(
    model: DriveModel, node: NodeSummary, fetch: Boolean, modifier: Modifier = Modifier, tiny: Boolean = false,
    until: @Composable () -> Unit,
) {
    val small by produceState(model.previews.ready(node, tiny), node.nodeId, node.contentId, tiny) {
        // A smaller one that is on screen stays until the larger one is there.
        value = model.previews.ready(node, tiny) ?: model.previewOf(node, fetch, tiny) ?: value
    }
    val shown = small
    if (shown == null) until()
    else Image(shown.asImageBitmap(), null, modifier, contentScale = ContentScale.Crop)
}
