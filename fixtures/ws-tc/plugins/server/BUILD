load("@rules_java//java:defs.bzl", "java_library")

java_library(
    name = "server",
    srcs = glob(["src/main/java/**/*.java"]),
    deps = [
        "//common/model",
        "//libs/kotlin:ids",
        "@maven_teamcity//:com_google_code_gson_gson",
        "@maven_teamcity//:com_google_guava_guava",
    ],
)
