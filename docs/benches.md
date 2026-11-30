---
level: advanced
---

# Running the benches

Every number of [Sizes and speeds](sizes.md) comes from a bench in the repository, by way of three steps:

1. `just bench-book` runs every bench at release and writes each report as JSON into the machine's directory of
   `docs/bench/`.
2. `just book-figures` draws the book's charts and tables from the reports of every machine.
3. A test fails when a chart differs from its report, or when a page writes a number no report holds.

One recipe reruns every number of one machine:

```console
$ just jobs=4 bench-book   # every bench at release, into docs/bench/x86_64 or docs/bench/aarch64
$ just book-figures        # the charts and tables of the book, from every machine's directory
```

`bench-book` writes into the directory of the running machine's architecture, so a rerun on one machine leaves the
other's reports as they are. `just bench-book DIR` writes into another directory, such as one outside `docs/bench`
for a run the book should not show. The run has a few conditions:

- Each bench runs on one core, except the RF chain with its worker threads.
- `bench-book` refuses a tree with changes, since a report names its commit.
- The RF chain needs as many GiB of free disk as `rf_gib` names, in `rf_dir` under `target/` by default.

Run the recipe on a quiet machine, and compare the load average under each table with your own run. `--help` lists
each bench's settings.

After a rerun, `cargo nextest run -p ww_tape_figures` names each number of [Sizes and speeds](sizes.md) that changed.
