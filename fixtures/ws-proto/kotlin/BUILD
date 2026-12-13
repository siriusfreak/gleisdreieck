load("@rules_kotlin//kotlin:jvm.bzl", "kt_jvm_library")

kt_jvm_library(
    name = "app",
    srcs = [
        "com/example/app/App.kt",
        "com/example/app/Settings.kt",
    ],
    plugins = ["//tools:serialization_plugin"],
    deps = [
        "//proto:greeter_java_proto",
        "//proto:greeter_kt_grpc",
        "@maven_tc//:io_grpc_grpc_api",
        "@maven_tc//:io_grpc_grpc_kotlin_stub",
        "@maven//:org_jetbrains_kotlinx_kotlinx_coroutines_core_jvm",
        "@maven_tc//:org_jetbrains_kotlinx_kotlinx_serialization_core_jvm",
        "@maven_tc//:org_jetbrains_kotlinx_kotlinx_serialization_json_jvm",
    ],
)
