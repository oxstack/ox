// Isolated Gradle project for the opt-in Android Firebase pilot.
//
// The normal Android build stays in build-android.sh: aapt2, d8 and
// apksigner. This project exists only because the Firebase Messaging SDK is
// published as Maven artifacts whose manifest, resources and transitive
// dependencies have to be merged by the Android Gradle Plugin.

pluginManagement {
    repositories {
        google()
        mavenCentral()
        gradlePluginPortal()
    }
}

dependencyResolutionManagement {
    repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
    repositories {
        google()
        mavenCentral()
    }
}

rootProject.name = "OXMobileFirebasePilot"
include(":app")
