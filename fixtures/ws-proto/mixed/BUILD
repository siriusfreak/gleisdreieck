load("@rules_kotlin//kotlin:jvm.bzl", "kt_jvm_library")

# A mixed Kotlin + Java module (WP45: javaSettings language level from the Java toolchain).
kt_jvm_library(
    name = "mixed",
    srcs = [
        "src/main/java/com/example/mixed/JavaPart.java",
        "src/main/kotlin/com/example/mixed/KotlinPart.kt",
    ],
    deps = ["@maven_tc//:com_google_guava_guava"],
)
