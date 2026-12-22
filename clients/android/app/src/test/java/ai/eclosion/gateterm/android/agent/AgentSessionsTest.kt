package ai.eclosion.gateterm.android.agent

import ai.eclosion.gateterm.android.wire.ControlJson
import ai.eclosion.gateterm.android.wire.ServerMsg
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.nio.charset.StandardCharsets

class AgentSessionsTest {
    private fun s(
        agent: String,
        sid: String,
        session: Long?,
        state: AgentState = AgentState.Idle,
        supports: Boolean? = null,
    ) = AgentSession(agent, sid, session, state, null, null, supports)

    @Test
    fun snapshotParsesSessionsAndOnlyTrustsExplicitTranscriptFlag() {
        val snap = AgentSessions.parseSnapshot(
            """{"sessions":[
                 {"agent_id":"codex","agent_session_id":"a","session":2,"state":"working","detail":"Bash",
                  "pending":null,"supports_transcript":true},
                 {"agent_id":"","agent_session_id":"x","state":"idle"}
               ],"transcript_enabled":true}""",
        )
        assertTrue(snap.transcriptEnabled)
        assertEquals(1, snap.sessions.size)
        val a = snap.sessions[0]
        assertEquals(2L, a.session)
        assertEquals(AgentState.Working, a.state)
        assertEquals("Bash", a.detail)
        assertNull(a.pending)
        assertEquals(true, a.supportsTranscript)

        assertFalse(AgentSessions.parseSnapshot("""{"sessions":[]}""").transcriptEnabled)
        assertFalse(AgentSessions.parseSnapshot("""{"sessions":[],"transcript_enabled":"true"}""").transcriptEnabled)
        assertFalse(AgentSessions.parseSnapshot("not json").transcriptEnabled)
    }

    @Test
    fun agentEventKeepsTranscriptSupportFromSnapshot() {
        var map = AgentSessions.replaceAll(listOf(s("codex", "a", 2, supports = true)))
        val payload = """{"type":"agent-event","agent_id":"codex","agent_session_id":"a","session":2,
            "state":"thinking","pending":null,"detail":null}"""
        val msg = ControlJson.parse(payload.toByteArray(StandardCharsets.UTF_8))
        assertTrue(msg is ServerMsg.AgentEvent)
        map = AgentSessions.applyEvent(map, (msg as ServerMsg.AgentEvent).session)
        assertEquals(AgentState.Thinking, map["codex a"]?.state)
        assertEquals(true, map["codex a"]?.supportsTranscript)
    }

    @Test
    fun doneRemovesTheSession() {
        var map = AgentSessions.replaceAll(listOf(s("codex", "a", 2), s("claude-code", "b", 2, AgentState.Done)))
        assertEquals(setOf("codex a"), map.keys)
        map = AgentSessions.applyEvent(map, s("codex", "a", 2, AgentState.Done))
        assertTrue(map.isEmpty())
    }

    @Test
    fun sessionListStatusTracksEventsAndFallsBackAfterAgentExit() {
        var map = AgentSessions.replaceAll(listOf(
            s("codex", "active", 7, AgentState.Thinking),
            s("claude-code", "idle", 7),
            s("pi", "elsewhere", 8, AgentState.Waiting),
            s("grok", "unmanaged", null, AgentState.Waiting),
        ))
        assertEquals("codex", AgentSessions.forSession(map, 7)?.agentId)
        val working = s("codex", "active", 7, AgentState.Working).copy(detail = "Bash")
        map = AgentSessions.applyEvent(map, working)
        assertEquals(working, AgentSessions.forSession(map, 7))
        val waiting = working.copy(state = AgentState.Waiting, pending = "approval-1")
        map = AgentSessions.applyEvent(map, waiting)
        assertEquals(waiting, AgentSessions.forSession(map, 7))
        map = AgentSessions.applyEvent(map, waiting.copy(state = AgentState.Done))
        assertEquals("claude-code", AgentSessions.forSession(map, 7)?.agentId)
        assertEquals(AgentState.Idle, AgentSessions.forSession(map, 7)?.state)
        map = AgentSessions.replaceAll(listOf(s("codex", "after-reconnect", 7)))
        assertEquals("after-reconnect", AgentSessions.forSession(map, 7)?.agentSessionId)
        assertNull(AgentSessions.forSession(map, 7)?.pending)
        assertNull(AgentSessions.forSession(map, 99))
    }

