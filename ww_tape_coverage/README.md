# ww_tape_coverage

The binary `ww-tape-coverage`: the line coverage of an lcov file per workspace crate, as a Markdown table.

```sh
just coverage   # the tests under cargo-llvm-cov: target/coverage/lcov.info, then this table in target/coverage/summary.md
```

A source file belongs to the crate whose `Cargo.toml` is nearest above it, named by its directory, as every crate of the workspace is. The table lists each crate's covered and found lines and their ratio, the total last. CI's coverage job puts it in the job summary.
