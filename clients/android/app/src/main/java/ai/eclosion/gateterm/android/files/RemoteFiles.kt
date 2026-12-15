package ai.eclosion.gateterm.android.files

import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import org.json.JSONObject
import uniffi.gateterm_cloud_ffi.FfiFileLinkTarget
import uniffi.gateterm_cloud_ffi.normalizeManualFileInput
import uniffi.gateterm_cloud_ffi.parseFileLinkTarget
import java.io.ByteArrayOutputStream
import java.nio.charset.StandardCharsets
import java.util.Base64
import java.util.concurrent.TimeUnit

enum class FileKind(val wire: String) {
    Image("image"),
    Markdown("markdown"),
    Html("html"),
    Text("text"),
    Binary("binary"),
    ;

    companion object {
        fun parse(raw: String?): FileKind =
            entries.firstOrNull { it.wire.equals(raw?.trim(), ignoreCase = true) } ?: Binary
    }
}

data class FileViewerRequest(
    val rawPath: String,
    val baseCwd: String? = null,
    val baseFile: String? = null,
    val lineStart: Int? = null,
    val lineEnd: Int? = null,
) {
    companion object {
        fun fromTarget(
            rawLink: String,
            baseCwd: String? = null,
            baseFile: String? = null,
        ): FileViewerRequest {
            val target = parseFileLinkTarget(rawLink)
            return FileViewerRequest(
                rawPath = target.rawPath,
                baseCwd = baseCwd?.takeIf { it.isNotBlank() },
                baseFile = baseFile?.takeIf { it.isNotBlank() },
                lineStart = target.lineStart?.toInt(),
                lineEnd = target.lineEnd?.toInt(),
            )
        }
    }
}

data class FileMeta(
    val path: String,
    val name: String,
    val kind: FileKind,
    val mime: String,
    val size: Long,
    val modifiedAt: Long?,
    val previewable: Boolean,
    val reason: String?,
) {
    val isSvg: Boolean
        get() = RemoteFiles.isSvgMime(mime) || RemoteFiles.isSvgPath(name)
}

data class FileContent(
    val bytes: ByteArray,
    val mime: String,
    val kind: FileKind,
    val path: String?,
) {
    override fun equals(other: Any?): Boolean {
        if (this === other) return true
        if (other !is FileContent) return false
        return bytes.contentEquals(other.bytes) &&
            mime == other.mime &&
            kind == other.kind &&
            path == other.path
    }

    override fun hashCode(): Int {
        var result = bytes.contentHashCode()
        result = 31 * result + mime.hashCode()
        result = 31 * result + kind.hashCode()
        result = 31 * result + (path?.hashCode() ?: 0)
        return result
    }
}

data class FilePreviewTicket(
    val ticket: String,
    val entryUrl: String,
    val path: String,
    val name: String,
    val kind: FileKind,
    val expiresInSecs: Long,
)

sealed class FileViewerError : Exception() {
    data object UnsupportedServer : FileViewerError()
    data class Unauthorized(override val message: String? = null) : FileViewerError()
    data class NotFound(override val message: String? = null) : FileViewerError()
    data class Forbidden(val code: String? = null, override val message: String? = null) : FileViewerError()
    data class TooLarge(val limit: Long? = null, override val message: String? = null) : FileViewerError()
    data class Binary(override val message: String? = null) : FileViewerError()
    data class BadRequest(val code: String? = null, override val message: String? = null) : FileViewerError()
    data class Network(override val message: String? = null) : FileViewerError()
    data class Other(val status: Int, val code: String? = null, override val message: String? = null) : FileViewerError()
}

enum class PreviewNavDecision {
    /** Scoped same-origin preview resource (`{origin}/preview/{ticket}/...`): allow inside WebView. */
    AllowInWebView,
    /** Safe cross-origin `http(s)://` (no embedded credentials) or `mailto:` URL: open via `ACTION_VIEW`. */
    OpenExternal,
    /** Same-origin non-preview endpoints, credentialed URLs, traversals, or unsafe schemes: reject completely. */
    Reject,
}

