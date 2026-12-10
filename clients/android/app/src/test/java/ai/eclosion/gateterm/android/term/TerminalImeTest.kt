package ai.eclosion.gateterm.android.term

import android.text.InputType
import android.view.inputmethod.EditorInfo
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class TerminalImeTest {
    private fun ByteArray.text() = toString(Charsets.UTF_8)

    @Test
    fun inputTypeRequestsPlainNoSuggestionsTextWithoutPasswordVariation() {
        val inputClass = TerminalIme.INPUT_TYPE and InputType.TYPE_MASK_CLASS
        val variation = TerminalIme.INPUT_TYPE and InputType.TYPE_MASK_VARIATION
        val flags = TerminalIme.INPUT_TYPE and InputType.TYPE_MASK_FLAGS

        assertEquals(InputType.TYPE_CLASS_TEXT, inputClass)
        assertEquals(InputType.TYPE_TEXT_VARIATION_NORMAL, variation)
        assertNotEquals(InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD, variation)
        assertNotEquals(InputType.TYPE_TEXT_VARIATION_PASSWORD, variation)
        assertNotEquals(InputType.TYPE_TEXT_VARIATION_WEB_PASSWORD, variation)
        assertTrue(flags and InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS != 0)
        assertEquals(0, flags and InputType.TYPE_TEXT_FLAG_AUTO_CORRECT)
        assertEquals(0, flags and InputType.TYPE_TEXT_FLAG_CAP_CHARACTERS)
        assertEquals(0, flags and InputType.TYPE_TEXT_FLAG_CAP_WORDS)
        assertEquals(0, flags and InputType.TYPE_TEXT_FLAG_CAP_SENTENCES)

        assertTrue(TerminalIme.IME_OPTIONS and EditorInfo.IME_FLAG_NO_FULLSCREEN != 0)
        assertTrue(TerminalIme.IME_OPTIONS and EditorInfo.IME_FLAG_NO_EXTRACT_UI != 0)
        assertEquals(EditorInfo.IME_ACTION_NONE, TerminalIme.IME_OPTIONS and EditorInfo.IME_MASK_ACTION)
    }

    @Test
    fun finishComposingTextFlushesPendingComposingBufferOnce() {
        val session = TerminalImeSession()
        val keyboard = TerminalKeyboard("linux")

        session.onSetComposingText("ls")
        assertTrue(session.composing)

        val first = session.onFinishComposingText(
            pendingEditable = "ls",
            inputEnabled = true,
            keyboard = keyboard,
            softModifiers = KeyModifiers(),
            modifyOtherKeys = 0,
            kittyKeyboardFlags = 0,
        )
        assertEquals("ls", first.bytes.text())
        assertFalse(session.composing)

        val second = session.onFinishComposingText(
            pendingEditable = "ls",
            inputEnabled = true,
            keyboard = keyboard,
            softModifiers = KeyModifiers(),
            modifyOtherKeys = 0,
            kittyKeyboardFlags = 0,
        )
        assertEquals("", second.bytes.text())
    }

    @Test
    fun commitTextReplacesComposingWithoutDoubleEmissionOnFollowingFinish() {
        val session = TerminalImeSession()
        val keyboard = TerminalKeyboard("linux")

        session.onSetComposingText("ni")
        val commit = session.onCommitText(
            text = "你好",
            inputEnabled = true,
            keyboard = keyboard,
            softModifiers = KeyModifiers(ctrl = true),
            modifyOtherKeys = 0,
            kittyKeyboardFlags = 0,
        )
        assertEquals("你好", commit.bytes.text())
        assertFalse(commit.consumeModifiers)
        assertFalse(session.composing)

        val trailingFinish = session.onFinishComposingText(
            pendingEditable = "",
            inputEnabled = true,
            keyboard = keyboard,
            softModifiers = KeyModifiers(),
            modifyOtherKeys = 0,
            kittyKeyboardFlags = 0,
        )
        assertEquals("", trailingFinish.bytes.text())
    }

    @Test
    fun singleAsciiCommitWithSoftModifierStillEncodesShortcutAndConsumesModifier() {
        val session = TerminalImeSession()
        val keyboard = TerminalKeyboard("linux")

        session.onSetComposingText("c")
        val commit = session.onCommitText(
            text = "c",
            inputEnabled = true,
            keyboard = keyboard,
            softModifiers = KeyModifiers(ctrl = true),
            modifyOtherKeys = 0,
            kittyKeyboardFlags = 0,
        )
        assertEquals("\u0003", commit.bytes.text())
        assertTrue(commit.consumeModifiers)
        assertFalse(session.composing)
    }

    @Test
    fun cancellingOrEmptyingComposingClearsComposingStateWithoutEmitting() {
        val session = TerminalImeSession()
        val keyboard = TerminalKeyboard("linux")

        session.onSetComposingText("ni")
        session.onSetComposingText("")
        assertFalse(session.composing)
        assertEquals(
            "",
            session.onFinishComposingText("ni", true, keyboard, KeyModifiers(), 0, 0).bytes.text(),
        )

        session.onSetComposingText("n")
        session.onAfterComposingDelete(remainingLength = 1)
        assertTrue(session.composing)
        session.onAfterComposingDelete(remainingLength = 0)
        assertFalse(session.composing)
    }
}
