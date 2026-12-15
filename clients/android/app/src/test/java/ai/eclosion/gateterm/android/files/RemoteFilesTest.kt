package ai.eclosion.gateterm.android.files

import ai.eclosion.gateterm.android.term.TerminalHyperlinkAction
import ai.eclosion.gateterm.android.term.TerminalView
import ai.eclosion.gateterm.android.ui.files.OpenPathUiState
import ai.eclosion.gateterm.android.ui.files.normalizeOpenPathFieldText
import ai.eclosion.gateterm.android.ui.files.prefillTerminalSelection
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Protocol
import okhttp3.Response
import okhttp3.ResponseBody.Companion.toResponseBody
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.gateterm_cloud_ffi.joinSoftWrappedPathInput
import uniffi.gateterm_cloud_ffi.normalizeManualFileInput
import java.nio.charset.StandardCharsets
import java.util.Base64
import java.util.concurrent.atomic.AtomicInteger

class RemoteFilesTest {
    @Test
    fun fileHistoryStackPreservesBaseFileAndLineAnchorsAcrossMultiHopNavigation() {
        val initial = FileViewerRequest(
            rawPath = "docs/README.md",
            baseCwd = "/repo",
            baseFile = null,
            lineStart = 5,
            lineEnd = 10,
        )
        var stack = FileHistoryStack.of(initial)
        assertEquals(1, stack.size)
        assertFalse(stack.canGoBack)
        assertEquals(initial, stack.current)

        stack = stack.pushFromMarkdownLink(
            rawLink = "./design.md#L20-L30",
            fromCanonicalPath = "/repo/docs/README.md",
        )
        assertEquals(2, stack.size)
        assertTrue(stack.canGoBack)
        assertEquals(
            FileViewerRequest(
                rawPath = "./design.md",
                baseCwd = "/repo",
                baseFile = "/repo/docs/README.md",
                lineStart = 20,
                lineEnd = 30,
            ),
            stack.current,
        )

        stack = stack.pushFromMarkdownLink(
            rawLink = "../src/main.rs:42",
            fromCanonicalPath = "/repo/docs/design.md",
        )
        assertEquals(3, stack.size)
        assertEquals(
            FileViewerRequest(
                rawPath = "../src/main.rs",
                baseCwd = "/repo",
                baseFile = "/repo/docs/design.md",
                lineStart = 42,
                lineEnd = null,
            ),
            stack.current,
        )

        // Pop back to design.md preserving its baseFile and line anchor
        stack = stack.back()
        assertEquals(2, stack.size)
        assertTrue(stack.canGoBack)
        assertEquals("./design.md", stack.current?.rawPath)
        assertEquals("/repo/docs/README.md", stack.current?.baseFile)
        assertEquals("/repo", stack.current?.baseCwd)
        assertEquals(20, stack.current?.lineStart)
        assertEquals(30, stack.current?.lineEnd)

        // Pop back to initial entry preserving its original line anchor and null baseFile
        stack = stack.back()
        assertEquals(1, stack.size)
        assertFalse(stack.canGoBack)
        assertEquals(initial, stack.current)

        // Popping last entry empties the stack (signals dismiss)
        val dismissed = stack.back()
        assertTrue(dismissed.isEmpty)
        assertNull(dismissed.current)

        // clear() empties a multi-entry stack completely
        val cleared = FileHistoryStack.of(initial)
            .pushFromMarkdownLink("./other.md", "/repo/docs/README.md")
            .clear()
        assertTrue(cleared.isEmpty)
        assertEquals(0, cleared.size)
        assertFalse(cleared.canGoBack)
    }

