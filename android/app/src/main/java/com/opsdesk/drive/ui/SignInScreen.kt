package com.opsdesk.drive.ui

import androidx.activity.compose.BackHandler
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Dns
import androidx.compose.material.icons.outlined.Key
import androidx.compose.material.icons.outlined.Lock
import androidx.compose.material.icons.outlined.Person
import androidx.compose.material.icons.outlined.Visibility
import androidx.compose.material.icons.outlined.VisibilityOff
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.autofill.ContentType
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.contentType
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import com.opsdesk.drive.DriveModel
import com.opsdesk.drive.Gate
import com.opsdesk.drive.R
import com.opsdesk.drive.SignInWay
import com.opsdesk.drive.ffi.looksLikeStartingPassword
import com.opsdesk.drive.ffi.shownAddress

/** One centred column, for everything before the drive itself. */
@Composable
private fun Page(content: @Composable ColumnScope.() -> Unit) {
    Surface(Modifier.fillMaxSize()) {
        Column(
            Modifier.fillMaxSize().safeDrawingPadding().imePadding().verticalScroll(rememberScrollState())
                .padding(24.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.Center,
        ) {
            Column(
                Modifier.widthIn(max = 440.dp).fillMaxWidth(),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(12.dp),
                content = content,
            )
        }
    }
}

@Composable
private fun Heading(title: String, detail: String) {
    Image(painterResource(R.drawable.ic_cloud), null, Modifier.size(120.dp))
    Text(title, style = MaterialTheme.typography.headlineMedium, textAlign = TextAlign.Center)
    Text(
        detail,
        style = MaterialTheme.typography.bodyLarge,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
        textAlign = TextAlign.Center,
    )
    Spacer(Modifier.height(8.dp))
}

@Composable
private fun Field(
    value: String,
    onChange: (String) -> Unit,
    label: String,
    icon: ImageVector,
    type: KeyboardType,
    fill: ContentType? = null,
    note: String? = null,
    onDone: (() -> Unit)? = null,
) {
    val secret = type == KeyboardType.Password
    var shown by remember { mutableStateOf(false) }
    OutlinedTextField(
        value,
        onChange,
        Modifier.fillMaxWidth().semantics { if (fill != null) contentType = fill },
        label = { Text(label) },
        leadingIcon = { Icon(icon, null) },
        trailingIcon = if (secret) {
            {
                IconButton({ shown = !shown }) {
                    Icon(
                        if (shown) Icons.Outlined.VisibilityOff else Icons.Outlined.Visibility,
                        if (shown) "Hide password" else "Show password",
                    )
                }
            }
        } else null,
        supportingText = note?.let { { Text(it) } },
        visualTransformation = if (secret && !shown) PasswordVisualTransformation() else VisualTransformation.None,
        singleLine = true,
        shape = MaterialTheme.shapes.large,
        keyboardOptions = KeyboardOptions(
            autoCorrectEnabled = false,
            keyboardType = type,
            imeAction = if (onDone == null) ImeAction.Next else ImeAction.Done,
        ),
        keyboardActions = KeyboardActions(onDone = { onDone?.invoke() }),
    )
}

@Composable
private fun Problem(text: String?) {
    AnimatedVisibility(text != null) {
        Surface(color = MaterialTheme.colorScheme.errorContainer, shape = MaterialTheme.shapes.medium) {
            Text(text.orEmpty(), Modifier.fillMaxWidth().padding(16.dp))
        }
    }
}

@Composable
private fun MainButton(text: String, busy: Boolean, enabled: Boolean, onClick: () -> Unit) {
    Button(onClick, Modifier.fillMaxWidth().height(52.dp), enabled = enabled && !busy) {
        if (busy) CircularProgressIndicator(Modifier.size(22.dp), strokeWidth = 2.dp) else Text(text)
    }
}

@Composable
fun SignInScreen(model: DriveModel) {
    var way by rememberSaveable { mutableStateOf(SignInWay.SignIn) }
    var password by remember { mutableStateOf("") }
    var recoveryKey by remember { mutableStateOf("") }
    val switchTo = { to: SignInWay ->
        way = to
        password = ""
        model.signInError = null
    }
    BackHandler(way != SignInWay.SignIn) { switchTo(SignInWay.SignIn) }
    LaunchedEffect(model.invitation) {
        model.invitation?.let {
            way = SignInWay.SignIn
            password = it
        }
    }

    // Whoever only has a starting password chooses the username together with the password.
    val named = model.email.isNotBlank() || way == SignInWay.SignIn && looksLikeStartingPassword(password)
    val ready = model.server.isNotBlank() && named && password.isNotEmpty() &&
        (way != SignInWay.Recover || recoveryKey.isNotBlank())
    val go = { if (ready) model.signIn(way, password, recoveryKey) }

    Page {
        NewVersions(model)
        when (way) {
            SignInWay.SignIn -> if (model.invitation != null) Heading(
                "You are invited", if (model.busy) "Opening your invitation…" else "Tap Sign in to open your invitation.",
            ) else Heading("Welcome back", "Your files are encrypted on this phone before they leave it.")
            SignInWay.Recover -> Heading("Recover your account", "Use your recovery key to choose a new password.")
        }
        Field(shownAddress(model.server), { model.server = it }, "Server address", Icons.Outlined.Dns, KeyboardType.Uri)
        Field(
            model.email, { model.email = it }, "Username or email", Icons.Outlined.Person, KeyboardType.Email,
            ContentType.EmailAddress,
        )
        if (way == SignInWay.Recover) {
            Field(recoveryKey, { recoveryKey = it }, "Recovery key", Icons.Outlined.Key, KeyboardType.Ascii)
        }
        val signingIn = way == SignInWay.SignIn
        Field(
            password, { password = it }, if (signingIn) "Password" else "New password",
            Icons.Outlined.Lock, KeyboardType.Password,
            if (signingIn) ContentType.Password else ContentType.NewPassword,
            onDone = go,
        )
        Problem(model.signInError)
        MainButton(
            when (way) {
                SignInWay.SignIn -> "Sign in"
                SignInWay.Recover -> "Set new password"
            },
            model.busy, ready, go,
        )
        if (signingIn) {
            if (hasCamera()) OutlinedButton(model::scan, Modifier.fillMaxWidth(), enabled = !model.busy) {
                Text("Scan a code instead")
            }
            TextButton({ switchTo(SignInWay.Recover) }) { Text("Forgot password?") }
            Text(
                "Signed in on another device? Open Devices there, add this phone, and scan the code it " +
                    "shows.\n\nWere you invited? Tap the link of your invitation again. For a new server of your own, use the " +
                    "starting password that its setup showed.",
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                textAlign = TextAlign.Center,
            )
        } else {
            TextButton({ switchTo(SignInWay.SignIn) }) { Text("Back to sign in") }
        }
    }

    model.certificate?.let { found ->
        AlertDialog(
            onDismissRequest = model::doNotTrust,
            title = { Text(if (found.changed) "The server's certificate changed" else "Is this your server?") },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    Text(
                        "This server made its own certificate. Go on only if this fingerprint is the same as " +
                            "the one its installer showed."
                    )
                    Text(found.fingerprint, fontFamily = FontFamily.Monospace)
                }
            },
            confirmButton = {
                TextButton({
                    model.trustCertificate()
                    when {
                        model.linkCode != null -> model.signInWithCode()
                        model.invitation == password -> model.join()
                        else -> model.signIn(way, password, recoveryKey)
                    }
                }) { Text("It is the same") }
            },
            dismissButton = { TextButton(model::doNotTrust) { Text("Cancel") } },
        )
    }
}

