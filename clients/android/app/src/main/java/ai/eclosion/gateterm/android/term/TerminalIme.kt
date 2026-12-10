package ai.eclosion.gateterm.android.term

import android.text.InputType
import android.view.inputmethod.EditorInfo

internal object TerminalIme {
    // 必须用 TYPE_CLASS_TEXT（TYPE_NULL 在 Gboard / 三星等键盘上常不弹盘或破坏中文输入），
    // 但不能带 VISIBLE_PASSWORD 等密码变体：小米 MIUI/HyperOS 等国产 ROM 会按密码框强行拉起安全键盘。
    const val INPUT_TYPE: Int =
        InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS

    const val IME_OPTIONS: Int =
        EditorInfo.IME_FLAG_NO_FULLSCREEN or
            EditorInfo.IME_FLAG_NO_EXTRACT_UI or
            EditorInfo.IME_ACTION_NONE
}

internal class ImeCommit(
    val bytes: ByteArray,
    val consumeModifiers: Boolean,
) {
    companion object {
        val Empty = ImeCommit(ByteArray(0), consumeModifiers = false)
    }
}

internal class TerminalImeSession {
    var composing: Boolean = false
        private set

    fun reset() {
        composing = false
    }

    fun onSetComposingText(text: CharSequence?) {
        composing = !text.isNullOrEmpty()
    }

    fun onAfterComposingDelete(remainingLength: Int) {
        if (remainingLength <= 0) composing = false
    }

    fun onCommitText(
        text: CharSequence?,
        inputEnabled: Boolean,
        keyboard: TerminalKeyboard,
        softModifiers: KeyModifiers,
        modifyOtherKeys: Int,
        kittyKeyboardFlags: Int,
    ): ImeCommit {
        val wasComposing = composing
        composing = false
        return encode(text, wasComposing, inputEnabled, keyboard, softModifiers, modifyOtherKeys, kittyKeyboardFlags)
    }

    fun onFinishComposingText(
        pendingEditable: CharSequence?,
        inputEnabled: Boolean,
        keyboard: TerminalKeyboard,
        softModifiers: KeyModifiers,
        modifyOtherKeys: Int,
        kittyKeyboardFlags: Int,
    ): ImeCommit {
        val wasComposing = composing
        composing = false
        if (!wasComposing) return ImeCommit.Empty
        return encode(pendingEditable, wasComposing = true, inputEnabled, keyboard, softModifiers, modifyOtherKeys, kittyKeyboardFlags)
    }

    private fun encode(
        text: CharSequence?,
        wasComposing: Boolean,
        inputEnabled: Boolean,
        keyboard: TerminalKeyboard,
        softModifiers: KeyModifiers,
        modifyOtherKeys: Int,
        kittyKeyboardFlags: Int,
    ): ImeCommit {
        if (!inputEnabled || text.isNullOrEmpty()) return ImeCommit.Empty
        val value = text.toString()
        val asciiKey = value.length == 1 && value[0].code in 32..126
        val modifiers = if (wasComposing && !asciiKey) KeyModifiers() else softModifiers
        val bytes = keyboard.committedText(
            value,
            modifiers,
            modifyOtherKeys,
            kittyKeyboardFlags = kittyKeyboardFlags,
        )
        val consumeModifiers = (!wasComposing || asciiKey) && value.length == 1 && value[0].code < 128 &&
            TerminalKey.fromAscii(value[0]) != null
        return ImeCommit(bytes, consumeModifiers)
    }
}
