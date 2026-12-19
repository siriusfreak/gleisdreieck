load("@rules_java//java:defs.bzl", "java_library")

# Outside the project view: a library of the modules (its compile jar is built by the sync).
java_library(
    name = "text",
    srcs = glob(["src/main/java/**/*.java"]),
    visibility = ["//visibility:public"],
    deps = ["@maven//:org_apache_commons_commons_lang3"],
)