    @Test
    fun classifyErrorMapsOldServerFallbackAndStructuredServerErrors() {
        assertEquals(
            FileViewerError.UnsupportedServer,
            RemoteFiles.classifyError(404, "text/html; charset=utf-8", "<!doctype html><html><body>SPA</body></html>"),
        )
        assertEquals(
            FileViewerError.UnsupportedServer,
            RemoteFiles.classifyError(404, "text/plain", "Not Found"),
        )
        assertEquals(
            FileViewerError.UnsupportedServer,
            RemoteFiles.classifyError(404, null, ""),
        )
        assertEquals(
            FileViewerError.UnsupportedServer,
            RemoteFiles.classifyError(405, "text/plain", "Method Not Allowed"),
        )

        val notFound = RemoteFiles.classifyError(
            404,
            "application/json",
            """{"error":"not_found","message":"file does not exist"}""",
        )
        assertTrue(notFound is FileViewerError.NotFound)
        assertEquals("file does not exist", notFound.message)

        val disabled = RemoteFiles.classifyError(
            403,
            "application/json",
            """{"error":"disabled","message":"remote files disabled"}""",
        )
        assertTrue(disabled is FileViewerError.Forbidden)
        assertEquals("disabled", (disabled as FileViewerError.Forbidden).code)

        val outsideRoots = RemoteFiles.classifyError(
            403,
            "application/json; charset=utf-8",
            """{"error":"outside_allowed_roots","message":"blocked"}""",
        )
        assertTrue(outsideRoots is FileViewerError.Forbidden)
        assertEquals("outside_allowed_roots", (outsideRoots as FileViewerError.Forbidden).code)

        val permDenied = RemoteFiles.classifyError(
            403,
            "application/json",
            """{"error":"permission_denied","message":"EACCES"}""",
        )
        assertTrue(permDenied is FileViewerError.Forbidden)
        assertEquals("permission_denied", (permDenied as FileViewerError.Forbidden).code)

        val plain403 = RemoteFiles.classifyError(403, "text/plain", "Forbidden")
        assertTrue(plain403 is FileViewerError.Forbidden)

        val tooLarge = RemoteFiles.classifyError(
            413,
            "application/json",
            """{"error":"too_large","message":"file too large","limit":2097152}""",
        )
        assertTrue(tooLarge is FileViewerError.TooLarge)
        assertEquals(2097152L, (tooLarge as FileViewerError.TooLarge).limit)

        val binary = RemoteFiles.classifyError(
            415,
            "application/json",
            """{"error":"binary","message":"binary files cannot be fetched"}""",
        )
        assertTrue(binary is FileViewerError.Binary)

        val isDir = RemoteFiles.classifyError(
            400,
            "application/json",
            """{"error":"is_directory","message":"target is a directory"}""",
        )
        assertTrue(isDir is FileViewerError.BadRequest)
        assertEquals("is_directory", (isDir as FileViewerError.BadRequest).code)

        val unauthorized = RemoteFiles.classifyError(
            401,
            "application/json",
            """{"error":"unauthorized","message":"unauthorized"}""",
        )
        assertTrue(unauthorized is FileViewerError.Unauthorized)
    }

