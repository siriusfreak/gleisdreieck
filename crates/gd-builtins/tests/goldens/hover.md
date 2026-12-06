==== function_hover(glob)
```starlark
glob(include=[], exclude=[], exclude_directories=1, allow_empty=unbound)
```

Glob returns a new, mutable, sorted list of every file in the current package that:

- Matches at least one pattern in `include`.
- Does not match any of the patterns in `exclude` (default `[]`).

If the `exclude_directories` argument is enabled (set to `1`), files of type directory will be omitted from the results (default `1`).
==== function_hover(select)
```starlark
select(x, no_match_error='')
```

`select()` is the helper function that makes a rule attribute configurable. See build encyclopedia for details.
==== function_hover(bazel_dep)
```starlark
bazel_dep(
    name,
    version='',
    max_compatibility_level=-1,
    repo_name='',
    dev_dependency=False,
)
```

Declares a direct dependency on another Bazel module.
==== function_hover(len)
```starlark
len(x)
```

Returns the length of a string, sequence (such as a list or tuple), dict, set, or other iterable.
==== param_hover(glob, exclude)
```starlark
exclude=[]
```

Parameter of `glob`.

The list of glob patterns to exclude.
==== signature(glob, Positional(0))
label: glob(include=[], exclude=[], exclude_directories=1, allow_empty=unbound)
active: Some(0)
params: ["include=[]", "exclude=[]", "exclude_directories=1", "allow_empty=unbound"]
doc: Some("Glob returns a new, mutable, sorted list of every file in the current package that:")
==== signature(glob, Positional(1))
label: glob(include=[], exclude=[], exclude_directories=1, allow_empty=unbound)
active: Some(1)
params: ["include=[]", "exclude=[]", "exclude_directories=1", "allow_empty=unbound"]
doc: Some("Glob returns a new, mutable, sorted list of every file in the current package that:")
==== signature(glob, Named("allow_empty"))
label: glob(include=[], exclude=[], exclude_directories=1, allow_empty=unbound)
active: Some(3)
params: ["include=[]", "exclude=[]", "exclude_directories=1", "allow_empty=unbound"]
doc: Some("Glob returns a new, mutable, sorted list of every file in the current package that:")