data class FileHistoryStack(
    val entries: List<FileViewerRequest> = emptyList(),
) {
    val current: FileViewerRequest? get() = entries.lastOrNull()
    val size: Int get() = entries.size
    val canGoBack: Boolean get() = entries.size > 1
    val isEmpty: Boolean get() = entries.isEmpty()

    fun push(request: FileViewerRequest): FileHistoryStack =
        copy(entries = entries + request)

    fun pushFromMarkdownLink(
        rawLink: String,
        fromCanonicalPath: String,
        fallbackCwd: String? = current?.baseCwd,
    ): FileHistoryStack = push(
        FileViewerRequest.fromTarget(
            rawLink = rawLink,
            baseCwd = fallbackCwd,
            baseFile = fromCanonicalPath,
        ),
    )

    fun back(): FileHistoryStack =
        if (entries.size <= 1) copy(entries = emptyList()) else copy(entries = entries.dropLast(1))

    fun clear(): FileHistoryStack = copy(entries = emptyList())

    companion object {
        fun of(initial: FileViewerRequest): FileHistoryStack = FileHistoryStack(listOf(initial))
    }
}

private val TICKET_REGEX = Regex("""^[A-Za-z0-9_-]+$""")
private val HEX_COLOR_REGEX = Regex("""^#[0-9a-fA-F]{6}$""")

fun isPreviewNavAllowed(url: String, origin: String, ticket: String): Boolean {
    if (ticket.isEmpty() || !TICKET_REGEX.matches(ticket)) return false
    if (url.isEmpty() || url.any { it.code <= 0x1F || it.code == 0x7F }) return false
    val trimmedUrl = url.trim()
    if (trimmedUrl.isEmpty()) return false

    val parsedOrigin = origin.trim().toHttpUrlOrNull() ?: return false
    if (parsedOrigin.scheme != "http" && parsedOrigin.scheme != "https") return false

    val parsedUrl = trimmedUrl.toHttpUrlOrNull() ?: return false
    if (parsedUrl.scheme != parsedOrigin.scheme ||
        parsedUrl.host != parsedOrigin.host ||
        parsedUrl.port != parsedOrigin.port
    ) {
        return false
    }
    if (parsedUrl.username.isNotEmpty() || parsedUrl.password.isNotEmpty()) return false

    // Inspect raw URL before OkHttp normalization could hide `..`, backslashes, `@`, or encoded separators.
    val rawBeforeQf = trimmedUrl.substringBefore('?').substringBefore('#')
    val rawLower = rawBeforeQf.lowercase()
    if (rawBeforeQf.contains('\\') ||
        rawLower.contains("%2f") ||
        rawLower.contains("%5c") ||
        rawLower.contains("%00")
    ) {
        return false
    }
    val afterScheme = rawBeforeQf.substringAfter("://", "")
    val slashIdx = afterScheme.indexOf('/')
    if (slashIdx < 0) return false
    val rawAuthority = afterScheme.substring(0, slashIdx)
    if ('@' in rawAuthority) return false
    val rawPath = afterScheme.substring(slashIdx)
    if (rawPath.split('/').any { seg ->
            val lower = seg.lowercase()
            lower == ".." || lower == "%2e%2e" || lower == ".%2e" || lower == "%2e."
        }
    ) {
        return false
    }

    val basePrefix = parsedOrigin.encodedPath.trimEnd('/')
    val requiredPrefix = "$basePrefix/preview/$ticket/"
    val encodedPath = parsedUrl.encodedPath
    return encodedPath.startsWith(requiredPrefix) && encodedPath.length > requiredPrefix.length
}

