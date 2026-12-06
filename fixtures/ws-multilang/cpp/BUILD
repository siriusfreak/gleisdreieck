load("@rules_cc//cc:defs.bzl", "cc_binary", "cc_library", "cc_test")

# Adapted from HG simpleMultiLanguageTest/cpp/BUILD (header, real code and googletest tests added; the local
# auto-configured toolchain replaces hermetic_cc_toolchain).

cc_binary(
    name = "binary",
    srcs = ["main.cpp"],
    deps = [":library"],
)

cc_library(
    name = "library",
    srcs = ["lib.cpp"],
    hdrs = ["lib.h"],
    visibility = ["//visibility:public"],
)

# TEST, TEST_F, TEST_P, TYPED_TEST; sharded (gtest honours TEST_TOTAL_SHARDS).
cc_test(
    name = "test",
    size = "small",
    srcs = ["test.cpp"],
    shard_count = 2,
    deps = [
        ":library",
        "@googletest//:gtest_main",
    ],
)

cc_test(
    name = "failing_test",
    size = "small",
    srcs = ["failing_test.cpp"],
    deps = [
        ":library",
        "@googletest//:gtest_main",
    ],
)
