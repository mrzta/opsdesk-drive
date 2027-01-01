plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.plugin.compose")
}

val release = providers.environmentVariable("OPS_DESK_RELEASE").orElse("development").get()

android {
    namespace = "com.opsdesk.drive"
    compileSdk {
        version = release(37) { minorApiLevel = 2 }
    }
    buildToolsVersion = "37.0.0"

    defaultConfig {
        applicationId = "com.opsdesk.drive"
        minSdk = 26
        targetSdk = 37
        versionCode = providers.environmentVariable("OPS_DESK_VERSION_CODE").orElse("1").get().toInt()
        versionName = release.removePrefix("v")
        val server = providers.environmentVariable("OPS_DESK_DEFAULT_SERVER_URL").orElse("").get()
        buildConfigField("String", "DEFAULT_SERVER", "\"$server\"")
        ndk { abiFilters += listOf("arm64-v8a", "x86_64") }
    }

    // The same app, but Google Play updates its own and does not let apps do so.
    flavorDimensions += "from"
    productFlavors {
        create("github") { dimension = "from" }
        create("play") { dimension = "from" }
    }

    signingConfigs {
        create("given") {
            providers.environmentVariable("OPS_DESK_KEYSTORE").orNull?.let {
                storeFile = file(it)
                storePassword = System.getenv("KEYSTORE_PASSWORD")
                keyAlias = System.getenv("KEY_ALIAS")
                keyPassword = System.getenv("KEY_PASSWORD") ?: storePassword
            }
        }
    }
    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            signingConfig = signingConfigs.getByName("given").takeIf { it.storeFile != null }
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    buildFeatures {
        compose = true
        buildConfig = true
    }
    sourceSets["main"].kotlin.directories += "src/main/kotlin-ffi"
    // Compressed, as the recognition engine would otherwise make the download three times as large.
    packaging { jniLibs { useLegacyPackaging = true } }
    lint { checkReleaseBuilds = false }
}

dependencies {
    implementation(platform("androidx.compose:compose-bom:2026.12.00"))
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.material:material-icons-extended:1.7.8")
    implementation("androidx.activity:activity-compose:1.13.1")
    implementation("androidx.lifecycle:lifecycle-viewmodel-compose:2.11.1")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.11.1")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.11.0")
    implementation("net.java.dev.jna:jna:5.19.1@aar")
    // The scanner for the QR code of another device. It works without Google's services and asks nobody.
    implementation("androidx.camera:camera-camera2:1.7.0")
    implementation("androidx.camera:camera-view:1.7.0")
    implementation("com.google.zxing:core:3.6.0")
    // The camera library asks for an older one with a known hole.
    constraints { implementation("com.google.guava:guava:33.8.0-android") }
    // Runs the recognition model for photo search on the phone.
    implementation("com.microsoft.onnxruntime:onnxruntime-android:1.32.0")
    // Only for the tests, which run on the PC: ./gradlew :app:testGithubDebugUnitTest
    testImplementation("junit:junit:4.13.2")
}
