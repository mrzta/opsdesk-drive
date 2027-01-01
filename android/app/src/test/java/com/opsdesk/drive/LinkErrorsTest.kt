package com.opsdesk.drive

import com.opsdesk.drive.ffi.DriveException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class LinkErrorsTest {
    @Test
    fun aCodeThatIsOverIsExplainedAndNotAskedAboutAgain() {
        for (over in listOf(DriveException.NotFound("gone"), DriveException.Integrity("another key"), DriveException.Crypto("aead"))) {
            assertEquals("This code does not work any more. Start again with a new one.", plainLink(over))
            assertTrue(endsLink(over))
            assertFalse(mayPass(over))
        }
        val taken = DriveException.Server(409u, "somebody else has answered this code already; say no on the new device")
        assertTrue(endsLink(taken))
        assertEquals("Somebody else has answered this code already; say no on the new device.", plainLink(taken))
    }

    @Test
    fun aWrongPasswordOrAMomentWithoutAConnectionDoesNotEndACode() {
        for (passing in listOf(DriveException.Network("reset"), DriveException.Server(429u, ""), DriveException.Server(503u, ""))) {
            assertTrue(mayPass(passing))
            assertFalse(endsLink(passing))
        }
        val wrong = DriveException.Server(403u, "the current password is wrong")
        assertFalse(endsLink(wrong) || mayPass(wrong))
        assertEquals("The current password is wrong.", plainLink(wrong))
    }
}
