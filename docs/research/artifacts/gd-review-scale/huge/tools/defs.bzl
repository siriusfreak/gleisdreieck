def _impl(ctx):
    return []
lib = rule(_impl, attrs = {"srcs": attr.label_list(allow_files = True), "deps": attr.label_list()})
def gen(n):
    for i in range(n):
        lib(name = "t%d" % i, srcs = ["f%d.txt" % i], deps = [":t%d" % (i - 1)] if i else [], tags = ["x"])
