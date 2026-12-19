# ADR 0082 — Limit inlining for compiled workers

- Status: Accepted in the performance fork
- Date: 2026-12-18
- Extends [ADR 0074](0074-worker-and-sdk-cache-inputs.md)

## Decision

For ordinary workers, retain
`--extra-gen-snapshot-options=--inlining_depth_threshold=2`.
Only for the verified automatic watch configuration, pass
`--extra-gen-snapshot-options=--inlining_depth_threshold=2,--max_inlined_per_depth=20`
to `dart compile exe`. For a depth-only comparison, set
`BUILD_RUNNER_ACCELERATOR_AOT_INLINE_LIMIT=0`. Include the exact option in the
AOT cache key so old local and shared executables are revalidated under
the new policy. The kernel, manifest and explicit worker paths are unchanged.

Both VM flags are internal. If the CLI or VM rejects either flag, discard
partial outputs and retry once with the SDK default. Other compiler errors
propagate normally. The cache key identifies the policy, including its
fallback for that SDK.

## Evidence

In a two-vCPU Linux rerun with a real application worker and two passes in
reverse order, compile time averaged 23.92 s at the SDK default, 21.46 s
at depth two and 18.79 s at depth one. Depth one increased the first edit
to 1.55–1.61 s, compared with 1.19–1.31 s at depth two. An earlier Linux
pair gave mixed compile results. These measurements cover a fresh executable
with a warm catalog and analyzer. They do not predict clean checkout time.

On macOS with Dart 3.14.3, the same comparison averaged 13.27 s at default
and 12.37 s at depth two. Both first edits averaged about 0.94 s. Verify
the output tree, cached parts, edit and reversal separately from timings.

## Width at depth two

Three paired cold watches on macOS with Dart 3.14.3 used empty caches,
alternating order and three different first model edits. Limiting inlining
to 20 per depth cut worker compilation by 738, 730 and 764 ms. Execution
gave some of this back. Time to watch readiness fell by 1187, 219 and
327 ms, respectively. The 18 edits and reversals per configuration went
from a median of 599 to 612 ms and a maximum of 719 to 747 ms. Outputs
and cached parts matched after every pair. A limit of 12 lost time in
execution and 32 saved less compile time in the first two pairs. These
are application-specific results. Check both phases again on Linux and
after SDK updates.

Keep depth-only compilation for ordinary workers. In two reversed pairs
of synchronous cold AOT builds, width 20 saved 800 and 924 ms compiling
but cost 715 and 133 ms overall. A regular kernel-first build launches
AOT compilation in the background. Its first build cannot benefit from
the shorter AOT compile.
