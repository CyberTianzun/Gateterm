import Foundation

enum RemoteFileKind: String, Equatable, Hashable, Sendable, CaseIterable {
    case image
    case markdown
    case html
    case text
    case binary

    static func parse(_ raw: String?) -> RemoteFileKind {
        guard let trimmed = raw?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased(),
              let kind = RemoteFileKind(rawValue: trimmed) else {
            return .binary
        }
        return kind
    }
}

struct FileViewerRequest: Identifiable, Equatable, Hashable, Sendable {
    let rawPath: String
    let baseCwd: String?
    let baseFile: String?
    let lineStart: Int?
    let lineEnd: Int?

    var id: String {
        "\(rawPath)\u{0}\(baseCwd ?? "")\u{0}\(baseFile ?? "")\u{0}\(lineStart.map(String.init) ?? "")\u{0}\(lineEnd.map(String.init) ?? "")"
    }

    init(
        rawPath: String,
        baseCwd: String? = nil,
        baseFile: String? = nil,
        lineStart: Int? = nil,
        lineEnd: Int? = nil
    ) {
        self.rawPath = rawPath
        self.baseCwd = baseCwd.flatMap { $0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : $0 }
        self.baseFile = baseFile.flatMap { $0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : $0 }
        self.lineStart = lineStart
        self.lineEnd = lineEnd
    }

    static func fromTarget(
        rawLink: String,
        baseCwd: String? = nil,
        baseFile: String? = nil
    ) -> FileViewerRequest {
        let target = parseFileLinkTarget(raw: rawLink)
        return FileViewerRequest(
            rawPath: target.rawPath,
            baseCwd: baseCwd,
            baseFile: baseFile,
            lineStart: target.lineStart.map { Int($0) },
            lineEnd: target.lineEnd.map { Int($0) }
        )
    }
}

struct RemoteFileMeta: Equatable, Hashable, Sendable {
    let path: String
    let name: String
    let kind: RemoteFileKind
    let mime: String
    let size: Int64
    let modifiedAt: Int64?
    let previewable: Bool
    let reason: String?

    var isSvg: Bool {
        RemoteFiles.isSvgMime(mime) || RemoteFiles.isSvgPath(name)
    }
}

struct RemoteFileContent: Equatable, Sendable {
    let data: Data
    let mime: String
    let kind: RemoteFileKind
    let path: String?
}

struct RemoteFilePreviewTicket: Equatable, Hashable, Sendable {
    let ticket: String
    let entryUrl: String
    let path: String
    let name: String
    let kind: RemoteFileKind
    let expiresInSecs: Int64
}

enum RemoteFileError: Error, Equatable, Sendable {
    case unsupportedServer
    case unauthorized(message: String? = nil)
    case notFound(message: String? = nil)
    case forbidden(code: String? = nil, message: String? = nil)
    case tooLarge(limit: Int64? = nil, message: String? = nil)
    case binary(message: String? = nil)
    case badRequest(code: String? = nil, message: String? = nil)
    case network(message: String? = nil)
    case other(status: Int, code: String? = nil, message: String? = nil)

    static func classify(status: Int, contentType: String?, data: Data) -> RemoteFileError {
        classify(status: status, contentType: contentType, body: String(decoding: data, as: UTF8.self))
    }

    static func classify(status: Int, contentType: String?, body: String) -> RemoteFileError {
        let ctLower = contentType?.lowercased() ?? ""
        let parsed = parseJsonError(ctLower: ctLower, body: body)
        let code = parsed?.code
        let message = parsed?.message
        let limit = parsed?.limit

        if code == "binary" || status == 415 {
            return .binary(message: message)
        }
        if code == "too_large" || status == 413 {
            return .tooLarge(limit: limit, message: message)
        }
        if status == 401 || code == "unauthorized" {
            return .unauthorized(message: message)
        }
        if status == 403 || code == "disabled" || code == "outside_allowed_roots" || code == "permission_denied" {
            return .forbidden(code: code, message: message)
        }
        if status == 404 {
            if code == "not_found" {
                return .notFound(message: message)
            }
            // Older Gateterm servers return non-JSON 404 or SPA HTML fallback for /api/files/*.
            return .unsupportedServer
        }
        if status == 405 && code == nil {
            return .unsupportedServer
        }
        if status == 200 && ctLower.contains("text/html") {
            return .unsupportedServer
        }
        if status == 400 {
            return .badRequest(code: code, message: message)
        }
        return .other(status: status, code: code, message: message)
    }

