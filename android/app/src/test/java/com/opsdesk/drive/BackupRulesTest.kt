package com.opsdesk.drive

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class BackupRulesTest {
    private val photo = PhotoKeys("41", addedAt = 1_000, size = 5_000, modified = 1_000)

    @Test
    fun aPhotoIsNotedWithWhenItWasChanged() {
        assertEquals("41:1000:5000", photo.older)
        assertEquals("41:1000:5000:1000", photo.now)
    }

    @Test
    fun whatWasNotedForAPhotoAsItIsNowCounts() {
        val notes = mapOf(photo.now to "abc")
        assertEquals("abc", backedUpAs(photo, notes::get))
        assertNull(backedUpAs(photo, emptyMap<String, String>()::get))
    }

    @Test
    fun aPhotoThatWasEditedSinceIsNotBackedUp() {
        val notes = mapOf(photo.now to "abc", photo.older to "abc")
        // The same size, as an edit can leave it.
        val edited = PhotoKeys("41", addedAt = 1_000, size = 5_000, modified = 9_000)
        assertNull(backedUpAs(edited, notes::get))
        // Another photo that got the number of one that was removed.
        assertNull(backedUpAs(PhotoKeys("41", addedAt = 2_000, size = 5_000, modified = 2_000), notes::get))
        assertNull(backedUpAs(PhotoKeys("41", addedAt = 1_000, size = 5_001, modified = 1_000), notes::get))
    }

    @Test
    fun aNoteFromBefore101CountsOnlyForWhatWasNotChangedSince() {
        val notes = mapOf(photo.older to "abc")
        assertEquals("abc", backedUpAs(photo, notes::get))
        // The phone writes the file within a minute of adding it.
        assertEquals("abc", backedUpAs(PhotoKeys("41", addedAt = 1_000, size = 5_000, modified = 1_060), notes::get))
        assertNull(backedUpAs(PhotoKeys("41", addedAt = 1_000, size = 5_000, modified = 1_061), notes::get))
    }

    @Test
    fun aNoteWithoutAHashStillSaysBackedUp() {
        assertEquals("", backedUpAs(photo, mapOf(photo.now to "")::get))
        // And is not looked up under the older name then.
        assertEquals("", backedUpAs(photo, mapOf(photo.now to "", photo.older to "abc")::get))
    }

    @Test
    fun onlyOldPhotosThatAreBackedUpAreOffered() {
        assertTrue(mayBeOffered(addedAt = 99, until = 100, backedUpAs = "abc"))
        assertTrue(mayBeOffered(addedAt = 99, until = 100, backedUpAs = ""))
        assertFalse("not old enough", mayBeOffered(addedAt = 100, until = 100, backedUpAs = "abc"))
        assertFalse("not backed up", mayBeOffered(addedAt = 1, until = 100, backedUpAs = null))
    }

    @Test
    fun onlyWhatTheDriveHasByteForByteCanLeaveThePhone() {
        val read = mapOf("abc" to listOf("first", "its twin"), "def" to listOf("second"))
        assertEquals(listOf("first", "its twin"), inDrive(read, listOf("abc")))
        assertEquals(emptyList<String>(), inDrive(read, emptyList()))
        // A server that names something it was not asked about, or the same twice, adds nothing.
        assertEquals(listOf("second"), inDrive(read, listOf("def", "xyz", "def")))
    }

    @Test
    fun whatWasChangedOrRemovedSinceItWasReadStays() {
        assertTrue(sameAsRead(size = 5_000, changedAt = 7, sizeNow = 5_000, changedNow = 7))
        assertTrue(sameAsRead(size = 5_000, changedAt = null, sizeNow = 5_000, changedNow = null))
        assertFalse(sameAsRead(size = 5_000, changedAt = 7, sizeNow = 5_001, changedNow = 7))
        assertFalse(sameAsRead(size = 5_000, changedAt = 7, sizeNow = 5_000, changedNow = 8))
        assertFalse(sameAsRead(size = 5_000, changedAt = 7, sizeNow = 5_000, changedNow = null))
        assertFalse("gone from the phone", sameAsRead(size = 5_000, changedAt = null, sizeNow = null, changedNow = null))
    }
}
