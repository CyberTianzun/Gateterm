import Foundation
import ImageIO
import SwiftUI
import UIKit

private let mdMaxDepth = 16
private let mdCopyFeedbackMs: UInt64 = 1500
private let mdInlineImageMaxDimPx = 1440

private final class CachedMdDocument: @unchecked Sendable {
    let doc: FfiMdDocument
    init(_ doc: FfiMdDocument) { self.doc = doc }
}

private enum MarkdownCache {
    private static let cache: NSCache<NSString, CachedMdDocument> = {
        let cache = NSCache<NSString, CachedMdDocument>()
        cache.countLimit = 256
        return cache
    }()

    static func parse(_ text: String) -> FfiMdDocument {
        let key = text as NSString
        if let cached = cache.object(forKey: key) {
            return cached.doc
        }
        let doc = parseMarkdown(text: text)
        cache.setObject(CachedMdDocument(doc), forKey: key)
        return doc
    }
}

private enum InlineMarkdownImageCache {
    private static let cache: NSCache<NSString, UIImage> = {
        let cache = NSCache<NSString, UIImage>()
        cache.countLimit = 64
        cache.totalCostLimit = 16 * 1024 * 1024
        return cache
    }()

    static func get(_ key: String) -> UIImage? {
        cache.object(forKey: key as NSString)
    }

    static func put(_ key: String, image: UIImage) {
        let cost: Int
        if let cg = image.cgImage {
            cost = max(1, cg.bytesPerRow * cg.height)
        } else {
            cost = max(1, Int(image.size.width * image.size.height * image.scale * image.scale * 4))
        }
        cache.setObject(image, forKey: key as NSString, cost: cost)
    }
}

/// Decodes raster image bytes, downsampling images larger than `maxPixelDimension` via ImageIO
/// so oversized remote screenshots cannot trigger memory spikes on iOS.
func decodeDownsampledImage(data: Data, maxPixelDimension: Int) -> UIImage? {
    guard !data.isEmpty else { return nil }
    if let source = CGImageSourceCreateWithData(data as CFData, nil),
       let props = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any] {
        let width = (props[kCGImagePropertyPixelWidth] as? NSNumber)?.intValue ?? 0
        let height = (props[kCGImagePropertyPixelHeight] as? NSNumber)?.intValue ?? 0
        if width > maxPixelDimension || height > maxPixelDimension {
            let options: [CFString: Any] = [
                kCGImageSourceCreateThumbnailFromImageAlways: true,
                kCGImageSourceCreateThumbnailWithTransform: true,
                kCGImageSourceShouldCacheImmediately: true,
                kCGImageSourceThumbnailMaxPixelSize: maxPixelDimension,
            ]
            if let cgImage = CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary) {
                return UIImage(cgImage: cgImage)
            }
        }
    }
    return UIImage(data: data)
}

private struct MarkdownFileContext {
    let baseCwd: String?
    let baseFile: String?
    let imageScope: String
    let refreshNonce: Int
    let onOpenFile: (@MainActor (FileViewerRequest) -> Void)?
    let loadLocalImage: (@Sendable (String) async -> Data?)?

    var enableLocalFileLinks: Bool { onOpenFile != nil }
}

func buildMarkdownAttributedString(
    runs: [FfiMdRun],
    palette: UiPalette,
    baseSize: CGFloat,
    baseBold: Bool = false,
    strikeThrough: Bool = false,
    enableLocalFileLinks: Bool = false
) -> AttributedString {
    var result = AttributedString()
    for run in runs {
        guard !run.text.isEmpty else { continue }
        var segment = AttributedString(run.text)
        let fontSize = run.code ? baseSize * 0.94 : baseSize
        let isBold = baseBold || run.bold
        let baseFont = Font.system(size: fontSize, weight: isBold ? .bold : .regular, design: .monospaced)
        segment.swiftUI.font = run.italic ? baseFont.italic() : baseFont

        let resolvedUrl: URL?
        switch run.linkKind {
        case .external:
            resolvedUrl = sanitizeMarkdownLinkUrl(run.link)
        case .localFile:
            if enableLocalFileLinks, let safeTarget = sanitizeLocalFileTarget(run.link) {
                resolvedUrl = MarkdownLocalLinkURL.encode(safeTarget)
            } else {
                resolvedUrl = nil
            }
        case .none:
            resolvedUrl = nil
        }

        if let url = resolvedUrl {
            segment.link = url
            segment.swiftUI.foregroundColor = Color(rgb: palette.accent)
            segment.swiftUI.underlineStyle = .single
        }
        if run.code {
            segment.swiftUI.foregroundColor = Color(rgb: palette.mdCode)
            segment.swiftUI.backgroundColor = Color(rgb: palette.panel2)
        }
        if run.strikethrough || strikeThrough {
            segment.swiftUI.strikethroughStyle = .single
        }
        result.append(segment)
    }
    return result
}

