package ai.eclosion.gateterm.android.ui.files

import android.annotation.SuppressLint
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.net.Uri
import android.view.ViewGroup
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.gestures.rememberTransformableState
import androidx.compose.foundation.gestures.transformable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.systemBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.DisableSelection
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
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
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import ai.eclosion.gateterm.android.R
import ai.eclosion.gateterm.android.appearance.UiPalette
import ai.eclosion.gateterm.android.files.FileHistoryStack
import ai.eclosion.gateterm.android.files.FileKind
import ai.eclosion.gateterm.android.files.FileMeta
import ai.eclosion.gateterm.android.files.FilePreviewTicket
import ai.eclosion.gateterm.android.files.FileViewerError
import ai.eclosion.gateterm.android.files.FileViewerRequest
import ai.eclosion.gateterm.android.files.PreviewNavDecision
import ai.eclosion.gateterm.android.files.RemoteFiles
import ai.eclosion.gateterm.android.files.RemoteFilesClient
import ai.eclosion.gateterm.android.files.buildSvgSandboxHtml
import ai.eclosion.gateterm.android.files.classifyPreviewNavigation
import ai.eclosion.gateterm.android.files.isPreviewNavAllowed
import ai.eclosion.gateterm.android.files.isSameOriginUrl
import ai.eclosion.gateterm.android.ui.term.ChatMarkdown
import ai.eclosion.gateterm.android.ui.term.toOpaqueColor
import java.io.ByteArrayInputStream
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext

private const val COPY_PATH_FEEDBACK_MS = 1500L
private const val VIEWER_MAX_BITMAP_DIM_PX = 4096
private const val MIN_ZOOM = 1f
private const val MAX_ZOOM = 8f
private const val DOUBLE_TAP_ZOOM = 2.5f

private sealed class ViewerLoadState {
    data class Loading(val request: FileViewerRequest) : ViewerLoadState()
    data class RasterImage(val meta: FileMeta, val bitmap: Bitmap) : ViewerLoadState()
    data class UnsupportedImageFormat(val meta: FileMeta) : ViewerLoadState()
    data class SvgImage(val meta: FileMeta, val bytes: ByteArray) : ViewerLoadState()
    data class Markdown(val meta: FileMeta, val text: String) : ViewerLoadState()
    data class TextCode(
        val meta: FileMeta,
        val lines: List<String>,
        val lineStart: Int?,
        val lineEnd: Int?,
    ) : ViewerLoadState()

    data class Html(
        val meta: FileMeta,
        val ticket: FilePreviewTicket,
        val fullUrl: String,
    ) : ViewerLoadState()

    data class Unsupported(val meta: FileMeta) : ViewerLoadState()
    data class Error(val error: FileViewerError, val request: FileViewerRequest) : ViewerLoadState()

    val metaOrNull: FileMeta?
        get() = when (this) {
            is RasterImage -> meta
            is UnsupportedImageFormat -> meta
            is SvgImage -> meta
            is Markdown -> meta
            is TextCode -> meta
            is Html -> meta
            is Unsupported -> meta
            is Loading, is Error -> null
        }
}

