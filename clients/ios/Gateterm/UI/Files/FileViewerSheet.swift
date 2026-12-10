import Foundation
import SwiftUI
import UIKit
import WebKit

private let fvCopyPathFeedbackMs: UInt64 = 1500
private let fvMaxImageDimPx = 4096
private let fvMinZoom: CGFloat = 1.0
private let fvMaxZoom: CGFloat = 8.0
private let fvDoubleTapZoom: CGFloat = 2.5

private enum ViewerLoadState {
    case loading(FileViewerRequest)
    case rasterImage(meta: RemoteFileMeta, image: UIImage)
    case unsupportedImageFormat(meta: RemoteFileMeta)
    case svgImage(meta: RemoteFileMeta, data: Data)
    case markdown(meta: RemoteFileMeta, text: String)
    case textCode(meta: RemoteFileMeta, lines: [String], widestCols: Int, lineStart: Int?, lineEnd: Int?)
    case html(meta: RemoteFileMeta, ticket: RemoteFilePreviewTicket, fullUrl: URL)
    case unsupported(meta: RemoteFileMeta)
    case error(error: RemoteFileError, request: FileViewerRequest)

    var meta: RemoteFileMeta? {
        switch self {
        case let .rasterImage(meta, _),
             let .unsupportedImageFormat(meta),
             let .svgImage(meta, _),
             let .markdown(meta, _),
             let .textCode(meta, _, _, _, _),
             let .html(meta, _, _),
             let .unsupported(meta):
            return meta
        case .loading, .error:
            return nil
        }
    }

    var isLoading: Bool {
        if case .loading = self { return true }
        return false
    }
}

struct FileViewerSheet: View {
    let request: FileViewerRequest
    let origin: String
    let token: String
    let palette: UiPalette
    let onDismiss: @MainActor () -> Void
    var client: RemoteFilesClient = .shared

    @State private var history: FileHistoryStack
    @State private var refreshNonce = 0
    @State private var loadState: ViewerLoadState
    @State private var pathCopied = false
    @State private var copyResetTask: Task<Void, Never>?

    init(
        request: FileViewerRequest,
        origin: String,
        token: String,
        palette: UiPalette,
        onDismiss: @escaping @MainActor () -> Void,
        client: RemoteFilesClient = .shared
    ) {
        self.request = request
        self.origin = origin
        self.token = token
        self.palette = palette
        self.onDismiss = onDismiss
        self.client = client
        _history = State(initialValue: FileHistoryStack.of(request))
        _loadState = State(initialValue: .loading(request))
    }

    private var currentRequest: FileViewerRequest {
        history.current ?? request
    }

    private var loadTaskId: String {
        "\(currentRequest.id)\u{1}\(origin)\u{1}\(token)\u{1}\(refreshNonce)"
    }

