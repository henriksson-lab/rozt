# Architecture test support

`rust_semantic.rs` parses Rust fixtures with `syn` before enforcing ownership boundaries. Use it
for claims about declarations, visibility, types, imports, implementations, attributes, macros,
or calls. It deliberately ignores comments, string literals, and formatting.

Text matching remains intentional when the text itself is the contract:

- Cargo feature wiring and exact `cfg` expressions;
- CSS, JavaScript, WGSL, HTML, and other non-Rust assets;
- documentation and user-visible protocol/error-message fixtures;
- generated fixture contents and exact serialization snapshots.

Do not add new `contains`-based Rust architecture guards. Extend `RustFacts` with the smallest
syntax-aware query needed by the invariant instead.
