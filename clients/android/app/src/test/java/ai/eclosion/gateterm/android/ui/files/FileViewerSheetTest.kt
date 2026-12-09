package ai.eclosion.gateterm.android.ui.files

import org.junit.Assert.assertEquals
import org.junit.Test

class FileViewerSheetTest {
    @Test
    fun singleDestroyRefDestroysAtMostOnceWhenDisposeRunsBeforeRelease() {
        val destroyed = mutableListOf<Any>()
        val ref = SingleDestroyRef<Any> { destroyed.add(it) }
        val view = Any()

        ref.attach(view)
        ref.dispose()
        ref.release(view)
        ref.dispose()

        assertEquals(listOf(view), destroyed)
    }

    @Test
    fun singleDestroyRefDestroysAtMostOnceWhenReleaseRunsBeforeDispose() {
        val destroyed = mutableListOf<Any>()
        val ref = SingleDestroyRef<Any> { destroyed.add(it) }
        val view = Any()

        ref.attach(view)
        ref.release(view)
        ref.dispose()
        ref.release(view)

        assertEquals(listOf(view), destroyed)
    }

    @Test
    fun singleDestroyRefIgnoresStaleReleaseAndCleansReplacedInstance() {
        val destroyed = mutableListOf<Any>()
        val ref = SingleDestroyRef<Any> { destroyed.add(it) }
        val first = Any()
        val second = Any()

        ref.attach(first)
        // Re-attaching a new view cleans up the previous one once
        ref.attach(second)
        assertEquals(listOf(first), destroyed)

        // Releasing the stale first view must not disturb the active second view
        ref.release(first)
        assertEquals(listOf(first), destroyed)

        // Disposing cleans up the active second view exactly once
        ref.dispose()
        ref.release(second)
        assertEquals(listOf(first, second), destroyed)
    }
}
