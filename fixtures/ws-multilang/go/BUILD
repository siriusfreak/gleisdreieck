load("@rules_go//go:def.bzl", "go_binary", "go_library", "go_test")

# Adapted from HG simpleMultiLanguageTest/go/BUILD (real code, importpaths and subtests added).

go_binary(
    name = "binary",
    srcs = ["bin.go"],
    deps = [":library"],
)

go_library(
    name = "library",
    srcs = ["lib.go"],
    importpath = "example.com/multilang/go/lib",
    visibility = ["//visibility:public"],
)

go_test(
    name = "test",
    size = "small",
    srcs = ["lib_test.go"],
    embed = [":library"],
)

# Subtests incl. one failing (`big one` → `big_one` in Go's output).
go_test(
    name = "failing_test",
    size = "small",
    srcs = ["failing_test.go"],
    embed = [":library"],
)
