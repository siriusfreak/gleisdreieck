load("@rules_java//java:defs.bzl", "java_library", "java_plugin")

# Annotation processing (WP46): AutoValue_Point exists only after javac ran the processor ("Build generated sources").
java_plugin(
    name = "autovalue_plugin",
    generates_api = True,
    processor_class = "com.google.auto.value.processor.AutoValueProcessor",
    deps = ["@maven_tc//:com_google_auto_value_auto_value"],
)

java_library(
    name = "values",
    srcs = ["com/example/apt/Point.java"],
    plugins = [":autovalue_plugin"],
    visibility = ["//visibility:public"],
    deps = ["@maven_tc//:com_google_auto_value_auto_value_annotations"],
)

java_library(
    name = "user",
    srcs = ["user/com/example/user/UsesPoint.java"],
    deps = [":values"],
)