    private struct ParsedJsonError {
        let code: String?
        let message: String?
        let limit: Int64?
    }

    private static func parseJsonError(ctLower: String, body: String) -> ParsedJsonError? {
        let trimmed = body.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        let looksJson = ctLower.contains("application/json")
            || ctLower.contains("+json")
            || trimmed.hasPrefix("{")
        guard looksJson, let obj = JSON(string: trimmed) else { return nil }

        let code = obj.nullableString("error")
            .flatMap { $0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : $0 }
        if code == nil && !ctLower.contains("json") {
            return nil
        }
        let message = obj.nullableString("message")
            .flatMap { $0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : $0 }
        let limit = obj.nullableInt64("limit").flatMap { $0 > 0 ? $0 : nil }
        return ParsedJsonError(code: code, message: message, limit: limit)
    }
}

enum PreviewNavDecision: Equatable, Sendable {
    /// Scoped same-origin preview resource (`{origin}/preview/{ticket}/...`): allow inside WebView.
    case allowInWebView
    /// Safe cross-origin `http(s)://` (no embedded credentials) or non-empty `mailto:` URL: open externally.
    case openExternal
    /// Same-origin non-preview endpoints, credentialed URLs, traversals, or unsafe schemes: reject completely.
    case reject
}

struct FileHistoryStack: Equatable, Sendable {
    private(set) var entries: [FileViewerRequest]

    init(entries: [FileViewerRequest] = []) {
        self.entries = entries
    }

    var current: FileViewerRequest? { entries.last }
    var count: Int { entries.count }
    var canGoBack: Bool { entries.count > 1 }
    var isEmpty: Bool { entries.isEmpty }

    mutating func push(_ request: FileViewerRequest) {
        entries.append(request)
    }

    mutating func pushFromMarkdownLink(
        rawLink: String,
        fromCanonicalPath: String,
        fallbackCwd: String? = nil
    ) {
        let effectiveCwd = fallbackCwd ?? current?.baseCwd
        push(
            FileViewerRequest.fromTarget(
                rawLink: rawLink,
                baseCwd: effectiveCwd,
                baseFile: fromCanonicalPath
            )
        )
    }

    @discardableResult
    mutating func pop() -> FileViewerRequest? {
        entries.popLast()
    }

    mutating func clear() {
        entries.removeAll()
    }

    static func of(_ initial: FileViewerRequest) -> FileHistoryStack {
        FileHistoryStack(entries: [initial])
    }
}

private struct ParsedHttpOrigin: Equatable {
    let scheme: String
    let host: String
    let port: Int
    let basePathPrefix: String
    let percentEncodedPath: String
}

private func hasAsciiControlChars(_ s: String) -> Bool {
    s.unicodeScalars.contains { $0.value <= 0x1F || $0.value == 0x7F }
}

private func isValidPreviewTicket(_ ticket: String) -> Bool {
    guard !ticket.isEmpty else { return false }
    return ticket.unicodeScalars.allSatisfy { scalar in
        let v = scalar.value
        return (0x30...0x39).contains(v) // 0-9
            || (0x41...0x5A).contains(v) // A-Z
            || (0x61...0x7A).contains(v) // a-z
            || v == 0x5F // _
            || v == 0x2D // -
    }
}

private func isSixDigitHexColor(_ color: String) -> Bool {
    let scalars = Array(color.unicodeScalars)
    guard scalars.count == 7, scalars[0] == "#" else { return false }
    return scalars[1...].allSatisfy { scalar in
        let v = scalar.value
        return (0x30...0x39).contains(v)
            || (0x41...0x46).contains(v)
            || (0x61...0x66).contains(v)
    }
}

private func substringBefore(_ s: String, delimiters: Set<Character>) -> String {
    if let idx = s.firstIndex(where: { delimiters.contains($0) }) {
        return String(s[..<idx])
    }
    return s
}

