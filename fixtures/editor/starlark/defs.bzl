"""Rules and macros used by the fixture workspace."""

load("@bazel_skylib//lib:paths.bzl", "paths")

_DEFAULT_SUFFIX = ".gen.cc"

MyInfo = provider(
    doc = "Information about generated sources.",
    fields = {
        "srcs": "depset of generated files",
        "count": "number of files",
    },
)

def _impl(ctx):
    """Implementation of generate_sources."""
    outs = []
    for src in ctx.files.srcs:
        out = ctx.actions.declare_file(paths.replace_extension(src.basename, _DEFAULT_SUFFIX))
        ctx.actions.run_shell(
            inputs = [src],
            outputs = [out],
            command = "cp '%s' '%s'\n" % (src.path, out.path),
        )
        outs.append(out)
    if not outs:
        fail("no sources")
    elif len(outs) > 100:
        print("many outputs: %d" % len(outs))
    else:
        pass
    return [DefaultInfo(files = depset(outs)), MyInfo(srcs = depset(outs), count = len(outs))]

generate_sources = rule(
    implementation = _impl,
    attrs = {
        "srcs": attr.label_list(allow_files = [".cc", ".h"]),
        "out": attr.string(default = ""),
    },
)

def macro(name, srcs = [], *args, visibility = None, **kwargs):
    native.filegroup(name = name + "_files", srcs = srcs, visibility = visibility)
    lookup = {k: v for k, v in kwargs.items() if v != None}
    squares = [x * x for x in range(10) if x % 2 == 0]
    first, (second, *rest) = squares[0], squares[1:]
    flags = lambda enabled = True: ["-DFOO"] if enabled else []
    return lookup, first, second, rest, flags, squares[::-1], r"\d+", b"\x00"

type Pair[T] = tuple[T, T]

def swap[T](p: Pair[T]) -> Pair[T]:
    return (p[1], p[0])

COUNT: int = 0
