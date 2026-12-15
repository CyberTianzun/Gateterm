import Foundation
#if canImport(UIKit)
import SwiftUI
#endif
import XCTest
@testable import Gateterm

private final class MockRemoteFilesURLProtocol: URLProtocol {
    typealias Handler = @Sendable (URLRequest) -> (status: Int, headers: [String: String], data: Data)

    private static let lock = NSLock()
    private static var handler: Handler?

    static func setHandler(_ next: Handler?) {
        lock.lock()
        handler = next
        lock.unlock()
    }

    override class func canInit(with request: URLRequest) -> Bool {
        true
    }

    override class func canonicalRequest(for request: URLRequest) -> URLRequest {
        request
    }

    override func startLoading() {
        Self.lock.lock()
        let activeHandler = Self.handler
        Self.lock.unlock()

        guard let activeHandler, let url = request.url else {
            client?.urlProtocol(self, didFailWithError: URLError(.badURL))
            return
        }
        let result = activeHandler(request)
        guard let response = HTTPURLResponse(
            url: url,
            statusCode: result.status,
            httpVersion: "HTTP/1.1",
            headerFields: result.headers
        ) else {
            client?.urlProtocol(self, didFailWithError: URLError(.cannotParseResponse))
            return
        }
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: result.data)
        client?.urlProtocolDidFinishLoading(self)
    }

    override func stopLoading() {}

    static func readBody(from request: URLRequest) -> Data {
        if let body = request.httpBody {
            return body
        }
        guard let stream = request.httpBodyStream else { return Data() }
        stream.open()
        defer { stream.close() }
        var data = Data()
        var buffer = [UInt8](repeating: 0, count: 4096)
        while stream.hasBytesAvailable {
            let count = stream.read(&buffer, maxLength: buffer.count)
            if count <= 0 { break }
            data.append(buffer, count: count)
        }
        return data
    }
}

final class RemoteFilesTests: XCTestCase {
    override func tearDown() {
        MockRemoteFilesURLProtocol.setHandler(nil)
        super.tearDown()
    }

    func testFileHistoryStackPreservesBaseFileAndLineAnchorsAcrossMultiHopNavigation() {
        let initial = FileViewerRequest(
            rawPath: "docs/README.md",
            baseCwd: "/repo",
            baseFile: nil,
            lineStart: 5,
            lineEnd: 10
        )
        var stack = FileHistoryStack.of(initial)
        XCTAssertEqual(stack.count, 1)
        XCTAssertFalse(stack.canGoBack)
        XCTAssertEqual(stack.current, initial)

        stack.pushFromMarkdownLink(
            rawLink: "./design.md#L20-L30",
            fromCanonicalPath: "/repo/docs/README.md"
        )
        XCTAssertEqual(stack.count, 2)
        XCTAssertTrue(stack.canGoBack)
        XCTAssertEqual(
            stack.current,
            FileViewerRequest(
                rawPath: "./design.md",
                baseCwd: "/repo",
                baseFile: "/repo/docs/README.md",
                lineStart: 20,
                lineEnd: 30
            )
        )

        stack.pushFromMarkdownLink(
            rawLink: "../src/main.rs:42",
            fromCanonicalPath: "/repo/docs/design.md"
        )
        XCTAssertEqual(stack.count, 3)
        XCTAssertEqual(
            stack.current,
            FileViewerRequest(
                rawPath: "../src/main.rs",
                baseCwd: "/repo",
                baseFile: "/repo/docs/design.md",
                lineStart: 42,
                lineEnd: nil
            )
        )

        // Pop back to design.md preserving its baseFile and line anchor
        _ = stack.pop()
        XCTAssertEqual(stack.count, 2)
        XCTAssertTrue(stack.canGoBack)
        XCTAssertEqual(stack.current?.rawPath, "./design.md")
        XCTAssertEqual(stack.current?.baseFile, "/repo/docs/README.md")
        XCTAssertEqual(stack.current?.baseCwd, "/repo")
        XCTAssertEqual(stack.current?.lineStart, 20)
        XCTAssertEqual(stack.current?.lineEnd, 30)

        // Pop back to initial entry preserving its original line anchor and nil baseFile
        _ = stack.pop()
        XCTAssertEqual(stack.count, 1)
        XCTAssertFalse(stack.canGoBack)
        XCTAssertEqual(stack.current, initial)

        // Popping last entry empties the stack (signals dismiss)
        _ = stack.pop()
        XCTAssertTrue(stack.isEmpty)
        XCTAssertNil(stack.current)

        // clear() empties a multi-entry stack completely
        var multi = FileHistoryStack.of(initial)
        multi.pushFromMarkdownLink(rawLink: "./other.md", fromCanonicalPath: "/repo/docs/README.md")
        multi.clear()
        XCTAssertTrue(multi.isEmpty)
        XCTAssertEqual(multi.count, 0)
        XCTAssertFalse(multi.canGoBack)
    }

    func testClassifyErrorMapsOldServerFallbackAndStructuredServerErrors() {
        XCTAssertEqual(
            RemoteFileError.classify(
                status: 404,
                contentType: "text/html; charset=utf-8",
                body: "<!doctype html><html><body>SPA</body></html>"
            ),
            .unsupportedServer
        )
        XCTAssertEqual(
            RemoteFileError.classify(status: 404, contentType: "text/plain", body: "Not Found"),
            .unsupportedServer
        )
        XCTAssertEqual(
            RemoteFileError.classify(status: 404, contentType: nil, body: ""),
            .unsupportedServer
        )
        XCTAssertEqual(
            RemoteFileError.classify(status: 405, contentType: "text/plain", body: "Method Not Allowed"),
            .unsupportedServer
        )
        XCTAssertEqual(
            RemoteFileError.classify(status: 200, contentType: "text/html; charset=utf-8", body: "<html></html>"),
            .unsupportedServer
        )

        XCTAssertEqual(
            RemoteFileError.classify(
                status: 404,
                contentType: "application/json",
                body: #"{"error":"not_found","message":"file does not exist"}"#
            ),
            .notFound(message: "file does not exist")
        )
        XCTAssertEqual(
            RemoteFileError.classify(
                status: 403,
                contentType: "application/json",
                body: #"{"error":"disabled","message":"remote files disabled"}"#
            ),
            .forbidden(code: "disabled", message: "remote files disabled")
        )
        XCTAssertEqual(
            RemoteFileError.classify(
                status: 403,
                contentType: "application/json; charset=utf-8",
                body: #"{"error":"outside_allowed_roots","message":"blocked"}"#
            ),
            .forbidden(code: "outside_allowed_roots", message: "blocked")
        )
        XCTAssertEqual(
            RemoteFileError.classify(
                status: 403,
                contentType: "application/json",
                body: #"{"error":"permission_denied","message":"EACCES"}"#
            ),
            .forbidden(code: "permission_denied", message: "EACCES")
        )
        XCTAssertEqual(
            RemoteFileError.classify(status: 403, contentType: "text/plain", body: "Forbidden"),
            .forbidden(code: nil, message: nil)
        )
        XCTAssertEqual(
            RemoteFileError.classify(
                status: 413,
                contentType: "application/json",
                body: #"{"error":"too_large","message":"file too large","limit":2097152}"#
            ),
            .tooLarge(limit: 2_097_152, message: "file too large")
        )
        XCTAssertEqual(
            RemoteFileError.classify(
                status: 415,
                contentType: "application/json",
                body: #"{"error":"binary","message":"binary files cannot be fetched"}"#
            ),
            .binary(message: "binary files cannot be fetched")
        )
        XCTAssertEqual(
            RemoteFileError.classify(
                status: 400,
                contentType: "application/json",
                body: #"{"error":"is_directory","message":"target is a directory"}"#
            ),
            .badRequest(code: "is_directory", message: "target is a directory")
        )
        XCTAssertEqual(
            RemoteFileError.classify(
                status: 401,
                contentType: "application/json",
                body: #"{"error":"unauthorized","message":"unauthorized"}"#
            ),
            .unauthorized(message: "unauthorized")
        )
    }

