# ADR 0074: Share compiled workers and SDK summaries by their inputs

- Status: Accepted
- Date: 2026-12-18
- Extends [ADR 0072](0072-workspace-kernel-first-and-helper-lock-boundary.md)
  and [ADR 0068](0068-packed-store-word-checksum.md)

## Context

A version bump in an application can invalidate the builder manifest without
changing the generated worker. Using the full manifest fingerprint for the
worker also discards a usable executable in that case. Fresh checkouts with
a warm analysis store still build the same SDK summary before opening it.

## Decision

Keep the full manifest fingerprint for discovery and planning. Use the
generated catalog bytes, resolved package configuration identity, normalized
lockfile, platform, SDK and experiments for the v3 AOT slot. Recheck the
executable and compiler dependency digests on reuse. A change to a builder
implementation therefore invalidates a hit even if the catalog is unchanged.
Older slots miss once.

When recording compiler dependencies, canonicalize package roots once per
depfile. Walk ancestors from the input to find the deepest root. Keep the
first sorted alias and the existing rules for workspace and compatibility
paths. Discard the index after each compilation.

Under the workspace SDK summary lock, seed an absent summary and dependency
file from a bounded indexed blob store. Key it by the stock dependency stamp
(Dart version and resolved analyzer and build_runner paths), canonical SDK
library path and revision. For Flutter include the engine stamp and embedder
configuration. Resolve the AOT facade to the real SDK. Always run the stock
generator to validate the pair. Only publish a newly generated pair whose
stamp matches the expected schema exactly. Never upload an existing checkout's
summary. Stage both files before renaming the stamp last.

## Consequences

The summary store uses a 64 MiB generation limit. Corruption, missing SDK
metadata, unavailable storage and lock failure leave generation to the stock
implementation. `BUILD_RUNNER_ACCELERATOR_BYTE_STORE=0` disables sharing.
As with the stock dependency stamp, this assumes installed toolchains and
package versions remain immutable. Isolate the cache when developing an SDK
or analyzer in place.

The first build after a toolchain or cache format change still pays cold
analysis costs. Keep the existing worker selection and background compilation
policy. See [measurements and limitations](../benchmarks/worker-and-sdk-startup.md).
