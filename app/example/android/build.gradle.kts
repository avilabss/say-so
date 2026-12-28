plugins { id("com.android.application") version "9.4.1" }

val app = layout.projectDirectory.dir("../..")

android {
    namespace = "example"
    compileSdk { version = release(37) { minorApiLevel = 2 } }
    ndkVersion = "30.0.16248370"
    defaultConfig {
        applicationId = "org.example.sayso"
        minSdk = 26
        targetSdk = 37
        versionCode = 412
        versionName = "1.4.0"
        ndk { abiFilters += "arm64-v8a" }
        // Without -Pserver=https://… it is one on the computer that the phone is plugged into: adb reverse tcp:8080 tcp:8080
        val server = providers.gradleProperty("server").getOrElse("http://127.0.0.1:8080")
        buildConfigField("String", "SERVER", "\"$server\"")
    }
    buildFeatures { buildConfig = true }
    buildTypes {
        release {
            isMinifyEnabled = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            signingConfig = signingConfigs["debug"] // Only ever for a phone at hand
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    sourceSets["main"].kotlin.directories += app.dir("android").asFile.path
}

/** Builds the core and writes its Kotlin side. */
abstract class BuildCore : DefaultTask() {
    @get:Internal abstract val rust: DirectoryProperty
    @get:Internal abstract val ndk: DirectoryProperty
    @get:OutputDirectory abstract val libraries: DirectoryProperty
    @get:OutputDirectory abstract val kotlin: DirectoryProperty
    @get:Inject abstract val commands: ExecOperations
    @get:Inject abstract val files: FileSystemOperations

    init {
        outputs.upToDateWhen { false } // Cargo knows best
    }

    @TaskAction
    fun build() {
        val tools = ndk.get().asFile.resolve("toolchains/llvm/prebuilt").listFiles()!!.single().resolve("bin")
        val target = "aarch64-linux-android"
        commands.exec {
            workingDir(rust)
            commandLine("cargo", "build", "--quiet", "--release", "--package", "example-library", "--target", target)
            environment("CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER" to tools.resolve("${target}26-clang").path)
        }
        // It keeps its symbols there, to look up crashes with. The Android plugin takes them out of the copy
        val library = rust.get().file("target/$target/release/libexample_library.so")
        files.sync {
            from(library) { into("arm64-v8a") }
            into(libraries)
        }
        commands.exec {
            workingDir(rust)
            commandLine("cargo", "run", "--quiet", "--package", "example", "--bin", "kotlin-bindings", "--", "generate", "--library", library.asFile.path, "--language", "kotlin", "--no-format", "--out-dir", kotlin.get())
        }
    }
}

androidComponents {
    onVariants { variant ->
        val buildCore = tasks.register<BuildCore>("buildCoreFor${variant.name.replaceFirstChar(Char::uppercase)}") {
            rust = app
            ndk = sdkComponents.ndkDirectory
        }
        variant.sources.jniLibs?.addGeneratedSourceDirectory(buildCore, BuildCore::libraries)
        variant.sources.kotlin?.addGeneratedSourceDirectory(buildCore, BuildCore::kotlin)
    }
}

dependencies {
    // Carries calls between Kotlin and Rust, for UniFFI
    implementation("net.java.dev.jna:jna:5.19.1@aar")
}