private func parseHttpUrl(_ raw: String) -> ParsedHttpOrigin? {
    guard !raw.isEmpty, !hasAsciiControlChars(raw) else { return nil }
    let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !trimmed.isEmpty else { return nil }
    let lower = trimmed.lowercased()
    guard lower.hasPrefix("http://") || lower.hasPrefix("https://") else { return nil }

    guard let schemeRange = trimmed.range(of: "://") else { return nil }
    let afterScheme = String(trimmed[schemeRange.upperBound...])
    let rawAuthority = substringBefore(afterScheme, delimiters: ["/", "?", "#"])
    guard !rawAuthority.isEmpty, !rawAuthority.contains("@"), !rawAuthority.contains("\\") else {
        return nil
    }

    guard let components = URLComponents(string: trimmed),
          components.url != nil,
          let scheme = components.scheme?.lowercased(),
          (scheme == "http" || scheme == "https"),
          components.user == nil,
          components.password == nil,
          components.percentEncodedUser == nil,
          components.percentEncodedPassword == nil,
          let rawHost = components.host,
          !rawHost.isEmpty else {
        return nil
    }

    var normalizedHost = rawHost.lowercased()
    if normalizedHost.hasPrefix("[") && normalizedHost.hasSuffix("]") {
        normalizedHost = String(normalizedHost.dropFirst().dropLast())
    }
    guard !normalizedHost.isEmpty else { return nil }

    let effectivePort: Int
    if let explicitPort = components.port {
        guard (1...65535).contains(explicitPort) else { return nil }
        effectivePort = explicitPort
    } else {
        effectivePort = (scheme == "https") ? 443 : 80
    }

    let encodedPath = components.percentEncodedPath
    var basePrefix = encodedPath
    while basePrefix.hasSuffix("/") {
        basePrefix.removeLast()
    }

    return ParsedHttpOrigin(
        scheme: scheme,
        host: normalizedHost,
        port: effectivePort,
        basePathPrefix: basePrefix,
        percentEncodedPath: encodedPath
    )
}

func isPreviewNavAllowed(url: String, origin: String, ticket: String) -> Bool {
    guard isValidPreviewTicket(ticket) else { return false }
    guard !url.isEmpty, !hasAsciiControlChars(url) else { return false }
    let trimmedUrl = url.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !trimmedUrl.isEmpty else { return false }

    guard let parsedOrigin = parseHttpUrl(origin),
          let parsedUrl = parseHttpUrl(trimmedUrl) else {
        return false
    }
    guard parsedUrl.scheme == parsedOrigin.scheme,
          parsedUrl.host == parsedOrigin.host,
          parsedUrl.port == parsedOrigin.port else {
        return false
    }

    // Inspect raw URL before any normalization could hide `..`, backslashes, `@`, or encoded separators.
    let rawBeforeQf = substringBefore(trimmedUrl, delimiters: ["?", "#"])
    let rawLower = rawBeforeQf.lowercased()
    if rawBeforeQf.contains("\\")
        || rawLower.contains("%2f")
        || rawLower.contains("%5c")
        || rawLower.contains("%00") {
        return false
    }
    guard let schemeRange = rawBeforeQf.range(of: "://") else { return false }
    let afterScheme = String(rawBeforeQf[schemeRange.upperBound...])
    guard let slashIdx = afterScheme.firstIndex(of: "/") else { return false }
    let rawAuthority = String(afterScheme[..<slashIdx])
    guard !rawAuthority.isEmpty, !rawAuthority.contains("@") else { return false }

    let rawPath = String(afterScheme[slashIdx...])
    let hasTraversal = rawPath.split(separator: "/", omittingEmptySubsequences: false).contains { seg in
        let segLower = seg.lowercased()
        return segLower == ".." || segLower == "%2e%2e" || segLower == ".%2e" || segLower == "%2e."
    }
    if hasTraversal {
        return false
    }

    let requiredPrefix = "\(parsedOrigin.basePathPrefix)/preview/\(ticket)/"
    return rawPath.hasPrefix(requiredPrefix)
        && rawPath.count > requiredPrefix.count
        && parsedUrl.percentEncodedPath.hasPrefix(requiredPrefix)
        && parsedUrl.percentEncodedPath.count > requiredPrefix.count
}

