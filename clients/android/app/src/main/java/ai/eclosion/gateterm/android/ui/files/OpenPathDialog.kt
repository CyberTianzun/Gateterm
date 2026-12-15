package ai.eclosion.gateterm.android.ui.files

import android.content.ClipboardManager
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LocalTextStyle
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.path
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.input.key.KeyEventType
import androidx.compose.ui.input.key.key
import androidx.compose.ui.input.key.onPreviewKeyEvent
import androidx.compose.ui.input.key.type
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import ai.eclosion.gateterm.android.R
import ai.eclosion.gateterm.android.files.FileViewerError
import ai.eclosion.gateterm.android.files.FileViewerRequest
import ai.eclosion.gateterm.android.files.RemoteFiles
import ai.eclosion.gateterm.android.files.RemoteFilesClient
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.gateterm_cloud_ffi.joinSoftWrappedPathInput

internal const val MAX_OPEN_PATH_PREFILL_CHARS = 2048

internal fun prefillTerminalSelection(rawSelection: String?): String {
    if (rawSelection.isNullOrEmpty()) return ""
    val codePointCount = rawSelection.codePointCount(0, rawSelection.length)
    if (codePointCount !in 1..MAX_OPEN_PATH_PREFILL_CHARS) return ""
    return joinSoftWrappedPathInput(rawSelection)
}

internal fun normalizeOpenPathFieldText(raw: String): String =
    if ('\n' in raw || '\r' in raw) joinSoftWrappedPathInput(raw) else raw

internal data class OpenPathUiState(
    val submitting: Boolean = false,
    val error: FileViewerError? = null,
    val epoch: Long = 0L,
) {
    fun onTextEdited(): OpenPathUiState =
        copy(submitting = false, error = null, epoch = epoch + 1L)

    fun beginSubmit(): Pair<OpenPathUiState, Long> {
        val nextEpoch = epoch + 1L
        return copy(submitting = true, error = null, epoch = nextEpoch) to nextEpoch
    }

    fun onSubmitSuccess(submitEpoch: Long): OpenPathUiState? =
        if (epoch != submitEpoch || !submitting) {
            null
        } else {
            copy(submitting = false, error = null, epoch = epoch + 1L)
        }

    fun onSubmitError(submitEpoch: Long, err: FileViewerError): OpenPathUiState =
        if (epoch != submitEpoch || !submitting) {
            this
        } else {
            copy(submitting = false, error = err)
        }
}