struct ChatMarkdownView: View {
    let text: String
    let palette: UiPalette
    var baseCwd: String? = nil
    var baseFile: String? = nil
    var imageScope: String = ""
    var refreshNonce: Int = 0
    var onOpenFile: (@MainActor (FileViewerRequest) -> Void)? = nil
    var loadLocalImage: (@Sendable (String) async -> Data?)? = nil

    var body: some View {
        let doc = MarkdownCache.parse(text)
        let fileContext = MarkdownFileContext(
            baseCwd: baseCwd,
            baseFile: baseFile,
            imageScope: imageScope,
            refreshNonce: refreshNonce,
            onOpenFile: onOpenFile,
            loadLocalImage: loadLocalImage
        )
        let openFile = onOpenFile
        let cwd = baseCwd
        let file = baseFile
        if !doc.root.isEmpty {
            VStack(alignment: .leading, spacing: 8) {
                MarkdownBlockListView(
                    doc: doc,
                    indices: doc.root,
                    palette: palette,
                    fileContext: fileContext,
                    depth: 0,
                    listDepth: 0,
                    strikeThrough: false
                )
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .environment(\.openURL, OpenURLAction { url in
                if let rawTarget = MarkdownLocalLinkURL.decode(url) {
                    if let openFile, let safe = sanitizeLocalFileTarget(rawTarget) {
                        let req = FileViewerRequest.fromTarget(
                            rawLink: safe,
                            baseCwd: cwd,
                            baseFile: file
                        )
                        Task { @MainActor in openFile(req) }
                    }
                    return .handled
                }
                if let safeExternal = sanitizeMarkdownLinkUrl(url.absoluteString) {
                    return .systemAction(safeExternal)
                }
                return .discarded
            })
        }
    }
}

private struct MarkdownBlockListView: View {
    let doc: FfiMdDocument
    let indices: [UInt32]
    let palette: UiPalette
    let fileContext: MarkdownFileContext
    let depth: Int
    let listDepth: Int
    let strikeThrough: Bool

    @ViewBuilder
    var body: some View {
        if depth >= mdMaxDepth - 1 {
            MarkdownFlattenedBlockListView(
                doc: doc,
                indices: indices,
                palette: palette,
                fileContext: fileContext,
                strikeThrough: strikeThrough
            )
        } else {
            ForEach(Array(indices.enumerated()), id: \.offset) { _, idx in
                let blockIndex = Int(idx)
                if doc.blocks.indices.contains(blockIndex) {
                    MarkdownBlockView(
                        doc: doc,
                        block: doc.blocks[blockIndex],
                        palette: palette,
                        fileContext: fileContext,
                        depth: depth,
                        listDepth: listDepth,
                        strikeThrough: strikeThrough
                    )
                }
            }
        }
    }
}

private struct MarkdownFlattenedBlockListView: View {
    let doc: FfiMdDocument
    let indices: [UInt32]
    let palette: UiPalette
    let fileContext: MarkdownFileContext
    let strikeThrough: Bool

    var body: some View {
        let flat = flattenDeepMarkdownBlocks(
            indices: indices,
            in: doc,
            inheritedStrikeThrough: strikeThrough
        )
        ForEach(Array(flat.enumerated()), id: \.offset) { _, entry in
            MarkdownLeafBlockView(
                block: doc.blocks[entry.blockIndex],
                palette: palette,
                fileContext: fileContext,
                strikeThrough: entry.strikeThrough
            )
        }
    }
}

private struct MarkdownLeafBlockView: View {
    let block: FfiMdBlock
    let palette: UiPalette
    let fileContext: MarkdownFileContext
    let strikeThrough: Bool

