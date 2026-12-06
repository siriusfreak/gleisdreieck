# BUILD file for a small C++ package.
# region Loads
load("@rules_cc//cc:defs.bzl", "cc_binary", "cc_library", "cc_test")
load(":defs.bzl", gen = "generate_sources")
# endregion

package(default_visibility = ["//visibility:public"])

COPTS = ["-Wall"] + select({
    "//conditions:default": [],
    ":debug": ["-g", "-O0"],
})

cc_library(
    name = "lib",
    srcs = glob(
        ["src/**/*.cc"],
        exclude = ["src/**/*_test.cc"],
    ),
    hdrs = glob(["include/**/*.h"]),
    copts = COPTS,
    deps = [
        ":base",
        "//third_party:absl",
    ],
)

cc_binary(
    name = "main",
    srcs = ["main.cc"],
    deps = [":lib"],
)

cc_test(
    name = "lib_test",
    size = "small",
    srcs = ["lib_test.cc"],
    tags = ["manual", "no-sandbox"],
    deps = [":lib"],
)

gen(name = "generated", out = "gen.cc")

[cc_test(
    name = "test_%s" % n,
    srcs = ["%s_test.cc" % n],
) for n in ["a", "b"]]

exports_files(["LICENSE"])