    @Test
    fun previewNavigationAllowlistAndClassificationEnforceStrictTicketOriginBoundary() {
        val origin = "http://127.0.0.1:7683"
        val ticket = "0123456789abcdef0123456789abcdef"

        // Allowed scoped preview URLs
        val allowedUrls = listOf(
            "http://127.0.0.1:7683/preview/$ticket/report.html",
            "http://127.0.0.1:7683/preview/$ticket/sub/chart.html?v=1#sec",
            "http://127.0.0.1:7683/preview/$ticket/assets/shot.png",
        )
        for (url in allowedUrls) {
            assertTrue("expected allowed: $url", isPreviewNavAllowed(url, origin, ticket))
            assertEquals(
                "expected AllowInWebView: $url",
                PreviewNavDecision.AllowInWebView,
                classifyPreviewNavigation(url, origin, ticket),
            )
        }

        // Same-origin non-preview endpoints, wrong tickets, and traversals MUST be rejected
        val rejectedSameOrigin = listOf(
            "http://127.0.0.1:7683/",
            "http://127.0.0.1:7683/api/sessions",
            "http://127.0.0.1:7683/api/files/content?path=/etc/passwd",
            "http://127.0.0.1:7683/preview/$ticket/",
            "http://127.0.0.1:7683/preview/other-ticket/report.html",
            "http://127.0.0.1:7683/preview/$ticket/../../api/sessions",
            "http://127.0.0.1:7683/preview/$ticket/..%2F..%2Fapi/sessions",
            "http://127.0.0.1:7683/preview/$ticket/%2e%2e/%2e%2e/api/sessions",
            "http://127.0.0.1:7683/preview/$ticket/sub/%2e%2e/report.html",
            "http://127.0.0.1:7683/preview/$ticket/..%5C..%5Capi/sessions",
            "http://127.0.0.1:7683/preview/$ticket/sub\\..\\api",
            "http://127.0.0.1:7683/preview/$ticket/a%00b.html",
        )
        for (url in rejectedSameOrigin) {
            assertFalse("expected disallowed: $url", isPreviewNavAllowed(url, origin, ticket))
            assertEquals(
                "expected Reject (never OpenExternal) for same-origin: $url",
                PreviewNavDecision.Reject,
                classifyPreviewNavigation(url, origin, ticket),
            )
        }

        // Explicit default port (:80 / :443) matches implicit origin and must still be rejected for non-preview paths
        assertEquals(
            PreviewNavDecision.Reject,
            classifyPreviewNavigation("http://example.internal:80/api/sessions", "http://example.internal", ticket),
        )
        assertTrue(isSameOriginUrl("http://example.internal:80/api/sessions", "http://example.internal"))
        assertFalse(isSameOriginUrl("https://example.com/docs", origin))

        // Credentialed URLs and disallowed schemes MUST be rejected
        val rejectedUnsafe = listOf(
            "http://user:pass@127.0.0.1:7683/preview/$ticket/report.html",
            "https://user:pass@example.com/secret",
            "https://user@example.com/path",
            "http://@example.com/path",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,<script>alert(1)</script>",
            "intent://scan/#Intent;end",
            "mailto:",
            "",
            "https://example.com/\nbad",
        )
        for (url in rejectedUnsafe) {
            assertFalse("expected disallowed: $url", isPreviewNavAllowed(url, origin, ticket))
            assertEquals(
                "expected Reject for unsafe URL: $url",
                PreviewNavDecision.Reject,
                classifyPreviewNavigation(url, origin, ticket),
            )
        }

        // Invalid tickets are always disallowed
        assertFalse(isPreviewNavAllowed("http://127.0.0.1:7683/preview//report.html", origin, ""))
        assertFalse(isPreviewNavAllowed("http://127.0.0.1:7683/preview/../api/sessions", origin, "../api"))

        // Safe cross-origin http(s):// and mailto: open externally (not in WebView)
        val externalUrls = listOf(
            "https://example.com/docs?q=1",
            "http://example.org/page",
            "http://127.0.0.1:9999/other-port",
            "mailto:dev@example.com",
        )
        for (url in externalUrls) {
            assertFalse("expected not in WebView: $url", isPreviewNavAllowed(url, origin, ticket))
            assertEquals(
                "expected OpenExternal: $url",
                PreviewNavDecision.OpenExternal,
                classifyPreviewNavigation(url, origin, ticket),
            )
        }
    }

