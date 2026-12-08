package ai.eclosion.gateterm.android.onboarding

/**
 * Axis-aligned rectangle in normalized `[0, 1]` image coordinates.
 */
data class NormalizedRect(
    val left: Float,
    val top: Float,
    val width: Float,
    val height: Float,
) {
    val right: Float get() = left + width
    val bottom: Float get() = top + height

    fun isValid(): Boolean =
        left >= 0f && top >= 0f && width > 0f && height > 0f && right <= 1f && bottom <= 1f

    fun overlaps(other: NormalizedRect): Boolean =
        left < other.right && right > other.left && top < other.bottom && bottom > other.top
}

/**
 * Normalized highlight anchors for the localized Web Settings pairing QR screenshot.
 */
data class WebSettingsHighlightAnchors(
    val tabRect: NormalizedRect,
    val qrRect: NormalizedRect,
)

/**
 * Constants and highlight geometry for the first-launch onboarding tutorial.
 */
object OnboardingConfig {
    const val CURRENT_VERSION = 1
    const val RELEASES_URL = "https://github.com/CyberTianzun/Gateterm/releases/latest"
    const val RELEASES_DISPLAY_URL = "github.com/CyberTianzun/Gateterm/releases/latest"
    const val STEP_COUNT = 4
    const val WEB_SETTINGS_QR_ASPECT_RATIO = 1280f / 880f

    // Pixel coordinates locked to the deterministic 1280x880 Web Settings -> Mobile QR screenshots.
    private val WEB_SETTINGS_QR_RECT = NormalizedRect(
        left = 0.0391f,
        top = 0.2705f,
        width = 0.3312f,
        height = 0.4818f,
    )

    val WEB_SETTINGS_ANCHORS_ZH = WebSettingsHighlightAnchors(
        tabRect = NormalizedRect(
            left = 0.4366f,
            top = 0.1341f,
            width = 0.1172f,
            height = 0.0727f,
        ),
        qrRect = WEB_SETTINGS_QR_RECT,
    )

    val WEB_SETTINGS_ANCHORS_EN = WebSettingsHighlightAnchors(
        tabRect = NormalizedRect(
            left = 0.5637f,
            top = 0.1341f,
            width = 0.1356f,
            height = 0.0727f,
        ),
        qrRect = WEB_SETTINGS_QR_RECT,
    )

    fun webSettingsAnchors(isEnglish: Boolean): WebSettingsHighlightAnchors =
        if (isEnglish) WEB_SETTINGS_ANCHORS_EN else WEB_SETTINGS_ANCHORS_ZH
}
