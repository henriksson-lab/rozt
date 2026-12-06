# Symbolising browser stack traces

Release UI builds run `wasm-opt -O1` (`crates/newvolim-ui/index.html`), which drops the wasm name
section (about 64 MB of Rust symbol names), so browser stack frames read
`newvolim-ui-<hash>_bg.wasm.wasm-function[12345]:0x…`; the panic message itself (text, file and
line) is unchanged. wasm-opt writes the function-index name map of exactly that module, and
`scripts/build-ui-release.sh` keeps it outside `dist` as
`target/rozt-ui-symbols/newvolim-ui-<hash>_bg.wasm.symbols.gz` (one `index:name` line per function,
imports included, matching Chrome's numbering); a deployment keeps it next to its UI bundle in
`ui-symbols/`. Take the map whose `<hash>` matches the trace and paste the trace into a file to
replace every `wasm-function[N]` with its name:

```sh
awk -F: 'NR==FNR { n[$1] = substr($0, length($1) + 2); next }
  { while (match($0, /wasm-function\[[0-9]+\]/)) {
      i = substr($0, RSTART + 14, RLENGTH - 15)
      $0 = substr($0, 1, RSTART - 1) n[i] substr($0, RSTART + RLENGTH) }
    print }' <(zcat newvolim-ui-<hash>_bg.wasm.symbols.gz) trace.txt
```