    @ViewBuilder
    var body: some View {
        switch block {
        case let .heading(level, runs):
            MarkdownHeadingView(
                level: Int(level),
                runs: runs,
                palette: palette,
                fileContext: fileContext,
                strikeThrough: strikeThrough
            )
        case let .paragraph(runs):
            MarkdownParagraphView(
                runs: runs,
                palette: palette,
                fileContext: fileContext,
                strikeThrough: strikeThrough
            )
        case let .image(alt, src):
            MarkdownLocalImageView(
                alt: alt,
                src: src,
                palette: palette,
                fileContext: fileContext
            )
        case let .codeBlock(lang, code):
            MarkdownCodeBlockView(lang: lang, code: code, palette: palette)
        case let .table(alignments, headers, rows):
            MarkdownTableView(
                alignments: alignments,
                headers: headers,
                rows: rows,
                palette: palette,
                fileContext: fileContext
            )
        case .thematicBreak:
            Rectangle()
                .fill(Color(rgb: palette.line))
                .frame(height: 1)
                .padding(.vertical, 4)
        case .blockQuote, .listBlock:
            EmptyView()
        }
    }
}

private struct MarkdownBlockView: View {
    let doc: FfiMdDocument
    let block: FfiMdBlock
    let palette: UiPalette
    let fileContext: MarkdownFileContext
    let depth: Int
    let listDepth: Int
    let strikeThrough: Bool

    @ViewBuilder
    var body: some View {
        switch block {
        case .heading, .paragraph, .image, .codeBlock, .table, .thematicBreak:
            MarkdownLeafBlockView(
                block: block,
                palette: palette,
                fileContext: fileContext,
                strikeThrough: strikeThrough
            )
        case let .blockQuote(children):
            MarkdownBlockQuoteView(
                doc: doc,
                children: children,
                palette: palette,
                fileContext: fileContext,
                depth: depth,
                listDepth: listDepth,
                strikeThrough: strikeThrough
            )
        case let .listBlock(ordered, start, items):
            MarkdownListView(
                doc: doc,
                ordered: ordered,
                start: start,
                items: items,
                palette: palette,
                fileContext: fileContext,
                depth: depth,
                listDepth: listDepth,
                strikeThrough: strikeThrough
            )
        }
    }
}

private struct MarkdownHeadingView: View {
    let level: Int
    let runs: [FfiMdRun]
    let palette: UiPalette
    let fileContext: MarkdownFileContext
    let strikeThrough: Bool

    var body: some View {
        let clamped = min(6, max(1, level))
        let size = CGFloat(markdownHeadingFontSize(clamped))
        VStack(alignment: .leading, spacing: 3) {
            HStack(alignment: .firstTextBaseline, spacing: 0) {
                Text(String(repeating: "#", count: clamped) + " ")
                    .font(.system(size: size, weight: .regular, design: .monospaced))
                    .foregroundStyle(Color(rgb: palette.dim))
                Text(buildMarkdownAttributedString(
                    runs: runs,
                    palette: palette,
                    baseSize: size,
                    baseBold: true,
                    strikeThrough: strikeThrough,
                    enableLocalFileLinks: fileContext.enableLocalFileLinks
                ))
                .foregroundStyle(Color(rgb: palette.mdHeading))
                .tint(Color(rgb: palette.accent))
                .textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            if clamped <= 2 {
                Rectangle()
                    .fill(Color(rgb: palette.line))
                    .frame(height: 1)
            }
        }
    }
}

private struct MarkdownParagraphView: View {
    let runs: [FfiMdRun]
    let palette: UiPalette
    let fileContext: MarkdownFileContext
    let strikeThrough: Bool