@Composable
fun OpenPathDialog(
    initialText: String = "",
    serverOs: String,
    origin: String,
    token: String,
    baseCwd: String? = null,
    onDismiss: () -> Unit,
    onResolved: (FileViewerRequest) -> Unit,
    client: RemoteFilesClient = RemoteFilesClient.shared,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val focusRequester = remember { FocusRequester() }
    val normalizedInitial = remember(initialText) {
        if (initialText.isEmpty()) "" else joinSoftWrappedPathInput(initialText)
    }
    var textFieldValue by remember(initialText) {
        mutableStateOf(
            TextFieldValue(
                text = normalizedInitial,
                selection = TextRange(0, normalizedInitial.length),
            ),
        )
    }
    var uiState by remember(initialText) { mutableStateOf(OpenPathUiState()) }
    var submitJob by remember { mutableStateOf<Job?>(null) }

    val cleanBaseCwd = remember(baseCwd) { baseCwd?.trim()?.takeIf { it.isNotEmpty() } }
    val isWindowsServer = remember(serverOs) { serverOs.trim().equals("windows", ignoreCase = true) }

    fun cancelInFlightOnEdit() {
        submitJob?.cancel()
        submitJob = null
        uiState = uiState.onTextEdited()
    }

    fun handleDismiss() {
        submitJob?.cancel()
        submitJob = null
        uiState = uiState.onTextEdited()
        onDismiss()
    }

    fun handleSubmit() {
        if (uiState.submitting) return
        submitJob?.cancel()
        val (startedState, epoch) = uiState.beginSubmit()
        uiState = startedState
        val inputSnapshot = textFieldValue.text
        submitJob = scope.launch {
            try {
                val resolved = withContext(Dispatchers.IO) {
                    client.resolveManualOpenPath(
                        rawInput = inputSnapshot,
                        serverOs = serverOs,
                        origin = origin,
                        token = token,
                        baseCwd = cleanBaseCwd,
                    )
                }
                val doneState = uiState.onSubmitSuccess(epoch) ?: return@launch
                uiState = doneState
                submitJob = null
                onResolved(resolved)
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (err: FileViewerError) {
                if (uiState.epoch == epoch && uiState.submitting) {
                    uiState = uiState.onSubmitError(epoch, err)
                    submitJob = null
                    runCatching { focusRequester.requestFocus() }
                }
            } catch (err: Exception) {
                if (uiState.epoch == epoch && uiState.submitting) {
                    uiState = uiState.onSubmitError(epoch, FileViewerError.Network(err.message))
                    submitJob = null
                    runCatching { focusRequester.requestFocus() }
                }
            }
        }
    }

    DisposableEffect(Unit) {
        onDispose {
            submitJob?.cancel()
            submitJob = null
        }
    }

    LaunchedEffect(Unit) {
        runCatching { focusRequester.requestFocus() }
    }

    AlertDialog(
        onDismissRequest = ::handleDismiss,
        title = {
            Text(text = stringResource(R.string.open_path_title))
        },
        text = {
            Column(
                modifier = Modifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                OutlinedTextField(
                    value = textFieldValue,
                    onValueChange = { next ->
                        val normalizedText = normalizeOpenPathFieldText(next.text)
                        val textEdited = normalizedText != textFieldValue.text || next.text != textFieldValue.text
                        textFieldValue = if (normalizedText != next.text) {
                            TextFieldValue(
                                text = normalizedText,
                                selection = TextRange(normalizedText.length),
                            )
                        } else {
                            next
                        }
                        if (textEdited) {
                            cancelInFlightOnEdit()
                        }
                    },
                    singleLine = true,
                    isError = uiState.error != null,
                    textStyle = LocalTextStyle.current.copy(fontFamily = FontFamily.Monospace),
                    placeholder = {
                        Text(
                            text = stringResource(
                                if (isWindowsServer) R.string.open_path_hint_win else R.string.open_path_hint_unix,
                            ),
                            fontFamily = FontFamily.Monospace,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    },
                    trailingIcon = {
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            if (textFieldValue.text.isNotEmpty()) {
                                IconButton(
                                    onClick = {
                                        cancelInFlightOnEdit()
                                        textFieldValue = TextFieldValue("")
                                        runCatching { focusRequester.requestFocus() }
                                    },
                                ) {
                                    Icon(
                                        imageVector = Icons.Default.Close,
                                        contentDescription = stringResource(R.string.open_path_clear),
                                    )
                                }
                            }
                            IconButton(
                                onClick = {
                                    val clipText = runCatching {
                                        val cm = context.getSystemService(ClipboardManager::class.java)
                                        cm?.primaryClip
                                            ?.takeIf { it.itemCount > 0 }
                                            ?.getItemAt(0)
                                            ?.coerceToText(context)
                                            ?.toString()
                                    }.getOrNull()
                                    if (!clipText.isNullOrEmpty()) {
                                        cancelInFlightOnEdit()
                                        val joined = joinSoftWrappedPathInput(clipText)
                                        textFieldValue = TextFieldValue(
                                            text = joined,
                                            selection = TextRange(joined.length),
                                        )
                                    }
                                    runCatching { focusRequester.requestFocus() }
                                },
                            ) {
                                Icon(
                                    imageVector = PasteClipboardIcon,
                                    contentDescription = stringResource(R.string.open_path_paste),
                                )
                            }
                        }
                    },
                    keyboardOptions = KeyboardOptions(
                        autoCorrectEnabled = false,
                        imeAction = ImeAction.Go,
                    ),
                    keyboardActions = KeyboardActions(
                        onGo = { handleSubmit() },
                        onDone = { handleSubmit() },
                    ),
                    modifier = Modifier
                        .fillMaxWidth()
                        .focusRequester(focusRequester)
                        .onPreviewKeyEvent { keyEvent ->
                            if (keyEvent.type == KeyEventType.KeyDown &&
                                (keyEvent.key == Key.Enter || keyEvent.key == Key.NumPadEnter)
                            ) {
                                handleSubmit()
                                true
                            } else {
                                false
                            }
                        },
                )

                if (cleanBaseCwd != null) {
                    Text(
                        text = stringResource(R.string.open_path_base_cwd, cleanBaseCwd),
                        style = MaterialTheme.typography.bodySmall,
                        fontFamily = FontFamily.Monospace,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }

                val currentError = uiState.error
                if (currentError != null) {
                    Text(
                        text = openPathErrorMessage(currentError),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.error,
                        modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite },
                    )
                }
            }
        },
        dismissButton = {
            TextButton(onClick = ::handleDismiss) {
                Text(text = stringResource(R.string.action_cancel))
            }
        },
        confirmButton = {
            TextButton(
                enabled = !uiState.submitting,
                onClick = ::handleSubmit,
            ) {
                if (uiState.submitting) {
                    CircularProgressIndicator(
                        modifier = Modifier.size(14.dp),
                        strokeWidth = 2.dp,
                    )
                    Spacer(Modifier.width(6.dp))
                }
                Text(
                    text = stringResource(
                        if (uiState.submitting) R.string.open_path_opening else R.string.open_path_open,
                    ),
                )
            }
        },
    )
}

@Composable
private fun openPathErrorMessage(error: FileViewerError): String = when (error) {
    FileViewerError.UnsupportedServer -> stringResource(R.string.file_viewer_error_unsupported_server)
    is FileViewerError.Unauthorized -> stringResource(R.string.file_viewer_error_unauthorized)
    is FileViewerError.NotFound -> stringResource(R.string.file_viewer_error_not_found)
    is FileViewerError.Forbidden -> when (error.code) {
        "disabled" -> stringResource(R.string.file_viewer_error_disabled)
        "outside_allowed_roots" -> stringResource(R.string.file_viewer_error_outside_roots)
        "permission_denied" -> stringResource(R.string.file_viewer_error_permission_denied)
        else -> stringResource(R.string.file_viewer_error_forbidden)
    }
    is FileViewerError.TooLarge -> {
        val limit = error.limit
        if (limit != null && limit > 0L) {
            stringResource(R.string.file_viewer_error_too_large_limit, RemoteFiles.formatByteSize(limit))
        } else {
            stringResource(R.string.file_viewer_error_too_large)
        }
    }
    is FileViewerError.Binary -> stringResource(R.string.file_viewer_error_binary)
    is FileViewerError.BadRequest -> when (error.code) {
        "is_directory" -> stringResource(R.string.file_viewer_error_is_directory)
        "not_a_file" -> stringResource(R.string.file_viewer_error_not_a_file)
        "remote_host_rejected" -> stringResource(R.string.file_viewer_error_remote_host)
        "missing_base_dir" -> stringResource(R.string.file_viewer_error_missing_base_dir)
        else -> stringResource(R.string.file_viewer_error_invalid_path)
    }
    is FileViewerError.Network, is FileViewerError.Other -> stringResource(R.string.file_viewer_error_load_failed)
}

internal val OpenFilePathIcon: ImageVector by lazy {
    ImageVector.Builder(
        name = "OpenFilePath",
        defaultWidth = 24.dp,
        defaultHeight = 24.dp,
        viewportWidth = 24f,
        viewportHeight = 24f,
    ).apply {
        path(
            fill = null,
            stroke = SolidColor(Color.White),
            strokeLineWidth = 1.7f,
            strokeLineCap = StrokeCap.Round,
            strokeLineJoin = StrokeJoin.Round,
        ) {
            // File outline with top-right folded corner and space at bottom-right for search lens
            moveTo(10.5f, 22f)
            horizontalLineTo(6f)
            arcTo(2f, 2f, 0f, isMoreThanHalf = false, isPositiveArc = true, 4f, 20f)
            verticalLineTo(4f)
            arcTo(2f, 2f, 0f, isMoreThanHalf = false, isPositiveArc = true, 6f, 2f)
            horizontalLineTo(14f)
            lineTo(20f, 8f)
            verticalLineTo(11f)
            // Corner fold
            moveTo(14f, 2f)
            verticalLineTo(6f)
            arcTo(2f, 2f, 0f, isMoreThanHalf = false, isPositiveArc = false, 16f, 8f)
            horizontalLineTo(20f)
            // Search lens circle (center 16.5, 16.5, r = 3)
            moveTo(19.5f, 16.5f)
            arcTo(3f, 3f, 0f, isMoreThanHalf = true, isPositiveArc = true, 13.5f, 16.5f)
            arcTo(3f, 3f, 0f, isMoreThanHalf = true, isPositiveArc = true, 19.5f, 16.5f)
            // Search lens handle
            moveTo(18.6f, 18.6f)
            lineTo(21f, 21f)
        }
    }.build()
}

private val PasteClipboardIcon: ImageVector by lazy {
    ImageVector.Builder(
        name = "PasteClipboard",
        defaultWidth = 24.dp,
        defaultHeight = 24.dp,
        viewportWidth = 24f,
        viewportHeight = 24f,
    ).apply {
        path(
            fill = null,
            stroke = SolidColor(Color.White),
            strokeLineWidth = 1.7f,
            strokeLineCap = StrokeCap.Round,
            strokeLineJoin = StrokeJoin.Round,
        ) {
            // Clipboard board
            moveTo(16f, 4f)
            horizontalLineTo(18f)
            arcTo(2f, 2f, 0f, isMoreThanHalf = false, isPositiveArc = true, 20f, 6f)
            verticalLineTo(20f)
            arcTo(2f, 2f, 0f, isMoreThanHalf = false, isPositiveArc = true, 18f, 22f)
            horizontalLineTo(6f)
            arcTo(2f, 2f, 0f, isMoreThanHalf = false, isPositiveArc = true, 4f, 20f)
            verticalLineTo(6f)
            arcTo(2f, 2f, 0f, isMoreThanHalf = false, isPositiveArc = true, 6f, 4f)
            horizontalLineTo(8f)
            // Top clip tab
            moveTo(9f, 2f)
            horizontalLineTo(15f)
            arcTo(1f, 1f, 0f, isMoreThanHalf = false, isPositiveArc = true, 16f, 3f)
            verticalLineTo(5f)
            arcTo(1f, 1f, 0f, isMoreThanHalf = false, isPositiveArc = true, 15f, 6f)
            horizontalLineTo(9f)
            arcTo(1f, 1f, 0f, isMoreThanHalf = false, isPositiveArc = true, 8f, 5f)
            verticalLineTo(3f)
            arcTo(1f, 1f, 0f, isMoreThanHalf = false, isPositiveArc = true, 9f, 2f)
            close()
        }
    }.build()
}
