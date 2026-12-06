load("@rules_kotlin//kotlin:jvm.bzl", "kt_jvm_binary", "kt_jvm_library", "kt_jvm_test")

# Adapted from HG simpleMultiLanguageTest/kotlin/BUILD (package com.example.kotlin, JUnit4 tests added).

kt_jvm_binary(
    name = "binary",
    srcs = ["Bin.kt"],
    main_class = "com.example.kotlin.BinKt",
    deps = [":library"],
)

kt_jvm_library(
    name = "library",
    srcs = ["Lib.kt"],
    visibility = ["//visibility:public"],
)

kt_jvm_test(
    name = "test",
    size = "small",
    srcs = ["Test.kt"],
    test_class = "com.example.kotlin.LibTest",
    deps = [
        ":library",
        "@maven//:junit_junit",
    ],
)
