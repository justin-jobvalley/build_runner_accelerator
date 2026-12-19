# ADR 0086 — Automatic watch experiment in the performance fork

- Status: Fork experiment
- Extends [ADR 0085](0085-linked-requirements.md)

## Selection

A plain single-package watch with a large local import cluster (128 or
more files in a group) can use a private compiler configuration. Preserve
explicit compiler and worker choices, filtered builds, plan-only commands
and workspace mode. Set
`BUILD_RUNNER_ACCELERATOR_EXPERIMENTAL_COMPILE_ISOLATION=0` to opt out.
One-shot builds and prewarm commands keep their existing behavior.

Verify the full transformed source tree digest for analyzer 14.7.0 and
dart_style 3.1.14, including licenses and pubspecs, before selecting the
automatic worker. The digest is specific to the tested patch set.
A missing or incompatible input, failed transformation or damaged copy
selects the ordinary compiler for the rest of the session. Drop the
worker and reprepare the manifest if the selection changes. Preserve
the strict errors of explicitly requested experiments.

## Cost and behavior

Compile the long-lived AOT worker at startup. Skip the automatic parallel
JIT linker, which competes with the compiler and builds a second analysis
context. A large watch may wait longer than a JIT start for its initial
worker.

Use the original Pub resolution for the SDK summary in both prewarm and
worker processes. The link and watch compiler copies have different paths
and would cause the stock generator to reject a freshly written summary.

Small runners skip the JIT summary shard during compilation. When the
automatic watch worker publishes its AOT readiness marker and the summary
is still absent, launch that executable once in summary-only mode. Trigger
validation and factory probing can proceed concurrently. Join the helper
before starting the pool, with an eight-second bound. The ordinary worker
always revalidates the result under the same lock, including after a failed
or interrupted helper. Setting `BUILD_RUNNER_ACCELERATOR_SDK_SUMMARY_PREWARM=0`
disables both prewarm paths.

The link and automatic workers share large import indexes for dependencies
bound by full library signatures. Record every name lookup, including
misses. Keep tracked imports out of the shared index. During a library
parse with at least four files and no pending changes, capture each unit's
text and metadata up front. Parse that text once per returned unit when a
builder first asks for the syntax tree or diagnostics. A fragment lookup
can read just its own part. Separate calls in automatic mode get distinct
trees, even in the same builder zone. The explicit link experiment retains
its per-zone cache from ADR 0083.

## Limitations

This relies on internal analyzer APIs. A missing requirement could reuse
a stale linked bundle. Delayed parsing can move an internal parser error to
first access. Exact source checks limit version drift but cannot prove
requirement coverage. Keep the experiment in the fork until validated
against additional builders and SDKs.

Run the link probe with the generated `worker-watch-package_config.json`
and SDK summary. Check old results after a part changes, diagnostics,
distinct trees, mixed imports and driver restarts. Compare cold watches
with full reference generation, intermediate parts, actions and reversals.
