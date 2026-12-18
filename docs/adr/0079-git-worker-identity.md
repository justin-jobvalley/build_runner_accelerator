# ADR 0079 — Reuse Dart workers across equivalent Git revisions

- Status: Accepted in the performance fork
- Date: 2026-12-18
- Extends [ADR 0074](0074-worker-and-sdk-cache-inputs.md)

## Context

Changing the Rust scheduler changes a Git pin in the app lockfile even when
the Dart compiler sees the same code. This discarded an otherwise usable
worker from the shared AOT cache. The manifest, graph and build results still
need their original configuration and source identities.

## Decision

For AOT candidate selection only, parse a lockfile that contains Git packages.
When a package's requested and resolved revisions are the same full 40-digit
hex commit, substitute a digest of its pubspec and the paths and bytes of the
Dart files under bin, lib and tool in the compiler's package root. Preserve
the repository, package path, version and remaining resolution. Use a separate
domain for this derived identity. A branch, tag or abbreviated pin remains
part of the lock. Unreadable inputs or an unsupported document fall back to
the original lock identity.

The generated entrypoint, architecture, SDK, experiments and package
configuration still participate in selection. Revalidate the executable and
every non-SDK compiler dependency against its current logical path as before.
An artifact from an untrusted cache is unsafe even when its checksums match.
Share the worker only within the same trust boundary. Keep manifest discovery,
graph reuse and result replay keyed independently. Existing Git-pinned caches
miss once after the key change.

## Evidence

A local run switched between accelerator revisions 14110b4 and 105794a.
Both selected the same compiled worker while the manifest was regenerated.
In separate fresh checkouts with the same analyzer store, a clean build took
22.85 s without the worker and 6.28 s with the transferred worker. The latter
skipped AOT compilation. All sources and cached parts matched. Transfer time
was excluded. An empty store still needs the initial compile.
