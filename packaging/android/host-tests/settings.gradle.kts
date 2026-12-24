// Plain JVM tests of the Android host's Bluetooth logic (`../ReyinHost/Ble.kt`), with a fake
// radio: no Android SDK, emulator or device. Run them with `bash test.sh`.
pluginManagement {
    repositories {
        mavenCentral()
        gradlePluginPortal()
    }
}

dependencyResolutionManagement {
    repositories {
        mavenCentral()
    }
}

rootProject.name = "reyin-host-tests"