fun classifyPreviewNavigation(url: String, origin: String, ticket: String): PreviewNavDecision {
    if (url.isEmpty() || url.any { it.code <= 0x1F || it.code == 0x7F }) {
        return PreviewNavDecision.Reject
    }
    val trimmed = url.trim()
    if (trimmed.isEmpty()) return PreviewNavDecision.Reject

    if (isPreviewNavAllowed(trimmed, origin, ticket)) {
        return PreviewNavDecision.AllowInWebView
    }

    if (trimmed.startsWith("mailto:", ignoreCase = true)) {
        return if (trimmed.length > "mailto:".length) {
            PreviewNavDecision.OpenExternal
        } else {
            PreviewNavDecision.Reject
        }
    }

    if (!trimmed.startsWith("http://", ignoreCase = true) &&
        !trimmed.startsWith("https://", ignoreCase = true)
    ) {
        return PreviewNavDecision.Reject
    }

    val afterScheme = trimmed.substringAfter("://", "")
    val rawAuthority = afterScheme
        .substringBefore('/')
        .substringBefore('?')
        .substringBefore('#')
    if (rawAuthority.isEmpty() || '@' in rawAuthority) {
        return PreviewNavDecision.Reject
    }

    val parsedUrl = trimmed.toHttpUrlOrNull() ?: return PreviewNavDecision.Reject
    if (parsedUrl.username.isNotEmpty() || parsedUrl.password.isNotEmpty()) {
        return PreviewNavDecision.Reject
    }

    val parsedOrigin = origin.trim().toHttpUrlOrNull() ?: return PreviewNavDecision.Reject
    if (parsedUrl.scheme == parsedOrigin.scheme &&
        parsedUrl.host == parsedOrigin.host &&
        parsedUrl.port == parsedOrigin.port
    ) {
        // Never leak same-origin non-preview endpoints (e.g. /api/*, /, other tickets) to system browser.
        return PreviewNavDecision.Reject
    }

    return PreviewNavDecision.OpenExternal
}

fun isSameOriginUrl(url: String, origin: String): Boolean {
    val parsedUrl = url.trim().toHttpUrlOrNull() ?: return false
    val parsedOrigin = origin.trim().toHttpUrlOrNull() ?: return false
    return parsedUrl.scheme == parsedOrigin.scheme &&
        parsedUrl.host == parsedOrigin.host &&
        parsedUrl.port == parsedOrigin.port
}

fun buildSvgSandboxHtml(svgBytes: ByteArray, backgroundHex: String = "#111111"): String {
    val safeBg = if (HEX_COLOR_REGEX.matches(backgroundHex)) backgroundHex else "#111111"
    val base64 = Base64.getEncoder().encodeToString(svgBytes)
    return buildString(base64.length + 384) {
        append("<!DOCTYPE html><html><head>")
        append("<meta charset=\"utf-8\">")
        append("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0, maximum-scale=8.0, user-scalable=yes\">")
        append("<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src data:; style-src 'unsafe-inline';\">")
        append("<style>")
        append("html,body{margin:0;padding:0;width:100%;height:100%;min-height:100vh;box-sizing:border-box;background:")
        append(safeBg)
        append(";display:flex;align-items:center;justify-content:center;}")
        append("img{max-width:100%;max-height:100%;padding:16px;box-sizing:border-box;object-fit:contain;display:block;}")
        append("</style></head><body>")
        append("<img alt=\"SVG\" src=\"data:image/svg+xml;base64,")
        append(base64)
        append("\"></body></html>")
    }
}

object RemoteFiles {
    fun classifyError(status: Int, contentType: String?, body: String): FileViewerError {
        val ctLower = contentType?.lowercase().orEmpty()
        val parsed = parseJsonError(ctLower, body)
        val code = parsed?.code
        val message = parsed?.message?.takeIf { it.isNotBlank() }
        val limit = parsed?.limit

        if (code == "binary" || status == 415) {
            return FileViewerError.Binary(message)
        }
        if (code == "too_large" || status == 413) {
            return FileViewerError.TooLarge(limit, message)
        }
        if (status == 401 || code == "unauthorized") {
            return FileViewerError.Unauthorized(message)
        }
        if (status == 403 || code in setOf("disabled", "outside_allowed_roots", "permission_denied")) {
            return FileViewerError.Forbidden(code, message)
        }
        if (status == 404) {
            return if (code == "not_found") {
                FileViewerError.NotFound(message)
            } else {
                // Older Gateterm servers return non-JSON 404 or SPA HTML fallback for /api/files/*.
                FileViewerError.UnsupportedServer
            }
        }
        if (status == 405 && code == null) {
            return FileViewerError.UnsupportedServer
        }
        if (status == 200 && ctLower.contains("text/html")) {
            return FileViewerError.UnsupportedServer
        }
        if (status == 400) {
            return FileViewerError.BadRequest(code, message)
        }
        return FileViewerError.Other(status, code, message)
    }

    fun isSvgMime(mime: String?): Boolean {
        val lower = mime?.trim()?.lowercase().orEmpty()
        return lower == "image/svg+xml" || lower.startsWith("image/svg+xml;")
    }

