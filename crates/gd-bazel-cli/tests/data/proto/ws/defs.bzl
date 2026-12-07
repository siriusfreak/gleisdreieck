"""A rule with one attribute of every Starlark attribute type, and a macro (generator_function)."""

def _kitchen_impl(ctx):
    outs = ([ctx.outputs.o] if ctx.outputs.o else []) + ctx.outputs.ol
    for f in outs:
        ctx.actions.write(f, ctx.attr.s)
    return [DefaultInfo(files = depset(outs))]

kitchen = rule(
    implementation = _kitchen_impl,
    attrs = {
        "b": attr.bool(),
        "i": attr.int(default = 3),
        "il": attr.int_list(),
        "l": attr.label(allow_files = True),
        "ld": attr.label_keyed_string_dict(allow_files = True),
        "ll": attr.label_list(allow_files = True),
        "o": attr.output(),
        "ol": attr.output_list(),
        "s": attr.string(default = "dflt"),
        "sd": attr.string_dict(),
        "sl": attr.string_list(),
        "sld": attr.string_list_dict(),
    },
)

def kitchen_macro(name, **kwargs):
    kitchen(name = name + "_a", **kwargs)
    kitchen(name = name + "_b", ll = [":" + name + "_a"], tags = ["generated"])
