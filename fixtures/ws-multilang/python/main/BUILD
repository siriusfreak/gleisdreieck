load("@pip//:requirements.bzl", "requirement")
load("@rules_python//python:defs.bzl", "py_binary")

# Adapted from HG simpleMultiLanguageTest/python/main/BUILD: the numpy/requests/certifi/... dependencies were
# replaced by one small pure-Python wheel (`packaging`).
py_binary(
    name = "main",
    srcs = ["main.py"],
    deps = [
        # workspace dependency
        "//python/libs/my_lib2",
        # python dependency via pip
        requirement("packaging"),
        # generated source
        "//python/generated:generated_directory_lib",
        "//python/generated:generated_files_lib",
    ],
)
