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
    @FocusState private var inputFocused: Bool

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
                        TextField(
                            L.t("open_path_title"),
                            text: $inputText,
                            prompt: Text(verbatim: placeholderText)
                        )
                        .font(.system(.body, design: .monospaced))
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .focused($inputFocused)
                        .submitLabel(.go)
                        .onSubmit { handleSubmit() }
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
        .onAppear {
            inputFocused = true
        }
        .task {
            if !inputFocused {
                inputFocused = true
            }
        }
        .onChange(of: initialText) { _, next in
            let normalized = next.isEmpty ? "" : joinSoftWrappedPathInput(raw: next)
            if normalized != inputText {
                cancelInFlightOnEdit()
                inputText = normalized
            }
        }
        .onChange(of: inputText) { oldValue, newValue in
            guard newValue != oldValue else { return }
            cancelInFlightOnEdit()
            let normalized = RemoteFiles.normalizeOpenPathFieldInput(newValue)
            if normalized != newValue {
                inputText = normalized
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
        if !inputText.isEmpty {
            cancelInFlightOnEdit()
            inputText = ""
        }
        inputFocused = true
    }

    @MainActor
    private func handlePaste() {
        if let clip = UIPasteboard.general.string, !clip.isEmpty {
            let joined = joinSoftWrappedPathInput(raw: clip)
            if joined != inputText {
                cancelInFlightOnEdit()
                inputText = joined
            }
        }
        inputFocused = true
    }

    @MainActor
    private func handleCancel() {
        submitTask?.cancel()
        submitTask = nil
        submitState.onTextEdited()
        inputFocused = false
        onCancel()
    }

    @MainActor
    private func handleSubmit() {
        guard !submitState.submitting else { return }
        submitTask?.cancel()
        let submitRevision = submitState.beginSubmit()
        let rawSnapshot = inputText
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
                inputFocused = false
                onResolved(resolved)
            } catch is CancellationError {
                return
            } catch let err as RemoteFileError {
                guard !Task.isCancelled else { return }
                submitState.finishError(err, for: submitRevision)
                if submitState.revision == submitRevision {
                    submitTask = nil
                    inputFocused = true
                }
            } catch {
                guard !Task.isCancelled else { return }
                submitState.finishError(.network(message: error.localizedDescription), for: submitRevision)
                if submitState.revision == submitRevision {
                    submitTask = nil
                    inputFocused = true
                }
            }
        }
    }
}
