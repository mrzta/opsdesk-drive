package com.opsdesk.drive

/**
 * The decisions of the photo backup that cost photos if they are wrong, without anything of Android in them, so
 * that they can be tested without a phone.
 */

/** Under which names a photo of the phone is noted once it is backed up. */
class PhotoKeys(id: String, val addedAt: Long, size: Long, val modified: Long) {
    /** What versions before 1.0.1 wrote. */
    val older = "$id:$addedAt:$size"

    /** With when it was changed, as an edit can leave the size as it was. */
    val now = "$older:$modified"
}

/**
 * The hash that was noted for a photo, or null if it was not backed up as it is now. [noted] is what is written
 * under a name, or null. An empty note counts: it was backed up before hashes were written down.
 */
fun backedUpAs(keys: PhotoKeys, noted: (String) -> String?): String? =
    noted(keys.now)
        // Versions before 1.0.1 did not note when it was changed, so only for what was not changed since.
        ?: if (keys.modified <= keys.addedAt + 60) noted(keys.older) else null

/** Old enough to leave the phone, and backed up as it is now. Only these are read again and looked for in the drive. */
fun mayBeOffered(addedAt: Long, until: Long, backedUpAs: String?) = addedAt < until && backedUpAs != null

/** Of what was read on the phone, by its hash, only that which the drive says it [stored]. */
fun <T> inDrive(read: Map<String, List<T>>, stored: Collection<String>): List<T> =
    stored.distinct().flatMap { read[it].orEmpty() }

/** On the phone as it was when it was read. What was changed since, or is gone, stays out. */
fun sameAsRead(size: Long, changedAt: Long?, sizeNow: Long?, changedNow: Long?) =
    sizeNow == size && changedNow == changedAt
