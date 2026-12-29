plugins {
    id("com.android.application") version "9.5.3" apply false
    id("org.jetbrains.kotlin.plugin.compose") version "2.5.0" apply false
}

buildscript {
    dependencies {
        // The Kotlin that comes with the Android plugin has to match the Compose one.
        classpath("org.jetbrains.kotlin:kotlin-gradle-plugin:2.5.0")
    }
}
