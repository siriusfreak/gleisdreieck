load("@pip//:requirements.bzl", "requirement")
load("@rules_python//python:defs.bzl", "py_binary", "py_library", "py_test")

# Adapted from HG simpleMultiLanguageTest/python/BUILD: real unittest/pytest tests added.

py_binary(
    name = "binary",
    srcs = ["bin.py"],
    main = "bin.py",
)

py_library(
    name = "library",
    srcs = ["lib.py"],
)

# unittest, verbose (per-case text only; Bazel writes its generic one-testcase test.xml).
py_test(
    name = "test",
    size = "small",
    srcs = ["test.py"],
    deps = [":library"],
)

# unittest with one failing case.
py_test(
    name = "failing_test",
    size = "small",
    srcs = ["failing_test.py"],
    deps = [":library"],
)

# pytest -v writing xunit1 JUnit XML to $XML_OUTPUT_FILE (pip dependency).
py_test(
    name = "pytest_test",
    size = "small",
    srcs = ["pytest_test.py"],
    deps = [
        ":library",
        requirement("pytest"),
    ],
)
