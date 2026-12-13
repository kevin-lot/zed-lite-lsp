# Roadmap

## Next
1. Measure in Zed for some days, with the method of
   [memory-measurement.md](memory-measurement.md).
2. Index `std`, `core` and `alloc` from the `rust-src` component of the toolchain, on demand,
   like the other dependencies.
3. Read `#[path]` on a module.

## Later
- Go to Implementation: the index already keeps the `impl` blocks.
- Document symbols, from the declarations of the index.
- Publish the extension in the list of Zed, so that Zed updates it too.
