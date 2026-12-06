# Deliberately broken targets (all `manual`; excluded from the project view). scripts/record-fixtures.sh builds them
# to record real compiler diagnostics (javac, kotlinc, clang, go), BEP failure events and FAILED TO BUILD summaries.
load("@rules_cc//cc:defs.bzl", "cc_library", "cc_test")
load("@rules_go//go:def.bzl", "go_library")
load("@rules_java//java:defs.bzl", "java_library")
load("@rules_kotlin//kotlin:jvm.bzl", "kt_jvm_library")

java_library(
    name = "java",
    srcs = ["java/Broken.java"],
    tags = ["manual"],
)

kt_jvm_library(
    name = "kotlin",
    srcs = ["kotlin/Broken.kt"],
    tags = ["manual"],
)

cc_library(
    name = "cpp",
    srcs = ["cpp/broken.cpp"],
    copts = ["-Wunused-variable"],
    tags = ["manual"],
)

go_library(
    name = "go",
    srcs = ["go/broken.go"],
    importpath = "example.com/multilang/broken/go",
    tags = ["manual"],
)

# FAILED TO BUILD: a test whose dependency does not compile.
cc_test(
    name = "cpp_test",
    srcs = ["cpp/broken_test.cpp"],
    tags = ["manual"],
    deps = [":cpp"],
)