    fun isSvgPath(path: String?): Boolean {
        val clean = path?.substringBefore('?')?.substringBefore('#')?.trim()?.lowercase().orEmpty()
        return clean.endsWith(".svg")
    }

    fun looksLikeSvgBytes(bytes: ByteArray): Boolean {
        if (bytes.isEmpty()) return false
        val prefixLen = minOf(bytes.size, 512)
        val head = String(bytes, 0, prefixLen, StandardCharsets.UTF_8)
            .trimStart('\uFEFF', ' ', '\t', '\r', '\n')
            .lowercase()
        return head.startsWith("<svg") || (head.startsWith("<?xml") && head.contains("<svg"))
    }

    fun resolvePreviewEntryUrl(origin: String, entryUrl: String): String {
        val base = origin.trim().trimEnd('/')
        val suffix = entryUrl.trim()
        return if (suffix.startsWith("/")) "$base$suffix" else "$base/$suffix"
    }

    fun resolveValidatedPreviewEntryUrl(origin: String, entryUrl: String, ticket: String): String {
        val fullUrl = resolvePreviewEntryUrl(origin, entryUrl)
        if (!isPreviewNavAllowed(fullUrl, origin, ticket)) {
            throw FileViewerError.UnsupportedServer
        }
        return fullUrl
    }

    fun basenameOf(path: String): String {
        val clean = path.trim().trimEnd('/', '\\')
        if (clean.isEmpty()) return path
        val idx = maxOf(clean.lastIndexOf('/'), clean.lastIndexOf('\\'))
        return if (idx >= 0 && idx + 1 < clean.length) clean.substring(idx + 1) else clean
    }

    fun normalizeLineRange(lineStart: Int?, lineEnd: Int?, totalLines: Int): IntRange? {
        if (lineStart == null || totalLines <= 0) return null
        val start = lineStart.coerceIn(1, totalLines)
        val end = (lineEnd ?: start).coerceIn(start, totalLines)
        return start..end
    }

    fun formatByteSize(bytes: Long): String {
        if (bytes < 1024L) return "$bytes B"
        val kb = bytes / 1024.0
        if (kb < 1024.0) return String.format(java.util.Locale.US, "%.1f KiB", kb)
        val mb = kb / 1024.0
        if (mb < 1024.0) return String.format(java.util.Locale.US, "%.1f MiB", mb)
        return String.format(java.util.Locale.US, "%.2f GiB", mb / 1024.0)
    }

    fun decodePercentPath(encoded: String): String {
        val out = ByteArrayOutputStream(encoded.length)
        var i = 0
        while (i < encoded.length) {
            val ch = encoded[i]
            if (ch == '%' && i + 2 < encoded.length) {
                val hi = hexDigit(encoded[i + 1])
                val lo = hexDigit(encoded[i + 2])
                if (hi >= 0 && lo >= 0) {
                    out.write((hi shl 4) or lo)
                    i += 3
                    continue
                }
            }
            if (ch.code < 0x80) {
                out.write(ch.code)
            } else {
                out.write(ch.toString().toByteArray(StandardCharsets.UTF_8))
            }
            i += 1
        }
        return String(out.toByteArray(), StandardCharsets.UTF_8)
    }

    private fun hexDigit(c: Char): Int = when (c) {
        in '0'..'9' -> c - '0'
        in 'a'..'f' -> c - 'a' + 10
        in 'A'..'F' -> c - 'A' + 10
        else -> -1
    }

    private data class ParsedJsonError(
        val code: String?,
        val message: String?,
        val limit: Long?,
    )

    private fun parseJsonError(ctLower: String, body: String): ParsedJsonError? {
        val trimmed = body.trim()
        if (trimmed.isEmpty()) return null
        val looksJson = ctLower.contains("application/json") ||
            ctLower.contains("+json") ||
            trimmed.startsWith("{")
        if (!looksJson) return null
        return try {
            val obj = JSONObject(trimmed)
            val code = if (obj.has("error") && !obj.isNull("error")) {
                obj.optString("error").takeIf { it.isNotBlank() }
            } else null
            if (code == null && !ctLower.contains("json")) return null
            val message = if (obj.has("message") && !obj.isNull("message")) {
                obj.optString("message").takeIf { it.isNotBlank() }
            } else null
            val limit = if (obj.has("limit") && !obj.isNull("limit")) {
                obj.optLong("limit").takeIf { it > 0L }
            } else null
            ParsedJsonError(code = code, message = message, limit = limit)
        } catch (_: Exception) {
            null
        }
    }
}