@Composable
fun FileViewerSheet(
    request: FileViewerRequest,
    origin: String,
    token: String,
    palette: UiPalette,
    onDismiss: () -> Unit,
    client: RemoteFilesClient = RemoteFilesClient.shared,
) {
    var history by remember(request) { mutableStateOf(FileHistoryStack.of(request)) }
    val currentRequest = history.current ?: request
    var refreshNonce by remember { mutableIntStateOf(0) }
    var loadState by remember { mutableStateOf<ViewerLoadState>(ViewerLoadState.Loading(currentRequest)) }
    var pathCopied by remember { mutableStateOf(false) }
    val context = LocalContext.current

    fun handleClose() {
        history = history.clear()
        onDismiss()
    }

    fun handleBack() {
        if (history.canGoBack) {
            history = history.back()
        } else {
            handleClose()
        }
    }

    LaunchedEffect(pathCopied) {
        if (pathCopied) {
            delay(COPY_PATH_FEEDBACK_MS)
            pathCopied = false
        }
    }

    LaunchedEffect(currentRequest, origin, token, refreshNonce) {
        loadState = ViewerLoadState.Loading(currentRequest)
        try {
            val meta = withContext(Dispatchers.IO) {
                client.fetchMeta(origin, token, currentRequest)
            }
            if (!meta.previewable || meta.kind == FileKind.Binary) {
                loadState = ViewerLoadState.Unsupported(meta)
                return@LaunchedEffect
            }
            when (meta.kind) {
                FileKind.Html -> {
                    // Always mint a fresh ticket (including on Refresh) so expired URLs are never reused.
                    val preview = withContext(Dispatchers.IO) {
                        client.createPreview(origin, token, currentRequest)
                    }
                    val fullUrl = RemoteFiles.resolveValidatedPreviewEntryUrl(
                        origin = origin,
                        entryUrl = preview.entryUrl,
                        ticket = preview.ticket,
                    )
                    loadState = ViewerLoadState.Html(meta = meta, ticket = preview, fullUrl = fullUrl)
                }
                FileKind.Image -> {
                    val content = withContext(Dispatchers.IO) {
                        client.fetchContent(origin, token, currentRequest)
                    }
                    if (meta.isSvg || RemoteFiles.isSvgMime(content.mime) || RemoteFiles.looksLikeSvgBytes(content.bytes)) {
                        loadState = ViewerLoadState.SvgImage(meta = meta, bytes = content.bytes)
                    } else {
                        val bitmap = withContext(Dispatchers.Default) {
                            decodeBitmapForViewer(content.bytes)
                        }
                        loadState = if (bitmap != null) {
                            ViewerLoadState.RasterImage(meta = meta, bitmap = bitmap)
                        } else {
                            ViewerLoadState.UnsupportedImageFormat(meta = meta)
                        }
                    }
                }
                FileKind.Markdown -> {
                    val content = withContext(Dispatchers.IO) {
                        client.fetchContent(origin, token, currentRequest)
                    }
                    loadState = ViewerLoadState.Markdown(
                        meta = meta,
                        text = content.bytes.toString(Charsets.UTF_8),
                    )
                }
                FileKind.Text -> {
                    val content = withContext(Dispatchers.IO) {
                        client.fetchContent(origin, token, currentRequest)
                    }
                    val lines = withContext(Dispatchers.Default) {
                        splitTextLines(content.bytes.toString(Charsets.UTF_8))
                    }
                    loadState = ViewerLoadState.TextCode(
                        meta = meta,
                        lines = lines,
                        lineStart = currentRequest.lineStart,
                        lineEnd = currentRequest.lineEnd,
                    )
                }
                FileKind.Binary -> {
                    loadState = ViewerLoadState.Unsupported(meta)
                }
            }
        } catch (cancel: CancellationException) {
            throw cancel
        } catch (err: FileViewerError) {
            loadState = ViewerLoadState.Error(err, currentRequest)
        } catch (err: Exception) {
            loadState = ViewerLoadState.Error(FileViewerError.Network(err.message), currentRequest)
        }
    }

    val bg = palette.background.toOpaqueColor()
    val fg = palette.foreground.toOpaqueColor()
    val panel = palette.panel.toOpaqueColor()
    val panel2 = palette.panel2.toOpaqueColor()
    val lineColor = palette.line.toOpaqueColor()
    val dim = palette.dim.toOpaqueColor()
    val accent = palette.accent.toOpaqueColor()

    val loadedMeta = loadState.metaOrNull
    val fileName = loadedMeta?.name?.takeIf { it.isNotBlank() }
        ?: RemoteFiles.basenameOf(currentRequest.rawPath)
    val fullPath = loadedMeta?.path?.takeIf { it.isNotBlank() } ?: currentRequest.rawPath
    val kindLabel = loadedMeta?.kind?.let { kindLabelFor(it) }

    Dialog(
        onDismissRequest = ::handleBack,
        properties = DialogProperties(
            usePlatformDefaultWidth = false,
            decorFitsSystemWindows = false,
            dismissOnBackPress = true,
            dismissOnClickOutside = false,
        ),
    ) {
        BackHandler { handleBack() }
        CompositionLocalProvider(LocalContentColor provides fg) {
            Surface(
                modifier = Modifier
                    .fillMaxSize()
                    .background(bg)
                    .systemBarsPadding(),
                color = bg,
                contentColor = fg,
            ) {
                Column(Modifier.fillMaxSize()) {
                    // Header row: Back (if stack > 1), filename + kind tag, Refresh, Close
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .background(panel)
                            .padding(horizontal = 4.dp, vertical = 4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        if (history.canGoBack) {
                            IconButton(onClick = { history = history.back() }) {
                                Icon(
                                    imageVector = Icons.AutoMirrored.Filled.ArrowBack,
                                    contentDescription = stringResource(R.string.file_viewer_back),
                                    tint = fg,
                                )
                            }
                        } else {
                            Spacer(Modifier.width(12.dp))
                        }

                        Row(
                            modifier = Modifier.weight(1f),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            Text(
                                text = fileName,
                                fontFamily = FontFamily.Monospace,
                                fontWeight = FontWeight.SemiBold,
                                fontSize = 14.sp,
                                color = fg,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.weight(1f, fill = false),
                            )
                            if (kindLabel != null) {
                                Text(
                                    text = kindLabel,
                                    fontFamily = FontFamily.Monospace,
                                    fontSize = 11.sp,
                                    color = accent,
                                    maxLines = 1,
                                    modifier = Modifier
                                        .clip(RoundedCornerShape(4.dp))
                                        .background(panel2)
                                        .border(1.dp, lineColor, RoundedCornerShape(4.dp))
                                        .padding(horizontal = 6.dp, vertical = 2.dp),
                                )
                            }
                        }

                        IconButton(
                            onClick = { refreshNonce++ },
                            enabled = loadState !is ViewerLoadState.Loading,
                        ) {
                            Icon(
                                imageVector = Icons.Filled.Refresh,
                                contentDescription = stringResource(R.string.file_viewer_refresh),
                                tint = fg,
                            )
                        }
                        IconButton(onClick = ::handleClose) {
                            Icon(
                                imageVector = Icons.Filled.Close,
                                contentDescription = stringResource(R.string.file_viewer_close),
                                tint = fg,
                            )
                        }
                    }

                    // Full remote path sub-bar (tap to copy)
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .background(panel)
                            .clickable(
                                role = Role.Button,
                                onClickLabel = stringResource(R.string.file_viewer_copy_path),
                            ) {
                                val cm = context.getSystemService(ClipboardManager::class.java)
                                if (cm != null) {
                                    cm.setPrimaryClip(ClipData.newPlainText("path", fullPath))
                                    pathCopied = true
                                }
                            }
                            .padding(horizontal = 16.dp, vertical = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Text(
                            text = fullPath,
                            fontFamily = FontFamily.Monospace,
                            fontSize = 11.5.sp,
                            color = dim,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f),
                        )
                        if (pathCopied) {
                            Text(
                                text = stringResource(R.string.file_viewer_path_copied),
                                fontFamily = FontFamily.Monospace,
                                fontSize = 11.sp,
                                color = accent,
                            )
                        }
                    }

                    HorizontalDivider(thickness = 1.dp, color = lineColor)

                    // Viewer body
                    Box(
                        modifier = Modifier
                            .weight(1f)
                            .fillMaxWidth()
                            .background(bg),
                    ) {
                        when (val state = loadState) {
                            is ViewerLoadState.Loading -> LoadingBody(palette)
                            is ViewerLoadState.RasterImage -> RasterImageBody(
                                bitmap = state.bitmap,
                                contentDescription = state.meta.name,
                                palette = palette,
                            )
                            is ViewerLoadState.UnsupportedImageFormat -> UnsupportedMetaBody(
                                meta = state.meta,
                                message = stringResource(R.string.file_viewer_error_image_decode),
                                palette = palette,
                            )
                            is ViewerLoadState.SvgImage -> {
                                key(state.meta.path, refreshNonce) {
                                    SvgSandboxWebView(
                                        svgBytes = state.bytes,
                                        palette = palette,
                                    )
                                }
                            }
                            is ViewerLoadState.Markdown -> MarkdownBody(
                                meta = state.meta,
                                text = state.text,
                                origin = origin,
                                token = token,
                                baseCwd = currentRequest.baseCwd,
                                refreshNonce = refreshNonce,
                                palette = palette,
                                client = client,
                                onOpenFile = { nextReq ->
                                    history = history.push(
                                        nextReq.copy(
                                            baseFile = nextReq.baseFile ?: state.meta.path,
                                            baseCwd = nextReq.baseCwd ?: currentRequest.baseCwd,
                                        ),
                                    )
                                },
                            )
                            is ViewerLoadState.TextCode -> TextCodeBody(
                                path = state.meta.path,
                                lines = state.lines,
                                lineStart = state.lineStart,
                                lineEnd = state.lineEnd,
                                palette = palette,
                            )
                            is ViewerLoadState.Html -> {
                                key(state.ticket.ticket) {
                                    HtmlPreviewWebView(
                                        url = state.fullUrl,
                                        origin = origin,
                                        ticket = state.ticket.ticket,
                                    )
                                }
                            }
                            is ViewerLoadState.Unsupported -> {
                                val message = when (state.meta.reason) {
                                    "too_large" -> stringResource(R.string.file_viewer_error_too_large)
                                    else -> stringResource(R.string.file_viewer_error_binary)
                                }
                                UnsupportedMetaBody(
                                    meta = state.meta,
                                    message = message,
                                    palette = palette,
                                )
                            }
                            is ViewerLoadState.Error -> ErrorBody(
                                error = state.error,
                                path = state.request.rawPath,
                                palette = palette,
                                onRetry = { refreshNonce++ },
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun kindLabelFor(kind: FileKind): String = when (kind) {
    FileKind.Image -> stringResource(R.string.file_viewer_kind_image)
    FileKind.Markdown -> stringResource(R.string.file_viewer_kind_markdown)
    FileKind.Html -> stringResource(R.string.file_viewer_kind_html)
    FileKind.Text -> stringResource(R.string.file_viewer_kind_text)
    FileKind.Binary -> stringResource(R.string.file_viewer_kind_binary)
}

@Composable
private fun LoadingBody(palette: UiPalette) {
    Column(
        modifier = Modifier
            .fillMaxSize()
            .padding(24.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) {
        CircularProgressIndicator(color = palette.accent.toOpaqueColor())
        Spacer(Modifier.height(12.dp))
        Text(
            text = stringResource(R.string.file_viewer_loading),
            fontFamily = FontFamily.Monospace,
            fontSize = 13.sp,
            color = palette.dim.toOpaqueColor(),
        )
    }
}

@Composable
private fun RasterImageBody(
    bitmap: Bitmap,
    contentDescription: String,
    palette: UiPalette,
) {
    var scale by remember(bitmap) { mutableFloatStateOf(MIN_ZOOM) }
    var offset by remember(bitmap) { mutableStateOf(Offset.Zero) }
    var containerSize by remember { mutableStateOf(IntSize.Zero) }

    fun clampOffset(raw: Offset, currentScale: Float): Offset {
        if (currentScale <= MIN_ZOOM + 0.01f) return Offset.Zero
        val maxX = containerSize.width * (currentScale - 1f) / 2f
        val maxY = containerSize.height * (currentScale - 1f) / 2f
        return Offset(
            x = raw.x.coerceIn(-maxX, maxX),
            y = raw.y.coerceIn(-maxY, maxY),
        )
    }

    val transformableState = rememberTransformableState { zoomChange, panChange, _ ->
        val nextScale = (scale * zoomChange).coerceIn(MIN_ZOOM, MAX_ZOOM)
        val nextOffset = if (nextScale <= MIN_ZOOM + 0.01f) {
            Offset.Zero
        } else {
            clampOffset(offset + panChange, nextScale)
        }
        scale = nextScale
        offset = nextOffset
    }

    Box(
        modifier = Modifier
            .fillMaxSize()
            .clipToBounds()
            .onSizeChanged { containerSize = it }
            .pointerInput(bitmap) {
                detectTapGestures(
                    onDoubleTap = {
                        if (scale > MIN_ZOOM + 0.05f) {
                            scale = MIN_ZOOM
                            offset = Offset.Zero
                        } else {
                            scale = DOUBLE_TAP_ZOOM
                            offset = Offset.Zero
                        }
                    },
                )
            }
            .transformable(state = transformableState),
        contentAlignment = Alignment.Center,
    ) {
        Image(
            bitmap = bitmap.asImageBitmap(),
            contentDescription = contentDescription,
            contentScale = ContentScale.Fit,
            modifier = Modifier
                .fillMaxSize()
                .graphicsLayer {
                    scaleX = scale
                    scaleY = scale
                    translationX = offset.x
                    translationY = offset.y
                },
        )

        // Compact bottom zoom controls
        Row(
            modifier = Modifier
                .align(Alignment.BottomCenter)
                .padding(bottom = 16.dp)
                .clip(RoundedCornerShape(8.dp))
                .background(palette.panel.toOpaqueColor().copy(alpha = 0.9f))
                .border(1.dp, palette.line.toOpaqueColor(), RoundedCornerShape(8.dp))
                .padding(horizontal = 6.dp, vertical = 4.dp),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            ZoomPill(
                label = "−",
                contentDescription = stringResource(R.string.file_viewer_zoom_out),
                palette = palette,
                onClick = {
                    val next = (scale / 1.4f).coerceIn(MIN_ZOOM, MAX_ZOOM)
                    scale = next
                    offset = clampOffset(offset, next)
                },
            )
            ZoomPill(
                label = if (scale <= MIN_ZOOM + 0.01f) {
                    stringResource(R.string.file_viewer_zoom_reset)
                } else {
                    "${(scale * 100).toInt()}%"
                },
                contentDescription = stringResource(R.string.file_viewer_zoom_reset),
                palette = palette,
                onClick = {
                    scale = MIN_ZOOM
                    offset = Offset.Zero
                },
            )
            ZoomPill(
                label = "+",
                contentDescription = stringResource(R.string.file_viewer_zoom_in),
                palette = palette,
                onClick = {
                    val next = (scale * 1.4f).coerceIn(MIN_ZOOM, MAX_ZOOM)
                    scale = next
                    offset = clampOffset(offset, next)
                },
            )
        }
    }
}

@Composable
private fun ZoomPill(
    label: String,
    contentDescription: String,
    palette: UiPalette,
    onClick: () -> Unit,
) {
    Text(
        text = label,
        fontFamily = FontFamily.Monospace,
        fontSize = 12.sp,
        color = palette.foreground.toOpaqueColor(),
        modifier = Modifier
            .clip(RoundedCornerShape(4.dp))
            .clickable(role = Role.Button, onClickLabel = contentDescription, onClick = onClick)
            .padding(horizontal = 10.dp, vertical = 4.dp),
    )
}

/**
 * Plain non-Compose-state holder that tracks an attached view/resource and guarantees
 * teardown runs at most once across both `AndroidView.onRelease` and `DisposableEffect.onDispose`,
 * without triggering recompositions when populated inside `AndroidView.factory`.
 */
internal class SingleDestroyRef<T : Any>(
    private val onDestroy: (T) -> Unit,
) {
    private var current: T? = null

    fun attach(value: T) {
        val prev = current
        if (prev != null && prev !== value) {
            current = null
            onDestroy(prev)
        }
        current = value
    }

    fun release(value: T) {
        if (current === value) {
            current = null
            onDestroy(value)
        }
    }

    fun dispose() {
        val active = current ?: return
        current = null
        onDestroy(active)
    }
}

@Composable
private fun SvgSandboxWebView(
    svgBytes: ByteArray,
    palette: UiPalette,
) {
    val bgHex = remember(palette.background) { "#%06x".format(palette.background and 0xFFFFFF) }
    val html = remember(svgBytes, bgHex) { buildSvgSandboxHtml(svgBytes, bgHex) }
    val webViewHolder = remember { SingleDestroyRef<WebView>(::destroyWebViewSafely) }

    DisposableEffect(webViewHolder) {
        onDispose { webViewHolder.dispose() }
    }

    AndroidView(
        factory = { ctx ->
            WebView(ctx).apply {
                setBackgroundColor(palette.background or 0xFF000000.toInt())
                settings.apply {
                    javaScriptEnabled = false
                    domStorageEnabled = false
                    allowFileAccess = false
                    allowContentAccess = false
                    blockNetworkLoads = true
                    setSupportZoom(true)
                    builtInZoomControls = true
                    displayZoomControls = false
                    loadWithOverviewMode = true
                    useWideViewPort = true
                    cacheMode = WebSettings.LOAD_NO_CACHE
                }
                webViewClient = object : WebViewClient() {
                    // Block all navigation inside the SVG sandbox.
                    override fun shouldOverrideUrlLoading(
                        view: WebView?,
                        request: WebResourceRequest?,
                    ): Boolean = true
                }
                loadDataWithBaseURL(null, html, "text/html", "utf-8", null)
                tag = html
                webViewHolder.attach(this)
            }
        },
        update = { view ->
            if (view.tag != html) {
                view.loadDataWithBaseURL(null, html, "text/html", "utf-8", null)
                view.tag = html
            }
        },
        onRelease = { view ->
            webViewHolder.release(view)
        },
        modifier = Modifier.fillMaxSize(),
    )
}

@SuppressLint("SetJavaScriptEnabled")
@Composable
private fun HtmlPreviewWebView(
    url: String,
    origin: String,
    ticket: String,
) {
    val webViewHolder = remember(ticket) { SingleDestroyRef<WebView>(::destroyWebViewSafely) }

    DisposableEffect(webViewHolder) {
        onDispose { webViewHolder.dispose() }
    }

    AndroidView(
        factory = { ctx ->
            WebView(ctx).apply {
                settings.apply {
                    javaScriptEnabled = true
                    domStorageEnabled = true
                    allowFileAccess = false
                    allowContentAccess = false
                    javaScriptCanOpenWindowsAutomatically = false
                    mixedContentMode = WebSettings.MIXED_CONTENT_NEVER_ALLOW
                    cacheMode = WebSettings.LOAD_NO_CACHE
                    setSupportZoom(true)
                    builtInZoomControls = true
                    displayZoomControls = false
                    loadWithOverviewMode = true
                    useWideViewPort = true
                }
                webViewClient = object : WebViewClient() {
                    override fun shouldOverrideUrlLoading(
                        view: WebView?,
                        request: WebResourceRequest?,
                    ): Boolean {
                        val targetUrl = request?.url?.toString().orEmpty()
                        return when (classifyPreviewNavigation(targetUrl, origin, ticket)) {
                            PreviewNavDecision.AllowInWebView -> false
                            PreviewNavDecision.OpenExternal -> {
                                if (request?.isForMainFrame != false) {
                                    runCatching {
                                        val intent = Intent(Intent.ACTION_VIEW, Uri.parse(targetUrl)).apply {
                                            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                                        }
                                        ctx.startActivity(intent)
                                    }
                                }
                                true
                            }
                            PreviewNavDecision.Reject -> true
                        }
                    }

                    override fun shouldInterceptRequest(
                        view: WebView?,
                        request: WebResourceRequest?,
                    ): WebResourceResponse? {
                        val targetUrl = request?.url?.toString().orEmpty()
                        if (isSameOriginUrl(targetUrl, origin) && !isPreviewNavAllowed(targetUrl, origin, ticket)) {
                            return WebResourceResponse(
                                "text/plain",
                                "utf-8",
                                403,
                                "Forbidden",
                                emptyMap(),
                                ByteArrayInputStream(ByteArray(0)),
                            )
                        }
                        return super.shouldInterceptRequest(view, request)
                    }
                }
                if (isPreviewNavAllowed(url, origin, ticket)) {
                    loadUrl(url)
                    tag = url
                }
                webViewHolder.attach(this)
            }
        },
        update = { view ->
            if (view.tag != url && isPreviewNavAllowed(url, origin, ticket)) {
                view.loadUrl(url)
                view.tag = url
            }
        },
        onRelease = { view ->
            webViewHolder.release(view)
        },
        modifier = Modifier.fillMaxSize(),
    )
}

@Composable
private fun MarkdownBody(
    meta: FileMeta,
    text: String,
    origin: String,
    token: String,
    baseCwd: String?,
    refreshNonce: Int,
    palette: UiPalette,
    client: RemoteFilesClient,
    onOpenFile: (FileViewerRequest) -> Unit,
) {
    val scrollState = rememberScrollState()
    LaunchedEffect(meta.path) {
        scrollState.scrollTo(0)
    }
    val loadLocalImage: suspend (String) -> ByteArray? = remember(origin, token, baseCwd, meta.path, client) {
        { rawPath ->
            withContext(Dispatchers.IO) {
                runCatching {
                    client.fetchContent(
                        origin = origin,
                        token = token,
                        request = FileViewerRequest(
                            rawPath = rawPath,
                            baseCwd = baseCwd,
                            baseFile = meta.path,
                        ),
                    ).bytes
                }.getOrNull()
            }
        }
    }
    Column(
        modifier = Modifier
            .fillMaxSize()
            .verticalScroll(scrollState)
            .padding(horizontal = 16.dp, vertical = 14.dp),
    ) {
        ChatMarkdown(
            text = text,
            palette = palette,
            baseCwd = baseCwd,
            baseFile = meta.path,
            imageScope = "$origin#$refreshNonce",
            onOpenFile = onOpenFile,
            loadLocalImage = loadLocalImage,
        )
    }
}

@Composable
private fun TextCodeBody(
    path: String,
    lines: List<String>,
    lineStart: Int?,
    lineEnd: Int?,
    palette: UiPalette,
) {
    val listState = rememberLazyListState()
    val horizontalScroll = rememberScrollState()
    val highlightRange = remember(lineStart, lineEnd, lines.size) {
        RemoteFiles.normalizeLineRange(lineStart, lineEnd, lines.size)
    }

    LaunchedEffect(path, lines.size, highlightRange) {
        if (highlightRange != null) {
            val targetIdx = (highlightRange.first - 1 - 2).coerceAtLeast(0)
            listState.scrollToItem(targetIdx)
        } else {
            listState.scrollToItem(0)
        }
    }

    val fg = palette.foreground.toOpaqueColor()
    val dim = palette.dim.toOpaqueColor()
    val gutterBg = palette.panel.toOpaqueColor()
    val highlightBg = palette.accent.toOpaqueColor().copy(alpha = 0.20f)
    val accent = palette.accent.toOpaqueColor()
    val codeStyle = remember(fg) {
        TextStyle(
            fontFamily = FontFamily.Monospace,
            fontSize = 12.5.sp,
            lineHeight = 19.sp,
            color = fg,
        )
    }
    val gutterDigits = remember(lines.size) { lines.size.coerceAtLeast(1).toString().length.coerceAtLeast(3) }
    val textMeasurer = rememberTextMeasurer()
    val density = LocalDensity.current
    val gutterWidthDp = remember(gutterDigits, codeStyle, density) {
        val sample = "9".repeat(gutterDigits)
        val px = textMeasurer.measure(text = sample, style = codeStyle).size.width
        with(density) { px.toDp() } + 20.dp
    }
    val widestLine = remember(lines) {
        lines.maxByOrNull { line -> visualLineWidth(line) }.orEmpty().take(512)
    }
    val widestLineWidthDp = remember(widestLine, codeStyle, density) {
        val px = textMeasurer.measure(text = widestLine, style = codeStyle, softWrap = false).size.width
        with(density) { px.toDp() } + 36.dp
    }

    BoxWithConstraints(Modifier.fillMaxSize()) {
        val totalContentWidth = maxOf(maxWidth, (gutterWidthDp + widestLineWidthDp).coerceAtMost(4000.dp))
        Box(
            modifier = Modifier
                .fillMaxSize()
                .horizontalScroll(horizontalScroll),
        ) {
            SelectionContainer {
                LazyColumn(
                    state = listState,
                    modifier = Modifier
                        .width(totalContentWidth)
                        .fillMaxHeight(),
                    contentPadding = PaddingValues(vertical = 8.dp),
                ) {
                    itemsIndexed(lines) { index, line ->
                        val lineNo = index + 1
                        val isHighlighted = highlightRange != null && lineNo in highlightRange
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .background(if (isHighlighted) highlightBg else Color.Transparent),
                            verticalAlignment = Alignment.Top,
                        ) {
                            DisableSelection {
                                Text(
                                    text = lineNo.toString(),
                                    style = codeStyle.copy(
                                        color = if (isHighlighted) accent else dim,
                                        fontWeight = if (isHighlighted) FontWeight.Bold else FontWeight.Normal,
                                        textAlign = TextAlign.End,
                                    ),
                                    modifier = Modifier
                                        .width(gutterWidthDp)
                                        .background(if (isHighlighted) highlightBg else gutterBg)
                                        .padding(horizontal = 8.dp, vertical = 1.dp),
                                )
                            }
                            Text(
                                text = line,
                                style = codeStyle,
                                softWrap = false,
                                modifier = Modifier
                                    .weight(1f)
                                    .padding(start = 10.dp, end = 16.dp, top = 1.dp, bottom = 1.dp),
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun UnsupportedMetaBody(
    meta: FileMeta,
    message: String,
    palette: UiPalette,
) {
    Column(
        modifier = Modifier
            .fillMaxSize()
            .padding(24.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(8.dp))
                .background(palette.panel.toOpaqueColor())
                .border(1.dp, palette.line.toOpaqueColor(), RoundedCornerShape(8.dp))
                .padding(20.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text(
                text = meta.name,
                fontFamily = FontFamily.Monospace,
                fontWeight = FontWeight.SemiBold,
                fontSize = 14.sp,
                color = palette.foreground.toOpaqueColor(),
            )
            Text(
                text = stringResource(
                    R.string.file_viewer_meta_summary,
                    RemoteFiles.formatByteSize(meta.size),
                    meta.mime,
                ),
                fontFamily = FontFamily.Monospace,
                fontSize = 12.sp,
                color = palette.dim.toOpaqueColor(),
            )
            Spacer(Modifier.height(4.dp))
            Text(
                text = message,
                fontFamily = FontFamily.Monospace,
                fontSize = 13.sp,
                lineHeight = 20.sp,
                color = palette.foreground.toOpaqueColor(),
            )
        }
    }
}

@Composable
private fun ErrorBody(
    error: FileViewerError,
    path: String,
    palette: UiPalette,
    onRetry: () -> Unit,
) {
    val message = errorMessageFor(error)
    Column(
        modifier = Modifier
            .fillMaxSize()
            .padding(24.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(8.dp))
                .background(palette.panel.toOpaqueColor())
                .border(1.dp, palette.line.toOpaqueColor(), RoundedCornerShape(8.dp))
                .padding(20.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Text(
                text = message,
                fontFamily = FontFamily.Monospace,
                fontSize = 13.sp,
                lineHeight = 20.sp,
                color = palette.foreground.toOpaqueColor(),
            )
            if (path.isNotBlank()) {
                Text(
                    text = path,
                    fontFamily = FontFamily.Monospace,
                    fontSize = 11.5.sp,
                    color = palette.dim.toOpaqueColor(),
                )
            }
            OutlinedButton(onClick = onRetry) {
                Text(
                    text = stringResource(R.string.file_viewer_retry),
                    fontFamily = FontFamily.Monospace,
                )
            }
        }
    }
}

@Composable
private fun errorMessageFor(error: FileViewerError): String = when (error) {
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

private fun destroyWebViewSafely(webView: WebView) {
    runCatching {
        webView.stopLoading()
        webView.loadUrl("about:blank")
        webView.clearHistory()
        webView.removeAllViews()
        (webView.parent as? ViewGroup)?.removeView(webView)
        webView.destroy()
    }
}

private fun decodeBitmapForViewer(bytes: ByteArray): Bitmap? {
    if (bytes.isEmpty()) return null
    return try {
        val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
        if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return null
        var sample = 1
        val maxSide = maxOf(bounds.outWidth, bounds.outHeight)
        while (maxSide / sample > VIEWER_MAX_BITMAP_DIM_PX) {
            sample *= 2
        }
        val opts = BitmapFactory.Options().apply { inSampleSize = sample }
        BitmapFactory.decodeByteArray(bytes, 0, bytes.size, opts)
    } catch (_: OutOfMemoryError) {
        null
    } catch (_: Exception) {
        null
    }
}

private fun splitTextLines(text: String): List<String> {
    if (text.isEmpty()) return listOf("")
    val normalized = text.replace("\r\n", "\n").replace('\r', '\n')
    val rawLines = normalized.split('\n')
    val trimmed = if (rawLines.size > 1 && rawLines.last().isEmpty()) {
        rawLines.dropLast(1)
    } else {
        rawLines
    }
    return trimmed.map { it.replace("\t", "    ") }
}

private fun visualLineWidth(line: String): Int {
    var w = 0
    for (ch in line) {
        w += if (ch.code > 0x7F) 2 else 1
    }
    return w
}