func classifyPreviewNavigation(url: String, origin: String, ticket: String) -> PreviewNavDecision {
    guard !url.isEmpty, !hasAsciiControlChars(url) else { return .reject }
    let trimmed = url.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !trimmed.isEmpty else { return .reject }

    if isPreviewNavAllowed(url: trimmed, origin: origin, ticket: ticket) {
        return .allowInWebView
    }

    let lower = trimmed.lowercased()
    if lower.hasPrefix("mailto:") {
        return (trimmed.count > "mailto:".count && URL(string: trimmed) != nil) ? .openExternal : .reject
    }

    guard lower.hasPrefix("http://") || lower.hasPrefix("https://") else {
        return .reject
    }
    guard let parsedUrl = parseHttpUrl(trimmed),
          let parsedOrigin = parseHttpUrl(origin) else {
        return .reject
    }
    if parsedUrl.scheme == parsedOrigin.scheme
        && parsedUrl.host == parsedOrigin.host
        && parsedUrl.port == parsedOrigin.port {
        // Never leak same-origin non-preview endpoints (e.g. /api/*, /, other tickets) externally.
        return .reject
    }
    return .openExternal
}

func isSameOriginUrl(_ url: String, origin: String) -> Bool {
    guard let parsedUrl = parseHttpUrl(url),
          let parsedOrigin = parseHttpUrl(origin) else {
        return false
    }
    return parsedUrl.scheme == parsedOrigin.scheme
        && parsedUrl.host == parsedOrigin.host
        && parsedUrl.port == parsedOrigin.port
}

func buildSvgSandboxHtml(svgData: Data, backgroundHex: String = "#111111") -> String {
    let safeBg = isSixDigitHexColor(backgroundHex) ? backgroundHex : "#111111"
    let base64 = svgData.base64EncodedString()
    return "<!DOCTYPE html><html><head>"
        + "<meta charset=\"utf-8\">"
        + "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0, maximum-scale=8.0, user-scalable=yes\">"
        + "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src data:; style-src 'unsafe-inline';\">"
        + "<style>"
        + "html,body{margin:0;padding:0;width:100%;height:100%;min-height:100vh;box-sizing:border-box;background:\(safeBg);display:flex;align-items:center;justify-content:center;}"
        + "img{max-width:100%;max-height:100%;padding:16px;box-sizing:border-box;object-fit:contain;display:block;}"
        + "</style></head><body>"
        + "<img alt=\"SVG\" src=\"data:image/svg+xml;base64,\(base64)\">"
        + "</body></html>"
}

struct OpenPathSubmitState: Equatable, Sendable {
    private(set) var submitting = false
    private(set) var error: RemoteFileError?
    private(set) var revision: UInt64 = 0

    mutating func onTextEdited() {
        revision &+= 1
        submitting = false
        error = nil
    }

    mutating func beginSubmit() -> UInt64 {
        revision &+= 1
        submitting = true
        error = nil
        return revision
    }

    mutating func finishSuccess(for submitRevision: UInt64) -> Bool {
        guard submitting, revision == submitRevision else { return false }
        revision &+= 1
        submitting = false
        error = nil
        return true
    }

    mutating func finishError(_ err: RemoteFileError, for submitRevision: UInt64) {
        guard submitting, revision == submitRevision else { return }
        submitting = false
        error = err
    }
}

struct OpenPathTextReplacement: Equatable, Sendable {
    let text: String
    let cursorUtf16Offset: Int
}

enum RemoteFiles {
    static func isSvgMime(_ mime: String?) -> Bool {
        let lower = mime?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() ?? ""
        return lower == "image/svg+xml" || lower.hasPrefix("image/svg+xml;")
    }

    static func isSvgPath(_ path: String?) -> Bool {
        guard let path else { return false }
        let clean = substringBefore(path, delimiters: ["?", "#"])
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .lowercased()
        return clean.hasSuffix(".svg")
    }