    func testPreviewNavigationAllowlistAndClassificationEnforceStrictTicketOriginBoundary() {
        let origin = "http://127.0.0.1:7683"
        let ticket = "0123456789abcdef0123456789abcdef"

        // Allowed scoped preview URLs
        let allowedUrls = [
            "http://127.0.0.1:7683/preview/\(ticket)/report.html",
            "http://127.0.0.1:7683/preview/\(ticket)/sub/chart.html?v=1#sec",
            "http://127.0.0.1:7683/preview/\(ticket)/assets/shot.png",
        ]
        for url in allowedUrls {
            XCTAssertTrue(isPreviewNavAllowed(url: url, origin: origin, ticket: ticket), "expected allowed: \(url)")
            XCTAssertEqual(
                classifyPreviewNavigation(url: url, origin: origin, ticket: ticket),
                .allowInWebView,
                "expected allowInWebView: \(url)"
            )
        }

        // Same-origin non-preview endpoints, wrong tickets, and traversals MUST be rejected
        let rejectedSameOrigin = [
            "http://127.0.0.1:7683/",
            "http://127.0.0.1:7683/api/sessions",
            "http://127.0.0.1:7683/api/files/content?path=/etc/passwd",
            "http://127.0.0.1:7683/preview/\(ticket)/",
            "http://127.0.0.1:7683/preview/other-ticket/report.html",
            "http://127.0.0.1:7683/preview/\(ticket)/../../api/sessions",
            "http://127.0.0.1:7683/preview/\(ticket)/..%2F..%2Fapi/sessions",
            "http://127.0.0.1:7683/preview/\(ticket)/%2e%2e/%2e%2e/api/sessions",
            "http://127.0.0.1:7683/preview/\(ticket)/sub/.%2e/report.html",
            "http://127.0.0.1:7683/preview/\(ticket)/sub/%2e./report.html",
            "http://127.0.0.1:7683/preview/\(ticket)/..%5C..%5Capi/sessions",
            "http://127.0.0.1:7683/preview/\(ticket)/sub\\..\\api",
            "http://127.0.0.1:7683/preview/\(ticket)/a%00b.html",
        ]
        for url in rejectedSameOrigin {
            XCTAssertFalse(isPreviewNavAllowed(url: url, origin: origin, ticket: ticket), "expected disallowed: \(url)")
            XCTAssertEqual(
                classifyPreviewNavigation(url: url, origin: origin, ticket: ticket),
                .reject,
                "expected reject (never openExternal) for same-origin: \(url)"
            )
        }

        // Explicit default port (:80 / :443) matches implicit origin and must still be rejected for non-preview paths
        XCTAssertEqual(
            classifyPreviewNavigation(
                url: "http://example.internal:80/api/sessions",
                origin: "http://example.internal",
                ticket: ticket
            ),
            .reject
        )
        XCTAssertEqual(
            classifyPreviewNavigation(
                url: "https://example.internal:443/api/sessions",
                origin: "https://example.internal",
                ticket: ticket
            ),
            .reject
        )
        XCTAssertTrue(isSameOriginUrl("http://example.internal:80/api/sessions", origin: "http://example.internal"))
        XCTAssertTrue(isSameOriginUrl("https://example.internal:443/api/sessions", origin: "https://example.internal"))
        XCTAssertFalse(isSameOriginUrl("https://example.com/docs", origin: origin))

        // Credentialed URLs and disallowed schemes MUST be rejected
        let rejectedUnsafe = [
            "http://user:pass@127.0.0.1:7683/preview/\(ticket)/report.html",
            "https://user:pass@example.com/secret",
            "https://user@example.com/path",
            "http://@example.com/path",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,<script>alert(1)</script>",
            "blob:https://example.com/1234",
            "intent://scan/#Intent;end",
            "mailto:",
            "",
            "https://example.com/\nbad",
        ]
        for url in rejectedUnsafe {
            XCTAssertFalse(isPreviewNavAllowed(url: url, origin: origin, ticket: ticket), "expected disallowed: \(url)")
            XCTAssertEqual(
                classifyPreviewNavigation(url: url, origin: origin, ticket: ticket),
                .reject,
                "expected reject for unsafe URL: \(url)"
            )
        }

        // Invalid tickets are always disallowed
        XCTAssertFalse(isPreviewNavAllowed(url: "http://127.0.0.1:7683/preview//report.html", origin: origin, ticket: ""))
        XCTAssertFalse(isPreviewNavAllowed(url: "http://127.0.0.1:7683/preview/../api/sessions", origin: origin, ticket: "../api"))

        // Safe cross-origin http(s):// and non-empty mailto: open externally (not in WebView)
        let externalUrls = [
            "https://example.com/docs?q=1",
            "http://example.org/page",
            "http://127.0.0.1:9999/other-port",
            "mailto:dev@example.com",
        ]
        for url in externalUrls {
            XCTAssertFalse(isPreviewNavAllowed(url: url, origin: origin, ticket: ticket), "expected not in WebView: \(url)")
            XCTAssertEqual(
                classifyPreviewNavigation(url: url, origin: origin, ticket: ticket),
                .openExternal,
                "expected openExternal: \(url)"
            )
        }
    }