@Composable
fun CodeScreen(model: DriveModel) {
    var code by remember { mutableStateOf("") }
    BackHandler { model.leaveCode() }
    Page {
        Heading("Enter your code", "Open your authenticator app and type the code it shows. A backup code works too.")
        Field(
            code, { code = it }, "Code", Icons.Outlined.Key, KeyboardType.Ascii, ContentType.SmsOtpCode,
            onDone = { if (code.isNotBlank()) model.enterCode(code) },
        )
        Problem(model.signInError)
        MainButton("Continue", model.busy, code.isNotBlank()) { model.enterCode(code) }
        TextButton(model::leaveCode) { Text("Back to sign in") }
    }
}

@Composable
fun ScanScreen(model: DriveModel) {
    BackHandler { model.leaveCode() }
    Page {
        Text("Scan the code", style = MaterialTheme.typography.headlineMedium, textAlign = TextAlign.Center)
        Text(
            "On a device that is signed in, open Devices and add this phone. It then shows the code.",
            color = MaterialTheme.colorScheme.onSurfaceVariant, textAlign = TextAlign.Center,
        )
        Scanner(model::willPick, model::scanned)
        TextButton(model::leaveCode) { Text("Cancel") }
    }
}

/** The code could be from somebody who wants this phone's photos in an account of their own. */
@Composable
fun LinkedToScreen(model: DriveModel, step: Gate.LinkedTo) {
    BackHandler { model.decide(false) }
    var saidYes by rememberSaveable { mutableStateOf(false) }
    Page {
        Heading("Is this your account?", "Whatever this phone stores goes into it.")
        Text(step.username.ifBlank { "No username" }, style = MaterialTheme.typography.titleLarge, textAlign = TextAlign.Center)
        Text("on ${step.server}", textAlign = TextAlign.Center)
        MainButton("Yes, sign in", saidYes, true) {
            saidYes = true
            model.decide(true)
        }
        TextButton({ model.decide(false) }, enabled = !saidYes) { Text("No") }
    }
}

