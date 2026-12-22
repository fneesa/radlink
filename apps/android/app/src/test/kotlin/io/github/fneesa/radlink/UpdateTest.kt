package io.github.fneesa.radlink

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class UpdateTest {
    private fun release(tag: String, file: String) =
        """{"tag_name":"$tag","html_url":"https://github.com/x","assets":[{"name":"$file"}]}"""

    @Test
    fun only_a_newer_release_with_an_app_counts() {
        val apk = "RADLINK-0.1.50.apk"
        assertEquals("0.1.50", newer("0.1.9", release("v0.1.50", apk)))
        assertEquals("0.2.0", newer("0.1.50", release("v0.2.0", apk)))
        assertNull(newer("0.1.50", release("v0.1.50", apk)))
        assertNull(newer("0.1.50", release("v0.1.9", apk)))
        assertNull("only the Windows program", newer("0.1.9", release("v0.1.50", "RADLINK-Setup.exe")))
        assertNull(newer("0.1.9", release("nightly", apk)))
        assertNull(newer("0.1.9", "<html>"))
    }
}
