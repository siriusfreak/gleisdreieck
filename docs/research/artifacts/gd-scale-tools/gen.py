import os, sys
root, npk, per = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
os.makedirs(root, exist_ok=True)
open(f"{root}/.bazelversion","w").write("8.2.0\n")
open(f"{root}/MODULE.bazel","w").write('module(name="scale")\n')
open(f"{root}/BUILD.bazel","w").write("")
os.makedirs(f"{root}/tools", exist_ok=True)
open(f"{root}/tools/BUILD.bazel","w").write("")
open(f"{root}/tools/defs.bzl","w").write('''
Info = provider(fields=["srcs"])
def _lib(ctx):
    return [DefaultInfo(files=depset(ctx.files.srcs)), Info(srcs=depset(ctx.files.srcs))]
lib = rule(_lib, attrs={"srcs": attr.label_list(allow_files=True), "deps": attr.label_list()})
def _bin(ctx):
    out = ctx.actions.declare_file(ctx.label.name + ".sh")
    ctx.actions.write(out, "#!/bin/sh\\necho hi\\n", is_executable=True)
    return [DefaultInfo(executable=out)]
bin = rule(_bin, attrs={"srcs": attr.label_list(allow_files=True), "deps": attr.label_list()}, executable=True)
my_test = rule(_bin, attrs={"srcs": attr.label_list(allow_files=True), "deps": attr.label_list()}, test=True)
def _ide(target, ctx):
    out = ctx.actions.declare_file(target.label.name + ".ide-info.json")
    srcs = [f.path for f in getattr(ctx.rule.files, "srcs", [])]
    deps = [str(d.label) for d in getattr(ctx.rule.attr, "deps", [])]
    ctx.actions.write(out, json.encode({"label": str(target.label), "kind": ctx.rule.kind, "srcs": srcs, "deps": deps}))
    return [OutputGroupInfo(ide_info = depset([out]))]
ide = aspect(_ide, attr_aspects=["deps"])
''')
for p in range(npk):
    d = f"{root}/pkgs/g{p//100:03d}/p{p:05d}"
    os.makedirs(d, exist_ok=True)
    lines = ['load("//tools:defs.bzl", "lib", "bin", "my_test")', 'package(default_visibility = ["//visibility:public"])']
    for t in range(per):
        name = f"t{t}"
        src = f"{name}.txt"
        if os.environ.get("MKSRC"): open(f"{d}/{src}","w").write("x\n")
        deps = []
        if t > 0: deps.append(f":t{t-1}")
        if p > 0: deps.append(f"//pkgs/g{(p-1)//100:03d}/p{p-1:05d}:t{t}")
        kind = "my_test" if t == per-1 else ("bin" if t == per-2 else "lib")
        lines.append(f'{kind}(name="{name}", srcs=["{src}"], deps={deps!r}, tags=["x"])')
    open(f"{d}/BUILD.bazel","w").write("\n".join(lines)+"\n")
