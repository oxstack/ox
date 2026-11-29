// The opt-in Android Firebase pilot.
//
// build-android-fcm.sh supplies every path and the debug key. Nothing here
// points at a checked-in Firebase project file: the path is validated to be
// outside the git checkout before this build runs.

plugins {
    id("com.android.application")
    id("com.google.gms.google-services")
}

fun requiredProperty(name: String): String =
    providers.gradleProperty(name).orNull
        ?: throw GradleException("missing -P$name; run desktop/ox-mobile/build-android-fcm.sh")

val abi = requiredProperty("ox.abi")
val nativeLibsDir = requiredProperty("ox.jniLibsDir")
val assetsDir = requiredProperty("ox.assetsDir")
val gpuiJavaDir = requiredProperty("ox.gpuiJavaDir")
val googleServicesJson = requiredProperty("ox.googleServicesJson")
val keystoreFile = requiredProperty("ox.keystore")
val keystorePassword = requiredProperty("ox.keystorePassword")
val keyAliasValue = requiredProperty("ox.keyAlias")

android {
    namespace = "dev.ox.mobile"
    compileSdk = 36
    buildToolsVersion = "36.0.0"

    defaultConfig {
        applicationId = "dev.ox.mobile"
        // Keep the normal APK's package, ABI and SDK range.
        minSdk = 28
        targetSdk = 36
        versionCode = 1
        versionName = "0.1.0"

        ndk {
            abiFilters.clear()
            abiFilters += abi
        }
    }

    signingConfigs {
        create("oxPilotDebug") {
            storeFile = file(keystoreFile)
            storePassword = keystorePassword
            keyAlias = keyAliasValue
            keyPassword = keystorePassword
        }
    }

    buildTypes {
        getByName("debug") {
            signingConfig = signingConfigs.getByName("oxPilotDebug")
        }
    }

    sourceSets {
        getByName("main") {
            // Build the SDK and the app from the same sources as the normal
            // APK. The manifest keeps dev.ox.mobile and the camera activity.
            manifest.srcFile("../../AndroidManifest.xml")
            // The Firebase classes are pilot-only: the normal build compiles
            // android/java alone and therefore never sees them.
            java.srcDirs(gpuiJavaDir, "../../java", "../../fcm-pilot/java")
            jniLibs.srcDir(nativeLibsDir)
            assets.srcDir(assetsDir)
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_1_8
        targetCompatibility = JavaVersion.VERSION_1_8
    }

    packaging {
        // The normal manifest sets extractNativeLibs=true; package the Rust
        // library the same way.
        jniLibs {
            useLegacyPackaging = true
        }
    }
}

dependencies {
    // Published on Google Maven as an AAR whose classes expose
    // FirebaseMessaging.register()/unregister() and
    // FirebaseMessagingService.onRegistered(String).
    implementation("com.google.firebase:firebase-messaging:26.0.2")
}

// The Google Services plugin only searches fixed source-set locations. Point
// its task at the explicit file the caller supplied instead. This runs after
// the plugin's own afterEvaluate hook so the explicit value wins.
afterEvaluate {
    tasks.withType<com.google.gms.googleservices.GoogleServicesTask>().configureEach {
        googleServicesJsonFiles.set(listOf(file(googleServicesJson)))
    }
}
