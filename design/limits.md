# Limits

The server resolves names without a compiler. These cases give no result, or a result that is
not exact.

## Not indexed

| Case | Why |
|---|---|
| `std`, `core` and `alloc` | Their sources are not in the Cargo registry, and they are large. Go to Definition on `std::…` gives nothing. |
| Items in a function body (`fn f() { struct S; }`) | Only for dependencies. In a root they are indexed. |
| Files that git ignores, and `target/` | The index uses the rules of `.gitignore`. |
| Dependencies from git or from a path outside the root | Only the Cargo registry is read. |
| The version of a crate that a dependency uses | When `Cargo.lock` has two versions of a crate, one version applies to all the root: the version that a package of the root uses, else the highest. |

## Macros

| Case | What the server does |
|---|---|
| `macro_rules!` called at item level with a body (`cfg_x! { … }`) | It indexes the items of the body. |
| `macro_rules!` called without arguments (`crate_root!();`) | It indexes the items of the first rule. It does this again after each change to a file of the root. The macro text comes from the open document, else from the disk. |
| Other `macro_rules!` | No expansion. A name in the arguments resolves by name in the same package. |
| `bitflags!` and similar | It finds `struct Name`, `enum Name`, `fn name` … at the top of the body. |
| Procedural macros and `derive` | No expansion. A `derive` of a known trait gives the trait methods. |

## Types

| Case | What the server does |
|---|---|
| Closure parameters, generic functions, iterator chains | No inference. A field or a method on an unknown type resolves by name in the same Cargo package. This can give more than one target. |
| `cfg` and Cargo features | Ignored: all the items count. A name can resolve to two items that never exist together. |
| `#[path = "…"]` on a module | Ignored. |
| Tuple fields (`.0`) | Go to Definition works. Find References does not track them. |

## Features

| Feature | State |
|---|---|
| Go to Definition, Find References, Rename | Yes. |
| Rename of a file module (`mod x;`) | Refused: the server does not move files. |
| Rename in a dependency | Refused. |
| Rename to a keyword (`type`, `fn`, `gen` …) | Refused. Raw identifiers (`r#type`) are not supported. |
| Go to Implementation, hover, completion, diagnostics | No. |

## Cost

| Case | Cost |
|---|---|
| The first request that names a large dependency | Up to 2 s, once, to index it (`gtk4`: 1.8 s). |
| Find References of a very common name (`new`) | About 0.5 s: each occurrence of the name is resolved. |
| A request in a crate with cycles of globs | Limited by a budget of 200 000 resolution steps. Past the budget, Go to Definition and Find References give fewer results, and a rename is refused. |
