import Foundation
import SwiftUI
import UIKit

struct OpenPathSheet: View {
    let initialText: String
    let serverOs: String
    let origin: String
    let token: String
    let baseCwd: String?
    let onCancel: @MainActor () -> Void
    let onResolved: @MainActor (FileViewerRequest) -> Void
    var client: RemoteFilesClient = .shared

    @State private var inputText: String
    @State private var submitState = OpenPathSubmitState()
    @State private var submitTask: Task<Void, Never>?
    @State private var fieldHandle = OpenPathFieldHandle()

    init(
        initialText: String = "",
        serverOs: String,
        origin: String,
        token: String,
        baseCwd: String? = nil,
        onCancel: @escaping @MainActor () -> Void,
        onResolved: @escaping @MainActor (FileViewerRequest) -> Void,
        client: RemoteFilesClient = .shared
    ) {
        self.initialText = initialText
        self.serverOs = serverOs
        self.origin = origin
        self.token = token
        self.baseCwd = baseCwd.flatMap {
            let trimmed = $0.trimmingCharacters(in: .whitespacesAndNewlines)
            return trimmed.isEmpty ? nil : trimmed
        }
        self.onCancel = onCancel
        self.onResolved = onResolved
        self.client = client
        let normalizedInitial = initialText.isEmpty ? "" : joinSoftWrappedPathInput(raw: initialText)
        _inputText = State(initialValue: normalizedInitial)
    }

    private var isWindowsServer: Bool {
        serverOs
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .caseInsensitiveCompare("windows") == .orderedSame
    }

    private var placeholderText: String {
        L.t(isWindowsServer ? "open_path_hint_win" : "open_path_hint_unix")
    }

    private var errorMessage: String? {
        submitState.error.map(RemoteFiles.localizedErrorMessage)
    }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    HStack(spacing: 8) {
                        OpenPathTextField(
                            text: $inputText,
                            placeholder: placeholderText,
                            accessibilityLabel: L.t("open_path_title"),
                            handle: fieldHandle,
                            onUserEdit: { cancelInFlightOnEdit() },
                            onSubmit: { handleSubmit() }
                        )
                        .frame(maxWidth: .infinity)

                        if !inputText.isEmpty {
                            Button {
                                handleClear()
                            } label: {
                                Image(systemName: "xmark.circle.fill")
                                    .foregroundStyle(.secondary)
                            }
                            .buttonStyle(.borderless)
                            .accessibilityLabel(L.t("open_path_clear"))
                        }

                        Button {
                            handlePaste()
                        } label: {
                            Label(L.t("open_path_paste"), systemImage: "doc.on.clipboard")
                                .font(.subheadline)
                        }
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 10)
                    .background(
                        Color(uiColor: .secondarySystemGroupedBackground),
                        in: RoundedRectangle(cornerRadius: 10)
                    )
                    .overlay(
                        RoundedRectangle(cornerRadius: 10)
                            .stroke(
                                errorMessage != nil
                                    ? Color.red.opacity(0.75)
                                    : Color(uiColor: .separator).opacity(0.4),
                                lineWidth: 1
                            )
                    )

                    if let baseCwd {
                        Text(L.t("open_path_base_cwd", baseCwd))
                            .font(.system(.caption, design: .monospaced))
                            .foregroundStyle(.secondary)
                            .lineLimit(2)
                            .truncationMode(.middle)
                    }

