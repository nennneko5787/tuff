plugins {
    `java-library`
}

group = "com.tuff"
version = "1.0.0"

repositories {
    mavenCentral()
    // Velocity API.
    maven("https://repo.opencollab.dev/maven-releases/")
    // Floodgate API (snapshot).
    maven("https://repo.opencollab.dev/maven-snapshots/")
}

dependencies {
    // Provided by the proxy at runtime.
    compileOnly("com.velocitypowered:velocity-api:3.4.0")
    annotationProcessor("com.velocitypowered:velocity-api:3.4.0")

    // Provided by the Floodgate plugin at runtime.
    compileOnly("org.geysermc.floodgate:api:2.2.2-SNAPSHOT")
}

java {
    toolchain {
        languageVersion.set(JavaLanguageVersion.of(17))
    }
}

tasks.jar {
    archiveFileName.set("floodgate-skin.jar")
}