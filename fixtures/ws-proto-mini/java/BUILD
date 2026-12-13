load("@rules_java//java:defs.bzl", "java_library")

genrule(
    name = "gen_version",
    outs = ["com/example/mini/Version.java"],
    cmd = "printf 'package com.example.mini;\\n\\npublic final class Version {\\n  public static final String V = \"1\";\\n}\\n' > $@",
)

java_library(
    name = "mini",
    srcs = [
        "com/example/mini/Uses.java",
        ":gen_version",
    ],
    deps = ["//proto:msg_java_proto"],
)
