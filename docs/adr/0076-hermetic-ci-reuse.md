# ADR 0076 — Reuse configuration and complete builds in isolated CI

- Status: Experimental, disabled by default
- Date: 2026-12-18
- Extends [ADR 0040](0040-interrupted-commit-recovery.md) and [ADR 0074](0074-worker-and-sdk-cache-inputs.md)

## Context

A new checkout can spend seconds rediscovering builders and running the same
actions even when its worker executable and analysis data are already warm.
[Gradle](https://docs.gradle.org/current/userguide/configuration_cache.html)
separates configuration reuse from output reuse.
[Bazel](https://bazel.build/versions/7.3.0/remote/caching) associates results
with the inputs of a deterministic action. Here the replay unit is one
successful build. No inferred import edge is evidence for skipping a build.

## Decision

Both experiments require a trusted cache, deterministic builders, an immutable
checkout during the build, and pinned external inputs. Do not enable them on
a writable developer checkout, for builds that depend on untracked state,
or when the cache can be written by untrusted jobs. Digests detect corruption,
they do not authenticate the producer.

### Configuration reuse

Set `BUILD_RUNNER_ACCELERATOR_SHARED_MANIFEST=1` for one-shot builds only
when builder implementations and their configuration inputs are immutable.
The shared entry binds the manifest to its generated Dart catalog. The key
covers the settings fingerprint, arguments, SDK, platform, frontend executable,
accelerator implementation and optional hermetic cache namespace. Restore
publishes the worker first and runs the normal manifest checks. A failed
lookup falls through to generation. A path or root builder whose behavior
changes without changing its configuration can invalidate this assumption.
Disable this option for those projects or change the namespace with it.

### Result reuse

Set `BUILD_RUNNER_ACCELERATOR_HERMETIC_CACHE` to a nonempty namespace other
than `0` for a plain native build in an isolated CI directory. Change it
whenever the environment or an external input changes. The namespace must
cover toolchain contents, resolved packages outside the root, symlink
targets outside the tree, and environment values a builder can observe.
Root `.git` and private `.dart_tool` state must have no influence beyond
the package configuration and graph. The shared cache must live outside
the checkout.

For example, after resolving locked dependencies in a disposable checkout:

```sh
export BUILD_RUNNER_ACCELERATOR_SHARED_MANIFEST=1
export BUILD_RUNNER_ACCELERATOR_HERMETIC_CACHE=isolated-ci-v1
export BUILD_RUNNER_ACCELERATOR_EXTRA_OUTPUTS='["lib/gen/assets.gen.dart"]'
"$binary" build --root "$PWD" --dart "$sdk/bin/dart" --jobs 2
```

The cache runs under the workspace lock after recovery, before frontend
selection, only when the local graph and artifact tree are absent. It hashes
the executable, SDK identity, root path, namespace, declared side outputs,
package configuration and graph, plus file names and contents under the root,
including checked-in generated files. It hashes symlink destinations as link
text. Readers overlap enumeration and hash in parallel. Sorted paths make
the key independent of the worker count and enumeration order.

On a miss, run the ordinary build. Recheck the input tree after success.
Only newly created graph outputs with matching digests and explicitly declared
side files can be added. If a builder rewrites or removes an existing source,
or an unexpected file appears, skip publication. The optional JSON array
`BUILD_RUNNER_ACCELERATOR_EXTRA_OUTPUTS` names side files a generator writes
directly outside the builder API. A side file must be a new regular file.
One checksummed entry per root and namespace holds the graph and new files,
up to 64 MiB. A different input replaces the previous entry after success.

On a hit, validate the entire entry, relative paths and absence of destinations
before writing anything. Restore the files and graph through normal publication
and recovery. A miss or corrupt entry rebuilds. Publication failure propagates
and leaves undo evidence. Subsequent local builds load the graph normally.
Watch, filtered builds, verification, worker overrides and workspace mode
keep their existing execution paths.

## Consequences

Exact replay can avoid all Dart startup for repeated input sets. Source edits
still require execution and can benefit from configuration reuse. A cold cache
pays for the normal build plus input hashing and storage. Time cache transfer,
tool installation and compilation separately when evaluating CI savings.
