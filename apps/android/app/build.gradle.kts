plugins {
    id("com.android.application")
}

// Set by the release workflow, for example -PappVersion=0.1.43.
val appVersion = (findProperty("appVersion") as String?) ?: "0.0.1"
val (major, minor, patch) = appVersion.split(".").map { it.toInt() }

android {
    namespace = "io.github.fneesa.radlink"
    compileSdk { version = release(37) { minorApiLevel = 2 } }

    defaultConfig {
        // Can never change once people have installed the app.
        applicationId = "io.github.fneesa.radlink"
        minSdk = 21
        targetSdk = 36
        versionName = appVersion
        versionCode = major * 1_000_000 + minor * 10_000 + patch
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
        // x86_64 is for emulators and Chromebooks; no handheld uses 32-bit x86 any more.
        ndk { abiFilters += listOf("arm64-v8a", "armeabi-v7a", "x86_64") }
    }
    buildFeatures { buildConfig = true }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

dependencies {
    implementation("com.squareup.okhttp3:okhttp:5.5.1")
    implementation("io.livekit:livekit-android:2.32.0")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.11.0")
    implementation("androidx.core:core:1.16.0")
    implementation("androidx.media:media:1.7.1")
    implementation("com.journeyapps:zxing-android-embedded:4.3.0")
    testImplementation("junit:junit:4.13.2")
    testImplementation("com.squareup.okhttp3:mockwebserver3:5.5.1")
    // Android has this built in, the JVM of the tests does not.
    testImplementation("org.json:json:20261213")
    androidTestImplementation("androidx.test:runner:1.7.0")
    androidTestImplementation("androidx.test:rules:1.7.0")
    androidTestImplementation("androidx.test.ext:junit:1.3.0")
    androidTestImplementation("androidx.test.uiautomator:uiautomator:2.3.0")
}