    static func looksLikeSvgData(_ data: Data) -> Bool {
        guard !data.isEmpty else { return false }
        let prefix = data.prefix(512)
        let raw = String(decoding: prefix, as: UTF8.self)
        let trimmedScalars = raw.unicodeScalars.drop(while: { scalar in
            let v = scalar.value
            return v == 0xFEFF || v == 0x20 || v == 0x09 || v == 0x0D || v == 0x0A
        })
        let trimmed = String(trimmedScalars).lowercased()
        return trimmed.hasPrefix("<svg") || (trimmed.hasPrefix("<?xml") && trimmed.contains("<svg"))
    }

    static func resolvePreviewEntryUrl(origin: String, entryUrl: String) -> String {
        var base = origin.trimmingCharacters(in: .whitespacesAndNewlines)
        while base.hasSuffix("/") {
            base.removeLast()
        }
        let suffix = entryUrl.trimmingCharacters(in: .whitespacesAndNewlines)
        return suffix.hasPrefix("/") ? "\(base)\(suffix)" : "\(base)/\(suffix)"
    }

    static func basename(of path: String) -> String {
        var clean = path.trimmingCharacters(in: .whitespacesAndNewlines)
        while clean.hasSuffix("/") || clean.hasSuffix("\\") {
            clean.removeLast()
        }
        guard !clean.isEmpty else { return path }
        if let idx = clean.lastIndex(where: { $0 == "/" || $0 == "\\" }) {
            let next = clean.index(after: idx)
            if next < clean.endIndex {
                return String(clean[next...])
            }
        }
        return clean
    }

    static func normalizeLineRange(lineStart: Int?, lineEnd: Int?, totalLines: Int) -> ClosedRange<Int>? {
        guard let lineStart, totalLines > 0 else { return nil }
        let start = min(max(lineStart, 1), totalLines)
        let end = min(max(lineEnd ?? start, start), totalLines)
        return start...end
    }

    static func formatByteSize(_ bytes: Int64) -> String {
        let clamped = max(Int64(0), bytes)
        if clamped < 1024 {
            return "\(clamped) B"
        }
        let kb = Double(clamped) / 1024.0
        if kb < 1024.0 {
            return String(format: "%.1f KiB", locale: Locale(identifier: "en_US_POSIX"), kb)
        }
        let mb = kb / 1024.0
        if mb < 1024.0 {
            return String(format: "%.1f MiB", locale: Locale(identifier: "en_US_POSIX"), mb)
        }
        return String(format: "%.2f GiB", locale: Locale(identifier: "en_US_POSIX"), mb / 1024.0)
    }

    /// Percent-decodes UTF-8 bytes without altering literal `+` signs.
    static func decodePercentPath(_ encoded: String) -> String {
        let bytes = Array(encoded.utf8)
        var out: [UInt8] = []
        out.reserveCapacity(bytes.count)
        var i = 0
        while i < bytes.count {
            if bytes[i] == 0x25, i + 2 < bytes.count,
               let hi = hexVal(bytes[i + 1]),
               let lo = hexVal(bytes[i + 2]) {
                out.append((hi << 4) | lo)
                i += 3
            } else {
                out.append(bytes[i])
                i += 1
            }
        }
        return String(decoding: out, as: UTF8.self)
    }

    static func splitTextLines(_ text: String) -> [String] {
        guard !text.isEmpty else { return [""] }
        let normalized = text
            .replacingOccurrences(of: "\r\n", with: "\n")
            .replacingOccurrences(of: "\r", with: "\n")
        var rawLines = normalized.split(separator: "\n", omittingEmptySubsequences: false).map(String.init)
        if rawLines.count > 1 && rawLines.last?.isEmpty == true {
            rawLines.removeLast()
        }
        return rawLines.map { $0.replacingOccurrences(of: "\t", with: "    ") }
    }

    static func visualLineWidth(_ line: String) -> Int {
        var width = 0
        for scalar in line.unicodeScalars {
            width += scalar.value > 0x7F ? 2 : 1
        }
        return width
    }

    static func headerValue(_ name: String, in headers: [AnyHashable: Any]) -> String? {
        for (key, value) in headers {
            if let keyStr = key as? String, keyStr.caseInsensitiveCompare(name) == .orderedSame {
                if let str = value as? String { return str }
                return String(describing: value)
            }
        }
        return nil
    }

