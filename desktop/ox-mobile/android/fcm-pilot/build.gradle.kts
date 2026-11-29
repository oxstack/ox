// Pinned build tools for the opt-in pilot. The Gradle distribution itself is
// pinned by build-android-fcm.sh (8.14.3, verified by SHA-256).
plugins {
    id("com.android.application") version "8.13.2" apply false
    id("com.google.gms.google-services") version "4.4.4" apply false
}
