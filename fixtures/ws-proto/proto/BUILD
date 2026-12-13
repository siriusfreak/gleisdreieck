load("@grpc-java//:java_grpc_library.bzl", "java_grpc_library")
load("@grpc_kotlin//:kt_jvm_grpc.bzl", "kt_jvm_grpc_library")
load("@protobuf//bazel:java_proto_library.bzl", "java_proto_library")
load("@protobuf//bazel:proto_library.bzl", "proto_library")
load("@protobuf//bazel/toolchains:proto_lang_toolchain.bzl", "proto_lang_toolchain")

package(default_visibility = ["//visibility:public"])

proto_library(
    name = "greeter_proto",
    srcs = ["greeter.proto"],
)

java_proto_library(
    name = "greeter_java_proto",
    deps = [":greeter_proto"],
)

java_grpc_library(
    name = "greeter_java_grpc",
    srcs = [":greeter_proto"],
    deps = [":greeter_java_proto"],
)

kt_jvm_grpc_library(
    name = "greeter_kt_grpc",
    srcs = [":greeter_proto"],
    deps = [":greeter_java_proto"],
)

# --proto_toolchain_for_java (.bazelrc): protoc's Java output compiles against protobuf-java from Maven.
proto_lang_toolchain(
    name = "java_proto_toolchain",
    command_line = "--java_out=$(OUT)",
    runtime = "@maven_tc//:com_google_protobuf_protobuf_java",
)
