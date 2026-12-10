#if canImport(UIKit)
import SwiftUI
#endif
import XCTest
@testable import Gateterm

/// Ported from the Android unit tests so both clients keep the same wire and URL behaviour.
final class ProtocolTests: XCTestCase {
    private func json(_ msg: ClientMsg) -> String {
        String(decoding: Frame.decode(ControlJson.encode(msg))!.payload, as: UTF8.self)
    }

    private func parse(_ text: String) -> ServerMsg? { ControlJson.parse(Data(text.utf8)) }

    func testFrameRoundTrip() {
        let encoded = Frame.encode(channel: 0x01020304, payload: Data([9, 8, 7]), flags: 2)
        XCTAssertEqual([UInt8](encoded.prefix(5)), [4, 3, 2, 1, 2])
        XCTAssertEqual(Frame.decode(encoded), Frame.Decoded(channel: 0x01020304, flags: 2, payload: Data([9, 8, 7])))
        XCTAssertNil(Frame.decode(Data([1, 2, 3])))
    }

    func testHelloEscapesTokenQuotes() {
        let text = json(.hello(token: "a\"b"))
        XCTAssertTrue(text.contains("\"type\":\"hello\""))
        XCTAssertTrue(text.contains("\"token\":\"a\\\"b\""))
        XCTAssertTrue(text.contains("\"proto\":1"))
    }

    func testAttachAndResizeCarryColorsOnlyWhenGiven() {
        let colors = TermColors.fromRGB(fg: 0xD4D4D4, bg: 0x191A1B)
        XCTAssertEqual(colors, TermColors(fg: "#d4d4d4", bg: "#191a1b"))
        let attach = JSON(string: json(.attach(id: 1, channel: 1, lastSeq: nil, cols: 80, rows: 24, colors: colors)))!
        XCTAssertEqual(attach.object("colors")?.string("fg"), "#d4d4d4")
        XCTAssertTrue(attach.raw["last_seq"] is NSNull)
        XCTAssertNotNil(JSON(string: json(.resize(channel: 1, cols: 80, rows: 24, colors: colors)))?.object("colors"))
        XCTAssertNil(JSON(string: json(.resize(channel: 1, cols: 80, rows: 24, colors: nil)))?.raw["colors"])
        let newSession = JSON(string: json(.newSession(name: nil, command: ["zsh", "-l"], cwd: nil)))!
        XCTAssertTrue(newSession.raw["name"] is NSNull)
        XCTAssertEqual(newSession.array("command") as? [String], ["zsh", "-l"])
    }