                    if let errorMessage {
                        Label {
                            Text(errorMessage)
                                .font(.footnote)
                        } icon: {
                            Image(systemName: "exclamationmark.circle.fill")
                                .font(.footnote)
                        }
                        .foregroundStyle(.red)
                        .fixedSize(horizontal: false, vertical: true)
                    }
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 14)
            }
            .background(Color(uiColor: .systemGroupedBackground).ignoresSafeArea())
            .navigationTitle(L.t("open_path_title"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(L.t("action_cancel")) {
                        handleCancel()
                    }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button {
                        handleSubmit()
                    } label: {
                        if submitState.submitting {
                            HStack(spacing: 6) {
                                ProgressView()
                                    .controlSize(.small)
                                Text(L.t("open_path_opening"))
                            }
                        } else {
                            Text(L.t("open_path_open"))
                                .bold()
                        }
                    }
                    .disabled(submitState.submitting)
                }
            }
        }
        .presentationDetents([.medium])
        .onChange(of: initialText) { _, next in
            let normalized = next.isEmpty ? "" : joinSoftWrappedPathInput(raw: next)
            if normalized != inputText {
                cancelInFlightOnEdit()
                inputText = normalized
                fieldHandle.setText(normalized)
            }
        }
        .onDisappear {
            submitTask?.cancel()
            submitTask = nil
        }
    }

    @MainActor
    private func cancelInFlightOnEdit() {
        submitTask?.cancel()
        submitTask = nil
        submitState.onTextEdited()
    }

    @MainActor
    private func handleClear() {
        let hadFieldText = !(fieldHandle.textField?.text ?? inputText).isEmpty
        if !inputText.isEmpty || hadFieldText {
            cancelInFlightOnEdit()
            inputText = ""
        }
        fieldHandle.setText("")
        fieldHandle.focus()
    }

    @MainActor
    private func handlePaste() {
        if let clip = UIPasteboard.general.string, !clip.isEmpty {
            let joined = joinSoftWrappedPathInput(raw: clip)
            let currentFieldText = fieldHandle.textField?.text ?? inputText
            if joined != inputText || joined != currentFieldText {
                cancelInFlightOnEdit()
                inputText = joined
            }
            fieldHandle.setText(joined)
        }
        fieldHandle.focus()
    }

    @MainActor
    private func handleCancel() {
        submitTask?.cancel()
        submitTask = nil
        submitState.onTextEdited()
        fieldHandle.blur()
        onCancel()
    }

    @MainActor
    private func handleSubmit() {
        guard !submitState.submitting else { return }
        submitTask?.cancel()
        let liveText = fieldHandle.commitAndReadText(fallback: inputText)
        if liveText != inputText {
            inputText = liveText
        }
        let submitRevision = submitState.beginSubmit()
        let rawSnapshot = liveText
        let osSnapshot = serverOs
        let originSnapshot = origin
        let tokenSnapshot = token
        let cwdSnapshot = baseCwd
        let clientRef = client

        submitTask = Task { @MainActor in
            do {
                let resolved = try await clientRef.resolveManualOpenPath(
                    rawInput: rawSnapshot,
                    serverOs: osSnapshot,
                    origin: originSnapshot,
                    token: tokenSnapshot,
                    baseCwd: cwdSnapshot
                )
                guard !Task.isCancelled else { return }
                guard submitState.finishSuccess(for: submitRevision) else { return }
                submitTask = nil
                fieldHandle.blur()
                onResolved(resolved)
            } catch is CancellationError {
                return
            } catch let err as RemoteFileError {
                guard !Task.isCancelled else { return }
                submitState.finishError(err, for: submitRevision)
                if submitState.revision == submitRevision {
                    submitTask = nil
                    fieldHandle.focus()
                }
            } catch {
                guard !Task.isCancelled else { return }
                submitState.finishError(.network(message: error.localizedDescription), for: submitRevision)
                if submitState.revision == submitRevision {
                    submitTask = nil
                    fieldHandle.focus()
                }
            }
        }
    }
}

@MainActor
private final class OpenPathFieldHandle {
    weak var textField: OpenPathUITextField?

    nonisolated init() {}

    func setText(_ newText: String) {
        guard let tf = textField else { return }
        if tf.markedTextRange != nil {
            tf.unmarkText()
        }
        if (tf.text ?? "") != newText {
            tf.text = newText
        }
        let endPos = tf.endOfDocument
        tf.selectedTextRange = tf.textRange(from: endPos, to: endPos)
    }

    func commitAndReadText(fallback: String) -> String {
        guard let tf = textField else { return fallback }
        if tf.markedTextRange != nil {
            tf.unmarkText()
        }
        return tf.text ?? fallback
    }

    func focus() {
        guard let tf = textField, tf.window != nil, !tf.isFirstResponder else { return }
        _ = tf.becomeFirstResponder()
    }

    func blur() {
        guard let tf = textField, tf.isFirstResponder else { return }
        _ = tf.resignFirstResponder()
    }
}

private final class OpenPathUITextField: UITextField {
    private var didAutoFocus = false

    override func didMoveToWindow() {
        super.didMoveToWindow()
        guard window != nil, !didAutoFocus else { return }
        didAutoFocus = true
        DispatchQueue.main.async { [weak self] in
            guard let self,
                  self.window != nil,
                  !self.isFirstResponder,
                  self.markedTextRange == nil else {
                return
            }
            _ = self.becomeFirstResponder()
        }
    }
}

private struct OpenPathTextField: UIViewRepresentable {
    @Binding var text: String
    let placeholder: String
    let accessibilityLabel: String
    let handle: OpenPathFieldHandle
    let onUserEdit: @MainActor () -> Void
    let onSubmit: @MainActor () -> Void

    func makeCoordinator() -> Coordinator {
        Coordinator()
    }

