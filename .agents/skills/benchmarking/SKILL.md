---
name: benchmarking
description: Add, run, or review Criterion benchmarks in GeoTrace, and measure a performance change against them.
---

# Benchmarking

Use this procedure when adding, updating, or running Criterion benchmarks in GeoTrace.

## 1. Read first

- `crates/gt-bench-util/src/lib.rs`, for `benchmark_entry_point!`, `WorkloadAxis`, and `benchmark_case_name!`.
- `crates/gt-logfile/benches/parse_log.rs`, for a single-axis log parsing benchmark.
- `crates/gt-log-view/benches/filter_log.rs`, for a multi-axis log filter benchmark.
- `crates/gt-map/benches/icon_batch.rs`, for a small single-axis benchmark with mesh output assertions.
- `crates/gt-test-utils/src/log_fixtures.rs` and `crates/gt-types/src/fixtures.rs`, for shared fixture builders.

Extend an existing target when the change affects what it measures.
Add a target when no target measures the affected operation.

## 2. Choose the workload

- Name the operation the change affects and the public crate API that reaches it.
- Prefer public crate APIs without widening production visibility.
- Keep `gt-bench-util` and `criterion` strictly in `[dev-dependencies]` so production crates depend on neither.
- List the workload axes the change is sensitive to, such as input size, track count, filter kind, or cache state.
- Keep the axes the change affects and omit unrelated dimensions.
- Pick a few cases per axis that bracket typical desktop workloads and the target extreme.
- Size fixtures so `just bench-test` finishes promptly while real runs still exercise realistic desktop workloads.
- Report `Throughput::Bytes` or `Throughput::Elements` matching the unit of work.

## 3. Write the benchmark commit

Write the benchmark on the commit before the optimization and commit it alone.

- Declare the entry point with `gt_bench_util::benchmark_entry_point!`, which installs `mimalloc::MiMalloc` as the global allocator and checks `MIMALLOC_PURGE_DELAY=-1` from `.cargo/config.toml`.
- Represent each varying dimension as an enum implementing `WorkloadAxis`, with variants in alphabetical order and `VARIANTS` in run order.
- Name axis-parameterized cases with `benchmark_case_name!`.
- Assert each case's result before measuring it so `just bench-test` catches silent rot.
- Keep setup and expensive drops outside the timed loop.
- Use `Bencher::iter_batched` when a routine consumes setup input or returns a large allocation, and return owned values so Criterion drops them after stopping the timer.
- Use `Bencher::iter_with_large_drop` when a routine needs no per-iteration setup and returns a value with a non-trivial drop.
- Choose `BatchSize::PerIteration` when each output allocates tens of megabytes or more so a batch stays within memory limits.
- Register each target as a `[[bench]]` entry in the owning crate's `Cargo.toml` with `harness = false` and a one-line comment stating what it measures.

Verify the benchmark commit before starting the optimization:

```bash
just clippy -p <package>
just bench-test -p <package> --bench <target>
```

`just bench-test` runs every case once under `--test`, executing all pre-measurement assertions without timing.

## 4. Measure the change

Record the baseline on the benchmark commit, measure noise on the same commit, then compare the optimization commit in the same session:

```bash
git switch --detach <benchmark-commit>
just bench <package> <target> --save-baseline before
just bench <package> <target> --baseline before
git switch <branch>
just bench <package> <target> --baseline before
```

- Run both sides in the same session, with the same features and toolchain, on an otherwise idle machine.
- Check the self-comparison on the benchmark commit first: the difference it reports for each case is that case's measurement noise.
- Record the baseline again when the noise exceeds the effect you expect to measure.
- Apply any benchmark adjustment to the benchmark commit as a `fixup!`, then record the baseline again.
- For noisy single-threaded cases on a hybrid processor, inspect core speeds with `lscpu -e=CPU,CORE,MAXMHZ`, build with `cargo bench -p <package> --bench <target> --no-run`, and run both sides under `taskset -c <cpu> just bench <package> <target> ...` on the same fast core other than core 0.
  Running through `just bench` after `--no-run` applies `MIMALLOC_PURGE_DELAY=-1` from `.cargo/config.toml` without compiling on the pinned core.
- Avoid pinning multi-threaded benchmarks or workloads whose result depends on thread scheduling.
- Re-run any case that moves by more than its noise before reporting it.
- Isolate which part of the optimization drives the gain when several changes land together.

## 5. Report

- Start with a brief, concrete explanation and conclusion without semicolons.
- Identify the measured baseline commit, the exact `just bench` commands, and matching conditions.
- Include a before and after table with units for every measured case.
- List any cases that got slower and state whether real desktop workloads reach them.
