load("@rules_java//java:defs.bzl", "java_binary", "java_library", "java_test")

# Adapted from HG simpleMultiLanguageTest/java/BUILD: same target names, sources moved below the `java/` source root
# (package com.example.multilang) so they compile and run; guava and JUnit come from Maven (with source jars).

java_binary(
    name = "binary",
    srcs = ["com/example/multilang/Bin.java"],
    main_class = "com.example.multilang.Bin",
    deps = [":library"],
)

java_library(
    name = "library",
    srcs = ["com/example/multilang/Lib.java"],
    visibility = ["//visibility:public"],
    deps = ["@maven//:com_google_guava_guava"],
)

java_test(
    name = "test",
    size = "small",
    srcs = ["com/example/multilang/LibTest.java"],
    test_class = "com.example.multilang.LibTest",
    deps = [
        ":library",
        "@maven//:junit_junit",
    ],
)

# One failing and one passing case (test-tree and "rerun failed" samples).
java_test(
    name = "failing_test",
    size = "small",
    srcs = ["com/example/multilang/FailingTest.java"],
    test_class = "com.example.multilang.FailingTest",
    deps = [
        ":library",
        "@maven//:junit_junit",
    ],
)
