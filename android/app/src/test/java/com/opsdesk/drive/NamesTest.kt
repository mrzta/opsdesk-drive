package com.opsdesk.drive

import org.junit.Assert.assertEquals
import org.junit.Test

class NamesTest {
    @Test
    fun aNameThatIsFreeStaysAsItIs() {
        assertEquals("Holiday.jpg", freeName("Holiday.jpg", emptySet()))
        assertEquals("Holiday.jpg", freeName("Holiday.jpg", setOf("other.jpg")))
    }

    @Test
    fun aTakenNameGetsTheNextNumberBeforeItsEnding() {
        assertEquals("Holiday (2).jpg", freeName("Holiday.jpg", setOf("holiday.jpg")))
        assertEquals("Holiday (4).jpg", freeName("Holiday.jpg", setOf("holiday.jpg", "holiday (2).jpg", "holiday (3).jpg")))
        assertEquals("archive.tar (2).gz", freeName("archive.tar.gz", setOf("archive.tar.gz")))
    }

    @Test
    fun namesWithoutAnEndingOrWithOnlyADotInFrontGetTheNumberAtTheEnd() {
        assertEquals("Notes (2)", freeName("Notes", setOf("notes")))
        assertEquals(".profile (2)", freeName(".profile", setOf(".profile")))
    }

    @Test
    fun capitalsAndSpacesAroundANameMakeNoOtherName() {
        assertEquals("holiday.jpg", nameKey("  Holiday.JPG "))
        assertEquals("HOLIDAY (2).JPG", freeName("HOLIDAY.JPG", setOf("holiday.jpg")))
    }

    @Test
    fun anInvitationIsForThisServerHoweverItsAddressWasTyped() {
        for (typed in listOf("drive.example.com", "Drive.Example.com", "drive.example.com:443")) {
            assertEquals(true, samePlace(typed, "drive.example.com"))
        }
        for (other in listOf("", "drive.example.com:8443", "drive.example.co", "evil.example")) {
            assertEquals(false, samePlace("drive.example.com", other))
        }
    }

    @Test
    fun filesThatArriveTogetherDoNotReplaceEachOther() {
        // The first of a name keeps it, and so becomes the next version of what the drive has.
        assertEquals(
            listOf("a.txt", "a (2).txt", "a (3).txt", "b.txt"),
            distinctNames(listOf("a.txt", "a.txt", "A.TXT", "b.txt"), setOf("a.txt")).map { it.lowercase() },
        )
        // A number that the drive or an earlier one of them has is not given again.
        assertEquals(
            listOf("a.txt", "a (3).txt", "a (4).txt"),
            distinctNames(listOf("a.txt", "a.txt", "a.txt"), setOf("a (2).txt")),
        )
        assertEquals(listOf("a (2).txt", "a (2) (2).txt"), distinctNames(listOf("a (2).txt", "a (2).txt"), emptySet()))
        assertEquals(emptyList<String>(), distinctNames(emptyList(), setOf("a.txt")))
    }
}
