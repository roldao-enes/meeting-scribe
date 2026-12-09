plugins {
    id("com.android.application")
}

// Version comes from Cargo (scripts/android.sh passes it), so a release has one source of truth.
val appVersionName = (findProperty("appVersionName") as String?) ?: "0.1.0"
val appVersionCode = ((findProperty("appVersionCode") as String?) ?: "1").toInt()

android {
    namespace = "app.meetingscribe.app"
    compileSdk = 36

    defaultConfig {
        applicationId = "app.meetingscribe.app"
        minSdk = 26
        targetSdk = 36
        versionCode = appVersionCode
        versionName = appVersionName
        ndk { abiFilters += listOf("arm64-v8a") }
    }
}
