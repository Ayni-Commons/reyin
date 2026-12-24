import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    kotlin("jvm") version "2.4.0"
}

// The code under test is the host's own files, compiled as they are. The other host files use the
// Android SDK and are left out; `Ble.kt` and `Transfer.kt` import nothing from it but `org.json`,
// which Android ships and the dependency below stands in for.
sourceSets.main {
    kotlin.setSrcDirs(listOf("../ReyinHost"))
    kotlin.include("Ble.kt", "Transfer.kt", "RadioLine.kt", "BarColour.kt")
}

// The same bytecode level the app is built for.
java {
    sourceCompatibility = JavaVersion.VERSION_17
    targetCompatibility = JavaVersion.VERSION_17
}

kotlin {
    compilerOptions { jvmTarget = JvmTarget.JVM_17 }
}

dependencies {
    // The JSON classes Android itself ships (`org.json`): `Transfer.kt` builds answers with them
    // and the tests read the pinned wire file with them.
    implementation("org.json:json:20250517")
}

// The tests are a plain program (`RunTests.kt`), not JUnit: JUnit is under the Eclipse Public
// Licence, a copyleft licence this repository does not take, and a program needs no framework.
// Gradle's JUnit task is turned off and `check` runs the program instead.
val hostTest by tasks.registering(JavaExec::class) {
    description = "Runs the host tests: Bluetooth against a fake radio, files against fake streams."
    group = "verification"
    classpath = sourceSets.test.get().runtimeClasspath
    mainClass = "net.reyin.host.RunTestsKt"
    systemProperty("reyin.wire", file("../../../crates/reyin-transport-ble/host-wire.json").absolutePath)
}

tasks.test { enabled = false }
tasks.check { dependsOn(hostTest) }