    var body: some View {
        Text(buildMarkdownAttributedString(
            runs: runs,
            palette: palette,
            baseSize: 13.5,
            strikeThrough: strikeThrough,
            enableLocalFileLinks: fileContext.enableLocalFileLinks
        ))
        .foregroundStyle(Color(rgb: palette.foreground))
        .tint(Color(rgb: palette.accent))
        .lineSpacing(3)
        .textSelection(.enabled)
        .fixedSize(horizontal: false, vertical: true)
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

private struct MarkdownLocalImageView: View {
    let alt: String
    let src: String
    let palette: UiPalette
    let fileContext: MarkdownFileContext

    @State private var loadedKey: String = ""
    @State private var decodedImage: UIImage?
    @State private var failedOrSvg = false
    @State private var loading = false

    var body: some View {
        let safeTarget = sanitizeLocalFileTarget(src)
        let parsed = safeTarget.map { parseFileLinkTarget(raw: $0) }
        let rawPath = parsed?.rawPath ?? src
        let trimmedAlt = alt.trimmingCharacters(in: .whitespacesAndNewlines)
        let label = trimmedAlt.isEmpty ? RemoteFiles.basename(of: rawPath) : trimmedAlt
        let isSvg = RemoteFiles.isSvgPath(rawPath)
        let cacheKey = "\(fileContext.imageScope)|\(fileContext.refreshNonce)|\(fileContext.baseFile ?? "")|\(fileContext.baseCwd ?? "")|\(rawPath)"
        let activeImage: UIImage? = {
            if isSvg { return nil }
            if loadedKey == cacheKey { return failedOrSvg ? nil : decodedImage }
            return InlineMarkdownImageCache.get(cacheKey)
        }()
        let isLoadingNow = (loadedKey == cacheKey) && loading
        let canOpen = safeTarget != nil && fileContext.onOpenFile != nil
        let openAction: @MainActor () -> Void = {
            guard let safeTarget, let onOpenFile = fileContext.onOpenFile else { return }
            onOpenFile(
                FileViewerRequest.fromTarget(
                    rawLink: safeTarget,
                    baseCwd: fileContext.baseCwd,
                    baseFile: fileContext.baseFile
                )
            )
        }

        Group {
            if let uiImage = activeImage {
                let imageCard = Image(uiImage: uiImage)
                    .resizable()
                    .scaledToFit()
                    .frame(maxWidth: .infinity, maxHeight: 240)
                    .background(Color(rgb: palette.panel))
                    .clipShape(RoundedRectangle(cornerRadius: 6))
                    .overlay(
                        RoundedRectangle(cornerRadius: 6)
                            .stroke(Color(rgb: palette.line), lineWidth: 1)
                    )
                if canOpen {
                    Button {
                        openAction()
                    } label: {
                        imageCard
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(label)
                } else {
                    imageCard
                        .accessibilityLabel(label)
                }
            } else {
                let chipText = isLoadingNow ? "[\(label)] …" : "[\(label)]"
                let chip = Text(chipText)
                    .font(.system(size: 12.5, design: .monospaced))
                    .foregroundStyle(Color(rgb: canOpen ? palette.accent : palette.dim))
                    .lineLimit(1)
                    .truncationMode(.middle)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                    .background(Color(rgb: palette.panel), in: RoundedRectangle(cornerRadius: 6))
                    .overlay(
                        RoundedRectangle(cornerRadius: 6)
                            .stroke(Color(rgb: palette.line), lineWidth: 1)
                    )
                if canOpen {
                    Button {
                        openAction()
                    } label: {
                        chip
                    }
                    .buttonStyle(.plain)
                } else {
                    chip
                }
            }
        }
        .task(id: "\(cacheKey)|\(fileContext.loadLocalImage != nil)") {
            loadedKey = cacheKey
            guard !isSvg, let _ = safeTarget, let loader = fileContext.loadLocalImage else {
                decodedImage = nil
                failedOrSvg = isSvg
                loading = false
                return
            }
            if let cached = InlineMarkdownImageCache.get(cacheKey) {
                decodedImage = cached
                failedOrSvg = false
                loading = false
                return
            }
            decodedImage = nil
            failedOrSvg = false
            loading = true
            let data = await loader(rawPath)
            guard !Task.isCancelled else { return }
            guard let data, !data.isEmpty, !RemoteFiles.looksLikeSvgData(data) else {
                failedOrSvg = true
                loading = false
                return
            }
            let image = await Task.detached(priority: .userInitiated) {
                decodeDownsampledImage(data: data, maxPixelDimension: mdInlineImageMaxDimPx)
            }.value
            guard !Task.isCancelled else { return }
            if let image {
                InlineMarkdownImageCache.put(cacheKey, image: image)
                decodedImage = image
                failedOrSvg = false
            } else {
                decodedImage = nil
                failedOrSvg = true
            }
            loading = false
        }
    }
}

private struct MarkdownCodeBlockView: View {
    let lang: String?
    let code: String
    let palette: UiPalette

    @State private var copied = false
    @State private var resetTask: Task<Void, Never>?

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 8) {
                Text((lang ?? "").lowercased())
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(Color(rgb: palette.dim))
                    .lineLimit(1)
                Spacer(minLength: 8)
                Button {
                    UIPasteboard.general.string = code
                    copied = true
                    resetTask?.cancel()
                    resetTask = Task { @MainActor in
                        try? await Task.sleep(for: .milliseconds(mdCopyFeedbackMs))
                        guard !Task.isCancelled else { return }
                        copied = false
                    }
                } label: {
                    Text(L.t(copied ? "chat_copied_code" : "chat_copy_code"))
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(Color(rgb: copied ? palette.accent : palette.dim))
                        .padding(.horizontal, 8)
                        .padding(.vertical, 3)
                        .background(Color(rgb: palette.background), in: RoundedRectangle(cornerRadius: 4))
                        .overlay(
                            RoundedRectangle(cornerRadius: 4)
                                .stroke(Color(rgb: copied ? palette.accent : palette.line), lineWidth: 1)
                        )
                }
                .buttonStyle(.plain)
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 5)
            .background(Color(rgb: palette.panel2))

            Rectangle()
                .fill(Color(rgb: palette.line))
                .frame(height: 1)

            ScrollView(.horizontal, showsIndicators: true) {
                Text(code)
                    .font(.system(size: 12.5, design: .monospaced))
                    .foregroundStyle(Color(rgb: palette.foreground))
                    .lineSpacing(2.5)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: true, vertical: true)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 10)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color(rgb: palette.panel))
        .clipShape(RoundedRectangle(cornerRadius: 6))
        .overlay(
            RoundedRectangle(cornerRadius: 6)
                .stroke(Color(rgb: palette.line), lineWidth: 1)
        )
        .onChange(of: code) { _, _ in
            resetTask?.cancel()
            resetTask = nil
            copied = false
        }
        .onDisappear {
            resetTask?.cancel()
            resetTask = nil
        }
    }
}

private struct MarkdownBlockQuoteView: View {
    let doc: FfiMdDocument
    let children: [UInt32]
    let palette: UiPalette
    let fileContext: MarkdownFileContext
    let depth: Int
    let listDepth: Int
    let strikeThrough: Bool

