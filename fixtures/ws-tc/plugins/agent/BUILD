load("@rules_kotlin//kotlin:jvm.bzl", "kt_jvm_library", "kt_jvm_test")

kt_jvm_library(
    name = "agent",
    srcs = glob(["src/main/kotlin/**/*.kt"]),
    deps = [
        "//common/model",
        "//common/util",
        "//libs/kotlin:ids",
        "@maven_teamcity//:commons_io_commons_io",
    ],
)

kt_jvm_test(
    name = "agent_test",
    srcs = glob(["src/test/kotlin/**/*.kt"]),
    test_class = "com.example.plugins.agent.AgentTest",
    deps = [":agent"],
)
