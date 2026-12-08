package ai.eclosion.gateterm.android.onboarding

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.net.URI

class OnboardingConfigTest {
    @Test
    fun releasesUrlMatchesGatetermGitHubRepository() {
        val uri = URI(OnboardingConfig.RELEASES_URL)
        assertEquals("https", uri.scheme)
        assertEquals("github.com", uri.host)
        assertEquals("/CyberTianzun/Gateterm/releases/latest", uri.path)
        assertTrue(OnboardingConfig.RELEASES_URL.endsWith(OnboardingConfig.RELEASES_DISPLAY_URL))
    }

    @Test
    fun webSettingsHighlightAnchorsAreValidAndNonOverlappingForBothLocales() {
        val locales = listOf(
            "zh" to OnboardingConfig.webSettingsAnchors(isEnglish = false),
            "en" to OnboardingConfig.webSettingsAnchors(isEnglish = true),
        )
        for ((locale, anchors) in locales) {
            assertTrue("$locale tab rect out of bounds: ${anchors.tabRect}", anchors.tabRect.isValid())
            assertTrue("$locale qr rect out of bounds: ${anchors.qrRect}", anchors.qrRect.isValid())
            assertFalse("$locale highlight rects must not overlap", anchors.tabRect.overlaps(anchors.qrRect))
            assertTrue(
                "$locale tab rect should sit above qr rect",
                anchors.tabRect.bottom <= anchors.qrRect.top,
            )
        }
        assertTrue(OnboardingConfig.WEB_SETTINGS_QR_ASPECT_RATIO > 1f)
        assertEquals(4, OnboardingConfig.STEP_COUNT)
    }
}