    func testParseHelloOkErrorSessionsAndResized() {
        guard case let .helloOk(proto, os, cloud, win32) = parse(#"{"type":"hello-ok","proto":1,"os":"windows","cloud_server_id":"srv-1"}"#) else {
            return XCTFail()
        }
        XCTAssertEqual(proto, 1); XCTAssertEqual(os, "windows"); XCTAssertEqual(cloud, "srv-1"); XCTAssertTrue(win32)
        for (field, expected) in [("", true), (#","win32_input_mode":false"#, false), (#","win32_input_mode":true"#, true)] {
            guard case let .helloOk(_, _, _, win32) = parse(#"{"type":"hello-ok","proto":1,"os":"windows"\#(field)}"#) else { return XCTFail() }
            XCTAssertEqual(win32, expected)
        }
        guard case let .helloOk(_, linuxOs, _, linuxWin32) = parse(#"{"type":"hello-ok","proto":1,"os":"linux"}"#) else { return XCTFail() }
        XCTAssertEqual(linuxOs, "linux"); XCTAssertFalse(linuxWin32)
        guard case let .error(message, channel) = parse(#"{"type":"error","message":"bad hello"}"#) else { return XCTFail() }
        XCTAssertEqual(message, "bad hello"); XCTAssertNil(channel)
        guard case let .sessions(list) = parse(#"{"type":"sessions","sessions":[{"id":2,"name":"zsh","cols":80,"rows":24,"created_at":1,"cwd":"/Users/alice/work"}]}"#) else {
            return XCTFail()
        }
        XCTAssertEqual(list, [SessionInfo(id: 2, name: "zsh", cols: 80, rows: 24, createdAt: 1, cwd: "/Users/alice/work")])
        guard case let .resized(ch, cols, rows) = parse(#"{"type":"resized","channel":1,"cols":100,"rows":30}"#) else { return XCTFail() }
        XCTAssertEqual([Int(ch), cols, rows], [1, 100, 30])
        guard case let .clipboard(clipCh, clipText) = parse(#"{"type":"clipboard","channel":3,"text":"copied 文本"}"#) else { return XCTFail() }
        XCTAssertEqual(clipCh, 3)
        XCTAssertEqual(clipText, "copied 文本")
        guard case .unknown("clipboard") = parse(#"{"type":"clipboard","channel":3}"#) else { return XCTFail() }
        guard case .unknown("agent-event") = parse(#"{"type":"agent-event","agent_id":"codex"}"#) else { return XCTFail() }
    }

    func testDaemonStartupLink() throws {
        let parsed = try ConnectionUrl.parse("http://192.168.1.10:7683/#token=s3cret")
        XCTAssertEqual(parsed.webSocketURL, "ws://192.168.1.10:7683/ws")
        XCTAssertEqual(parsed.httpOrigin(), "http://192.168.1.10:7683")
        XCTAssertEqual(parsed.token, "s3cret")
        XCTAssertEqual(parsed.displayHost, "192.168.1.10:7683")
        XCTAssertNil(parsed.title)
        XCTAssertFalse(parsed.isLoopback)
    }

    func testUrlVariants() throws {
        XCTAssertEqual(try ConnectionUrl.parse("10.0.0.2:9000", tokenOverride: "abc").webSocketURL, "ws://10.0.0.2:9000/ws")
        XCTAssertEqual(try ConnectionUrl.parse("https://term.example/#token=x").webSocketURL, "wss://term.example/ws")
        XCTAssertEqual(try ConnectionUrl.parse("ws://host.internal:7683/ws#token=t").webSocketURL, "ws://host.internal:7683/ws")
        XCTAssertEqual(try ConnectionUrl.parse("http://h:1/#token=old", tokenOverride: "new").token, "new")
        XCTAssertEqual(try ConnectionUrl.parse("http://h:1/?token=from-query").token, "from-query")
        XCTAssertTrue(try ConnectionUrl.parse("http://127.0.0.1:7683/#token=a").isLoopback)
        XCTAssertTrue(try ConnectionUrl.parse("http://localhost:7683/#token=a").isLoopback)
        XCTAssertTrue(try ConnectionUrl.parse("http://0.0.0.0:7683/#token=a").isWildcardBind)
        XCTAssertNil(try ConnectionUrl.parse("http://192.168.0.4:7683/").token)
        XCTAssertTrue(ConnectionUrl.looksLikeURL("  https://x/#token=1 "))
        XCTAssertFalse(ConnectionUrl.looksLikeURL("not a url"))
        XCTAssertThrowsError(try ConnectionUrl.parse("   "))

        let withTitle = try ConnectionUrl.parse(
            "http://192.168.1.2:49152/#token=a%2Bb+%26%3D%23%E5%AF%86%E7%A0%81&title=%E7%A0%94%E5%8F%91+1%E5%8F%B7%2Ba%26b%3D%23%E6%B5%8B%E8%AF%95"
        )
        XCTAssertEqual(withTitle.token, "a+b &=#密码")
        XCTAssertEqual(withTitle.title, "研发 1号+a&b=#测试")

        let queryTitle = try ConnectionUrl.parse("http://192.168.1.2:7683/?token=t&title=Query+Box")
        XCTAssertEqual(queryTitle.token, "t")
        XCTAssertEqual(queryTitle.title, "Query Box")

        let bothTitles = try ConnectionUrl.parse("http://192.168.1.2:7683/?token=qt&title=Query+Box#token=ft&title=Fragment+Box")
        XCTAssertEqual(bothTitles.token, "ft")
        XCTAssertEqual(bothTitles.title, "Fragment Box")

        let withOverride = try ConnectionUrl.parse("http://192.168.1.2:7683/#token=old&title=Studio", tokenOverride: "new")
        XCTAssertEqual(withOverride.token, "new")
        XCTAssertEqual(withOverride.title, "Studio")

        XCTAssertNil(try ConnectionUrl.parse("http://192.168.1.2:7683/#token=t&title=%20%0D%0A").title)
        XCTAssertNil(try ConnectionUrl.parse("http://192.168.1.2:7683/#token=t&title=").title)
        XCTAssertEqual(try ConnectionUrl.parse("http://192.168.1.2:7683/#token=t&title=Mac%0D%0AStudio").title, "Mac Studio")
        XCTAssertEqual(try ConnectionUrl.parse("http://192.168.1.2:7683/#token=t&title=++Mac%0AMini%0DPro++").title, "Mac Mini Pro")

        let emoji130 = String(repeating: "%F0%9F%9A%80", count: 130)
        let capped = try ConnectionUrl.parse("http://192.168.1.2:7683/#token=t&title=\(emoji130)")
        XCTAssertEqual(capped.title?.unicodeScalars.count, 128)
        XCTAssertEqual(capped.title, String(repeating: "🚀", count: 128))

        let trimmedAfterCap = try ConnectionUrl.parse(
            "http://192.168.1.2:7683/#token=t&title=\(String(repeating: "a", count: 127))+b"
        )
        XCTAssertEqual(trimmedAfterCap.title, String(repeating: "a", count: 127))

        for bad in [
            "http://192.168.1.2:7683/#token=ok&title=%ZZ",
            "http://192.168.1.2:7683/#token=ok&title=%FF",
            "http://192.168.1.2:7683/#token=ok&title=%E",
            "http://192.168.1.2:7683/#token=%ZZ",
            "http://192.168.1.2:7683/#token=%FF",
        ] {
            XCTAssertThrowsError(try ConnectionUrl.parse(bad), bad) { error in
                XCTAssertEqual(error as? ConnectionUrlError, ConnectionUrlError(reason: "malformed"), bad)
            }
        }
    }

    func testQrFillsAddressAndTokenSeparately() throws {
        let result = try ConnectionQr.parse("http://192.168.1.2:49152/#token=a%2Bb+%26%3D%23%E5%AF%86%E7%A0%81")
        XCTAssertEqual(result, ScannedConnection(url: "ws://192.168.1.2:49152/ws", token: "a+b &=#密码", name: "192.168.1.2:49152"))
        XCTAssertEqual(try ConnectionQr.parse("http://[fd00::2]:9000/#token=t").url, "ws://[fd00::2]:9000/ws")
        XCTAssertEqual(try ConnectionQr.parse("https://term.example:9443/#token=t").url, "wss://term.example:9443/ws")
        XCTAssertEqual(try ConnectionQr.parse("http://192.168.1.2:7683/").token, "")

        let titled = try ConnectionQr.parse(
            "http://192.168.1.2:49152/#token=a%2Bb+%26%3D%23%E5%AF%86%E7%A0%81&title=%E7%A0%94%E5%8F%91+1%E5%8F%B7%2Ba%26b%3D%23%E6%B5%8B%E8%AF%95"
        )
        XCTAssertEqual(
            titled,
            ScannedConnection(url: "ws://192.168.1.2:49152/ws", token: "a+b &=#密码", name: "研发 1号+a&b=#测试")
        )
        XCTAssertEqual(try ConnectionQr.parse("http://192.168.1.2:7683/#token=t&title=%20%0D%0A").name, "192.168.1.2:7683")
        XCTAssertEqual(try ConnectionQr.parse("http://192.168.1.2:7683/?token=t&title=Query+Box").name, "Query Box")
        XCTAssertEqual(
            try ConnectionQr.parse("http://192.168.1.2:7683/?token=t&title=Query+Box#token=t&title=Fragment+Box").name,
            "Fragment Box"
        )
        let emoji130 = String(repeating: "%F0%9F%9A%80", count: 130)
        XCTAssertEqual(
            try ConnectionQr.parse("http://192.168.1.2:7683/#token=t&title=\(emoji130)").name,
            String(repeating: "🚀", count: 128)
        )
    }

    func testQrRejectsNonConnectionCodesAndNonRoutableTargets() {
        for raw in ["not a url", "javascript:alert(1)", "file:///etc/passwd", "http://0.0.0.0/", "http://127.0.0.1/",
                    "http://127.4.3.2/", "http://localhost/", "http://[::1]/", "http://[::]/", "http://user:pass@192.168.1.2/",
                    "http://host:0/", "http://host:70000/", "http://host/#token=%ZZ", "http://host/#token=%FF",
                    "http://192.168.1.2:7683/#token=ok&title=%ZZ", "http://192.168.1.2:7683/#token=ok&title=%FF",
                    "http://host/#token=" + String(repeating: "x", count: 8192)] {
            XCTAssertThrowsError(try ConnectionQr.parse(raw), raw) { error in
                XCTAssertEqual(error as? ConnectionUrlError, ConnectionUrlError(reason: "qr"), raw)
            }
        }
    }

    func testCloudLinkPrefersMostRecentConnection() {
        let a = ServerConnection(id: "a", name: "", url: "http://a", token: "t", createdAt: 0, lastUsedAt: 5, cloudServerId: "s")
        let b = ServerConnection(id: "b", name: "", url: "http://b", token: "t", createdAt: 0, lastUsedAt: 9, cloudServerId: "s")
        XCTAssertEqual(CloudLink.find([a, b], cloudServerId: "s")?.id, "b")
        XCTAssertNil(CloudLink.record([a], connectionId: "a", cloudServerId: "s"))
        XCTAssertEqual(CloudLink.record([a], connectionId: "a", cloudServerId: "x")?.first?.cloudServerId, "x")
    }

    func testPendingOpenIsConsumedOnceForTheTargetServer() {
        var tracker = PendingOpenTracker()
        tracker.onTap(PendingOpen(connectionId: "c", session: 3, notificationTag: "tag"))
        XCTAssertNil(tracker.onSessions(selectedServer: "other", sessions: []))
        let session = SessionInfo(id: 3, name: "", cols: 80, rows: 24, createdAt: 0)
        XCTAssertEqual(tracker.onSessions(selectedServer: "c", sessions: [session]), .open(3, notificationTag: "tag"))
        XCTAssertNil(tracker.onSessions(selectedServer: "c", sessions: [session]))
        tracker.onTap(PendingOpen(connectionId: "c", session: 4, notificationTag: nil))
        XCTAssertEqual(tracker.onSessions(selectedServer: "c", sessions: [session]), .sessionGone)
        tracker.onTap(PendingOpen(connectionId: "c", session: 4, notificationTag: nil))
        tracker.onConnectStart("d")
        XCTAssertNil(tracker.current)
    }

    func testAgentPushPayload() {
        let push = AgentPush.parse(["server_id": "srv", "session": "7", "agent_id": "codex", "kind": "permission", "tool_name": "Bash"])
        XCTAssertEqual(push?.tag, "srv:7:codex")
        XCTAssertEqual(push?.kind, .permission)
        XCTAssertNil(AgentPush.parse(["server_id": "srv", "session": "x", "agent_id": "codex", "kind": "waiting"]))
    }

    func testLocaleDefaultAndSystemResolution() {
        XCTAssertEqual(LocalePref.default, .auto)
        XCTAssertEqual(resolveLocale(.en, systemTags: ["zh-CN"]), .en)
        XCTAssertEqual(resolveLocale(.zhCN, systemTags: ["en-US"]), .zhCN)
        XCTAssertEqual(resolveLocale(.auto, systemTags: ["zh-Hans-CN", "en-US"]), .zhCN)
        XCTAssertEqual(resolveLocale(.auto, systemTags: ["en-US", "zh-Hans-US"]), .en)
        XCTAssertEqual(resolveLocale(.auto, systemTags: ["zh-Hant-TW"]), .zhCN)
        XCTAssertEqual(resolveLocale(.auto, systemTags: ["en_GB", "zh_CN"]), .en)
        XCTAssertEqual(resolveLocale(.auto, systemTags: ["fr-FR", "de-DE", "zh-Hans"]), .zhCN)
        XCTAssertEqual(resolveLocale(.auto, systemTags: ["fr-FR", "de-DE"]), .en)
        XCTAssertEqual(resolveLocale(.auto, systemTags: []), .en)
    }

    func testUserPromptsFilterIdentifiesRealPromptsAndStripsNonPromptBlocks() {
        let pureUser = ChatMessage(id: "u1", role: .user, ts: nil, blocks: [.text("Fix bug")])
        XCTAssertTrue(pureUser.isUserPrompt)
        XCTAssertEqual(pureUser.userPromptTextBlocks, ["Fix bug"])

        let mixedUser = ChatMessage(
            id: "u2",
            role: .user,
            ts: nil,
            blocks: [
                .toolResult(ok: true, text: "output"),
                .text("   "),
                .text("Now add tests"),
                .toolUse(name: "Read", input: "a.swift"),
                .text("Second line"),
            ]
        )
        XCTAssertTrue(mixedUser.isUserPrompt)
        XCTAssertEqual(mixedUser.userPromptTextBlocks, ["Now add tests", "Second line"])

        let pureToolResult = ChatMessage(id: "tr1", role: .user, ts: nil, blocks: [.toolResult(ok: true, text: "ok")])
        XCTAssertFalse(pureToolResult.isUserPrompt)
        XCTAssertEqual(pureToolResult.userPromptTextBlocks, [])

        let piToolTurn = ChatMessage(
            id: "pi1",
            role: .user,
            ts: nil,
            blocks: [.toolUse(name: "bash", input: "ls"), .toolResult(ok: true, text: "file.txt")]
        )
        XCTAssertFalse(piToolTurn.isUserPrompt)
        XCTAssertEqual(piToolTurn.userPromptTextBlocks, [])

        let blankUser = ChatMessage(id: "u-blank", role: .user, ts: nil, blocks: [.text("  \n\t ")])
        XCTAssertFalse(blankUser.isUserPrompt)
        XCTAssertEqual(blankUser.userPromptTextBlocks, [])

        let assistant = ChatMessage(id: "a1", role: .assistant, ts: nil, blocks: [.text("Sure")])
        XCTAssertFalse(assistant.isUserPrompt)
        XCTAssertEqual(assistant.userPromptTextBlocks, [])

        let system = ChatMessage(id: "s1", role: .system, ts: nil, blocks: [.text("System notice")])
        XCTAssertFalse(system.isUserPrompt)
        XCTAssertEqual(system.userPromptTextBlocks, [])

        let messages = [
            pureUser,
            assistant,
            pureToolResult,
            piToolTurn,
            system,
            mixedUser,
            blankUser,
        ]
        XCTAssertEqual(Chat.userPrompts(messages).map(\.id), ["u1", "u2"])
    }

    func testHarnessPrefixesAndCodexMarkerAreExcludedFromUserPrompts() {
        let harnessInputs = [
            "# AGENTS.md instructions\nDo X",
            "  <environment_context>\n<cwd>/repo</cwd>",
            "<permissions instructions>\nallow",
            "<developer_instructions>\nbe terse",
            "<system-reminder>hook output</system-reminder>",
            "<local-command-caveat>caveat</local-command-caveat>",
            "<command-name>/clear</command-name>",
            "This session is being continued from a previous conversation\nSummary...",
            "Context\n## My request for Codex:\n   \t ",
        ]
        for (idx, text) in harnessInputs.enumerated() {
            XCTAssertTrue(Chat.isHarnessUserText(text), "expected harness text at index \(idx)")
            let msg = ChatMessage(id: "h\(idx)", role: .user, ts: nil, blocks: [.text(text)])
            XCTAssertFalse(msg.isUserPrompt, "expected non-user-prompt at index \(idx)")
            XCTAssertEqual(msg.userPromptTextBlocks, [])
        }

        let codexPrompt = ChatMessage(
            id: "codex-real",
            role: .user,
            ts: nil,
            blocks: [.text("Preamble\n## My request for Codex:\nFix the crash")]
        )
        XCTAssertTrue(codexPrompt.isUserPrompt)
        XCTAssertEqual(codexPrompt.userPromptTextBlocks, ["Preamble\n## My request for Codex:\nFix the crash"])

        let mixedHarnessAndReal = ChatMessage(
            id: "mixed-harness",
            role: .user,
            ts: nil,
            blocks: [
                .toolResult(ok: true, text: "ok"),
                .text("<system-reminder>ignored</system-reminder>"),
                .text("Real prompt"),
            ]
        )
        XCTAssertTrue(mixedHarnessAndReal.isUserPrompt)
        XCTAssertEqual(mixedHarnessAndReal.userPromptTextBlocks, ["Real prompt"])
        XCTAssertTrue(Chat.hasUserPrompt([mixedHarnessAndReal]))
        XCTAssertFalse(Chat.hasUserPrompt([
            ChatMessage(id: "h-only", role: .user, ts: nil, blocks: [.text("<system-reminder>only</system-reminder>")]),
            ChatMessage(id: "a-only", role: .assistant, ts: nil, blocks: [.text("reply")]),
        ]))
    }

    func testUiPaletteMarkdownColorsMeetContrastAcrossBuiltinsAndFallbacks() {
        for theme in AppearanceCodec.builtins {
            let palette = theme.palette
            let headingContrast = contrast(palette.mdHeading, palette.background)
            let codeBgContrast = contrast(palette.mdCode, palette.background)
            let codePanel2Contrast = contrast(palette.mdCode, palette.panel2)
            XCTAssertGreaterThanOrEqual(headingContrast, 3.0, "\(theme.name) mdHeading contrast \(headingContrast)")
            XCTAssertGreaterThanOrEqual(codeBgContrast, 3.0, "\(theme.name) mdCode vs bg contrast \(codeBgContrast)")
            XCTAssertGreaterThanOrEqual(codePanel2Contrast, 3.0, "\(theme.name) mdCode vs panel2 contrast \(codePanel2Contrast)")
        }

        var oneHalfLight = AppearanceCodec.light2026
        oneHalfLight.name = "One Half Light"
        oneHalfLight.background = 0xFAFAFA
        oneHalfLight.foreground = 0x383A42
        oneHalfLight.ansi = [
            0x383A42, 0xE45649, 0x50A14F, 0xC18401,
            0x0184BC, 0xA626A4, 0x0997B3, 0xBABABA,
            0x4F525E, 0xE06C75, 0x98C379, 0xD8B36E,
            0x61AFEF, 0xC678DD, 0x56B6C2, 0xFFFFFF,
        ]
        let oneHalfPalette = oneHalfLight.palette
        XCTAssertGreaterThanOrEqual(contrast(oneHalfPalette.mdCode, oneHalfPalette.background), 3.0)
        XCTAssertGreaterThanOrEqual(contrast(oneHalfPalette.mdCode, oneHalfPalette.panel2), 3.0)

        var pale = AppearanceCodec.light2026
        pale.name = "Pale Solarized"
        pale.background = 0xFDF6E3
        pale.foreground = 0x586E75
        pale.ansi = [
            0x073642, 0xDC322F, 0x93A1A1, 0xEEE8D5,
            0x1D6FA5, 0xD33682, 0x93A1A1, 0xEEE8D5,
            0x002B36, 0xCB4B16, 0xEEE8D5, 0xFDF6E3,
            0x839496, 0x6C71C4, 0xEEE8D5, 0xFDF6E3,
        ]
        let palePalette = pale.palette
        XCTAssertEqual(palePalette.mdHeading, palePalette.accent)
        XCTAssertEqual(palePalette.mdCode, palePalette.accent)
        XCTAssertGreaterThanOrEqual(contrast(palePalette.mdHeading, palePalette.background), 3.0)
        XCTAssertGreaterThanOrEqual(contrast(palePalette.mdCode, palePalette.background), 3.0)
        XCTAssertGreaterThanOrEqual(contrast(palePalette.mdCode, palePalette.panel2), 3.0)

        var extreme = pale
        extreme.ansi[4] = 0xEEE8D5
        extreme.ansi[12] = 0xFDF6E3
        let extremePalette = extreme.palette
        XCTAssertEqual(extremePalette.mdHeading, extremePalette.foreground)
        XCTAssertEqual(extremePalette.mdCode, extremePalette.foreground)
        XCTAssertGreaterThanOrEqual(contrast(extremePalette.mdHeading, extremePalette.background), 3.0)
        XCTAssertGreaterThanOrEqual(contrast(extremePalette.mdCode, extremePalette.background), 3.0)
        XCTAssertGreaterThanOrEqual(contrast(extremePalette.mdCode, extremePalette.panel2), 3.0)

        var bgOnlyAccent = oneHalfLight
        bgOnlyAccent.ansi[2] = 0xD8B36E
        bgOnlyAccent.ansi[3] = 0xD8B36E
        bgOnlyAccent.ansi[6] = 0xD8B36E
        bgOnlyAccent.ansi[10] = 0xD8B36E
        bgOnlyAccent.ansi[11] = 0xD8B36E
        bgOnlyAccent.ansi[14] = 0xD8B36E
        bgOnlyAccent.ansi[4] = 0xC18401
        bgOnlyAccent.ansi[12] = 0xC18401
        let bgOnlyPalette = bgOnlyAccent.palette
        XCTAssertEqual(bgOnlyPalette.mdHeading, bgOnlyPalette.accent)
        XCTAssertEqual(bgOnlyPalette.mdCode, bgOnlyPalette.foreground)
        XCTAssertGreaterThanOrEqual(contrast(bgOnlyPalette.mdCode, bgOnlyPalette.panel2), 3.0)

        var shortAnsi = AppearanceCodec.dark2026
        shortAnsi.ansi = []
        let fallbackPalette = shortAnsi.palette
        XCTAssertEqual(fallbackPalette.mdHeading, shortAnsi.foreground)
        XCTAssertEqual(fallbackPalette.mdCode, shortAnsi.foreground)
    }

    func testMarkdownFfiParsingAndPureHelpers() {
        let md = """
        # H1 Title
        ### H3 Title

        ```rust
        fn main() {}
        ```

        - [x] done
        - [ ] todo
          - nested

        | Left | Center | Right |
        |:-----|:------:|------:|
        | **a** | `b` | c |

        [ok](https://example.com) [xss](javascript:alert(1))
        """
        let doc = parseMarkdown(text: md)
        let rootBlocks = doc.root.compactMap { idx -> FfiMdBlock? in
            let i = Int(idx)
            return doc.blocks.indices.contains(i) ? doc.blocks[i] : nil
        }

        let headings = rootBlocks.compactMap { block -> (UInt8, [FfiMdRun])? in
            if case let .heading(level, runs) = block { return (level, runs) }
            return nil
        }
        XCTAssertEqual(headings.count, 2)
        XCTAssertEqual(headings[0].0, 1)
        XCTAssertEqual(headings[0].1.map(\.text).joined(), "H1 Title")
        XCTAssertEqual(headings[1].0, 3)

        let codeBlocks = rootBlocks.compactMap { block -> (String?, String)? in
            if case let .codeBlock(lang, code) = block { return (lang, code) }
            return nil
        }
        XCTAssertEqual(codeBlocks.count, 1)
        XCTAssertEqual(codeBlocks[0].0, "rust")
        XCTAssertEqual(codeBlocks[0].1, "fn main() {}")

        let lists = rootBlocks.compactMap { block -> (Bool, UInt64, [FfiMdListItem])? in
            if case let .listBlock(ordered, start, items) = block { return (ordered, start, items) }
            return nil
        }
        XCTAssertEqual(lists.count, 1)
        XCTAssertFalse(lists[0].0)
        XCTAssertEqual(lists[0].2.count, 2)
        XCTAssertEqual(lists[0].2[0].checked, true)
        XCTAssertEqual(lists[0].2[1].checked, false)
        XCTAssertTrue(lists[0].2[1].children.contains { idx in
            let i = Int(idx)
            guard doc.blocks.indices.contains(i) else { return false }
            if case .listBlock = doc.blocks[i] { return true }
            return false
        })

        let tables = rootBlocks.compactMap { block -> ([FfiMdAlign], [FfiMdTableCell], [[FfiMdTableCell]])? in
            if case let .table(alignments, headers, rows) = block { return (alignments, headers, rows) }
            return nil
        }
        XCTAssertEqual(tables.count, 1)
        XCTAssertEqual(tables[0].0, [.left, .center, .right])
        XCTAssertEqual(tables[0].1.count, 3)
        XCTAssertEqual(tables[0].2.count, 1)
        XCTAssertTrue(tables[0].2[0][0].runs.first?.bold == true)
        XCTAssertTrue(tables[0].2[0][1].runs.first?.code == true)

        XCTAssertEqual(sanitizeMarkdownLinkUrl("  https://example.com/a  ")?.absoluteString, "https://example.com/a")
        XCTAssertEqual(sanitizeMarkdownLinkUrl("mailto:test@example.com")?.absoluteString, "mailto:test@example.com")
        XCTAssertNil(sanitizeMarkdownLinkUrl(nil))
        XCTAssertNil(sanitizeMarkdownLinkUrl(""))
        XCTAssertNil(sanitizeMarkdownLinkUrl("https://"))
        XCTAssertNil(sanitizeMarkdownLinkUrl("javascript:alert(1)"))
        XCTAssertNil(sanitizeMarkdownLinkUrl("data:text/html,x"))
        XCTAssertNil(sanitizeMarkdownLinkUrl("file:///etc/passwd"))
        XCTAssertNil(sanitizeMarkdownLinkUrl("https://example.com/\nbad"))

        XCTAssertEqual(markdownHeadingFontSize(1), 15.5)
        XCTAssertEqual(markdownHeadingFontSize(2), 14.5)
        XCTAssertEqual(markdownHeadingFontSize(3), 13.5)
    }

    func testFlattenDeepMarkdownBlocksPreservesLeafAndTaskStrikeThrough() {
        let deepQuoteDoc = parseMarkdown(text: String(repeating: "> ", count: 64) + "leaf")
        let flatQuote = flattenDeepMarkdownBlocks(indices: deepQuoteDoc.root, in: deepQuoteDoc)
        XCTAssertEqual(flatQuote.count, 1)
        XCTAssertFalse(flatQuote[0].strikeThrough)
        if case let .paragraph(runs) = deepQuoteDoc.blocks[flatQuote[0].blockIndex] {
            XCTAssertEqual(runs.map(\.text).joined(), "leaf")
        } else {
            XCTFail("Expected leaf paragraph from flattened deep blockquote")
        }

        let deepTaskMd = String(repeating: "> ", count: 20) + "- [x] done\n" +
            String(repeating: "> ", count: 20) + "- [ ] todo"
        let deepTaskDoc = parseMarkdown(text: deepTaskMd)
        let flatTasks = flattenDeepMarkdownBlocks(indices: deepTaskDoc.root, in: deepTaskDoc)
        XCTAssertEqual(flatTasks.count, 2)
        XCTAssertTrue(flatTasks[0].strikeThrough)
        XCTAssertFalse(flatTasks[1].strikeThrough)
        if case let .paragraph(firstRuns) = deepTaskDoc.blocks[flatTasks[0].blockIndex],
           case let .paragraph(secondRuns) = deepTaskDoc.blocks[flatTasks[1].blockIndex] {
            XCTAssertEqual(firstRuns.map(\.text).joined(), "done")
            XCTAssertEqual(secondRuns.map(\.text).joined(), "todo")
        } else {
            XCTFail("Expected paragraph leaves from flattened task list")
        }

        let deepListMd = (0..<40).map { String(repeating: "  ", count: $0) + "- item \($0)" }.joined(separator: "\n")
        let deepListDoc = parseMarkdown(text: deepListMd)
        let flatList = flattenDeepMarkdownBlocks(indices: deepListDoc.root, in: deepListDoc)
        XCTAssertEqual(flatList.count, 40)
        if case let .paragraph(lastRuns) = deepListDoc.blocks[flatList[39].blockIndex] {
            XCTAssertEqual(lastRuns.map(\.text).joined(), "item 39")
        } else {
            XCTFail("Expected last item paragraph in flattened 40-level list")
        }
    }

    #if canImport(UIKit)
    func testMarkdownAttributedRunsStyling() {
        let palette = AppearanceCodec.dark2026.palette
        let runs = [
            FfiMdRun(text: "both", bold: true, italic: true, strikethrough: true, code: false, link: nil, linkKind: .none),
            FfiMdRun(text: " ", bold: false, italic: false, strikethrough: false, code: false, link: nil, linkKind: .none),
            FfiMdRun(text: "code()", bold: false, italic: false, strikethrough: false, code: true, link: nil, linkKind: .none),
            FfiMdRun(text: " ", bold: false, italic: false, strikethrough: false, code: false, link: nil, linkKind: .none),
            FfiMdRun(text: "safe", bold: false, italic: false, strikethrough: false, code: false, link: "https://example.com", linkKind: .external),
            FfiMdRun(text: " ", bold: false, italic: false, strikethrough: false, code: false, link: nil, linkKind: .none),
            FfiMdRun(text: "evil", bold: false, italic: false, strikethrough: false, code: false, link: "javascript:alert(1)", linkKind: .external),
        ]
        let attr = buildMarkdownAttributedString(runs: runs, palette: palette, baseSize: 13.5)
        XCTAssertEqual(String(attr.characters), "both code() safe evil")
        let bothRun = attr.runs.first { String(attr[$0.range].characters) == "both" }
        XCTAssertNotNil(bothRun?.attributes[AttributeScopes.SwiftUIAttributes.FontAttribute.self])
        XCTAssertEqual(bothRun?.attributes[AttributeScopes.SwiftUIAttributes.StrikethroughStyleAttribute.self], Text.LineStyle.single)
        let safeRun = attr.runs.first { String(attr[$0.range].characters) == "safe" }
        XCTAssertEqual(safeRun?.attributes[AttributeScopes.FoundationAttributes.LinkAttribute.self]?.absoluteString, "https://example.com")
        XCTAssertEqual(safeRun?.attributes[AttributeScopes.SwiftUIAttributes.ForegroundColorAttribute.self], Color(rgb: palette.accent))
        XCTAssertEqual(safeRun?.attributes[AttributeScopes.SwiftUIAttributes.UnderlineStyleAttribute.self], Text.LineStyle.single)
        let evilRun = attr.runs.first { String(attr[$0.range].characters) == "evil" }
        XCTAssertNil(evilRun?.attributes[AttributeScopes.FoundationAttributes.LinkAttribute.self])
        let codeRun = attr.runs.first { String(attr[$0.range].characters) == "code()" }
        XCTAssertEqual(codeRun?.attributes[AttributeScopes.SwiftUIAttributes.ForegroundColorAttribute.self], Color(rgb: palette.mdCode))
        XCTAssertEqual(codeRun?.attributes[AttributeScopes.SwiftUIAttributes.BackgroundColorAttribute.self], Color(rgb: palette.panel2))
    }
    #endif
}