    func testBuildSvgSandboxHtmlWrapsBase64InImgWithStrictCspAndNeverInlinesRawSvg() {
        let maliciousSvg = #"<svg xmlns="http://www.w3.org/2000/svg"><script>alert('xss')</script><circle r="10"/></svg>"#
        let data = Data(maliciousSvg.utf8)
        let expectedB64 = data.base64EncodedString()

        let html = buildSvgSandboxHtml(svgData: data)
        XCTAssertTrue(
            html.contains(#"<meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src data:; style-src 'unsafe-inline';">"#)
        )
        XCTAssertTrue(html.contains(#"src="data:image/svg+xml;base64,\#(expectedB64)""#))
        XCTAssertTrue(html.contains("<img "))
        XCTAssertTrue(html.contains("min-height:100vh"))
        XCTAssertFalse(html.lowercased().contains("<svg"), "must never inline raw <svg> tag")
        XCTAssertFalse(html.lowercased().contains("<script"), "must never inline raw <script> tag")

        // Invalid backgroundHex must fall back safely without injection
        let injected = buildSvgSandboxHtml(svgData: data, backgroundHex: "#000;}</style><script>alert(1)</script>")
        XCTAssertFalse(injected.lowercased().contains("<script"))
        XCTAssertTrue(injected.contains("background:#111111;"))

        // Valid 6-digit hex color is preserved
        let customBg = buildSvgSandboxHtml(svgData: data, backgroundHex: "#1a1b26")
        XCTAssertTrue(customBg.contains("background:#1a1b26;"))
    }

    #if canImport(UIKit)
    func testTerminalHyperlinkClassificationRoutesFileUrisSeparatelyFromExternalUrls() {
        XCTAssertEqual(TerminalHostView.classifyTerminalHyperlink("file:///tmp/report.html"), .localFile)
        XCTAssertEqual(TerminalHostView.classifyTerminalHyperlink("FILE://localhost/home/u/a.md#L10"), .localFile)
        XCTAssertEqual(TerminalHostView.classifyTerminalHyperlink("https://example.com"), .external)
        XCTAssertEqual(TerminalHostView.classifyTerminalHyperlink("http://example.com/a"), .external)
        XCTAssertEqual(TerminalHostView.classifyTerminalHyperlink("mailto:test@example.com"), .external)
        XCTAssertEqual(TerminalHostView.classifyTerminalHyperlink("mailto:"), .none)
        XCTAssertEqual(TerminalHostView.classifyTerminalHyperlink("javascript:alert(1)"), .none)
        XCTAssertEqual(TerminalHostView.classifyTerminalHyperlink("data:text/html,hi"), .none)
        XCTAssertEqual(TerminalHostView.classifyTerminalHyperlink(nil), .none)
        XCTAssertEqual(TerminalHostView.classifyTerminalHyperlink(""), .none)
        XCTAssertEqual(TerminalHostView.classifyTerminalHyperlink("file:///tmp/a\nb"), .none)
    }
    #endif

    func testLocalLinkSanitizationAndInternalUrlRoundTrip() {
        XCTAssertEqual(sanitizeLocalFileTarget("./src/main.rs#L10-L20"), "./src/main.rs#L10-L20")
        XCTAssertEqual(sanitizeLocalFileTarget("/etc/hosts"), "/etc/hosts")
        XCTAssertEqual(sanitizeLocalFileTarget("file:///Users/alice/doc.md"), "file:///Users/alice/doc.md")
        XCTAssertEqual(sanitizeLocalFileTarget("FILE://localhost/Users/alice/doc.md"), "FILE://localhost/Users/alice/doc.md")
        XCTAssertEqual(sanitizeLocalFileTarget(#"C:\repo\main.rs"#), #"C:\repo\main.rs"#)
        XCTAssertEqual(sanitizeLocalFileTarget("C:/repo/main.rs"), "C:/repo/main.rs")

        XCTAssertNil(sanitizeLocalFileTarget("#section"))
        XCTAssertNil(sanitizeLocalFileTarget("?query=1"))
        XCTAssertNil(sanitizeLocalFileTarget("//evil.com/path"))
        XCTAssertNil(sanitizeLocalFileTarget(#"\\evil\share\a.txt"#))
        XCTAssertNil(sanitizeLocalFileTarget("file://evil.com/share/a.txt"))
        XCTAssertNil(sanitizeLocalFileTarget("file:////evil.com/share/a.txt"))
        XCTAssertNil(sanitizeLocalFileTarget("javascript:alert(1)"))
        XCTAssertNil(sanitizeLocalFileTarget("data:text/html,hi"))
        XCTAssertNil(sanitizeLocalFileTarget("https://example.com/a.md"))
        XCTAssertNil(sanitizeLocalFileTarget("docs/a\nb.md"))

        let roundTripTargets = [
            "docs/design #1.md#L10-L20",
            "src/c++/foo&bar=1.rs:42",
            "/srv/中文/图%20片.png",
            #"C:\work\a+b\file.txt"#,
            "file:///Users/alice/my%20file.md#L5",
        ]
        for raw in roundTripTargets {
            let encoded = MarkdownLocalLinkURL.encode(raw)
            XCTAssertNotNil(encoded, "failed to encode: \(raw)")
            XCTAssertEqual(encoded?.scheme, MarkdownLocalLinkURL.scheme)
            XCTAssertEqual(encoded.flatMap(MarkdownLocalLinkURL.decode), raw, "round-trip mismatch for: \(raw)")
        }
        XCTAssertNil(MarkdownLocalLinkURL.decode(URL(string: "https://example.com/?target=a")!))
    }

    func testNormalizeLineRangePercentDecodeSvgSniffAndSplitLines() {
        XCTAssertNil(RemoteFiles.normalizeLineRange(lineStart: nil, lineEnd: nil, totalLines: 100))
        XCTAssertNil(RemoteFiles.normalizeLineRange(lineStart: 5, lineEnd: 10, totalLines: 0))
        XCTAssertEqual(RemoteFiles.normalizeLineRange(lineStart: 10, lineEnd: nil, totalLines: 100), 10...10)
        XCTAssertEqual(RemoteFiles.normalizeLineRange(lineStart: 10, lineEnd: 20, totalLines: 100), 10...20)
        XCTAssertEqual(RemoteFiles.normalizeLineRange(lineStart: 0, lineEnd: 5, totalLines: 100), 1...5)
        XCTAssertEqual(RemoteFiles.normalizeLineRange(lineStart: 10, lineEnd: 5, totalLines: 100), 10...10)
        XCTAssertEqual(RemoteFiles.normalizeLineRange(lineStart: 99, lineEnd: 120, totalLines: 50), 50...50)

        XCTAssertEqual(
            RemoteFiles.decodePercentPath("/srv/%E8%AE%BE%E8%AE%A1%20%231/a+b.md"),
            "/srv/设计 #1/a+b.md"
        )

        XCTAssertEqual(RemoteFiles.splitTextLines(""), [""])
        XCTAssertEqual(RemoteFiles.splitTextLines("a\r\nb\tc\n"), ["a", "b    c"])
        XCTAssertEqual(RemoteFiles.visualLineWidth("abc"), 3)
        XCTAssertEqual(RemoteFiles.visualLineWidth("a中b"), 4)

        XCTAssertTrue(RemoteFiles.looksLikeSvgData(Data("\u{FEFF}\r\n  <svg viewBox=\"0 0 10 10\"></svg>".utf8)))
        XCTAssertTrue(RemoteFiles.looksLikeSvgData(Data("<?xml version=\"1.0\"?><svg></svg>".utf8)))
        XCTAssertFalse(RemoteFiles.looksLikeSvgData(Data([0x89, 0x50, 0x4E, 0x47])))
        XCTAssertTrue(RemoteFiles.isSvgPath("diagrams/arch.SVG?v=1"))
        XCTAssertTrue(RemoteFiles.isSvgMime("image/svg+xml; charset=utf-8"))
    }

    private final class AtomicCounter: @unchecked Sendable {
        private let lock = NSLock()
        private var value = 0

        func next() -> Int {
            lock.lock()
            defer { lock.unlock() }
            value += 1
            return value
        }

        var current: Int {
            lock.lock()
            defer { lock.unlock() }
            return value
        }
    }

    private final class LockedRecorder<T>: @unchecked Sendable {
        private let lock = NSLock()
        private var items: [T] = []

        func append(_ item: T) {
            lock.lock()
            defer { lock.unlock() }
            items.append(item)
        }

        var values: [T] {
            lock.lock()
            defer { lock.unlock() }
            return items
        }
    }

    func testRemoteFilesClientFetchesMetaContentAndMintsFreshPreviewTickets() async throws {
        let ticketCounter = AtomicCounter()

        MockRemoteFilesURLProtocol.setHandler { req in
            if req.value(forHTTPHeaderField: "Authorization") != "Bearer secret-tok" {
                return (
                    401,
                    ["Content-Type": "application/json"],
                    Data(#"{"error":"unauthorized","message":"bad token"}"#.utf8)
                )
            }
            guard let url = req.url,
                  let comps = URLComponents(url: url, resolvingAgainstBaseURL: false) else {
                return (400, ["Content-Type": "text/plain"], Data())
            }
            let query = Dictionary(
                uniqueKeysWithValues: (comps.queryItems ?? []).map { ($0.name, $0.value ?? "") }
            )
            switch comps.path {
            case "/api/files/meta":
                let pathParam = query["path"] ?? ""
                if pathParam.contains("missing") {
                    return (
                        404,
                        ["Content-Type": "application/json"],
                        Data(#"{"error":"not_found","message":"missing"}"#.utf8)
                    )
                }
                if pathParam.contains("legacy") {
                    return (
                        200,
                        ["Content-Type": "text/html; charset=utf-8"],
                        Data("<!doctype html><html><body>SPA</body></html>".utf8)
                    )
                }
                XCTAssertEqual(query["cwd"], "/repo")
                // Verify literal '+' in path was percent-encoded as %2B in raw query string
                if pathParam.contains("c++") {
                    XCTAssertTrue(comps.percentEncodedQuery?.contains("c%2B%2B") == true)
                }
                return (
                    200,
                    ["Content-Type": "application/json"],
                    Data(#"{"path":"/repo/report.html","name":"report.html","kind":"html","mime":"text/html; charset=utf-8","size":128,"modified_at":1765160000,"previewable":true,"reason":null}"#.utf8)
                )
            case "/api/files/content":
                return (
                    200,
                    [
                        "Content-Type": "text/plain; charset=utf-8",
                        "X-Gateterm-File-Kind": "text",
                        "X-Gateterm-File-Path": "/repo/src/main.rs",
                    ],
                    Data("fn main() {}\n".utf8)
                )
            case "/api/files/preview":
                XCTAssertEqual(req.httpMethod, "POST")
                let bodyObj = JSON(data: MockRemoteFilesURLProtocol.readBody(from: req))
                XCTAssertEqual(bodyObj?.string("path"), "report.html")
                XCTAssertEqual(bodyObj?.string("cwd"), "/repo")
                let n = ticketCounter.next()
                let ticket = "ticket000\(n)"
                let json = #"{"ticket":"\#(ticket)","entry_url":"/preview/\#(ticket)/report.html","path":"/repo/report.html","name":"report.html","kind":"html","expires_in_secs":600}"#
                return (200, ["Content-Type": "application/json"], Data(json.utf8))
            default:
                return (404, ["Content-Type": "text/plain"], Data("Not Found".utf8))
            }
        }

        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [MockRemoteFilesURLProtocol.self]
        let session = URLSession(configuration: config)
        let client = RemoteFilesClient(session: session)
        let origin = "http://127.0.0.1:7683"

        let meta = try await client.fetchMeta(
            origin: origin,
            token: "secret-tok",
            request: FileViewerRequest(rawPath: "c++/report.html", baseCwd: "/repo")
        )
        XCTAssertEqual(meta.path, "/repo/report.html")
        XCTAssertEqual(meta.name, "report.html")
        XCTAssertEqual(meta.kind, .html)
        XCTAssertTrue(meta.previewable)

        let content = try await client.fetchContent(
            origin: origin,
            token: "secret-tok",
            request: FileViewerRequest(rawPath: "src/main.rs", baseCwd: "/repo")
        )
        XCTAssertEqual(String(decoding: content.data, as: UTF8.self), "fn main() {}\n")
        XCTAssertEqual(content.kind, .text)
        XCTAssertEqual(content.path, "/repo/src/main.rs")

        let first = try await client.createPreview(
            origin: origin,
            token: "secret-tok",
            request: FileViewerRequest(rawPath: "report.html", baseCwd: "/repo")
        )
        let second = try await client.createPreview(
            origin: origin,
            token: "secret-tok",
            request: FileViewerRequest(rawPath: "report.html", baseCwd: "/repo")
        )
        XCTAssertEqual(first.ticket, "ticket0001")
        XCTAssertEqual(second.ticket, "ticket0002")
        XCTAssertEqual(
            RemoteFiles.resolvePreviewEntryUrl(origin: origin, entryUrl: second.entryUrl),
            "\(origin)/preview/ticket0002/report.html"
        )

        do {
            _ = try await client.fetchMeta(
                origin: origin,
                token: "secret-tok",
                request: FileViewerRequest(rawPath: "missing.md")
            )
            XCTFail("Expected .notFound error")
        } catch let err as RemoteFileError {
            XCTAssertEqual(err, .notFound(message: "missing"))
        }

        do {
            _ = try await client.fetchMeta(
                origin: origin,
                token: "secret-tok",
                request: FileViewerRequest(rawPath: "legacy.md")
            )
            XCTFail("Expected .unsupportedServer error")
        } catch let err as RemoteFileError {
            XCTAssertEqual(err, .unsupportedServer)
        }
    }

    func testMarkdownFfiLocalFileLinksAndStandaloneImages() {
        let md = """
        See [main](src/main.rs#L10-L20) and [web](https://example.com).

        ![shot](./shot.png)

        ![ext](https://example.com/a.png)
        """
        let doc = parseMarkdown(text: md)
        let rootBlocks = doc.root.compactMap { idx -> FfiMdBlock? in
            let i = Int(idx)
            return doc.blocks.indices.contains(i) ? doc.blocks[i] : nil
        }

        let images = rootBlocks.compactMap { block -> (String, String)? in
            if case let .image(alt, src) = block { return (alt, src) }
            return nil
        }
        XCTAssertEqual(images.count, 1)
        XCTAssertEqual(images.first?.0, "shot")
        XCTAssertEqual(images.first?.1, "./shot.png")

        if case let .paragraph(runs) = rootBlocks.first {
            let localRun = runs.first { $0.text == "main" }
            XCTAssertEqual(localRun?.linkKind, .localFile)
            XCTAssertEqual(localRun?.link, "src/main.rs#L10-L20")
            let extRun = runs.first { $0.text == "web" }
            XCTAssertEqual(extRun?.linkKind, .external)
            XCTAssertEqual(extRun?.link, "https://example.com")

            #if canImport(UIKit)
            let palette = AppearanceCodec.dark2026.palette
            let attr = buildMarkdownAttributedString(
                runs: runs,
                palette: palette,
                baseSize: 13.5,
                enableLocalFileLinks: true
            )
            let mainAttrRun = attr.runs.first { String(attr[$0.range].characters) == "main" }
            let mainLink = mainAttrRun?.attributes[AttributeScopes.FoundationAttributes.LinkAttribute.self]
            XCTAssertEqual(mainLink?.scheme, MarkdownLocalLinkURL.scheme)
            XCTAssertEqual(mainLink.flatMap(MarkdownLocalLinkURL.decode), "src/main.rs#L10-L20")
            #endif
        } else {
            XCTFail("Expected first block to be a paragraph")
        }

        let target = parseFileLinkTarget(raw: "src/main.rs#L10-L20")
        XCTAssertEqual(target.rawPath, "src/main.rs")
        XCTAssertEqual(target.lineStart, 10)
        XCTAssertEqual(target.lineEnd, 20)
    }

    func testAllFileViewerLocalizationKeysExist() {
        let requiredKeys = [
            "file_viewer_title",
            "file_viewer_back",
            "file_viewer_refresh",
            "file_viewer_close",
            "file_viewer_copy_path",
            "file_viewer_path_copied",
            "file_viewer_loading",
            "file_viewer_retry",
            "file_viewer_kind_image",
            "file_viewer_kind_markdown",
            "file_viewer_kind_html",
            "file_viewer_kind_text",
            "file_viewer_kind_binary",
            "file_viewer_zoom_out",
            "file_viewer_zoom_in",
            "file_viewer_zoom_reset",
            "file_viewer_meta_summary",
            "file_viewer_error_unsupported_server",
            "file_viewer_error_not_found",
            "file_viewer_error_forbidden",
            "file_viewer_error_disabled",
            "file_viewer_error_outside_roots",
            "file_viewer_error_permission_denied",
            "file_viewer_error_too_large",
            "file_viewer_error_too_large_limit",
            "file_viewer_error_binary",
            "file_viewer_error_is_directory",
            "file_viewer_error_not_a_file",
            "file_viewer_error_remote_host",
            "file_viewer_error_missing_base_dir",
            "file_viewer_error_invalid_path",
            "file_viewer_error_unauthorized",
            "file_viewer_error_image_decode",
            "file_viewer_error_load_failed",
            "open_path_title",
            "open_path_hint_unix",
            "open_path_hint_win",
            "open_path_base_cwd",
            "open_path_open",
            "open_path_opening",
            "open_path_paste",
            "open_path_clear",
        ]
        for key in requiredKeys {
            XCTAssertNotNil(AndroidStrings.zh[key], "Missing zh string key: \(key)")
            XCTAssertNotNil(AndroidStrings.en[key], "Missing en string key: \(key)")
        }
        XCTAssertEqual(AndroidStrings.zh["open_path_hint_win"], #"D:\project\out\report.html:42"#)
        XCTAssertEqual(AndroidStrings.en["open_path_hint_win"], #"D:\project\out\report.html:42"#)
    }

    private func makeMockClient() -> RemoteFilesClient {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [MockRemoteFilesURLProtocol.self]
        return RemoteFilesClient(session: URLSession(configuration: config))
    }

    func testUniffiManualFileNormalizationAndSoftWrapJoinRoundTrip() {
        XCTAssertEqual(
            joinSoftWrappedPathInput(raw: "/Users/hiro/very/long/\n  path/to/report.html"),
            "/Users/hiro/very/long/path/to/report.html"
        )
        XCTAssertEqual(
            joinSoftWrappedPathInput(raw: "│ D:\\online\\Octoterm\\ │\n│ docs\\protocol.md │"),
            #"D:\online\Octoterm\docs\protocol.md"#
        )

        let linuxTargets = normalizeManualFileInput(
            raw: "文件已保存到：/tmp/out/report.html:25。",
            serverOs: "linux"
        )
        XCTAssertEqual(linuxTargets.count, 1)
        XCTAssertEqual(linuxTargets.first?.rawPath, "/tmp/out/report.html")
        XCTAssertEqual(linuxTargets.first?.lineStart, 25)
        XCTAssertNil(linuxTargets.first?.lineEnd)

        let winTargets = normalizeManualFileInput(
            raw: #"Saved to D:\\online\\Octoterm\\docs\\a.md#L10-L20。"#,
            serverOs: "windows"
        )
        XCTAssertEqual(winTargets.count, 1)
        XCTAssertEqual(winTargets.first?.rawPath, #"D:\online\Octoterm\docs\a.md"#)
        XCTAssertEqual(winTargets.first?.lineStart, 10)
        XCTAssertEqual(winTargets.first?.lineEnd, 20)

        let parensTargets = normalizeManualFileInput(
            raw: "(见 /tmp/shot (1).png)",
            serverOs: "linux"
        )
        XCTAssertEqual(parensTargets.first?.rawPath, "/tmp/shot (1).png")

        let backtickRangeTargets = normalizeManualFileInput(
            raw: "`/tmp/a.rs`:42-50。",
            serverOs: "linux"
        )
        XCTAssertEqual(backtickRangeTargets.first?.rawPath, "/tmp/a.rs")
        XCTAssertEqual(backtickRangeTargets.first?.lineStart, 42)
        XCTAssertEqual(backtickRangeTargets.first?.lineEnd, 50)

        let wsTargets = normalizeManualFileInput(
            raw: "/tmp/report.html 已生成",
            serverOs: "linux"
        )
        XCTAssertEqual(wsTargets.map(\.rawPath), ["/tmp/report.html 已生成", "/tmp/report.html"])

        let winWsTargets = normalizeManualFileInput(
            raw: #"C:\Program Files\App\out.png (240KB)"#,
            serverOs: "windows"
        )
        XCTAssertEqual(
            winWsTargets.map(\.rawPath),
            [#"C:\Program Files\App\out.png (240KB)"#, #"C:\Program Files\App\out.png"#]
        )
    }

    func testResolveManualOpenPathRejectsInvalidAndUnsafeInputsWithZeroNetworkRequests() async throws {
        let requestCount = AtomicCounter()
        MockRemoteFilesURLProtocol.setHandler { _ in
            _ = requestCount.next()
            return (200, ["Content-Type": "application/json"], Data("{}".utf8))
        }

        let client = makeMockClient()
        let invalidCases: [(String, String)] = [
            ("", "linux"),
            ("   \n\t  ", "linux"),
            ("https://evil.com/report.html", "linux"),
            ("http://example.com/a.md", "windows"),
            ("mailto:user@example.com", "linux"),
            ("file://evil.com/tmp/a.txt", "linux"),
            (#"\\host\share\secret.txt"#, "windows"),
            ("//host/share/secret.txt", "linux"),
        ]

        for (rawInput, serverOs) in invalidCases {
            do {
                _ = try await client.resolveManualOpenPath(
                    rawInput: rawInput,
                    serverOs: serverOs,
                    origin: "http://127.0.0.1:7683",
                    token: "secret-tok",
                    baseCwd: "/repo"
                )
                XCTFail("Expected invalid_path error for input: \(rawInput)")
            } catch let err as RemoteFileError {
                XCTAssertEqual(err, .badRequest(code: "invalid_path", message: nil), "for input: \(rawInput)")
            }
        }
        XCTAssertEqual(requestCount.current, 0)
    }

    func testResolveManualOpenPathReturnsPrimaryRequestOnHttp200WithSingleRequest() async throws {
        let requestedPaths = LockedRecorder<String>()
        let requestedCwds = LockedRecorder<String>()
        MockRemoteFilesURLProtocol.setHandler { req in
            guard let url = req.url,
                  let comps = URLComponents(url: url, resolvingAgainstBaseURL: false) else {
                return (400, ["Content-Type": "text/plain"], Data())
            }
            let query = Dictionary(
                uniqueKeysWithValues: (comps.queryItems ?? []).map { ($0.name, $0.value ?? "") }
            )
            requestedPaths.append(query["path"] ?? "")
            requestedCwds.append(query["cwd"] ?? "")
            return (
                200,
                ["Content-Type": "application/json"],
                Data(#"{"path":"/Users/me/我的文档/方案 v2.md","name":"方案 v2.md","kind":"binary","mime":"application/octet-stream","size":512,"modified_at":1765160000,"previewable":false,"reason":"binary"}"#.utf8)
            )
        }

        let client = makeMockClient()
        let resolved = try await client.resolveManualOpenPath(
            rawInput: "`我的文档/方案 v2.md`:12-30",
            serverOs: "macos",
            origin: "http://127.0.0.1:7683",
            token: "secret-tok",
            baseCwd: "/Users/me"
        )

        XCTAssertEqual(requestedPaths.values, ["我的文档/方案 v2.md"])
        XCTAssertEqual(requestedCwds.values, ["/Users/me"])
        XCTAssertEqual(
            resolved,
            FileViewerRequest(
                rawPath: "我的文档/方案 v2.md",
                baseCwd: "/Users/me",
                baseFile: nil,
                lineStart: 12,
                lineEnd: 30
            )
        )
    }

    func testResolveManualOpenPathRetriesFallbackCandidateOnceOnStructuredNotFound() async throws {
        let requestedPaths = LockedRecorder<String>()
        MockRemoteFilesURLProtocol.setHandler { req in
            guard let url = req.url,
                  let comps = URLComponents(url: url, resolvingAgainstBaseURL: false) else {
                return (400, ["Content-Type": "text/plain"], Data())
            }
            let query = Dictionary(
                uniqueKeysWithValues: (comps.queryItems ?? []).map { ($0.name, $0.value ?? "") }
            )
            let path = query["path"] ?? ""
            requestedPaths.append(path)
            if path == "/tmp/report.html 已生成" {
                return (
                    404,
                    ["Content-Type": "application/json"],
                    Data(#"{"error":"not_found","message":"missing primary"}"#.utf8)
                )
            }
            return (
                200,
                ["Content-Type": "application/json"],
                Data(#"{"path":"/tmp/report.html","name":"report.html","kind":"html","mime":"text/html","size":256,"modified_at":1765160000,"previewable":true,"reason":null}"#.utf8)
            )
        }

        let client = makeMockClient()
        let resolved = try await client.resolveManualOpenPath(
            rawInput: "/tmp/report.html 已生成",
            serverOs: "linux",
            origin: "http://127.0.0.1:7683",
            token: "secret-tok",
            baseCwd: "/repo"
        )

        XCTAssertEqual(requestedPaths.values, ["/tmp/report.html 已生成", "/tmp/report.html"])
        XCTAssertEqual(
            resolved,
            FileViewerRequest(
                rawPath: "/tmp/report.html",
                baseCwd: "/repo",
                baseFile: nil,
                lineStart: nil,
                lineEnd: nil
            )
        )
    }

    func testResolveManualOpenPathDoubleFailurePreservesPrimaryNotFoundOrSpecificFallbackError() async throws {
        // Case 1: Both primary and fallback return 404 not_found -> rethrow primary .notFound
        let bothMissingCount = AtomicCounter()
        MockRemoteFilesURLProtocol.setHandler { _ in
            let n = bothMissingCount.next()
            let msg = (n == 1) ? "primary missing" : "fallback missing"
            return (
                404,
                ["Content-Type": "application/json"],
                Data(#"{"error":"not_found","message":"\#(msg)"}"#.utf8)
            )
        }

        let client = makeMockClient()
        do {
            _ = try await client.resolveManualOpenPath(
                rawInput: "/tmp/report.html 已生成",
                serverOs: "linux",
                origin: "http://127.0.0.1:7683",
                token: "tok"
            )
            XCTFail("Expected primary .notFound error")
        } catch let err as RemoteFileError {
            XCTAssertEqual(err, .notFound(message: "primary missing"))
        }
        XCTAssertEqual(bothMissingCount.current, 2)

        // Case 2: Primary returns 404 not_found, fallback returns 400 is_directory -> throw specific fallback error
        let dirFallbackCount = AtomicCounter()
        MockRemoteFilesURLProtocol.setHandler { _ in
            let n = dirFallbackCount.next()
            if n == 1 {
                return (
                    404,
                    ["Content-Type": "application/json"],
                    Data(#"{"error":"not_found","message":"not found"}"#.utf8)
                )
            }
            return (
                400,
                ["Content-Type": "application/json"],
                Data(#"{"error":"is_directory","message":"target is a directory"}"#.utf8)
            )
        }

        do {
            _ = try await client.resolveManualOpenPath(
                rawInput: "/tmp/out.dir 已生成",
                serverOs: "linux",
                origin: "http://127.0.0.1:7683",
                token: "tok"
            )
            XCTFail("Expected .badRequest(code: is_directory)")
        } catch let err as RemoteFileError {
            XCTAssertEqual(err, .badRequest(code: "is_directory", message: "target is a directory"))
        }
        XCTAssertEqual(dirFallbackCount.current, 2)
    }

    func testResolveManualOpenPathDoesNotRetryFallbackOnUnsupportedServerOrForbidden() async throws {
        // Non-JSON 404 -> .unsupportedServer (must NOT retry candidates[1])
        let legacyCount = AtomicCounter()
        MockRemoteFilesURLProtocol.setHandler { _ in
            _ = legacyCount.next()
            return (
                404,
                ["Content-Type": "text/html; charset=utf-8"],
                Data("<!doctype html><html><body>SPA</body></html>".utf8)
            )
        }

        let client = makeMockClient()
        do {
            _ = try await client.resolveManualOpenPath(
                rawInput: "/tmp/report.html 已生成",
                serverOs: "linux",
                origin: "http://127.0.0.1:7683",
                token: "tok"
            )
            XCTFail("Expected .unsupportedServer")
        } catch let err as RemoteFileError {
            XCTAssertEqual(err, .unsupportedServer)
        }
        XCTAssertEqual(legacyCount.current, 1)

        // HTTP 403 outside_allowed_roots -> .forbidden (must NOT retry candidates[1])
        let forbiddenCount = AtomicCounter()
        MockRemoteFilesURLProtocol.setHandler { _ in
            _ = forbiddenCount.next()
            return (
                403,
                ["Content-Type": "application/json"],
                Data(#"{"error":"outside_allowed_roots","message":"blocked"}"#.utf8)
            )
        }

        do {
            _ = try await client.resolveManualOpenPath(
                rawInput: "/tmp/report.html 已生成",
                serverOs: "linux",
                origin: "http://127.0.0.1:7683",
                token: "tok"
            )
            XCTFail("Expected .forbidden")
        } catch let err as RemoteFileError {
            XCTAssertEqual(err, .forbidden(code: "outside_allowed_roots", message: "blocked"))
        }
        XCTAssertEqual(forbiddenCount.current, 1)

        // Pre-cancelled Task -> CancellationError with 0 requests
        let cancelledCount = AtomicCounter()
        MockRemoteFilesURLProtocol.setHandler { _ in
            _ = cancelledCount.next()
            return (200, ["Content-Type": "application/json"], Data("{}".utf8))
        }
        let preCancelledTask = Task<FileViewerRequest, Error> {
            _ = withUnsafeCurrentTask { $0?.cancel() }
            return try await client.resolveManualOpenPath(
                rawInput: "/tmp/report.html",
                serverOs: "linux",
                origin: "http://127.0.0.1:7683",
                token: "tok"
            )
        }
        do {
            _ = try await preCancelledTask.value
            XCTFail("Expected CancellationError")
        } catch is CancellationError {
            // expected
        }
        XCTAssertEqual(cancelledCount.current, 0)
    }

    func testOpenPathFieldNormalizationSubmitRevisionAndErrorLocalization() {
        // Viewport selection prefill filter: non-blank and count <= maxChars (default 2048)
        XCTAssertNil(RemoteFiles.sanitizeViewportSelection(nil))
        XCTAssertNil(RemoteFiles.sanitizeViewportSelection(""))
        XCTAssertNil(RemoteFiles.sanitizeViewportSelection("   \n\t "))
        let exact2048 = "/" + String(repeating: "a", count: 2047)
        XCTAssertEqual(exact2048.count, 2048)
        XCTAssertEqual(RemoteFiles.sanitizeViewportSelection(exact2048), exact2048)
        let over2048 = "/" + String(repeating: "a", count: 2048)
        XCTAssertEqual(over2048.count, 2049)
        XCTAssertNil(RemoteFiles.sanitizeViewportSelection(over2048))
        XCTAssertNil(RemoteFiles.sanitizeViewportSelection("/tmp/a.md", maxChars: 0))

        let term = AlacrittyTerm(cols: 20, rows: 3)
        term.write(Data("/tmp/very/long/\r\npath/report.html".utf8))
        let copied = RemoteFiles.sanitizeViewportSelection(
            term.copyViewport(TermSelection(x0: 0, y0: 0, x1: 19, y1: 1))
        )
        XCTAssertEqual(copied.map { joinSoftWrappedPathInput(raw: $0) }, "/tmp/very/long/path/report.html")

        // Single-line typing preserves trailing/middle spaces, while LF/CR/CRLF normalizes soft wraps
        XCTAssertEqual(RemoteFiles.normalizeOpenPathFieldInput("/Users/me/方案 "), "/Users/me/方案 ")
        XCTAssertEqual(RemoteFiles.normalizeOpenPathFieldInput("/Users/me/方案 v2.md"), "/Users/me/方案 v2.md")
        XCTAssertEqual(
            RemoteFiles.normalizeOpenPathFieldInput("/Users/me/very/long/\n  report.html"),
            "/Users/me/very/long/report.html"
        )
        XCTAssertEqual(
            RemoteFiles.normalizeOpenPathFieldInput("/Users/me/very/long/\r\n  report.html"),
            "/Users/me/very/long/report.html"
        )
        XCTAssertEqual(
            RemoteFiles.normalizeOpenPathFieldInput("/Users/me/very/long/\r  report.html"),
            "/Users/me/very/long/report.html"
        )

        // Monotonic revision invalidates in-flight submit when text is edited/pasted/cleared
        var state = OpenPathSubmitState()
        XCTAssertFalse(state.submitting)
        XCTAssertNil(state.error)

        let rev1 = state.beginSubmit()
        XCTAssertTrue(state.submitting)
        XCTAssertNil(state.error)

        // User edits text while rev1 is in flight -> submitting=false, error=nil, revision increments
        state.onTextEdited()
        XCTAssertFalse(state.submitting)
        XCTAssertNil(state.error)
        XCTAssertNotEqual(state.revision, rev1)

        // Stale completion or error from rev1 must be ignored
        XCTAssertFalse(state.finishSuccess(for: rev1))
        state.finishError(.notFound(message: "stale"), for: rev1)
        XCTAssertFalse(state.submitting)
        XCTAssertNil(state.error)

        // Fresh submit rev2 records error and clears on next edit
        let rev2 = state.beginSubmit()
        state.finishError(.badRequest(code: "is_directory", message: nil), for: rev2)
        XCTAssertFalse(state.submitting)
        XCTAssertEqual(state.error, .badRequest(code: "is_directory", message: nil))

        state.onTextEdited()
        XCTAssertNil(state.error)

        // Fresh submit rev3 completes cleanly once
        let rev3 = state.beginSubmit()
        XCTAssertTrue(state.finishSuccess(for: rev3))
        XCTAssertFalse(state.submitting)
        XCTAssertFalse(state.finishSuccess(for: rev3))

        // Error localization maps every error variant to a non-empty localized message (never raw key)
        let errors: [RemoteFileError] = [
            .unsupportedServer,
            .unauthorized(message: nil),
            .notFound(message: nil),
            .forbidden(code: "disabled", message: nil),
            .forbidden(code: "outside_allowed_roots", message: nil),
            .forbidden(code: "permission_denied", message: nil),
            .forbidden(code: nil, message: nil),
            .tooLarge(limit: 2_097_152, message: nil),
            .tooLarge(limit: nil, message: nil),
            .binary(message: nil),
            .badRequest(code: "is_directory", message: nil),
            .badRequest(code: "not_a_file", message: nil),
            .badRequest(code: "remote_host_rejected", message: nil),
            .badRequest(code: "missing_base_dir", message: nil),
            .badRequest(code: "invalid_path", message: nil),
            .network(message: "timeout"),
            .other(status: 500, code: nil, message: nil),
        ]
        for err in errors {
            let msg = RemoteFiles.localizedErrorMessage(err)
            XCTAssertFalse(msg.isEmpty)
            XCTAssertFalse(msg.hasPrefix("file_viewer_error_"), "Unresolved i18n key: \(msg)")
        }
    }

    func testApplyOpenPathTextReplacementInterceptsMultilinePasteAndLeavesSingleLineTypingNative() {
        // Normal single-line typing, backspace, spaces, CJK/IME commit, and single-line paste return nil
        XCTAssertNil(
            RemoteFiles.applyOpenPathTextReplacement(
                current: "/Users/me/",
                nsRange: NSRange(location: 10, length: 0),
                replacement: "a"
            )
        )
        XCTAssertNil(
            RemoteFiles.applyOpenPathTextReplacement(
                current: "/Users/me/方案",
                nsRange: NSRange(location: 12, length: 0),
                replacement: " "
            )
        )
        XCTAssertNil(
            RemoteFiles.applyOpenPathTextReplacement(
                current: "/Users/me/方案",
                nsRange: NSRange(location: 11, length: 1),
                replacement: ""
            )
        )
        XCTAssertNil(
            RemoteFiles.applyOpenPathTextReplacement(
                current: "",
                nsRange: NSRange(location: 0, length: 0),
                replacement: "/tmp/single-line.md"
            )
        )

        // Multi-line soft-wrapped POSIX path pasted into empty field joins without injecting spaces
        let posixEmpty = RemoteFiles.applyOpenPathTextReplacementWithCursor(
            current: "",
            nsRange: NSRange(location: 0, length: 0),
            replacement: "/Users/hiro/very/long/\n  path/report.html"
        )
        XCTAssertEqual(
            posixEmpty,
            OpenPathTextReplacement(
                text: "/Users/hiro/very/long/path/report.html",
                cursorUtf16Offset: "/Users/hiro/very/long/path/report.html".utf16.count
            )
        )
        XCTAssertEqual(
            RemoteFiles.applyOpenPathTextReplacement(
                current: "",
                nsRange: NSRange(location: 0, length: 0),
                replacement: "/Users/hiro/very/long/\n  path/report.html"
            ),
            "/Users/hiro/very/long/path/report.html"
        )

        // Multi-line Windows & TUI-boxed path with CRLF / CR pasted into empty field
        XCTAssertEqual(
            RemoteFiles.applyOpenPathTextReplacement(
                current: "",
                nsRange: NSRange(location: 0, length: 0),
                replacement: "│ D:\\online\\Octoterm\\out\\ │\r\n│ report.html             │"
            ),
            #"D:\online\Octoterm\out\report.html"#
        )
        XCTAssertEqual(
            RemoteFiles.applyOpenPathTextReplacement(
                current: "",
                nsRange: NSRange(location: 0, length: 0),
                replacement: "C:\\Users\\admin\\very\\\r  deep\\file.rs:42"
            ),
            #"C:\Users\admin\very\deep\file.rs:42"#
        )

        // Multi-line paste spliced into a partial range selection preserves prefix/suffix & computes UTF-16 caret
        let partial = RemoteFiles.applyOpenPathTextReplacementWithCursor(
            current: "查看 OLD:42",
            nsRange: NSRange(location: 3, length: 3),
            replacement: "/Users/me/我的文档/\n  方案 v2.md"
        )
        let expectedInserted = "/Users/me/我的文档/方案 v2.md"
        XCTAssertEqual(
            partial,
            OpenPathTextReplacement(
                text: "查看 \(expectedInserted):42",
                cursorUtf16Offset: "查看 ".utf16.count + expectedInserted.utf16.count
            )
        )

        // Bare Return key inputs ("\n", "\r", "\r\n") are recognized and never wipe selected path text
        XCTAssertTrue(RemoteFiles.isBareReturnReplacement("\n"))
        XCTAssertTrue(RemoteFiles.isBareReturnReplacement("\r"))
        XCTAssertTrue(RemoteFiles.isBareReturnReplacement("\r\n"))
        XCTAssertFalse(RemoteFiles.isBareReturnReplacement("/tmp/a.md\n"))
        XCTAssertFalse(RemoteFiles.isBareReturnReplacement(""))

        XCTAssertEqual(
            RemoteFiles.applyOpenPathTextReplacement(
                current: "/tmp/report.html",
                nsRange: NSRange(location: 0, length: 16),
                replacement: "\n"
            ),
            "/tmp/report.html"
        )
        XCTAssertEqual(
            RemoteFiles.applyOpenPathTextReplacement(
                current: "/tmp/report.html",
                nsRange: NSRange(location: 16, length: 0),
                replacement: "\r"
            ),
            "/tmp/report.html"
        )

        // Out-of-bounds or NSNotFound NSRange falls back gracefully without trapping
        XCTAssertEqual(
            RemoteFiles.applyOpenPathTextReplacement(
                current: "/tmp/",
                nsRange: NSRange(location: NSNotFound, length: 99),
                replacement: "sub/\n  doc.md"
            ),
            "/tmp/sub/doc.md"
        )
        XCTAssertEqual(
            RemoteFiles.applyOpenPathTextReplacement(
                current: "/tmp/",
                nsRange: NSRange(location: -4, length: 999),
                replacement: "/var/log/\n  app.log"
            ),
            "/var/log/app.log"
        )
    }
}