    /// Filters terminal viewport selection text for Open Path prefill (non-blank and `count <= maxChars`).
    static func sanitizeViewportSelection(_ raw: String?, maxChars: Int = 2048) -> String? {
        guard maxChars > 0,
              let raw,
              !raw.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
              raw.count <= maxChars else {
            return nil
        }
        return raw
    }

    /// Normalizes pasted multi-line soft-wrapped path text while leaving single-line typing
    /// (including spaces and IME composition) untouched.
    static func normalizeOpenPathFieldInput(_ raw: String) -> String {
        guard raw.utf8.contains(where: { $0 == 0x0A || $0 == 0x0D }) else {
            return raw
        }
        return joinSoftWrappedPathInput(raw: raw)
    }

    static func isBareReturnReplacement(_ replacement: String) -> Bool {
        replacement == "\n" || replacement == "\r" || replacement == "\r\n"
    }

    /// Pure `UITextFieldDelegate` replacement helper: intercepts ONLY when `replacement`
    /// contains `\n` or `\r` (`0x0A` / `0x0D`), returning `nil` for normal single-line typing
    /// and IME composition so UIKit handles keystrokes, cursor movement, and marked text natively.
    static func applyOpenPathTextReplacement(
        current: String,
        nsRange: NSRange,
        replacement: String
    ) -> String? {
        applyOpenPathTextReplacementWithCursor(
            current: current,
            nsRange: nsRange,
            replacement: replacement
        )?.text
    }

    static func applyOpenPathTextReplacementWithCursor(
        current: String,
        nsRange: NSRange,
        replacement: String
    ) -> OpenPathTextReplacement? {
        guard replacement.utf8.contains(where: { $0 == 0x0A || $0 == 0x0D }) else {
            return nil
        }

        let utf16Count = current.utf16.count
        let clampedLocation = min(max(0, nsRange.location), utf16Count)
        let clampedLength = min(max(0, nsRange.length), utf16Count - clampedLocation)

        if isBareReturnReplacement(replacement) {
            return OpenPathTextReplacement(
                text: current,
                cursorUtf16Offset: clampedLocation + clampedLength
            )
        }

        let clampedNsRange = NSRange(location: clampedLocation, length: clampedLength)
        let range = Range(clampedNsRange, in: current) ?? (current.endIndex..<current.endIndex)

        let prefix = current[..<range.lowerBound]
        let suffix = current[range.upperBound...]
        let joined = joinSoftWrappedPathInput(raw: replacement)
        let updated = String(prefix) + joined + String(suffix)
        let cursorOffset = prefix.utf16.count + joined.utf16.count
        return OpenPathTextReplacement(text: updated, cursorUtf16Offset: cursorOffset)
    }

    static func localizedErrorMessage(_ error: RemoteFileError) -> String {
        switch error {
        case .unsupportedServer:
            return L.t("file_viewer_error_unsupported_server")
        case .unauthorized:
            return L.t("file_viewer_error_unauthorized")
        case .notFound:
            return L.t("file_viewer_error_not_found")
        case let .forbidden(code, _):
            switch code {
            case "disabled": return L.t("file_viewer_error_disabled")
            case "outside_allowed_roots": return L.t("file_viewer_error_outside_roots")
            case "permission_denied": return L.t("file_viewer_error_permission_denied")
            default: return L.t("file_viewer_error_forbidden")
            }
        case let .tooLarge(limit, _):
            if let limit, limit > 0 {
                return L.t("file_viewer_error_too_large_limit", formatByteSize(limit))
            }
            return L.t("file_viewer_error_too_large")
        case .binary:
            return L.t("file_viewer_error_binary")
        case let .badRequest(code, _):
            switch code {
            case "is_directory": return L.t("file_viewer_error_is_directory")
            case "not_a_file": return L.t("file_viewer_error_not_a_file")
            case "remote_host_rejected": return L.t("file_viewer_error_remote_host")
            case "missing_base_dir": return L.t("file_viewer_error_missing_base_dir")
            default: return L.t("file_viewer_error_invalid_path")
            }
        case .network, .other:
            return L.t("file_viewer_error_load_failed")
        }
    }