    @Test
    fun buildSvgSandboxHtmlWrapsBase64InImgWithStrictCspAndNeverInlinesRawSvg() {
        val maliciousSvg = """<svg xmlns="http://www.w3.org/2000/svg"><script>alert('xss')</script><circle r="10"/></svg>"""
        val bytes = maliciousSvg.toByteArray(StandardCharsets.UTF_8)
        val expectedB64 = Base64.getEncoder().encodeToString(bytes)

        val html = buildSvgSandboxHtml(bytes)
        assertTrue(
            html.contains("""<meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src data:; style-src 'unsafe-inline';">"""),
        )
        assertTrue(html.contains("""src="data:image/svg+xml;base64,$expectedB64""""))
        assertTrue(html.contains("<img "))
        assertTrue(html.contains("width:100%;height:100%;min-height:100vh;"))
        assertFalse("must never inline raw <svg> tag", html.contains("<svg", ignoreCase = true))
        assertFalse("must never inline raw <script> tag", html.contains("<script", ignoreCase = true))

        // Invalid backgroundHex must fall back safely without injection
        val injected = buildSvgSandboxHtml(bytes, backgroundHex = "#000;}</style><script>alert(1)</script>")
        assertFalse(injected.contains("<script", ignoreCase = true))
        assertTrue(injected.contains("background:#111111;"))
    }

    @Test
    fun resolveValidatedPreviewEntryUrlRejectsOutOfScopeEntryUrls() {
        val origin = "http://127.0.0.1:7683"
        val ticket = "0123456789abcdef0123456789abcdef"

        assertEquals(
            "$origin/preview/$ticket/docs/report.html",
            RemoteFiles.resolveValidatedPreviewEntryUrl(origin, "/preview/$ticket/docs/report.html", ticket),
        )
        assertEquals(
            "https://term.example.com/gateterm/preview/$ticket/report.html",
            RemoteFiles.resolveValidatedPreviewEntryUrl(
                "https://term.example.com/gateterm",
                "/preview/$ticket/report.html",
                ticket,
            ),
        )

        val invalidEntries = listOf(
            "/api/sessions",
            "/preview/other-ticket/report.html",
            "/preview/$ticket/",
            "/preview/$ticket/../../api/sessions",
            "/preview/$ticket/..%2F..%2Fapi/sessions",
            "https://evil.example/phish.html",
            "//evil.example/phish.html",
            "javascript:alert(1)",
            "",
        )
        for (bad in invalidEntries) {
            val thrown = try {
                RemoteFiles.resolveValidatedPreviewEntryUrl(origin, bad, ticket)
                null
            } catch (e: FileViewerError) {
                e
            }
            assertEquals(
                "out-of-scope entryUrl must throw UnsupportedServer: $bad",
                FileViewerError.UnsupportedServer,
                thrown,
            )
        }
    }

    @Test
    fun terminalHyperlinkClassificationRoutesFileUrisSeparatelyFromExternalUrls() {
        assertEquals(TerminalHyperlinkAction.LocalFile, TerminalView.classifyTerminalHyperlink("file:///tmp/report.html"))
        assertEquals(TerminalHyperlinkAction.LocalFile, TerminalView.classifyTerminalHyperlink("FILE://localhost/home/u/a.md#L10"))
        assertEquals(TerminalHyperlinkAction.External, TerminalView.classifyTerminalHyperlink("https://example.com"))
        assertEquals(TerminalHyperlinkAction.External, TerminalView.classifyTerminalHyperlink("http://example.com/a"))
        assertEquals(TerminalHyperlinkAction.External, TerminalView.classifyTerminalHyperlink("mailto:test@example.com"))
        assertEquals(TerminalHyperlinkAction.None, TerminalView.classifyTerminalHyperlink("javascript:alert(1)"))
        assertEquals(TerminalHyperlinkAction.None, TerminalView.classifyTerminalHyperlink("data:text/html,hi"))
        assertEquals(TerminalHyperlinkAction.None, TerminalView.classifyTerminalHyperlink(null))
        assertEquals(TerminalHyperlinkAction.None, TerminalView.classifyTerminalHyperlink(""))
    }

    @Test
    fun normalizeLineRangeAndPercentDecodeHandleEdgeCases() {
        assertNull(RemoteFiles.normalizeLineRange(null, null, 100))
        assertNull(RemoteFiles.normalizeLineRange(5, 10, 0))
        assertEquals(10..10, RemoteFiles.normalizeLineRange(10, null, 100))
        assertEquals(10..20, RemoteFiles.normalizeLineRange(10, 20, 100))
        assertEquals(1..5, RemoteFiles.normalizeLineRange(0, 5, 100))
        assertEquals(10..10, RemoteFiles.normalizeLineRange(10, 5, 100))
        assertEquals(50..50, RemoteFiles.normalizeLineRange(99, 120, 50))

        assertEquals(
            "/srv/设计 #1/a+b.md",
            RemoteFiles.decodePercentPath("/srv/%E8%AE%BE%E8%AE%A1%20%231/a+b.md"),
        )
    }

    @Test
    fun remoteFilesClientFetchesMetaContentAndMintsFreshPreviewTickets() {
        val ticketCounter = AtomicInteger(0)
        val mockHttp = OkHttpClient.Builder()
            .addInterceptor { chain ->
                val req = chain.request()
                val auth = req.header("Authorization")
                if (auth != "Bearer secret-tok") {
                    return@addInterceptor Response.Builder()
                        .request(req)
                        .protocol(Protocol.HTTP_1_1)
                        .code(401)
                        .message("Unauthorized")
                        .body("""{"error":"unauthorized","message":"bad token"}""".toResponseBody("application/json".toMediaType()))
                        .build()
                }
                when (req.url.encodedPath) {
                    "/api/files/meta" -> {
                        val pathParam = req.url.queryParameter("path").orEmpty()
                        if (pathParam.contains("missing")) {
                            Response.Builder()
                                .request(req)
                                .protocol(Protocol.HTTP_1_1)
                                .code(404)
                                .message("Not Found")
                                .body("""{"error":"not_found","message":"missing"}""".toResponseBody("application/json".toMediaType()))
                                .build()
                        } else if (pathParam.contains("legacy")) {
                            Response.Builder()
                                .request(req)
                                .protocol(Protocol.HTTP_1_1)
                                .code(200)
                                .message("OK")
                                .body("<!doctype html><html><body>SPA</body></html>".toResponseBody("text/html; charset=utf-8".toMediaType()))
                                .build()
                        } else {
                            assertEquals("/repo", req.url.queryParameter("cwd"))
                            Response.Builder()
                                .request(req)
                                .protocol(Protocol.HTTP_1_1)
                                .code(200)
                                .message("OK")
                                .body(
                                    """{"path":"/repo/report.html","name":"report.html","kind":"html","mime":"text/html; charset=utf-8","size":128,"modified_at":1765160000,"previewable":true,"reason":null}"""
                                        .toResponseBody("application/json".toMediaType()),
                                )
                                .build()
                        }
                    }
                    "/api/files/content" -> {
                        Response.Builder()
                            .request(req)
                            .protocol(Protocol.HTTP_1_1)
                            .code(200)
                            .message("OK")
                            .header("X-Gateterm-File-Kind", "text")
                            .header("X-Gateterm-File-Path", "/repo/src/main.rs")
                            .body("fn main() {}\n".toResponseBody("text/plain; charset=utf-8".toMediaType()))
                            .build()
                    }
                    "/api/files/preview" -> {
                        assertEquals("POST", req.method)
                        val n = ticketCounter.incrementAndGet()
                        val ticket = "ticket000$n"
                        Response.Builder()
                            .request(req)
                            .protocol(Protocol.HTTP_1_1)
                            .code(200)
                            .message("OK")
                            .body(
                                """{"ticket":"$ticket","entry_url":"/preview/$ticket/report.html","path":"/repo/report.html","name":"report.html","kind":"html","expires_in_secs":600}"""
                                    .toResponseBody("application/json".toMediaType()),
                            )
                            .build()
                    }
                    else -> {
                        Response.Builder()
                            .request(req)
                            .protocol(Protocol.HTTP_1_1)
                            .code(404)
                            .message("Not Found")
                            .body("Not Found".toResponseBody("text/plain".toMediaType()))
                            .build()
                    }
                }
            }
            .build()

        val origin = "http://127.0.0.1:7683"
        val client = RemoteFilesClient(mockHttp)

        val meta = client.fetchMeta(origin, "secret-tok", FileViewerRequest("report.html", baseCwd = "/repo"))
        assertEquals("/repo/report.html", meta.path)
        assertEquals("report.html", meta.name)
        assertEquals(FileKind.Html, meta.kind)
        assertTrue(meta.previewable)

        val content = client.fetchContent(origin, "secret-tok", FileViewerRequest("src/main.rs", baseCwd = "/repo"))
        assertEquals("fn main() {}\n", content.bytes.toString(StandardCharsets.UTF_8))
        assertEquals(FileKind.Text, content.kind)
        assertEquals("/repo/src/main.rs", content.path)

        val first = client.createPreview(origin, "secret-tok", FileViewerRequest("report.html", baseCwd = "/repo"))
        val second = client.createPreview(origin, "secret-tok", FileViewerRequest("report.html", baseCwd = "/repo"))
        assertEquals("ticket0001", first.ticket)
        assertEquals("ticket0002", second.ticket)
        assertEquals("$origin/preview/ticket0002/report.html", RemoteFiles.resolvePreviewEntryUrl(origin, second.entryUrl))

        val missingErr = try {
            client.fetchMeta(origin, "secret-tok", FileViewerRequest("missing.md"))
            null
        } catch (e: FileViewerError) {
            e
        }
        assertTrue(missingErr is FileViewerError.NotFound)

        val legacyErr = try {
            client.fetchMeta(origin, "secret-tok", FileViewerRequest("legacy.md"))
            null
        } catch (e: FileViewerError) {
            e
        }
        assertEquals(FileViewerError.UnsupportedServer, legacyErr)
    }

    @Test
    fun uniffiManualFileNormalizationAndSoftWrapJoinWorkForWindowsLinuxAndTuiLines() {
        assertEquals(
            "/Users/hiro/very/long/path/to/report.html",
            joinSoftWrappedPathInput("/Users/hiro/very/long/\n  path/to/report.html"),
        )
        assertEquals(
            "D:\\online\\Octoterm\\docs\\protocol.md",
            joinSoftWrappedPathInput("│ D:\\online\\Octoterm\\ │\n│ docs\\protocol.md │"),
        )

        val linuxTargets = normalizeManualFileInput("文件已保存到：/tmp/out/report.html:25。", "linux")
        assertEquals(1, linuxTargets.size)
        assertEquals("/tmp/out/report.html", linuxTargets[0].rawPath)
        assertEquals(25u, linuxTargets[0].lineStart)
        assertNull(linuxTargets[0].lineEnd)

        val winTargets = normalizeManualFileInput(
            "Saved to D:\\\\online\\\\Octoterm\\\\docs\\\\a.md#L10-L20。",
            "windows",
        )
        assertEquals(1, winTargets.size)
        assertEquals("D:\\online\\Octoterm\\docs\\a.md", winTargets[0].rawPath)
        assertEquals(10u, winTargets[0].lineStart)
        assertEquals(20u, winTargets[0].lineEnd)

        val parensTargets = normalizeManualFileInput("(见 /tmp/shot (1).png)", "linux")
        assertTrue(parensTargets.isNotEmpty())
        assertEquals("/tmp/shot (1).png", parensTargets[0].rawPath)

        val wsTargets = normalizeManualFileInput("/tmp/report.html 已生成", "linux")
        assertEquals(2, wsTargets.size)
        assertEquals("/tmp/report.html 已生成", wsTargets[0].rawPath)
        assertEquals("/tmp/report.html", wsTargets[1].rawPath)
    }

    @Test
    fun resolveManualOpenPathRejectsInvalidAndUnsafeInputsWithoutNetworkCalls() {
        val requestCount = AtomicInteger(0)
        val mockHttp = OkHttpClient.Builder()
            .addInterceptor { chain ->
                requestCount.incrementAndGet()
                Response.Builder()
                    .request(chain.request())
                    .protocol(Protocol.HTTP_1_1)
                    .code(200)
                    .message("OK")
                    .body("{}".toResponseBody("application/json".toMediaType()))
                    .build()
            }
            .build()
        val client = RemoteFilesClient(mockHttp)
        val origin = "http://127.0.0.1:7683"

        val invalidCases = listOf(
            "" to "linux",
            "   \n\t  " to "linux",
            "https://evil.com/report.html" to "linux",
            "http://example.com/a.md" to "windows",
            "mailto:user@example.com" to "linux",
            "file://evil.com/tmp/a.txt" to "linux",
            """\\host\share\secret.txt""" to "windows",
            "//host/share/secret.txt" to "linux",
        )

        for ((rawInput, serverOs) in invalidCases) {
            val err = try {
                client.resolveManualOpenPath(
                    rawInput = rawInput,
                    serverOs = serverOs,
                    origin = origin,
                    token = "tok",
                    baseCwd = "/repo",
                )
                null
            } catch (e: FileViewerError) {
                e
            }
            assertTrue("expected BadRequest for '$rawInput', got $err", err is FileViewerError.BadRequest)
            assertEquals("invalid_path", (err as FileViewerError.BadRequest).code)
        }
        assertEquals(0, requestCount.get())
    }

    @Test
    fun resolveManualOpenPathReturnsPrimaryRequestOnMeta200WithSingleRequest() {
        val requestedPaths = mutableListOf<String>()
        val mockHttp = OkHttpClient.Builder()
            .addInterceptor { chain ->
                val req = chain.request()
                val path = req.url.queryParameter("path").orEmpty()
                requestedPaths += path
                assertEquals("/Users/me", req.url.queryParameter("cwd"))
                Response.Builder()
                    .request(req)
                    .protocol(Protocol.HTTP_1_1)
                    .code(200)
                    .message("OK")
                    .body(
                        """{"path":"/Users/me/我的文档/方案 v2.md","name":"方案 v2.md","kind":"markdown","mime":"text/markdown","size":512,"modified_at":1765160000,"previewable":true,"reason":null}"""
                            .toResponseBody("application/json".toMediaType()),
                    )
                    .build()
            }
            .build()

        val client = RemoteFilesClient(mockHttp)
        val resolved = client.resolveManualOpenPath(
            rawInput = "`我的文档/方案 v2.md`:12-30",
            serverOs = "macos",
            origin = "http://127.0.0.1:7683",
            token = "secret-tok",
            baseCwd = "/Users/me",
        )

        assertEquals(listOf("我的文档/方案 v2.md"), requestedPaths)
        assertEquals(
            FileViewerRequest(
                rawPath = "我的文档/方案 v2.md",
                baseCwd = "/Users/me",
                baseFile = null,
                lineStart = 12,
                lineEnd = 30,
            ),
            resolved,
        )
    }

    @Test
    fun resolveManualOpenPathRetriesFallbackCandidateOnceOnStructuredNotFound() {
        val requestedPaths = mutableListOf<String>()
        val mockHttp = OkHttpClient.Builder()
            .addInterceptor { chain ->
                val req = chain.request()
                val path = req.url.queryParameter("path").orEmpty()
                requestedPaths += path
                if (path == "/tmp/report.html 已生成") {
                    Response.Builder()
                        .request(req)
                        .protocol(Protocol.HTTP_1_1)
                        .code(404)
                        .message("Not Found")
                        .body(
                            """{"error":"not_found","message":"missing primary"}"""
                                .toResponseBody("application/json".toMediaType()),
                        )
                        .build()
                } else {
                    Response.Builder()
                        .request(req)
                        .protocol(Protocol.HTTP_1_1)
                        .code(200)
                        .message("OK")
                        .body(
                            """{"path":"/tmp/report.html","name":"report.html","kind":"html","mime":"text/html","size":256,"modified_at":1765160000,"previewable":true,"reason":null}"""
                                .toResponseBody("application/json".toMediaType()),
                        )
                        .build()
                }
            }
            .build()

        val client = RemoteFilesClient(mockHttp)
        val resolved = client.resolveManualOpenPath(
            rawInput = "/tmp/report.html 已生成",
            serverOs = "linux",
            origin = "http://127.0.0.1:7683",
            token = "secret-tok",
            baseCwd = "/repo",
        )

        assertEquals(listOf("/tmp/report.html 已生成", "/tmp/report.html"), requestedPaths)
        assertEquals(
            FileViewerRequest(
                rawPath = "/tmp/report.html",
                baseCwd = "/repo",
                baseFile = null,
                lineStart = null,
                lineEnd = null,
            ),
            resolved,
        )
    }

    @Test
    fun resolveManualOpenPathDoubleFailurePreservesPrimaryNotFoundOrSpecificFallbackError() {
        // Case 1: Both primary and fallback return 404 not_found -> rethrow primary NotFound
        val bothMissingRequests = AtomicInteger(0)
        val bothMissingClient = RemoteFilesClient(
            OkHttpClient.Builder()
                .addInterceptor { chain ->
                    val req = chain.request()
                    val count = bothMissingRequests.incrementAndGet()
                    val msg = if (count == 1) "primary missing" else "fallback missing"
                    Response.Builder()
                        .request(req)
                        .protocol(Protocol.HTTP_1_1)
                        .code(404)
                        .message("Not Found")
                        .body("""{"error":"not_found","message":"$msg"}""".toResponseBody("application/json".toMediaType()))
                        .build()
                }
                .build(),
        )

        val err1 = try {
            bothMissingClient.resolveManualOpenPath(
                rawInput = "/tmp/report.html 已生成",
                serverOs = "linux",
                origin = "http://127.0.0.1:7683",
                token = "tok",
            )
            null
        } catch (e: FileViewerError) {
            e
        }
        assertEquals(2, bothMissingRequests.get())
        assertTrue(err1 is FileViewerError.NotFound)
        assertEquals("primary missing", err1?.message)

        // Case 2: Primary returns 404 not_found, fallback returns 400 is_directory -> throw specific fallback error
        val dirFallbackRequests = AtomicInteger(0)
        val dirFallbackClient = RemoteFilesClient(
            OkHttpClient.Builder()
                .addInterceptor { chain ->
                    val req = chain.request()
                    val count = dirFallbackRequests.incrementAndGet()
                    if (count == 1) {
                        Response.Builder()
                            .request(req)
                            .protocol(Protocol.HTTP_1_1)
                            .code(404)
                            .message("Not Found")
                            .body("""{"error":"not_found","message":"not found"}""".toResponseBody("application/json".toMediaType()))
                            .build()
                    } else {
                        Response.Builder()
                            .request(req)
                            .protocol(Protocol.HTTP_1_1)
                            .code(400)
                            .message("Bad Request")
                            .body("""{"error":"is_directory","message":"target is a directory"}""".toResponseBody("application/json".toMediaType()))
                            .build()
                    }
                }
                .build(),
        )

        val err2 = try {
            dirFallbackClient.resolveManualOpenPath(
                rawInput = "/tmp/out.dir 已生成",
                serverOs = "linux",
                origin = "http://127.0.0.1:7683",
                token = "tok",
            )
            null
        } catch (e: FileViewerError) {
            e
        }
        assertEquals(2, dirFallbackRequests.get())
        assertTrue(err2 is FileViewerError.BadRequest)
        assertEquals("is_directory", (err2 as FileViewerError.BadRequest).code)
    }

    @Test
    fun resolveManualOpenPathDoesNotRetryFallbackOnUnsupportedServerOrForbidden() {
        // Non-JSON 404 -> UnsupportedServer (must NOT retry candidates[1])
        val legacyCount = AtomicInteger(0)
        val legacyClient = RemoteFilesClient(
            OkHttpClient.Builder()
                .addInterceptor { chain ->
                    legacyCount.incrementAndGet()
                    Response.Builder()
                        .request(chain.request())
                        .protocol(Protocol.HTTP_1_1)
                        .code(404)
                        .message("Not Found")
                        .body("<!doctype html><html>SPA</html>".toResponseBody("text/html".toMediaType()))
                        .build()
                }
                .build(),
        )

        val legacyErr = try {
            legacyClient.resolveManualOpenPath(
                rawInput = "/tmp/report.html 已生成",
                serverOs = "linux",
                origin = "http://127.0.0.1:7683",
                token = "tok",
            )
            null
        } catch (e: FileViewerError) {
            e
        }
        assertEquals(FileViewerError.UnsupportedServer, legacyErr)
        assertEquals(1, legacyCount.get())

        // 403 outside_allowed_roots -> Forbidden (must NOT retry candidates[1])
        val forbiddenCount = AtomicInteger(0)
        val forbiddenClient = RemoteFilesClient(
            OkHttpClient.Builder()
                .addInterceptor { chain ->
                    forbiddenCount.incrementAndGet()
                    Response.Builder()
                        .request(chain.request())
                        .protocol(Protocol.HTTP_1_1)
                        .code(403)
                        .message("Forbidden")
                        .body(
                            """{"error":"outside_allowed_roots","message":"blocked"}"""
                                .toResponseBody("application/json".toMediaType()),
                        )
                        .build()
                }
                .build(),
        )

        val forbiddenErr = try {
            forbiddenClient.resolveManualOpenPath(
                rawInput = "/tmp/report.html 已生成",
                serverOs = "linux",
                origin = "http://127.0.0.1:7683",
                token = "tok",
            )
            null
        } catch (e: FileViewerError) {
            e
        }
        assertTrue(forbiddenErr is FileViewerError.Forbidden)
        assertEquals("outside_allowed_roots", (forbiddenErr as FileViewerError.Forbidden).code)
        assertEquals(1, forbiddenCount.get())
    }

    @Test
    fun openPathSelectionPrefillFieldNormalizationAndInFlightEditStateBehaveDeterministically() {
        // 1..=2048 selection prefill rule + soft-wrap join
        assertEquals("", prefillTerminalSelection(null))
        assertEquals("", prefillTerminalSelection(""))
        assertEquals(
            "/tmp/very/long/path/report.html",
            prefillTerminalSelection("/tmp/very/long/\n  path/report.html"),
        )
        val exact2048 = "/" + "a".repeat(2047)
        assertEquals(2048, exact2048.length)
        assertEquals(exact2048, prefillTerminalSelection(exact2048))
        val over2048 = "/" + "a".repeat(2048)
        assertEquals(2049, over2048.length)
        assertEquals("", prefillTerminalSelection(over2048))

        // Typing spaces in a single-line path preserves trailing space while typing,
        // whereas multi-line paste containing \n or \r normalizes via joinSoftWrappedPathInput.
        assertEquals("/Users/me/方案 ", normalizeOpenPathFieldText("/Users/me/方案 "))
        assertEquals(
            "/Users/me/very/long/report.html",
            normalizeOpenPathFieldText("/Users/me/very/long/\r\n  report.html"),
        )

        // In-flight edit cancels/invalidates stale submit, resets submitting=false and error=null
        var state = OpenPathUiState()
        val (submitting1, epoch1) = state.beginSubmit()
        state = submitting1
        assertTrue(state.submitting)
        assertNull(state.error)

        // User edits text while epoch1 is in flight -> submitting resets to false, error cleared
        state = state.onTextEdited()
        assertFalse(state.submitting)
        assertNull(state.error)

        // Stale error or success from epoch1 cannot overwrite state
        assertNull(state.onSubmitSuccess(epoch1))
        state = state.onSubmitError(epoch1, FileViewerError.NotFound("stale"))
        assertFalse(state.submitting)
        assertNull(state.error)

        // Fresh submit epoch2 records error and clears on next edit
        val (submitting2, epoch2) = state.beginSubmit()
        state = submitting2
        state = state.onSubmitError(epoch2, FileViewerError.NotFound("missing"))
        assertFalse(state.submitting)
        assertTrue(state.error is FileViewerError.NotFound)

        state = state.onTextEdited()
        assertNull(state.error)
    }
}