/** Until the device whose code was scanned says yes. */
@Composable
fun LinkingScreen(model: DriveModel, step: Gate.Linking) {
    BackHandler { model.leaveCode() }
    Page {
        Heading("Say yes on the other device", "It has to show the same digits as this phone.")
        Digits(step.digits)
        CircularProgressIndicator(Modifier.padding(16.dp))
        TextButton(model::leaveCode) { Text("Cancel") }
    }
}

/** For two people, or one with two devices, to compare. */
@Composable
fun Digits(digits: String) {
    Text(
        digits, Modifier.fillMaxWidth(),
        style = MaterialTheme.typography.displayMedium, fontFamily = FontFamily.Monospace, textAlign = TextAlign.Center,
    )
}

/** The first sign-in: from here on the person's own password counts, and nobody else knows it. */
@Composable
fun OwnPasswordScreen(model: DriveModel, step: Gate.OwnPassword) {
    var username by remember { mutableStateOf(step.email) }
    var password by remember { mutableStateOf("") }
    var again by remember { mutableStateOf("") }
    val problem = when {
        password.isNotEmpty() && password.length < 12 -> "Use at least 12 characters, such as four random words"
        again.isNotEmpty() && again != password -> "The two are not the same"
        else -> null
    }
    val ready = problem == null && username.isNotBlank() && password.isNotEmpty() && again.isNotEmpty()
    val go = { if (ready) model.chooseOwnPassword(username.trim(), password) }
    BackHandler { model.leaveCode() }
    Page {
        if (step.invited) {
            Heading(
                "You are invited",
                "You get a drive of your own on ${shownAddress(step.server).removePrefix("https://")}. Choose a password that only you know. " +
                    "Nobody else ever learns it, not even the server.",
            )
            Field(
                username, { username = it }, "Username", Icons.Outlined.Person, KeyboardType.Email, ContentType.NewUsername,
            )
        } else {
            Heading(
                "Choose your own password",
                "Only this password opens your files. Nobody else ever learns it, not even the server. " +
                    "The starting password stops working.",
            )
            Text("You sign in as ${step.email.lowercase()}", style = MaterialTheme.typography.bodyLarge)
        }
        Field(
            password, { password = it }, "Your own password", Icons.Outlined.Lock, KeyboardType.Password,
            ContentType.NewPassword,
        )
        Field(
            again, { again = it }, "The same password again", Icons.Outlined.Lock, KeyboardType.Password,
            ContentType.NewPassword, note = problem, onDone = go,
        )
        Problem(model.signInError)
        MainButton(if (step.invited) "Join" else "Use this password", model.busy, ready, go)
        TextButton(model::leaveCode) { Text("Back to sign in") }
    }
}

@Composable
fun RecoveryKeyScreen(model: DriveModel, step: Gate.RecoveryKey) {
    BackHandler {}
    Page {
        Heading(
            "Write down your recovery key",
            "It is the only way back into your files if you forget your password. It is shown only this once.",
        )
        Card(Modifier.fillMaxWidth()) {
            SelectionContainer {
                Text(
                    step.key, Modifier.fillMaxWidth().padding(20.dp),
                    fontFamily = FontFamily.Monospace,
                    style = MaterialTheme.typography.titleMedium,
                    textAlign = TextAlign.Center,
                )
            }
        }
        MainButton("I wrote it down", busy = false, enabled = true, onClick = model::recoveryKeyKept)
    }
}