    @Test
    fun sessionListEmphasizesTheAgentNeedingAttentionRegardlessOfTranscriptSupport() {
        val states = listOf(AgentState.Idle, AgentState.Thinking, AgentState.Working, AgentState.Error, AgentState.Waiting)
        var map = AgentSessions.replaceAll(states.map { state ->
            s("agent-${state.wire}", state.wire, 7, state, supports = state == AgentState.Idle)
        })
        for (state in states.reversed()) {
            val selected = AgentSessions.forSession(map, 7)!!
            assertEquals(state, selected.state)
            map = AgentSessions.applyEvent(map, selected.copy(state = AgentState.Done))
        }
        assertNull(AgentSessions.forSession(map, 7))
    }

    @Test
    fun malformedAgentEventIsIgnoredNotFatal() {
        val msg = ControlJson.parse("""{"type":"agent-event","state":"idle"}""".toByteArray(StandardCharsets.UTF_8))
        assertTrue(msg is ServerMsg.Unknown)
    }

    /** 先 codex 后 claude:按状态挑出来的那个读不了记录时,聊天要看读得了的那个 */
    @Test
    fun chatPrefersAReadableAgentOverAHigherPriorityOne() {
        val map = AgentSessions.replaceAll(
            listOf(
                s("pi", "p", 3, AgentState.Waiting, supports = false),
                s("codex", "c", 3, AgentState.Idle, supports = true),
            ),
        )
        assertEquals("pi", AgentSessions.forSession(map, 3)?.agentId)
        assertEquals("codex", AgentSessions.chatAgentFor(map, 3)?.agentId)
        assertTrue(AgentSessions.chatAvailable(map, 3, transcriptEnabled = true))
        assertFalse(AgentSessions.chatAvailable(map, 3, transcriptEnabled = false))
        assertFalse(AgentSessions.chatAvailable(map, 4, transcriptEnabled = true))
        assertFalse(AgentSessions.chatAvailable(map, null, transcriptEnabled = true))
    }

    /** 事件先于快照到达时还不知道能不能读 —— 不开入口,等快照补齐 */
    @Test
    fun unknownTranscriptSupportDoesNotOpenChat() {
        val map = AgentSessions.applyEvent(emptyMap(), s("codex", "a", 2))
        assertFalse(AgentSessions.chatAvailable(map, 2, transcriptEnabled = true))
    }

    @Test
    fun snapshotParsesCwdAndAgentEventsPreserveIt() {
        val snap = AgentSessions.parseSnapshot(
            """{"sessions":[
                 {"agent_id":"claude-code","agent_session_id":"s1","session":5,"state":"working",
                  "cwd":"/Users/dev/project","supports_transcript":true}
               ],"transcript_enabled":true}""",
        )
        assertEquals(1, snap.sessions.size)
        assertEquals("/Users/dev/project", snap.sessions[0].cwd)

        var map = AgentSessions.replaceAll(snap.sessions)
        val wsEvent = """{"type":"agent-event","agent_id":"claude-code","agent_session_id":"s1","session":5,
            "state":"idle","pending":null,"detail":null}"""
        val msg = ControlJson.parse(wsEvent.toByteArray(StandardCharsets.UTF_8)) as ServerMsg.AgentEvent
        assertNull(msg.session.cwd)
        map = AgentSessions.applyEvent(map, msg.session)
        assertEquals(AgentState.Idle, map["claude-code s1"]?.state)
        assertEquals("/Users/dev/project", map["claude-code s1"]?.cwd)
        assertEquals(true, map["claude-code s1"]?.supportsTranscript)
    }