    var body: some View {
        let loadedMeta = loadState.meta
        let fileName: String = {
            if let name = loadedMeta?.name, !name.isEmpty { return name }
            return RemoteFiles.basename(of: currentRequest.rawPath)
        }()
        let fullPath: String = {
            if let path = loadedMeta?.path, !path.isEmpty { return path }
            return currentRequest.rawPath
        }()
        let kindLabel = loadedMeta.map { kindLabelFor($0.kind) }

        VStack(spacing: 0) {
            // Header bar: Back (if stack > 1), filename + kind badge, Refresh, Close
            HStack(spacing: 6) {
                if history.canGoBack {
                    Button {
                        handleBack()
                    } label: {
                        Image(systemName: "chevron.backward")
                            .font(.system(size: 16, weight: .semibold))
                            .foregroundStyle(Color(rgb: palette.foreground))
                            .frame(width: 36, height: 36)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(L.t("file_viewer_back"))
                }

                HStack(spacing: 8) {
                    Text(fileName)
                        .font(.system(size: 14, weight: .semibold, design: .monospaced))
                        .foregroundStyle(Color(rgb: palette.foreground))
                        .lineLimit(1)
                        .truncationMode(.middle)
                    if let kindLabel {
                        Text(kindLabel)
                            .font(.system(size: 11, design: .monospaced))
                            .foregroundStyle(Color(rgb: palette.accent))
                            .lineLimit(1)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(Color(rgb: palette.panel2), in: RoundedRectangle(cornerRadius: 4))
                            .overlay(
                                RoundedRectangle(cornerRadius: 4)
                                    .stroke(Color(rgb: palette.line), lineWidth: 1)
                            )
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.leading, history.canGoBack ? 0 : 12)

                Button {
                    refreshNonce += 1
                } label: {
                    Image(systemName: "arrow.clockwise")
                        .font(.system(size: 15, weight: .medium))
                        .foregroundStyle(Color(rgb: loadState.isLoading ? palette.dim : palette.foreground))
                        .frame(width: 36, height: 36)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .disabled(loadState.isLoading)
                .accessibilityLabel(L.t("file_viewer_refresh"))

                Button {
                    handleClose()
                } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(Color(rgb: palette.foreground))
                        .frame(width: 36, height: 36)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel(L.t("file_viewer_close"))
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 6)
            .background(Color(rgb: palette.panel).ignoresSafeArea(edges: .top))

            // Full remote path sub-bar (tap to copy)
            Button {
                UIPasteboard.general.string = fullPath
                pathCopied = true
                copyResetTask?.cancel()
                copyResetTask = Task { @MainActor in
                    try? await Task.sleep(for: .milliseconds(fvCopyPathFeedbackMs))
                    guard !Task.isCancelled else { return }
                    pathCopied = false
                }
            } label: {
                HStack(spacing: 8) {
                    Text(fullPath)
                        .font(.system(size: 11.5, design: .monospaced))
                        .foregroundStyle(Color(rgb: palette.dim))
                        .lineLimit(1)
                        .truncationMode(.middle)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    if pathCopied {
                        Text(L.t("file_viewer_path_copied"))
                            .font(.system(size: 11, design: .monospaced))
                            .foregroundStyle(Color(rgb: palette.accent))
                    }
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 6)
                .background(Color(rgb: palette.panel))
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel(L.t("file_viewer_copy_path"))
            .accessibilityValue(fullPath)

            Rectangle()
                .fill(Color(rgb: palette.line))
                .frame(height: 1)

            // Main viewer body
            ZStack {
                Color(rgb: palette.background)
                    .ignoresSafeArea(edges: .bottom)
                viewerBody
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .background(Color(rgb: palette.background).ignoresSafeArea())
        .foregroundStyle(Color(rgb: palette.foreground))
        .tint(Color(rgb: palette.accent))
        .environment(\.colorScheme, palette.light ? .light : .dark)
        .onChange(of: request) { _, next in
            history = FileHistoryStack.of(next)
            refreshNonce = 0
        }
        .onDisappear {
            copyResetTask?.cancel()
            copyResetTask = nil
        }
        .task(id: loadTaskId) {
            await loadCurrentFile()
        }
    }

    @ViewBuilder
    private var viewerBody: some View {
        switch loadState {
        case .loading:
            LoadingViewerBody(palette: palette)
        case let .rasterImage(meta, image):
            RasterImageViewerBody(
                image: image,
                accessibilityLabel: meta.name,
                palette: palette
            )
            .id("\(meta.path)|\(refreshNonce)")
        case let .unsupportedImageFormat(meta):
            UnsupportedMetaBody(
                meta: meta,
                message: L.t("file_viewer_error_image_decode"),
                palette: palette
            )
        case let .svgImage(meta, data):
            SvgSandboxWebView(
                svgData: data,
                backgroundHex: String(format: "#%06x", palette.background & 0xFFFFFF),
                backgroundRgb: palette.background
            )
            .id("\(meta.path)|\(refreshNonce)")
        case let .markdown(meta, text):
            MarkdownViewerBody(
                meta: meta,
                text: text,
                origin: origin,
                token: token,
                baseCwd: currentRequest.baseCwd,
                refreshNonce: refreshNonce,
                palette: palette,
                client: client,
                onOpenFile: { nextReq in
                    let resolved = FileViewerRequest(
                        rawPath: nextReq.rawPath,
                        baseCwd: nextReq.baseCwd ?? currentRequest.baseCwd,
                        baseFile: nextReq.baseFile ?? meta.path,
                        lineStart: nextReq.lineStart,
                        lineEnd: nextReq.lineEnd
                    )
                    history.push(resolved)
                }
            )
            .id("\(meta.path)|\(refreshNonce)")
        case let .textCode(meta, lines, widestCols, lineStart, lineEnd):
            TextCodeViewerBody(
                path: meta.path,
                lines: lines,
                widestCols: widestCols,
                lineStart: lineStart,
                lineEnd: lineEnd,
                palette: palette
            )
        case let .html(_, ticket, fullUrl):
            HtmlPreviewWebView(
                url: fullUrl,
                origin: origin,
                ticket: ticket.ticket,
                backgroundRgb: palette.background
            )
            .id(ticket.ticket)
        case let .unsupported(meta):
            let message = meta.reason == "too_large"
                ? L.t("file_viewer_error_too_large")
                : L.t("file_viewer_error_binary")
            UnsupportedMetaBody(meta: meta, message: message, palette: palette)
        case let .error(error, failedRequest):
            ErrorViewerBody(
                error: error,
                path: failedRequest.rawPath,
                palette: palette,
                onRetry: { refreshNonce += 1 }
            )
        }
    }

    @MainActor
    private func handleClose() {
        history.clear()
        onDismiss()
    }

    @MainActor
    private func handleBack() {
        if history.canGoBack {
            _ = history.pop()
        } else {
            handleClose()
        }
    }

    @MainActor
    private func loadCurrentFile() async {
        let req = currentRequest
        loadState = .loading(req)
        do {
            let meta = try await client.fetchMeta(origin: origin, token: token, request: req)
            guard !Task.isCancelled else { return }
            if !meta.previewable || meta.kind == .binary {
                loadState = .unsupported(meta: meta)
                return
            }
            switch meta.kind {
            case .html:
                // Always mint a fresh ticket (including on Refresh) so expired preview URLs are never reused.
                let preview = try await client.createPreview(origin: origin, token: token, request: req)
                guard !Task.isCancelled else { return }
                let fullUrlStr = RemoteFiles.resolvePreviewEntryUrl(origin: origin, entryUrl: preview.entryUrl)
                guard isPreviewNavAllowed(url: fullUrlStr, origin: origin, ticket: preview.ticket),
                      let fullUrl = URL(string: fullUrlStr) else {
                    loadState = .error(error: .unsupportedServer, request: req)
                    return
                }
                loadState = .html(meta: meta, ticket: preview, fullUrl: fullUrl)
            case .image:
                let content = try await client.fetchContent(origin: origin, token: token, request: req)
                guard !Task.isCancelled else { return }
                if meta.isSvg || RemoteFiles.isSvgMime(content.mime) || RemoteFiles.looksLikeSvgData(content.data) {
                    loadState = .svgImage(meta: meta, data: content.data)
                } else {
                    let image = await Task.detached(priority: .userInitiated) {
                        decodeDownsampledImage(data: content.data, maxPixelDimension: fvMaxImageDimPx)
                    }.value
                    guard !Task.isCancelled else { return }
                    if let image {
                        loadState = .rasterImage(meta: meta, image: image)
                    } else {
                        loadState = .unsupportedImageFormat(meta: meta)
                    }
                }
            case .markdown:
                let content = try await client.fetchContent(origin: origin, token: token, request: req)
                guard !Task.isCancelled else { return }
                let text = String(decoding: content.data, as: UTF8.self)
                loadState = .markdown(meta: meta, text: text)
            case .text:
                let content = try await client.fetchContent(origin: origin, token: token, request: req)
                guard !Task.isCancelled else { return }
                let (lines, widestCols) = await Task.detached(priority: .userInitiated) {
                    let split = RemoteFiles.splitTextLines(String(decoding: content.data, as: UTF8.self))
                    let maxCols = min(512, split.reduce(0) { max($0, RemoteFiles.visualLineWidth($1)) })
                    return (split, maxCols)
                }.value
                guard !Task.isCancelled else { return }
                loadState = .textCode(
                    meta: meta,
                    lines: lines,
                    widestCols: widestCols,
                    lineStart: req.lineStart,
                    lineEnd: req.lineEnd
                )
            case .binary:
                loadState = .unsupported(meta: meta)
            }
        } catch is CancellationError {
            return
        } catch let err as RemoteFileError {
            guard !Task.isCancelled else { return }
            loadState = .error(error: err, request: req)
        } catch {
            guard !Task.isCancelled else { return }
            loadState = .error(error: .network(message: error.localizedDescription), request: req)
        }
    }
}

private func kindLabelFor(_ kind: RemoteFileKind) -> String {
    switch kind {
    case .image: L.t("file_viewer_kind_image")
    case .markdown: L.t("file_viewer_kind_markdown")
    case .html: L.t("file_viewer_kind_html")
    case .text: L.t("file_viewer_kind_text")
    case .binary: L.t("file_viewer_kind_binary")
    }
}

private func errorMessageFor(_ error: RemoteFileError) -> String {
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
            return L.t("file_viewer_error_too_large_limit", RemoteFiles.formatByteSize(limit))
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

private struct LoadingViewerBody: View {
    let palette: UiPalette

    var body: some View {
        VStack(spacing: 12) {
            ProgressView()
                .tint(Color(rgb: palette.accent))
            Text(L.t("file_viewer_loading"))
                .font(.system(size: 13, design: .monospaced))
                .foregroundStyle(Color(rgb: palette.dim))
        }
        .padding(24)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

@MainActor
private final class ZoomControlHandle {
    weak var scrollView: ZoomableImageScrollView?

    nonisolated init() {}

    func zoomIn() {
        scrollView?.stepZoom(factor: 1.4)
    }

    func zoomOut() {
        scrollView?.stepZoom(factor: 1.0 / 1.4)
    }

    func reset() {
        scrollView?.resetZoom()
    }
}

private final class ZoomableImageScrollView: UIScrollView, UIScrollViewDelegate {
    let imageView = UIImageView()
    var onZoomChange: (@MainActor (CGFloat) -> Void)?
    private var lastBoundsSize: CGSize = .zero

    override init(frame: CGRect) {
        super.init(frame: frame)
        delegate = self
        minimumZoomScale = fvMinZoom
        maximumZoomScale = fvMaxZoom
        bouncesZoom = true
        showsHorizontalScrollIndicator = false
        showsVerticalScrollIndicator = false
        decelerationRate = .fast
        contentInsetAdjustmentBehavior = .never

        imageView.contentMode = .scaleAspectFit
        imageView.isUserInteractionEnabled = false
        addSubview(imageView)

        let doubleTap = UITapGestureRecognizer(target: self, action: #selector(handleDoubleTap(_:)))
        doubleTap.numberOfTapsRequired = 2
        addGestureRecognizer(doubleTap)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError() }

    func setImage(_ image: UIImage) {
        guard imageView.image !== image else { return }
        setZoomScale(minimumZoomScale, animated: false)
        imageView.image = image
        layoutImageToFitBounds()
    }

    func stepZoom(factor: CGFloat) {
        let next = min(fvMaxZoom, max(fvMinZoom, zoomScale * factor))
        setZoomScale(next, animated: true)
    }

    func resetZoom() {
        setZoomScale(minimumZoomScale, animated: true)
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        if bounds.size != lastBoundsSize, bounds.width > 0, bounds.height > 0 {
            lastBoundsSize = bounds.size
            layoutImageToFitBounds()
        }
        centerImageView()
    }

    private func layoutImageToFitBounds() {
        guard bounds.width > 0, bounds.height > 0 else { return }
        if zoomScale != minimumZoomScale {
            setZoomScale(minimumZoomScale, animated: false)
        }
        imageView.transform = .identity
        imageView.frame = CGRect(origin: .zero, size: bounds.size)
        contentSize = bounds.size
        contentOffset = .zero
        centerImageView()
    }

    private func centerImageView() {
        let offsetX = max(0, (bounds.width - contentSize.width) * 0.5)
        let offsetY = max(0, (bounds.height - contentSize.height) * 0.5)
        imageView.center = CGPoint(
            x: contentSize.width * 0.5 + offsetX,
            y: contentSize.height * 0.5 + offsetY
        )
    }

    func viewForZooming(in scrollView: UIScrollView) -> UIView? {
        imageView
    }

    func scrollViewDidZoom(_ scrollView: UIScrollView) {
        centerImageView()
        let nextScale = scrollView.zoomScale
        Task { @MainActor [weak self] in
            self?.onZoomChange?(nextScale)
        }
    }

    @objc private func handleDoubleTap(_ gesture: UITapGestureRecognizer) {
        if zoomScale > minimumZoomScale + 0.05 {
            setZoomScale(minimumZoomScale, animated: true)
        } else {
            let location = gesture.location(in: imageView)
            let targetScale = min(maximumZoomScale, fvDoubleTapZoom)
            let width = bounds.width / targetScale
            let height = bounds.height / targetScale
            let rect = CGRect(
                x: location.x - width * 0.5,
                y: location.y - height * 0.5,
                width: width,
                height: height
            )
            zoom(to: rect, animated: true)
        }
    }
}

private struct ZoomableImageRepresentable: UIViewRepresentable {
    let image: UIImage
    let backgroundRgb: Int
    let handle: ZoomControlHandle
    let onZoomChange: @MainActor (CGFloat) -> Void

    func makeUIView(context: Context) -> ZoomableImageScrollView {
        let view = ZoomableImageScrollView(frame: .zero)
        view.backgroundColor = UIColor(rgb: backgroundRgb)
        view.onZoomChange = onZoomChange
        view.setImage(image)
        handle.scrollView = view
        return view
    }

    func updateUIView(_ view: ZoomableImageScrollView, context: Context) {
        view.backgroundColor = UIColor(rgb: backgroundRgb)
        view.onZoomChange = onZoomChange
        view.setImage(image)
        handle.scrollView = view
    }
}

private struct RasterImageViewerBody: View {
    let image: UIImage
    let accessibilityLabel: String
    let palette: UiPalette

    @State private var handle = ZoomControlHandle()
    @State private var scale: CGFloat = fvMinZoom

    var body: some View {
        ZStack(alignment: .bottom) {
            ZoomableImageRepresentable(
                image: image,
                backgroundRgb: palette.background,
                handle: handle,
                onZoomChange: { scale = $0 }
            )
            .accessibilityLabel(accessibilityLabel)

            // Compact bottom zoom controls
            HStack(spacing: 6) {
                zoomPill(
                    label: "−",
                    accessibilityLabel: L.t("file_viewer_zoom_out"),
                    action: { handle.zoomOut() }
                )
                zoomPill(
                    label: scale <= fvMinZoom + 0.01
                        ? L.t("file_viewer_zoom_reset")
                        : "\(Int((scale * 100).rounded()))%",
                    accessibilityLabel: L.t("file_viewer_zoom_reset"),
                    action: { handle.reset() }
                )
                zoomPill(
                    label: "+",
                    accessibilityLabel: L.t("file_viewer_zoom_in"),
                    action: { handle.zoomIn() }
                )
            }
            .padding(.horizontal, 6)
            .padding(.vertical, 4)
            .background(Color(rgb: palette.panel).opacity(0.92), in: RoundedRectangle(cornerRadius: 8))
            .overlay(
                RoundedRectangle(cornerRadius: 8)
                    .stroke(Color(rgb: palette.line), lineWidth: 1)
            )
            .padding(.bottom, 16)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    @MainActor
    private func zoomPill(
        label: String,
        accessibilityLabel: String,
        action: @escaping @MainActor () -> Void
    ) -> some View {
        Button {
            action()
        } label: {
            Text(label)
                .font(.system(size: 12, design: .monospaced))
                .foregroundStyle(Color(rgb: palette.foreground))
                .padding(.horizontal, 10)
                .padding(.vertical, 4)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(accessibilityLabel)
    }
}

private struct SvgSandboxWebView: UIViewRepresentable {
    let svgData: Data
    let backgroundHex: String
    let backgroundRgb: Int

    func makeCoordinator() -> Coordinator {
        Coordinator()
    }

    func makeUIView(context: Context) -> WKWebView {
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        config.defaultWebpagePreferences.allowsContentJavaScript = false
        config.preferences.javaScriptCanOpenWindowsAutomatically = false

        let webView = WKWebView(frame: .zero, configuration: config)
        webView.isOpaque = false
        webView.backgroundColor = UIColor(rgb: backgroundRgb)
        webView.scrollView.backgroundColor = UIColor(rgb: backgroundRgb)
        webView.navigationDelegate = context.coordinator
        webView.uiDelegate = context.coordinator

        context.coordinator.loadIfNeeded(svgData: svgData, backgroundHex: backgroundHex, into: webView)
        return webView
    }

    func updateUIView(_ webView: WKWebView, context: Context) {
        webView.backgroundColor = UIColor(rgb: backgroundRgb)
        webView.scrollView.backgroundColor = UIColor(rgb: backgroundRgb)
        context.coordinator.loadIfNeeded(svgData: svgData, backgroundHex: backgroundHex, into: webView)
    }

    static func dismantleUIView(_ webView: WKWebView, coordinator: Coordinator) {
        webView.stopLoading()
        webView.navigationDelegate = nil
        webView.uiDelegate = nil
        webView.loadHTMLString("", baseURL: nil)
    }

    @MainActor
    final class Coordinator: NSObject, WKNavigationDelegate, WKUIDelegate {
        private var loadedData: Data?
        private var loadedBackgroundHex: String?
        private var initialLoadPermitted = false

        nonisolated override init() {
            super.init()
        }

        func loadIfNeeded(svgData: Data, backgroundHex: String, into webView: WKWebView) {
            guard loadedData != svgData || loadedBackgroundHex != backgroundHex else { return }
            loadedData = svgData
            loadedBackgroundHex = backgroundHex
            let html = buildSvgSandboxHtml(svgData: svgData, backgroundHex: backgroundHex)
            initialLoadPermitted = true
            webView.loadHTMLString(html, baseURL: nil)
        }

        func webView(
            _ webView: WKWebView,
            decidePolicyFor navigationAction: WKNavigationAction,
            decisionHandler: @escaping (WKNavigationActionPolicy) -> Void
        ) {
            let urlStr = navigationAction.request.url?.absoluteString
            let allowInitial = initialLoadPermitted
                && navigationAction.navigationType == .other
                && (urlStr == nil || urlStr == "about:blank")
            if allowInitial {
                initialLoadPermitted = false
                decisionHandler(.allow)
            } else {
                decisionHandler(.cancel)
            }
        }

        func webView(
            _ webView: WKWebView,
            createWebViewWith configuration: WKWebViewConfiguration,
            for navigationAction: WKNavigationAction,
            windowFeatures: WKWindowFeatures
        ) -> WKWebView? {
            // Never allow popups or target="_blank" from the SVG sandbox.
            nil
        }
    }
}

private struct HtmlPreviewWebView: UIViewRepresentable {
    let url: URL
    let origin: String
    let ticket: String
    let backgroundRgb: Int

    func makeCoordinator() -> Coordinator {
        Coordinator()
    }

    func makeUIView(context: Context) -> WKWebView {
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        config.defaultWebpagePreferences.allowsContentJavaScript = true
        config.preferences.javaScriptCanOpenWindowsAutomatically = false

        let webView = WKWebView(frame: .zero, configuration: config)
        webView.backgroundColor = UIColor(rgb: backgroundRgb)
        webView.scrollView.backgroundColor = UIColor(rgb: backgroundRgb)
        webView.navigationDelegate = context.coordinator
        webView.uiDelegate = context.coordinator

        context.coordinator.origin = origin
        context.coordinator.ticket = ticket
        context.coordinator.loadedUrl = url
        // Never attach Bearer Authorization headers to preview WebView requests.
        webView.load(URLRequest(url: url))
        return webView
    }

    func updateUIView(_ webView: WKWebView, context: Context) {
        context.coordinator.origin = origin
        context.coordinator.ticket = ticket
        webView.backgroundColor = UIColor(rgb: backgroundRgb)
        webView.scrollView.backgroundColor = UIColor(rgb: backgroundRgb)
        if context.coordinator.loadedUrl != url {
            context.coordinator.loadedUrl = url
            webView.load(URLRequest(url: url))
        }
    }

    static func dismantleUIView(_ webView: WKWebView, coordinator: Coordinator) {
        webView.stopLoading()
        webView.navigationDelegate = nil
        webView.uiDelegate = nil
        webView.loadHTMLString("", baseURL: nil)
    }

    @MainActor
    final class Coordinator: NSObject, WKNavigationDelegate, WKUIDelegate {
        var origin: String = ""
        var ticket: String = ""
        var loadedUrl: URL?

        nonisolated override init() {
            super.init()
        }

        func webView(
            _ webView: WKWebView,
            decidePolicyFor navigationAction: WKNavigationAction,
            decisionHandler: @escaping (WKNavigationActionPolicy) -> Void
        ) {
            let targetStr = navigationAction.request.url?.absoluteString ?? ""
            switch classifyPreviewNavigation(url: targetStr, origin: origin, ticket: ticket) {
            case .allowInWebView:
                decisionHandler(.allow)
            case .openExternal:
                if navigationAction.targetFrame?.isMainFrame != false,
                   let externalUrl = URL(string: targetStr) {
                    UIApplication.shared.open(externalUrl)
                }
                decisionHandler(.cancel)
            case .reject:
                decisionHandler(.cancel)
            }
        }

        func webView(
            _ webView: WKWebView,
            createWebViewWith configuration: WKWebViewConfiguration,
            for navigationAction: WKNavigationAction,
            windowFeatures: WKWindowFeatures
        ) -> WKWebView? {
            let targetStr = navigationAction.request.url?.absoluteString ?? ""
            switch classifyPreviewNavigation(url: targetStr, origin: origin, ticket: ticket) {
            case .allowInWebView:
                if let targetUrl = navigationAction.request.url {
                    webView.load(URLRequest(url: targetUrl))
                }
            case .openExternal:
                if let externalUrl = URL(string: targetStr) {
                    UIApplication.shared.open(externalUrl)
                }
            case .reject:
                break
            }
            return nil
        }
    }
}

private struct MarkdownViewerBody: View {
    let meta: RemoteFileMeta
    let text: String
    let origin: String
    let token: String
    let baseCwd: String?
    let refreshNonce: Int
    let palette: UiPalette
    let client: RemoteFilesClient
    let onOpenFile: @MainActor (FileViewerRequest) -> Void

    var body: some View {
        let metaPath = meta.path
        let originCopy = origin
        let tokenCopy = token
        let cwdCopy = baseCwd
        let clientRef = client
        ScrollView {
            ChatMarkdownView(
                text: text,
                palette: palette,
                baseCwd: baseCwd,
                baseFile: metaPath,
                imageScope: originCopy,
                refreshNonce: refreshNonce,
                onOpenFile: onOpenFile,
                loadLocalImage: { rawPath in
                    try? await clientRef.fetchContent(
                        origin: originCopy,
                        token: tokenCopy,
                        request: FileViewerRequest(
                            rawPath: rawPath,
                            baseCwd: cwdCopy,
                            baseFile: metaPath
                        )
                    ).data
                }
            )
            .padding(.horizontal, 16)
            .padding(.vertical, 14)
            .frame(maxWidth: 820, alignment: .leading)
            .frame(maxWidth: .infinity)
        }
    }
}

private struct TextCodeViewerBody: View {
    let path: String
    let lines: [String]
    let widestCols: Int
    let lineStart: Int?
    let lineEnd: Int?
    let palette: UiPalette

    private static let charWidth: CGFloat = {
        let font = UIFont.monospacedSystemFont(ofSize: 12.5, weight: .regular)
        return max(7.0, ("M" as NSString).size(withAttributes: [.font: font]).width)
    }()

    var body: some View {
        let highlightRange = RemoteFiles.normalizeLineRange(
            lineStart: lineStart,
            lineEnd: lineEnd,
            totalLines: lines.count
        )
        let gutterDigits = max(3, String(max(1, lines.count)).count)
        let gutterWidth = CGFloat(gutterDigits) * Self.charWidth + 20
        let contentNaturalWidth = min(4000, gutterWidth + CGFloat(widestCols) * Self.charWidth + 36)
        let highlightBg = Color(rgb: palette.accent).opacity(0.20)
        let gutterBg = Color(rgb: palette.panel)
        let fg = Color(rgb: palette.foreground)
        let dim = Color(rgb: palette.dim)
        let accent = Color(rgb: palette.accent)
        let scrollTaskId = "\(path)|\(lines.count)|\(highlightRange?.lowerBound ?? 0)|\(highlightRange?.upperBound ?? 0)"

        GeometryReader { geo in
            let rowWidth = max(geo.size.width, contentNaturalWidth)
            ScrollView(.horizontal, showsIndicators: true) {
                ScrollViewReader { proxy in
                    ScrollView(.vertical, showsIndicators: true) {
                        LazyVStack(alignment: .leading, spacing: 0) {
                            if !lines.isEmpty {
                                ForEach(1...lines.count, id: \.self) { lineNo in
                                    let line = lines[lineNo - 1]
                                    let isHighlighted = highlightRange?.contains(lineNo) ?? false
                                    HStack(alignment: .top, spacing: 0) {
                                        Text("\(lineNo)")
                                            .font(.system(size: 12.5, weight: isHighlighted ? .bold : .regular, design: .monospaced))
                                            .foregroundStyle(isHighlighted ? accent : dim)
                                            .padding(.horizontal, 8)
                                            .padding(.vertical, 2)
                                            .frame(width: gutterWidth, alignment: .trailing)
                                            .background(isHighlighted ? highlightBg : gutterBg)

                                        Text(line.isEmpty ? " " : line)
                                            .font(.system(size: 12.5, design: .monospaced))
                                            .foregroundStyle(fg)
                                            .lineLimit(1)
                                            .textSelection(.enabled)
                                            .padding(.leading, 10)
                                            .padding(.trailing, 16)
                                            .padding(.vertical, 2)
                                            .frame(maxWidth: .infinity, alignment: .leading)
                                    }
                                    .frame(width: rowWidth, alignment: .leading)
                                    .background(isHighlighted ? highlightBg : Color.clear)
                                }
                            }
                        }
                        .padding(.vertical, 8)
                        .frame(width: rowWidth, alignment: .leading)
                    }
                    .task(id: scrollTaskId) {
                        await Task.yield()
                        guard !Task.isCancelled else { return }
                        if let highlightRange {
                            let target = max(1, highlightRange.lowerBound - 2)
                            proxy.scrollTo(target, anchor: .top)
                        } else if !lines.isEmpty {
                            proxy.scrollTo(1, anchor: .top)
                        }
                    }
                }
            }
        }
    }
}

private struct UnsupportedMetaBody: View {
    let meta: RemoteFileMeta
    let message: String
    let palette: UiPalette

    var body: some View {
        VStack {
            VStack(alignment: .leading, spacing: 8) {
                Text(meta.name)
                    .font(.system(size: 14, weight: .semibold, design: .monospaced))
                    .foregroundStyle(Color(rgb: palette.foreground))
                Text(L.t("file_viewer_meta_summary", RemoteFiles.formatByteSize(meta.size), meta.mime))
                    .font(.system(size: 12, design: .monospaced))
                    .foregroundStyle(Color(rgb: palette.dim))
                Text(message)
                    .font(.system(size: 13, design: .monospaced))
                    .foregroundStyle(Color(rgb: palette.foreground))
                    .lineSpacing(3)
                    .padding(.top, 4)
            }
            .padding(20)
            .frame(maxWidth: 520, alignment: .leading)
            .background(Color(rgb: palette.panel), in: RoundedRectangle(cornerRadius: 8))
            .overlay(
                RoundedRectangle(cornerRadius: 8)
                    .stroke(Color(rgb: palette.line), lineWidth: 1)
            )
            .padding(24)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

private struct ErrorViewerBody: View {
    let error: RemoteFileError
    let path: String
    let palette: UiPalette
    let onRetry: @MainActor () -> Void

    var body: some View {
        VStack {
            VStack(alignment: .leading, spacing: 10) {
                Text(errorMessageFor(error))
                    .font(.system(size: 13, design: .monospaced))
                    .foregroundStyle(Color(rgb: palette.foreground))
                    .lineSpacing(3)
                if !path.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    Text(path)
                        .font(.system(size: 11.5, design: .monospaced))
                        .foregroundStyle(Color(rgb: palette.dim))
                        .textSelection(.enabled)
                }
                Button {
                    onRetry()
                } label: {
                    Text(L.t("file_viewer_retry"))
                }
                .font(.system(size: 13, design: .monospaced))
                .buttonStyle(.bordered)
                .tint(Color(rgb: palette.accent))
            }
            .padding(20)
            .frame(maxWidth: 520, alignment: .leading)
            .background(Color(rgb: palette.panel), in: RoundedRectangle(cornerRadius: 8))
            .overlay(
                RoundedRectangle(cornerRadius: 8)
                    .stroke(Color(rgb: palette.line), lineWidth: 1)
            )
            .padding(24)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}
