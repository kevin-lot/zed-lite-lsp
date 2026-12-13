# Limits

What the server does not do, or does only in part. It finds the names without a compiler: the
results are good for most code, but not exact.

## Go to Definition and Find References

- A name of `std`, `core` or `alloc` gives no result.
- A dependency from git, or from a folder outside the project, gives no result. The server reads
  only the dependencies that Cargo downloaded from a registry.
- Find References looks only in the project, not in its dependencies.
- The code that a procedural macro generates is not visible.
- When the server does not know the type of a value, for example in a closure, it can show more
  than one target for a field or a method.
- The server ignores `cfg` and the Cargo features: a name can have a target that your build does
  not use.
- Find References does not find the fields of a tuple (`.0`).

## Rename

The server refuses to rename:

- A name of a dependency.
- A module that has its own file (`mod x;`).
- A name to a Rust keyword. Raw identifiers (`r#type`) are not supported.

## Not available

Completion, hover, diagnostics and Go to Implementation. Use `cargo` and `clippy` for the errors
of the code.

## Speed

The first request that names a large dependency can take about 2 seconds. The next ones
are fast.
