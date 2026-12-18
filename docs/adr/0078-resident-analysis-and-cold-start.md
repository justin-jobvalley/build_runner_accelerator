# ADR 0078 — Reuse resident analysis and overlap cold AOT compilation

- Status: Accepted in the performance fork
- Date: 2026-12-18
- Extends [ADR 0073](0073-process-pool-expansion.md) and [ADR 0075](0075-dependency-aware-worker-scheduling.md)

## Context

A shared analyzer store saves linking work. Each new Dart process still walks
the dependency graph, loads source bytes and initializes an analysis driver.
A one-field edit on the student app made eight workers traverse almost the same
6,125 files. The dependency graph also cannot prove that a builder ignores an
imported declaration. Skipping those actions would require stronger evidence.

## Decision

After a successful batch on the sole initialized worker reports at least
2,048 dependency nodes, keep up to 4,096 input names in its current package.
The adaptive pool uses that worker for a normal, homogeneous, potentially
resolver-backed batch of 2 to 128 requests when at least three quarters of its
inputs are covered. Clear this information on initialization. A reset between
phases may make a hint inaccurate. It never authorizes a skipped action.
The explicit resolver cap, eager mode, other packages, unrelated batches,
known non-resolver work and existing wider pools retain their policies.

On a one-shot build, automatically launch the existing targeted linker only
when a synchronous AOT compile is expected, the shared worker cache and SDK
fingerprint are absent, there is no local graph, and a local import cluster
covers at least 128 sources. Require at least eight available CPUs and 6 GiB
of available memory including cgroup limits. Exclude filtered, plan-only,
verification, custom-worker and forced JIT builds. The existing prewarm and
byte-store switches still apply. Explicit
`BUILD_RUNNER_ACCELERATOR_TARGETED_PREWARM=0` disables the helper and
`=1` retains the previous explicit experiment. Kernel-first builds stay on
their current path because the worker can reach the analysis gate well before
the speculative linker finishes.

## Evidence and limits

On an 18-core Mac, three alternating pairs using the default worker count
and a restored graph reduced the median for a field addition from 2.98 s
to 2.05 s. All 116 actions remained scheduled. One sample took 3.36 s, so
the change is a scheduling heuristic. With no accelerator cache the default
kernel-first run took 24.88 s before and 20.50 s with reuse in single trials.
A separate single-worker AOT comparison took 25.36 and 25.54 s without the
linker, 19.81 and 20.57 s with it. These times exclude building Rust.
They do not establish a speedup for every machine or builder. The app's
two-core CI runner must not auto-start this helper.
