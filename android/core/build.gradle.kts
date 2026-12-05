// Trip recording logic with no Android dependencies, so it is fully testable on the JVM:
// privacy trimming, batching, protobuf encoding, roughness, the upload queue and the uploader.
import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    alias(libs.plugins.kotlin.jvm)
    alias(libs.plugins.wire)
}

java {
    sourceCompatibility = JavaVersion.VERSION_17
    targetCompatibility = JavaVersion.VERSION_17
}

kotlin {
    compilerOptions { jvmTarget.set(JvmTarget.JVM_17) }
}

wire {
    // The same schema the server uses.
    sourcePath { srcDir("../../proto") }
    kotlin {}
}

dependencies {
    api(libs.wire.runtime)
    api(libs.okhttp)
    testImplementation(libs.junit.jupiter)
    testImplementation(libs.okhttp.mockwebserver)
    testRuntimeOnly(libs.junit.launcher)
}

tasks.test {
    useJUnitPlatform()
    // End-to-end test against a running ingest server: ROADPULSE_INGEST_URL=http://localhost:8080
    environment("ROADPULSE_INGEST_URL", System.getenv("ROADPULSE_INGEST_URL") ?: "")
    testLogging { events("failed"); showStandardStreams = true; exceptionFormat = org.gradle.api.tasks.testing.logging.TestExceptionFormat.FULL }
}
