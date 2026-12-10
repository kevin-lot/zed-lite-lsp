# Roadmap

## Next
1. Measure in Zed for some days, with the method of
   [doc/memory-measurement.md](../doc/memory-measurement.md).
2. Index `std`, `core` and `alloc` from the `rust-src` component of the toolchain, on demand,
   like the other dependencies.
3. Run the expansion of the macros called without arguments again after a change to a file.
4. Read `#[path]` on a module.

## Later
- Go to Implementation: the index already keeps the `impl` blocks.
- Document symbols, from the declarations of the index.
- Release the extension: a GitHub repository, then a download of the binary from the
  extension.