    @Test
    fun snapshotAndEventParseUnreadDoneAndProgressAndRejectMalformed() {
        val snap = AgentSessions.parseSnapshot(
            """{"sessions":[
                 {"agent_id":"codex","agent_session_id":"p0","session":1,"state":"working","progress":0,"unread_done":false},
                 {"agent_id":"codex","agent_session_id":"p42","session":1,"state":"thinking","progress":42},
                 {"agent_id":"codex","agent_session_id":"p100","session":1,"state":"waiting","progress":100},
                 {"agent_id":"codex","agent_session_id":"pfloat","session":1,"state":"working","progress":42.6},
                 {"agent_id":"codex","agent_session_id":"done1","session":1,"state":"idle","unread_done":true,"progress":55},
                 {"agent_id":"codex","agent_session_id":"badbool","session":1,"state":"working","progress":true,"unread_done":"true"},
                 {"agent_id":"codex","agent_session_id":"badneg","session":1,"state":"working","progress":-1,"unread_done":1},
                 {"agent_id":"codex","agent_session_id":"badhi","session":1,"state":"working","progress":101},
                 {"agent_id":"codex","agent_session_id":"badstr","session":1,"state":"working","progress":"50"}
               ],"transcript_enabled":false}""",
        )
        val byId = snap.sessions.associateBy { it.agentSessionId }

        assertEquals(0, byId["p0"]?.progress)
        assertEquals(0, byId["p0"]?.displayProgress)
        assertFalse(byId["p0"]!!.unreadDone)
        assertFalse(byId["p0"]!!.isUnreadDone)

        assertEquals(42, byId["p42"]?.progress)
        assertEquals(42, byId["p42"]?.displayProgress)

        assertEquals(100, byId["p100"]?.progress)
        assertEquals(100, byId["p100"]?.displayProgress)

        assertEquals(43, byId["pfloat"]?.progress)
        assertEquals(43, byId["pfloat"]?.displayProgress)

        val unreadIdle = byId["done1"]!!
        assertTrue(unreadIdle.unreadDone)
        assertTrue(unreadIdle.isUnreadDone)
        assertNull(unreadIdle.displayProgress)

        assertNull(byId["badbool"]?.progress)
        assertFalse(byId["badbool"]!!.unreadDone)
        assertNull(byId["badneg"]?.progress)
        assertFalse(byId["badneg"]!!.unreadDone)
        assertNull(byId["badhi"]?.progress)
        assertNull(byId["badstr"]?.progress)

        // Direct model checks for displayProgress & isUnreadDone
        assertNull(s("codex", "idle-p", 1, AgentState.Idle).copy(progress = 80).displayProgress)
        assertNull(s("codex", "done-p", 1, AgentState.Done).copy(progress = 80).displayProgress)
        assertFalse(s("codex", "work-u", 1, AgentState.Working).copy(unreadDone = true).isUnreadDone)

        // WS agent-event parsing parity
        val wsPayload = """{"type":"agent-event","agent_id":"codex","agent_session_id":"ws1","session":9,
            "state":"working","progress":65,"unread_done":true}"""
        val wsMsg = ControlJson.parse(wsPayload.toByteArray(StandardCharsets.UTF_8)) as ServerMsg.AgentEvent
        assertEquals(65, wsMsg.session.progress)
        assertEquals(65, wsMsg.session.displayProgress)
        assertTrue(wsMsg.session.unreadDone)
        assertFalse(wsMsg.session.isUnreadDone)

        // replaceAll normalizes progress to null on idle
        val map = AgentSessions.replaceAll(listOf(unreadIdle))
        assertNull(map[unreadIdle.key]?.progress)
        assertTrue(map[unreadIdle.key]!!.isUnreadDone)
    }

    @Test
    fun applyEventClearsOmittedUnreadDoneAndProgressWhilePreservingCwdAndTranscript() {
        val snap = AgentSessions.parseSnapshot(
            """{"sessions":[
                 {"agent_id":"claude-code","agent_session_id":"s1","session":5,"state":"working",
                  "progress":65,"unread_done":false,"cwd":"/work/repo","supports_transcript":true}
               ],"transcript_enabled":true}""",
        )
        var map = AgentSessions.replaceAll(snap.sessions)
        assertEquals(65, map["claude-code s1"]?.progress)

        // Subsequent working event omits progress -> must clear prior progress = 65
        val workingNoProg = ControlJson.parse(
            """{"type":"agent-event","agent_id":"claude-code","agent_session_id":"s1","session":5,
                "state":"working","detail":"Edit"}""".toByteArray(StandardCharsets.UTF_8),
        ) as ServerMsg.AgentEvent
        map = AgentSessions.applyEvent(map, workingNoProg.session)
        assertNull(map["claude-code s1"]?.progress)
        assertNull(map["claude-code s1"]?.displayProgress)
        assertEquals("/work/repo", map["claude-code s1"]?.cwd)
        assertEquals(true, map["claude-code s1"]?.supportsTranscript)

        // Turn completes with unread_done = true
        val finished = ControlJson.parse(
            """{"type":"agent-event","agent_id":"claude-code","agent_session_id":"s1","session":5,
                "state":"idle","unread_done":true,"progress":90,"detail":"Build succeeded"}""".toByteArray(StandardCharsets.UTF_8),
        ) as ServerMsg.AgentEvent
        map = AgentSessions.applyEvent(map, finished.session)
        assertTrue(map["claude-code s1"]!!.unreadDone)
        assertTrue(map["claude-code s1"]!!.isUnreadDone)
        assertNull(map["claude-code s1"]?.progress)
        assertEquals("/work/repo", map["claude-code s1"]?.cwd)
        assertEquals(true, map["claude-code s1"]?.supportsTranscript)

        // User views terminal -> server emits idle with omitted unread_done -> must clear back to false
        val readIdle = ControlJson.parse(
            """{"type":"agent-event","agent_id":"claude-code","agent_session_id":"s1","session":5,
                "state":"idle"}""".toByteArray(StandardCharsets.UTF_8),
        ) as ServerMsg.AgentEvent
        map = AgentSessions.applyEvent(map, readIdle.session)
        assertFalse(map["claude-code s1"]!!.unreadDone)
        assertFalse(map["claude-code s1"]!!.isUnreadDone)
        assertNull(map["claude-code s1"]?.progress)
        assertEquals("/work/repo", map["claude-code s1"]?.cwd)
        assertEquals(true, map["claude-code s1"]?.supportsTranscript)
    }

