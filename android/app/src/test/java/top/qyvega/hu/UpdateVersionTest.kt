package top.qyvega.hu

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class UpdateVersionTest {
    @Test fun manifestAndNumericOrder() {
        assertEquals(BuildConfig.VERSION_CODE, UpdateVersion.code(BuildConfig.VERSION_NAME))
        assertEquals(3000, UpdateVersion.code("0.3.0"))
        assertEquals(3009, UpdateVersion.code("0.3.9"))
        assertEquals(3010, UpdateVersion.code("0.3.10"))
        assertEquals(1_000_000, UpdateVersion.code("1.0.0"))
    }

    @Test fun packagesCannotCrossUpdateChannels() {
        val release = "hu-android-0.3.1.apk"
        val preview = "hu-android-0.3.1-preview.apk"
        assertEquals(3001, UpdateVersion.artifact(release, "release"))
        assertEquals(3001, UpdateVersion.artifact(preview, "preview"))
        assertNull(UpdateVersion.artifact(release, "preview"))
        assertNull(UpdateVersion.artifact(preview, "release"))
        assertNull(UpdateVersion.artifact(preview, "debug"))
    }

    @Test fun rejectInvalidVersionsAndOtherAttachments() {
        listOf("0.0.0", "0.03.1", "0.3", "0.3.0-rc", "0.3.1000", "2100.0.1", "999999999999.0.0").forEach {
            assertNull(UpdateVersion.code(it))
        }
        assertNull(UpdateVersion.artifact("hu-android-0.3.1.apk.sha256", "release"))
        assertNull(UpdateVersion.artifact("other-0.3.1.apk", "release"))
    }
}
