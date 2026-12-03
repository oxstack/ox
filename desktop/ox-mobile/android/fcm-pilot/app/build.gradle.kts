// The opt-in Android Firebase pilot.
//
// build-android-fcm.sh supplies the input paths and signs only the debug APK. Nothing here
// points at a checked-in Firebase project file: the path is validated to be
// outside the git checkout before this build runs.

plugins {
    id("com.android.application")
}

fun requiredProperty(name: String): String =
    providers.gradleProperty(name).orNull
        ?: throw GradleException("missing -P$name; run desktop/ox-mobile/build-android-fcm.sh")

// build-android-fcm.sh passes -Pox.fcm=false for a standard Google Play app
// bundle. The Firebase APKs and the optional Firebase bundle omit the
// property, so they keep the existing plugin, dependency and source set.
val fcmEnabled = providers.gradleProperty("ox.fcm").getOrElse("true").toBoolean()
if (fcmEnabled) {
    apply(plugin = "com.google.gms.google-services")
}

val abi = requiredProperty("ox.abi")
val nativeLibsDir = requiredProperty("ox.jniLibsDir")
val assetsDir = requiredProperty("ox.assetsDir")
val gpuiJavaDir = requiredProperty("ox.gpuiJavaDir")
val googleServicesJson = if (fcmEnabled) requiredProperty("ox.googleServicesJson") else ""
val debugKeystore = providers.gradleProperty("ox.keystore").orNull

android {
    namespace = "dev.ox.mobile"
    compileSdk = 36
    buildToolsVersion = "36.0.0"

    defaultConfig {
        applicationId = "dev.ox.mobile"
        // Keep the normal APK's package, ABI and SDK range.
        minSdk = 28
        targetSdk = 36
        versionCode = providers.gradleProperty("ox.versionCode").getOrElse("1").toInt()
        versionName = providers.gradleProperty("ox.versionName").getOrElse("0.1.0")

        ndk {
            abiFilters.clear()
            abiFilters += abi
        }
    }

    signingConfigs {
        if (debugKeystore != null) {
            create("oxPilotDebug") {
                storeFile = file(debugKeystore)
                storePassword = requiredProperty("ox.keystorePassword")
                keyAlias = requiredProperty("ox.keyAlias")
                keyPassword = requiredProperty("ox.keystorePassword")
            }
        }
    }

    buildTypes {
        getByName("debug") {
            signingConfig = signingConfigs.findByName("oxPilotDebug")
        }
        getByName("release") {
            signingConfig = null
            isDebuggable = false
        }
    }

    sourceSets {
        val messagingManifest = "src/fcm/AndroidManifest.xml"
        if (fcmEnabled) {
            getByName("debug").manifest.srcFile(messagingManifest)
            getByName("release").manifest.srcFile(messagingManifest)
        }
        getByName("main") {
            // Build the SDK and the app from the same sources as the normal
            // APK. The manifest keeps dev.ox.mobile and the camera activity.
            manifest.srcFile("../../AndroidManifest.xml")
            // The Firebase classes are pilot-only: the normal build compiles
            // android/java alone and therefore never sees them.
            res.srcDir("../../res")
            if (fcmEnabled) {
                java.srcDirs(gpuiJavaDir, "../../java", "../../fcm-pilot/java")
            } else {
                java.srcDirs(gpuiJavaDir, "../../java")
            }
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
    if (fcmEnabled) {
        // Published on Google Maven as an AAR whose classes expose
        // FirebaseMessaging.register()/unregister() and
        // FirebaseMessagingService.onRegistered(String).
        implementation("com.google.firebase:firebase-messaging:26.0.2")
    }
}

// The Google Services plugin only searches fixed source-set locations. Point
// its task at the explicit file the caller supplied instead. This runs after
// the plugin's own afterEvaluate hook so the explicit value wins.
if (fcmEnabled) {
    afterEvaluate {
        tasks.withType<com.google.gms.googleservices.GoogleServicesTask>().configureEach {
            googleServicesJsonFiles.set(listOf(file(googleServicesJson)))
        }
    }
}