    func makeUIView(context: Context) -> OpenPathUITextField {
        let textBinding = $text
        context.coordinator.bind(
            text: text,
            isComposingMarkedText: false,
            setText: { textBinding.wrappedValue = $0 },
            onUserEdit: onUserEdit,
            onSubmit: onSubmit
        )

        let textField = OpenPathUITextField(frame: .zero)
        let calloutSize = UIFont.preferredFont(forTextStyle: .callout).pointSize
        textField.font = UIFont.monospacedSystemFont(ofSize: calloutSize, weight: .regular)
        textField.borderStyle = .none
        textField.backgroundColor = .clear
        textField.textColor = .label
        textField.placeholder = placeholder
        textField.accessibilityLabel = accessibilityLabel
        textField.text = text
        textField.autocorrectionType = .no
        textField.autocapitalizationType = .none
        textField.smartQuotesType = .no
        textField.smartDashesType = .no
        textField.spellCheckingType = .no
        textField.returnKeyType = .go
        textField.enablesReturnKeyAutomatically = true
        textField.clearButtonMode = .never
        textField.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        textField.setContentHuggingPriority(.defaultLow, for: .horizontal)
        textField.setContentCompressionResistancePriority(.required, for: .vertical)
        textField.setContentHuggingPriority(.required, for: .vertical)
        textField.delegate = context.coordinator
        textField.addTarget(
            context.coordinator,
            action: #selector(Coordinator.editingChanged(_:)),
            for: .editingChanged
        )
        handle.textField = textField
        return textField
    }

    func updateUIView(_ uiView: OpenPathUITextField, context: Context) {
        let isComposing = uiView.markedTextRange != nil
        let textBinding = $text
        context.coordinator.bind(
            text: text,
            isComposingMarkedText: isComposing,
            setText: { textBinding.wrappedValue = $0 },
            onUserEdit: onUserEdit,
            onSubmit: onSubmit
        )
        handle.textField = uiView
        if uiView.placeholder != placeholder {
            uiView.placeholder = placeholder
        }
        if uiView.accessibilityLabel != accessibilityLabel {
            uiView.accessibilityLabel = accessibilityLabel
        }
        if !isComposing, (uiView.text ?? "") != text {
            uiView.text = text
            let endPos = uiView.endOfDocument
            uiView.selectedTextRange = uiView.textRange(from: endPos, to: endPos)
        }
    }

    static func dismantleUIView(_ uiView: OpenPathUITextField, coordinator: Coordinator) {
        uiView.delegate = nil
        uiView.removeTarget(
            coordinator,
            action: #selector(Coordinator.editingChanged(_:)),
            for: .editingChanged
        )
        if uiView.isFirstResponder {
            _ = uiView.resignFirstResponder()
        }
    }

    @MainActor
    final class Coordinator: NSObject, UITextFieldDelegate {
        private var boundText = ""
        private var lastObservedText = ""
        private var setBoundText: (@MainActor (String) -> Void)?
        private var onUserEdit: (@MainActor () -> Void)?
        private var onSubmit: (@MainActor () -> Void)?

        nonisolated override init() {
            super.init()
        }

        func bind(
            text: String,
            isComposingMarkedText: Bool,
            setText: @escaping @MainActor (String) -> Void,
            onUserEdit: @escaping @MainActor () -> Void,
            onSubmit: @escaping @MainActor () -> Void
        ) {
            self.boundText = text
            if !isComposingMarkedText {
                self.lastObservedText = text
            }
            self.setBoundText = setText
            self.onUserEdit = onUserEdit
            self.onSubmit = onSubmit
        }

        @objc func editingChanged(_ sender: UITextField) {
            var current = sender.text ?? ""
            if sender.markedTextRange != nil {
                if current != lastObservedText {
                    lastObservedText = current
                    onUserEdit?()
                    if boundText.isEmpty != current.isEmpty {
                        boundText = current
                        setBoundText?(current)
                    }
                }
                return
            }

            let normalized = RemoteFiles.normalizeOpenPathFieldInput(current)
            if normalized != current {
                current = normalized
                sender.text = normalized
                let endPos = sender.endOfDocument
                sender.selectedTextRange = sender.textRange(from: endPos, to: endPos)
            }
            if current != lastObservedText || current != boundText {
                lastObservedText = current
                onUserEdit?()
                if boundText != current {
                    boundText = current
                    setBoundText?(current)
                }
            }
        }

        func textField(
            _ textField: UITextField,
            shouldChangeCharactersIn range: NSRange,
            replacementString string: String
        ) -> Bool {
            if RemoteFiles.isBareReturnReplacement(string) {
                onSubmit?()
                return false
            }
            guard let edit = RemoteFiles.applyOpenPathTextReplacementWithCursor(
                current: textField.text ?? "",
                nsRange: range,
                replacement: string
            ) else {
                return true
            }
            textField.text = edit.text
            lastObservedText = edit.text
            if let pos = textField.position(
                from: textField.beginningOfDocument,
                offset: edit.cursorUtf16Offset
            ) {
                textField.selectedTextRange = textField.textRange(from: pos, to: pos)
            }
            onUserEdit?()
            if boundText != edit.text {
                boundText = edit.text
                setBoundText?(edit.text)
            }
            return false
        }

        func textFieldShouldReturn(_ textField: UITextField) -> Bool {
            onSubmit?()
            return false
        }
    }
}