class RemoteFilesClient(
    private val http: OkHttpClient = defaultHttpClient,
) {
    fun resolveManualOpenPath(
        rawInput: String,
        serverOs: String,
        origin: String,
        token: String,
        baseCwd: String? = null,
    ): FileViewerRequest {
        val candidates = normalizeManualFileInput(rawInput, serverOs)
        if (candidates.isEmpty()) {
            throw FileViewerError.BadRequest(code = "invalid_path")
        }
        val cleanBaseCwd = baseCwd?.takeIf { it.isNotBlank() }

        fun toRequest(target: FfiFileLinkTarget): FileViewerRequest = FileViewerRequest(
            rawPath = target.rawPath,
            baseCwd = cleanBaseCwd,
            baseFile = null,
            lineStart = target.lineStart?.toInt(),
            lineEnd = target.lineEnd?.toInt(),
        )

        val primaryRequest = toRequest(candidates[0])
        return try {
            fetchMeta(origin, token, primaryRequest)
            primaryRequest
        } catch (primaryErr: FileViewerError.NotFound) {
            if (candidates.size <= 1) {
                throw primaryErr
            }
            val fallbackRequest = toRequest(candidates[1])
            try {
                fetchMeta(origin, token, fallbackRequest)
                fallbackRequest
            } catch (_: FileViewerError.NotFound) {
                throw primaryErr
            }
        }
    }

    fun fetchMeta(origin: String, token: String, request: FileViewerRequest): FileMeta {
        val url = buildQueryUrl(origin, "/api/files/meta", request)
            ?: throw FileViewerError.BadRequest("invalid_path", "Invalid server URL")
        val httpReq = Request.Builder()
            .url(url)
            .header("Authorization", "Bearer $token")
            .get()
            .build()
        return try {
            http.newCall(httpReq).execute().use { response ->
                val contentType = response.header("Content-Type")
                val body = response.body?.string().orEmpty()
                if (!response.isSuccessful) {
                    throw RemoteFiles.classifyError(response.code, contentType, body)
                }
                if (contentType?.lowercase()?.contains("text/html") == true) {
                    throw FileViewerError.UnsupportedServer
                }
                parseMetaJson(body)
            }
        } catch (e: FileViewerError) {
            throw e
        } catch (e: Exception) {
            throw FileViewerError.Network(e.message)
        }
    }

    fun fetchContent(origin: String, token: String, request: FileViewerRequest): FileContent {
        val url = buildQueryUrl(origin, "/api/files/content", request)
            ?: throw FileViewerError.BadRequest("invalid_path", "Invalid server URL")
        val httpReq = Request.Builder()
            .url(url)
            .header("Authorization", "Bearer $token")
            .get()
            .build()
        return try {
            http.newCall(httpReq).execute().use { response ->
                val contentType = response.header("Content-Type")
                if (!response.isSuccessful) {
                    val errBody = response.body?.string().orEmpty()
                    throw RemoteFiles.classifyError(response.code, contentType, errBody)
                }
                val kindHeader = response.header("X-Gateterm-File-Kind")
                val mime = contentType ?: "application/octet-stream"
                if (kindHeader == null && mime.lowercase().startsWith("text/html")) {
                    // Older server SPA fallback served index.html instead of /api/files/content.
                    throw FileViewerError.UnsupportedServer
                }
                val bytes = response.body?.bytes() ?: ByteArray(0)
                val encodedPath = response.header("X-Gateterm-File-Path")
                val decodedPath = encodedPath?.takeIf { it.isNotEmpty() }?.let(RemoteFiles::decodePercentPath)
                FileContent(
                    bytes = bytes,
                    mime = mime,
                    kind = FileKind.parse(kindHeader),
                    path = decodedPath,
                )
            }
        } catch (e: FileViewerError) {
            throw e
        } catch (e: Exception) {
            throw FileViewerError.Network(e.message)
        }
    }

    fun createPreview(origin: String, token: String, request: FileViewerRequest): FilePreviewTicket {
        val url = (origin.trim().trimEnd('/') + "/api/files/preview").toHttpUrlOrNull()
            ?: throw FileViewerError.BadRequest("invalid_path", "Invalid server URL")
        val json = JSONObject().apply {
            put("path", request.rawPath)
            request.baseCwd?.takeIf { it.isNotBlank() }?.let { put("cwd", it) }
            request.baseFile?.takeIf { it.isNotBlank() }?.let { put("base_file", it) }
        }
        val httpReq = Request.Builder()
            .url(url)
            .header("Authorization", "Bearer $token")
            .post(json.toString().toRequestBody(JSON_MEDIA_TYPE))
            .build()
        return try {
            http.newCall(httpReq).execute().use { response ->
                val contentType = response.header("Content-Type")
                val body = response.body?.string().orEmpty()
                if (!response.isSuccessful) {
                    throw RemoteFiles.classifyError(response.code, contentType, body)
                }
                if (contentType?.lowercase()?.contains("text/html") == true) {
                    throw FileViewerError.UnsupportedServer
                }
                parsePreviewJson(body)
            }
        } catch (e: FileViewerError) {
            throw e
        } catch (e: Exception) {
            throw FileViewerError.Network(e.message)
        }
    }

    private fun buildQueryUrl(origin: String, endpointPath: String, request: FileViewerRequest) =
        (origin.trim().trimEnd('/') + endpointPath).toHttpUrlOrNull()
            ?.newBuilder()
            ?.addQueryParameter("path", request.rawPath)
            ?.apply {
                request.baseCwd?.takeIf { it.isNotBlank() }?.let { addQueryParameter("cwd", it) }
                request.baseFile?.takeIf { it.isNotBlank() }?.let { addQueryParameter("base_file", it) }
            }
            ?.build()

    private fun parseMetaJson(body: String): FileMeta {
        val obj = try {
            JSONObject(body)
        } catch (_: Exception) {
            throw FileViewerError.UnsupportedServer
        }
        val path = obj.optString("path")
        val name = obj.optString("name")
        val kindStr = obj.optString("kind")
        if (path.isEmpty() || kindStr.isEmpty()) {
            throw FileViewerError.UnsupportedServer
        }
        return FileMeta(
            path = path,
            name = name.ifEmpty { RemoteFiles.basenameOf(path) },
            kind = FileKind.parse(kindStr),
            mime = obj.optString("mime").ifEmpty { "application/octet-stream" },
            size = obj.optLong("size", 0L).coerceAtLeast(0L),
            modifiedAt = if (obj.has("modified_at") && !obj.isNull("modified_at")) obj.optLong("modified_at") else null,
            previewable = obj.optBoolean("previewable", false),
            reason = if (obj.has("reason") && !obj.isNull("reason")) obj.optString("reason").takeIf { it.isNotBlank() } else null,
        )
    }

    private fun parsePreviewJson(body: String): FilePreviewTicket {
        val obj = try {
            JSONObject(body)
        } catch (_: Exception) {
            throw FileViewerError.UnsupportedServer
        }
        val ticket = obj.optString("ticket")
        val entryUrl = obj.optString("entry_url")
        val path = obj.optString("path")
        if (ticket.isEmpty() || entryUrl.isEmpty() || path.isEmpty()) {
            throw FileViewerError.UnsupportedServer
        }
        return FilePreviewTicket(
            ticket = ticket,
            entryUrl = entryUrl,
            path = path,
            name = obj.optString("name").ifEmpty { RemoteFiles.basenameOf(path) },
            kind = FileKind.parse(obj.optString("kind").ifEmpty { "html" }),
            expiresInSecs = obj.optLong("expires_in_secs", 600L).coerceAtLeast(1L),
        )
    }

    companion object {
        private val JSON_MEDIA_TYPE = "application/json; charset=utf-8".toMediaType()

        private val defaultHttpClient: OkHttpClient by lazy {
            OkHttpClient.Builder()
                .connectTimeout(10, TimeUnit.SECONDS)
                .readTimeout(30, TimeUnit.SECONDS)
                .callTimeout(45, TimeUnit.SECONDS)
                .build()
        }

        val shared: RemoteFilesClient by lazy { RemoteFilesClient(defaultHttpClient) }
    }
}
