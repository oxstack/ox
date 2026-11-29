// Pinned build tools for the opt-in pilot. build-android-fcm.sh picks the
// Gradle release (see the README); the plugin stays pinned here.
plugins {
    id("com.android.application") version "8.13.2" apply false
    id("com.google.gms.google-services") version "4.4.4" apply false
}
