load("@rules_kotlin//kotlin:core.bzl", "define_kt_toolchain", "kt_compiler_plugin")

define_kt_toolchain(
    name = "kotlin_toolchain",
    api_version = "1.9",
    jvm_target = "21",
    language_version = "2.1",
)

# kotlinx-serialization from Maven (not rules_kotlin's bundled copy).
kt_compiler_plugin(
    name = "serialization_plugin",
    compile_phase = True,
    id = "org.jetbrains.kotlinx.serialization",
    stubs_phase = True,
    visibility = ["//visibility:public"],
    deps = ["@maven_tc//:org_jetbrains_kotlin_kotlin_serialization_compiler_plugin"],
)