    private static func hexVal(_ byte: UInt8) -> UInt8? {
        switch byte {
        case 0x30...0x39: byte - 0x30
        case 0x61...0x66: byte - 0x61 + 10
        case 0x41...0x46: byte - 0x41 + 10
        default: nil
        }
    }
}

final class RemoteFilesClient: Sendable {
    static let defaultSession: URLSession = {
        let config = URLSessionConfiguration.default
        config.timeoutIntervalForRequest = 15
        config.timeoutIntervalForResource = 45
        return URLSession(configuration: config)
    }()

    static let shared = RemoteFilesClient()

    private let session: URLSession

    init(session: URLSession = RemoteFilesClient.defaultSession) {
        self.session = session
    }

    func resolveManualOpenPath(
        rawInput: String,
        serverOs: String,
        origin: String,
        token: String,
        baseCwd: String? = nil
    ) async throws -> FileViewerRequest {
        try Task.checkCancellation()
        let candidates = normalizeManualFileInput(raw: rawInput, serverOs: serverOs)
        guard !candidates.isEmpty else {
            throw RemoteFileError.badRequest(code: "invalid_path", message: nil)
        }

        let primaryRequest = makeManualRequest(target: candidates[0], baseCwd: baseCwd)
        try Task.checkCancellation()
        do {
            _ = try await fetchMeta(origin: origin, token: token, request: primaryRequest)
            try Task.checkCancellation()
            return primaryRequest
        } catch let primaryErr as RemoteFileError {
            guard case .notFound = primaryErr, candidates.count > 1 else {
                throw primaryErr
            }
            try Task.checkCancellation()
            let fallbackRequest = makeManualRequest(target: candidates[1], baseCwd: baseCwd)
            do {
                _ = try await fetchMeta(origin: origin, token: token, request: fallbackRequest)
                try Task.checkCancellation()
                return fallbackRequest
            } catch let fallbackErr as RemoteFileError {
                if case .notFound = fallbackErr {
                    throw primaryErr
                }
                throw fallbackErr
            }
        }
    }

    func fetchMeta(origin: String, token: String, request: FileViewerRequest) async throws -> RemoteFileMeta {
        let http = ServerHTTP(origin: origin, token: token, session: session)
        let response = try await perform(http: http, path: "/api/files/meta", query: queryItems(for: request), method: "GET", body: nil)
        guard (200..<300).contains(response.status) else {
            throw RemoteFileError.classify(status: response.status, contentType: response.contentType, data: response.data)
        }
        if response.contentType?.lowercased().contains("text/html") == true {
            throw RemoteFileError.unsupportedServer
        }
        return try parseMetaJson(response.data)
    }

    func fetchContent(origin: String, token: String, request: FileViewerRequest) async throws -> RemoteFileContent {
        let http = ServerHTTP(origin: origin, token: token, session: session)
        let response = try await perform(http: http, path: "/api/files/content", query: queryItems(for: request), method: "GET", body: nil)
        guard (200..<300).contains(response.status) else {
            throw RemoteFileError.classify(status: response.status, contentType: response.contentType, data: response.data)
        }
        let kindHeader = RemoteFiles.headerValue("X-Gateterm-File-Kind", in: response.headers)
        let mime = response.contentType ?? "application/octet-stream"
        if kindHeader == nil && mime.lowercased().hasPrefix("text/html") {
            // Older server SPA fallback served index.html instead of /api/files/content.
            throw RemoteFileError.unsupportedServer
        }
        let encodedPath = RemoteFiles.headerValue("X-Gateterm-File-Path", in: response.headers)
        let decodedPath = encodedPath.flatMap { $0.isEmpty ? nil : RemoteFiles.decodePercentPath($0) }
        return RemoteFileContent(
            data: response.data,
            mime: mime,
            kind: RemoteFileKind.parse(kindHeader),
            path: decodedPath
        )
    }

