package com.opsdesk.drive

import java.time.Instant
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class UpdatesTest {
    @Test
    fun onlyANewerReleaseIsAnUpdate() {
        assertTrue(Updates.isOlder("1.1.9", "v1.1.10"))
        assertTrue(Updates.isOlder("1.1.9", "2.0.0"))
        assertFalse(Updates.isOlder("1.1.10", "1.1.10"))
        assertFalse(Updates.isOlder("1.1.10", "1.1.9"))
        assertFalse(Updates.isOlder("development", "1.1.9"))
        assertFalse(Updates.isOlder("1.1.9", "photo-model-1"))
    }

    @Test
    fun theAppFollowsADayAfterTheServer() {
        val release = Updates.Release("1.1.10", "https://example.com/app.apk", 1, Instant.parse("2027-01-01T12:00:00Z"))
        assertFalse(Updates.isDue(release, Instant.parse("2027-01-01T11:00:00Z")))
        assertFalse(Updates.isDue(release, Instant.parse("2027-01-02T11:59:59Z")))
        assertTrue(Updates.isDue(release, Instant.parse("2027-01-02T12:00:00Z")))
    }
}
