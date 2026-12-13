# Limits

The server resolves names without a compiler. These cases give no result, or a result that is
not exact.

## Not indexed

| Case | Why |
|---|---|
| `std`, `core` and `alloc` | Their sources are not in the Cargo registry, and they are large. Go to Definition on `std::…` gives nothing. |
| Items in a function body of a dependency (`fn f() { struct S; }`) | The index of a dependency does not go into the blocks. In its function, the name of the item still resolves, by scope, but not its fields and its methods. |
| `mod`, `use` and `macro_rules!` in a function body | They are not in the index. A `use` of a name still applies in its block. A glob (`use a::*`), an inline module and a macro do not. |
| Files that git ignores, and `target/` | The index uses the rules of `.gitignore`. |
| Dependencies from git or from a path outside the root | Only the Cargo registry is read. |
| The version of a crate that a dependency uses | When `Cargo.lock` has two versions of a crate, one version applies to all the root: the version that a package of the root uses, else the highest. |

## Macros

| Case | What the server does |
|---|---|
| `macro_rules!` called at item level with a body (`cfg_x! { … }`) | It indexes the items of the body. |
| `macro_rules!` called without arguments (`crate_root!();`) | It indexes the items of the first rule. The macro text comes from the open document, else from the disk. [Index](architecture.md#index) tells when it expands the macro again. |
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
| A request in a file of a dependency that has changes in the editor | No result: the index of a dependency comes from the disk. |
| Rename to a keyword (`type`, `fn`, `gen` …) | Refused. Raw identifiers (`r#type`) are not supported. |
| Go to Implementation, hover, completion, diagnostics | No. |

## Cost

| Case | Cost |
|---|---|
| The first request that names a large dependency | The time to index it, once. The [results](memory-measurement.md#results) give the time for `gtk4`. |
| Find References of a very common name (`new`) | Each occurrence of the name is resolved. The [results](memory-measurement.md#results) give the time. |
| A request in a crate with cycles of globs | Limited by the [step budget](architecture.md#a-request). Past the budget, Go to Definition and Find References give fewer results, and a rename is refused. |