    func createPreview(origin: String, token: String, request: FileViewerRequest) async throws -> RemoteFilePreviewTicket {
        var payload: [String: Any] = ["path": request.rawPath]
        if let cwd = request.baseCwd, !cwd.isEmpty {
            payload["cwd"] = cwd
        }
        if let baseFile = request.baseFile, !baseFile.isEmpty {
            payload["base_file"] = baseFile
        }
        guard let body = try? JSONSerialization.data(withJSONObject: payload) else {
            throw RemoteFileError.badRequest(code: "invalid_path", message: "Invalid request payload")
        }
        let http = ServerHTTP(origin: origin, token: token, session: session)
        let response = try await perform(http: http, path: "/api/files/preview", query: [], method: "POST", body: body)
        guard (200..<300).contains(response.status) else {
            throw RemoteFileError.classify(status: response.status, contentType: response.contentType, data: response.data)
        }
        if response.contentType?.lowercased().contains("text/html") == true {
            throw RemoteFileError.unsupportedServer
        }
        return try parsePreviewJson(response.data)
    }

    private func makeManualRequest(target: FfiFileLinkTarget, baseCwd: String?) -> FileViewerRequest {
        FileViewerRequest(
            rawPath: target.rawPath,
            baseCwd: baseCwd,
            baseFile: nil,
            lineStart: target.lineStart.map { Int($0) },
            lineEnd: target.lineEnd.map { Int($0) }
        )
    }

    private func queryItems(for request: FileViewerRequest) -> [(String, String)] {
        var items = [("path", request.rawPath)]
        if let cwd = request.baseCwd, !cwd.isEmpty {
            items.append(("cwd", cwd))
        }
        if let baseFile = request.baseFile, !baseFile.isEmpty {
            items.append(("base_file", baseFile))
        }
        return items
    }

    private func perform(
        http: ServerHTTP,
        path: String,
        query: [(String, String)],
        method: String,
        body: Data?
    ) async throws -> (status: Int, contentType: String?, headers: [AnyHashable: Any], data: Data) {
        do {
            return try await http.requestDetailed(path, query: query, method: method, body: body)
        } catch is CancellationError {
            throw CancellationError()
        } catch let urlError as URLError where urlError.code == .cancelled {
            throw CancellationError()
        } catch let urlError as URLError where urlError.code == .badURL {
            throw RemoteFileError.badRequest(code: "invalid_path", message: "Invalid server URL")
        } catch let fileError as RemoteFileError {
            throw fileError
        } catch {
            throw RemoteFileError.network(message: error.localizedDescription)
        }
    }

    private func parseMetaJson(_ data: Data) throws -> RemoteFileMeta {
        guard let obj = JSON(data: data) else {
            throw RemoteFileError.unsupportedServer
        }
        let path = obj.string("path")
        let kindStr = obj.string("kind")
        guard !path.isEmpty, !kindStr.isEmpty else {
            throw RemoteFileError.unsupportedServer
        }
        let rawName = obj.string("name")
        let rawMime = obj.string("mime")
        let reason = obj.nullableString("reason")
            .flatMap { $0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : $0 }
        return RemoteFileMeta(
            path: path,
            name: rawName.isEmpty ? RemoteFiles.basename(of: path) : rawName,
            kind: RemoteFileKind.parse(kindStr),
            mime: rawMime.isEmpty ? "application/octet-stream" : rawMime,
            size: max(Int64(0), obj.int64("size", default: 0)),
            modifiedAt: obj.nullableInt64("modified_at"),
            previewable: obj.bool("previewable", default: false),
            reason: reason
        )
    }

    private func parsePreviewJson(_ data: Data) throws -> RemoteFilePreviewTicket {
        guard let obj = JSON(data: data) else {
            throw RemoteFileError.unsupportedServer
        }
        let ticket = obj.string("ticket")
        let entryUrl = obj.string("entry_url")
        let path = obj.string("path")
        guard !ticket.isEmpty, !entryUrl.isEmpty, !path.isEmpty else {
            throw RemoteFileError.unsupportedServer
        }
        let rawName = obj.string("name")
        let rawKind = obj.string("kind")
        return RemoteFilePreviewTicket(
            ticket: ticket,
            entryUrl: entryUrl,
            path: path,
            name: rawName.isEmpty ? RemoteFiles.basename(of: path) : rawName,
            kind: RemoteFileKind.parse(rawKind.isEmpty ? "html" : rawKind),
            expiresInSecs: max(Int64(1), obj.int64("expires_in_secs", default: 600))
        )
    }
}