    @Test
    fun forSessionAndChatAgentPreferUnreadDoneOverPlainIdleAndBelowActive() {
        val plainIdle = s("claude-code", "plain-idle", 7, AgentState.Idle, supports = true)
        val unreadIdle = s("codex", "unread-idle", 7, AgentState.Idle, supports = true).copy(unreadDone = true)
        val thinking = s("opencode", "thinking", 7, AgentState.Thinking, supports = true)
        val working = s("pi", "working", 7, AgentState.Working, supports = true)
        val error = s("grok", "error", 7, AgentState.Error, supports = true)
        val waiting = s("agy", "waiting", 7, AgentState.Waiting, supports = true)

        assertEquals(0, s("x", "d", 7, AgentState.Done).effectivePriority)
        assertEquals(1, plainIdle.effectivePriority)
        assertEquals(2, unreadIdle.effectivePriority)
        assertEquals(3, thinking.effectivePriority)
        assertEquals(4, working.effectivePriority)
        assertEquals(5, error.effectivePriority)
        assertEquals(6, waiting.effectivePriority)

        var map = AgentSessions.replaceAll(listOf(plainIdle, unreadIdle, thinking, working, error, waiting))
        val expectedOrder = listOf(waiting, error, working, thinking, unreadIdle, plainIdle)
        for (expected in expectedOrder) {
            assertEquals(expected.agentSessionId, AgentSessions.forSession(map, 7)?.agentSessionId)
            assertEquals(expected.agentSessionId, AgentSessions.chatAgentFor(map, 7)?.agentSessionId)
            map = AgentSessions.applyEvent(map, expected.copy(state = AgentState.Done))
        }
        assertNull(AgentSessions.forSession(map, 7))
        assertNull(AgentSessions.chatAgentFor(map, 7))

        // Unreadable active agent wins forSession, while readable unreadIdle beats readable plainIdle in chatAgentFor
        val unreadableWorking = s("osc", "osc7501-7", 7, AgentState.Working, supports = false)
        val mixed = AgentSessions.replaceAll(listOf(plainIdle, unreadIdle, unreadableWorking))
        assertEquals("osc7501-7", AgentSessions.forSession(mixed, 7)?.agentSessionId)
        assertEquals("unread-idle", AgentSessions.chatAgentFor(mixed, 7)?.agentSessionId)
    }

    @Test
    fun classifyAgentDetailTrimsWhitespaceAndRecognizesNotices() {
        assertNull(classifyAgentDetail(null))
        assertNull(classifyAgentDetail(""))
        assertNull(classifyAgentDetail("   "))
        assertEquals(AgentDetail.Notice(AgentNoticeKind.Permission), classifyAgentDetail("permission_prompt"))
        assertEquals(AgentDetail.Notice(AgentNoticeKind.Permission), classifyAgentDetail(" permission_prompt "))
        assertEquals(AgentDetail.Notice(AgentNoticeKind.Idle), classifyAgentDetail("\tidle_prompt\n"))
        assertEquals(AgentDetail.Notice(AgentNoticeKind.Input), classifyAgentDetail("agent_needs_input"))
        assertEquals(AgentDetail.Notice(AgentNoticeKind.Choice), classifyAgentDetail("elicitation_dialog"))
        assertEquals(AgentDetail.Raw("Bash"), classifyAgentDetail(" Bash "))
        assertEquals(AgentDetail.Raw("Compiling crates..."), classifyAgentDetail("Compiling crates..."))
    }
}
