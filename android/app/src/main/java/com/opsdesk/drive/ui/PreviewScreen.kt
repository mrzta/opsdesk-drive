package com.opsdesk.drive.ui

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.outlined.OpenInNew
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.opsdesk.drive.DriveModel
import com.opsdesk.drive.TextPreview

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun PreviewScreen(model: DriveModel, preview: TextPreview) {
    BackHandler { model.closePreview() }
    Scaffold(topBar = {
        TopAppBar(
            title = { Text(preview.node.name, maxLines = 1, overflow = TextOverflow.Ellipsis) },
            navigationIcon = {
                IconButton(model::closePreview) { Icon(Icons.AutoMirrored.Filled.ArrowBack, "Back") }
            },
            actions = {
                IconButton({ model.openElsewhere(preview.node) }) {
                    Icon(Icons.AutoMirrored.Outlined.OpenInNew, "Open in another app")
                }
            },
        )
    }) { inside ->
        Box(Modifier.fillMaxSize().padding(inside), Alignment.Center) {
            val bytes = preview.bytes
            val problem = preview.problem
            when {
                problem != null -> Text(problem, Modifier.padding(32.dp))
                bytes == null -> CircularProgressIndicator()
                else -> SelectionContainer(Modifier.fillMaxSize().verticalScroll(rememberScrollState())) {
                    Text(remember(bytes) { String(bytes) }, Modifier.padding(16.dp))
                }
            }
        }
    }
}
