package com.opsdesk.drive

/** The drive takes names with the same key for the same name. */
fun nameKey(name: String) = name.trim().lowercase()

/** [wanted], or that with a number if [taken] has its key. */
fun freeName(wanted: String, taken: Set<String>): String {
    if (nameKey(wanted) !in taken) return wanted
    val dot = wanted.lastIndexOf('.').takeIf { it > 0 } ?: wanted.length
    return generateSequence(2) { it + 1 }.map { "${wanted.take(dot)} ($it)${wanted.drop(dot)}" }
        .first { nameKey(it) !in taken }
}

/**
 * For files that arrive together: the first of a name keeps it, and becomes the next version of what has it in
 * the drive. The others get names that are free, as they would replace the first one. [there] is in the drive.
 */
fun distinctNames(names: List<String>, there: Set<String>): List<String> {
    val given = HashSet<String>()
    return names.map { name ->
        (if (nameKey(name) in given) freeName(name, given + there) else name).also { given += nameKey(it) }
    }
}
