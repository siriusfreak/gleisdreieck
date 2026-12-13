load("@rules_java//java:defs.bzl", "java_library")

java_library(
    name = "client",
    srcs = ["com/example/client/Client.java"],
    deps = [
        "//proto:greeter_java_grpc",
        "//proto:greeter_java_proto",
        "@maven//:com_google_guava_guava",
        "@maven_tc//:io_grpc_grpc_api",
        "@maven_tc//:io_grpc_grpc_stub",
    ],
)