    @ViewBuilder
    var body: some View {
        if depth >= mdMaxDepth - 1 {
            MarkdownFlattenedBlockListView(
                doc: doc,
                indices: children,
                palette: palette,
                fileContext: fileContext,
                strikeThrough: strikeThrough
            )
        } else {
            VStack(alignment: .leading, spacing: 6) {
                MarkdownBlockListView(
                    doc: doc,
                    indices: children,
                    palette: palette,
                    fileContext: fileContext,
                    depth: depth + 1,
                    listDepth: listDepth,
                    strikeThrough: strikeThrough
                )
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.leading, 12)
            .overlay(alignment: .leading) {
                Capsule()
                    .fill(Color(rgb: palette.accent))
                    .frame(width: 2)
            }
            .opacity(0.85)
        }
    }
}

private struct MarkdownListView: View {
    let doc: FfiMdDocument
    let ordered: Bool
    let start: UInt64
    let items: [FfiMdListItem]
    let palette: UiPalette
    let fileContext: MarkdownFileContext
    let depth: Int
    let listDepth: Int
    let strikeThrough: Bool

    @ViewBuilder
    var body: some View {
        if depth >= mdMaxDepth - 1 {
            VStack(alignment: .leading, spacing: 4) {
                ForEach(Array(items.enumerated()), id: \.offset) { _, item in
                    MarkdownFlattenedBlockListView(
                        doc: doc,
                        indices: item.children,
                        palette: palette,
                        fileContext: fileContext,
                        strikeThrough: strikeThrough || (item.checked == true)
                    )
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        } else {
            VStack(alignment: .leading, spacing: 4) {
                ForEach(Array(items.enumerated()), id: \.offset) { idx, item in
                    let isCheckedTask = item.checked == true
                    HStack(alignment: .firstTextBaseline, spacing: 6) {
                        Text(marker(for: item, index: idx))
                            .font(.system(size: 13.5, design: .monospaced))
                            .foregroundStyle(Color(rgb: isCheckedTask ? palette.accent : palette.dim))
                        VStack(alignment: .leading, spacing: 4) {
                            itemChildren(item, isCheckedTask: isCheckedTask)
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .opacity(isCheckedTask ? 0.72 : 1)
                    }
                }
            }
            .padding(.leading, listDepth == 0 ? 2 : 10)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    @ViewBuilder
    private func itemChildren(_ item: FfiMdListItem, isCheckedTask: Bool) -> some View {
        if let firstIdx = item.children.first,
           doc.blocks.indices.contains(Int(firstIdx)),
           case .paragraph = doc.blocks[Int(firstIdx)] {
            MarkdownBlockView(
                doc: doc,
                block: doc.blocks[Int(firstIdx)],
                palette: palette,
                fileContext: fileContext,
                depth: depth + 1,
                listDepth: listDepth + 1,
                strikeThrough: strikeThrough || isCheckedTask
            )
            if item.children.count > 1 {
                MarkdownBlockListView(
                    doc: doc,
                    indices: Array(item.children.dropFirst()),
                    palette: palette,
                    fileContext: fileContext,
                    depth: depth + 1,
                    listDepth: listDepth + 1,
                    strikeThrough: strikeThrough
                )
            }
        } else {
            MarkdownBlockListView(
                doc: doc,
                indices: item.children,
                palette: palette,
                fileContext: fileContext,
                depth: depth + 1,
                listDepth: listDepth + 1,
                strikeThrough: strikeThrough || isCheckedTask
            )
        }
    }

    private func marker(for item: FfiMdListItem, index: Int) -> String {
        if let checked = item.checked {
            return checked ? "[x]" : "[ ]"
        }
        if ordered {
            return "\(start + UInt64(index))."
        }
        switch listDepth % 3 {
        case 0: return "•"
        case 1: return "◦"
        default: return "▪"
        }
    }
}

private struct MarkdownTableView: View {
    let alignments: [FfiMdAlign]
    let headers: [FfiMdTableCell]
    let rows: [[FfiMdTableCell]]
    let palette: UiPalette
    let fileContext: MarkdownFileContext

    private var colCount: Int {
        max(headers.count, rows.map(\.count).max() ?? 0, alignments.count)
    }

    var body: some View {
        let count = colCount
        if count > 0 {
            ScrollView(.horizontal, showsIndicators: true) {
                Grid(alignment: .leading, horizontalSpacing: 0, verticalSpacing: 0) {
                    GridRow {
                        ForEach(0..<count, id: \.self) { col in
                            tableCell(
                                runs: col < headers.count ? headers[col].runs : [],
                                align: col < alignments.count ? alignments[col] : .none,
                                isHeader: true
                            )
                        }
                    }
                    ForEach(Array(rows.enumerated()), id: \.offset) { _, row in
                        GridRow {
                            ForEach(0..<count, id: \.self) { col in
                                tableCell(
                                    runs: col < row.count ? row[col].runs : [],
                                    align: col < alignments.count ? alignments[col] : .none,
                                    isHeader: false
                                )
                            }
                        }
                    }
                }
                .overlay(Rectangle().stroke(Color(rgb: palette.line), lineWidth: 1))
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private func tableCell(runs: [FfiMdRun], align: FfiMdAlign, isHeader: Bool) -> some View {
        let attr = buildMarkdownAttributedString(
            runs: runs,
            palette: palette,
            baseSize: 12.5,
            baseBold: isHeader,
            enableLocalFileLinks: fileContext.enableLocalFileLinks
        )
        let content = attr.characters.isEmpty ? AttributedString(" ") : attr
        return Text(content)
            .foregroundStyle(Color(rgb: isHeader ? palette.mdHeading : palette.foreground))
            .tint(Color(rgb: palette.accent))
            .multilineTextAlignment(textAlignment(for: align))
            .textSelection(.enabled)
            .fixedSize(horizontal: false, vertical: true)
            .padding(.horizontal, 10)
            .padding(.vertical, 6)
            .frame(minWidth: 48, maxWidth: 280, maxHeight: .infinity, alignment: frameAlignment(for: align))
            .background(isHeader ? Color(rgb: palette.panel) : Color.clear)
            .overlay(Rectangle().stroke(Color(rgb: palette.line), lineWidth: 0.5))
    }

    private func textAlignment(for align: FfiMdAlign) -> TextAlignment {
        switch align {
        case .center: .center
        case .right: .trailing
        case .left, .none: .leading
        }
    }

    private func frameAlignment(for align: FfiMdAlign) -> Alignment {
        switch align {
        case .center: .top
        case .right: .topTrailing
        case .left, .none: .topLeading
        }
    }
}
