load("@protobuf//bazel:java_proto_library.bzl", "java_proto_library")
load("@protobuf//bazel:proto_library.bzl", "proto_library")

package(default_visibility = ["//visibility:public"])

proto_library(
    name = "msg_proto",
    srcs = ["msg.proto"],
)

java_proto_library(
    name = "msg_java_proto",
    deps = [":msg_proto"],
)
