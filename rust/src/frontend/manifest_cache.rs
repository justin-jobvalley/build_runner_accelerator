//! Opt-in machine-wide cache of the generated builder manifest and its worker
//! catalog, for fresh CI checkouts whose app sources changed while the builder
//! configuration did not.
//!
//! Enabled only by `BUILD_RUNNER_ACCELERATOR_SHARED_MANIFEST=1`. The entry key
//! covers the configuration (settings fingerprint and build arguments), the
//! toolchain (OS, architecture, Dart SDK) and the implementation (frontend
//! executable and the accelerator package's Dart sources). It does not cover
//! the Dart sources of builder packages: hosted and git dependencies are
//! pinned by the lockfile in the settings fingerprint, but a path dependency
//! or root package whose builder factory changes its probed shape without a
//! `build.yaml`/`pubspec.yaml` change is not detected. Use it only where
//! dependencies are trusted and immutable.
//!
//! One file holds the manifest and its catalog, so a reader can never pair
//! them across entries. A restore only materializes the pair in the
//! workspace; the caller still accepts it through `read_manifest`.

use crate::builder::BuilderManifestFile;
use crate::cli::Options;
use crate::digest::{bare_digest, digest_bytes, worker_source_digest};
use crate::worker_kernel::{aot_sdk_identity, dart_sdk_root_for_binary, shared_cache_root};
use crate::workspace::Workspace;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const ENABLE_ENV: &str = "BUILD_RUNNER_ACCELERATOR_SHARED_MANIFEST";
const SCHEMA: u32 = 1;
const KEY_DOMAIN: &[u8] = b"shared-manifest-v1";

#[derive(Deserialize, Serialize)]
struct Entry {
    schema: u32,
    key: String,
    payload_digest: String,
    manifest: String,
    worker_source: String,
}

pub(super) struct SharedManifest {
    entry: PathBuf,
    key: String,
    fingerprint: String,
}

fn enabled_value(value: Option<&str>) -> bool {
    value == Some("1")
}

impl SharedManifest {
    /// `None` when the cache is disabled or any key input is unavailable.
    pub(super) fn open(
        options: &Options,
        workspace: &Workspace,
        fingerprint: &str,
    ) -> Option<Self> {
        if options.command != "build" || !enabled_value(std::env::var(ENABLE_ENV).ok().as_deref()) {
            return None;
        }
        let root = shared_cache_root(&workspace.root)?;
        match cache_key(options, workspace, fingerprint) {
            Ok(key) => Some(Self::at(&root, key, fingerprint)),
            Err(error) => {
                eprintln!("Rust shared manifest unavailable ({error})");
                None
            }
        }
    }

    fn at(cache_root: &Path, key: String, fingerprint: &str) -> Self {
        Self {
            entry: cache_root
                .join("shared-manifest")
                .join(bare_digest(&key))
                .join("entry.json"),
            key,
            fingerprint: fingerprint.to_owned(),
        }
    }

    /// Materializes a validated entry as the workspace manifest and worker.
    /// Returns false, leaving the workspace untouched, when the entry is
    /// missing or does not validate against the current key and fingerprint.
    pub(super) fn restore(&self, manifest_path: &Path, worker_entrypoint: &Path) -> bool {
        let Some(entry) = self.load() else {
            return false;
        };
        // Same order as the generator: the worker is published before the
        // manifest that binds it, so an interruption leaves no accepted pair.
        let written =
            crate::atomic_file::write_atomic(worker_entrypoint, entry.worker_source.as_bytes())
                .and_then(|()| {
                    crate::atomic_file::write_atomic(manifest_path, entry.manifest.as_bytes())
                });
        match written {
            Ok(()) => true,
            Err(error) => {
                eprintln!("Rust shared manifest restore failed; generating ({error})");
                false
            }
        }
    }

    fn load(&self) -> Option<Entry> {
        let metadata = fs::symlink_metadata(&self.entry).ok()?;
        if !metadata.is_file() || metadata.len() > 16 * 1024 * 1024 {
            return None;
        }
        let entry = serde_json::from_slice::<Entry>(&fs::read(&self.entry).ok()?).ok()?;
        (entry.schema == SCHEMA
            && entry.key == self.key
            && entry.payload_digest == payload_digest(&entry.manifest, &entry.worker_source)
            && self.binds(&entry.manifest, &entry.worker_source))
        .then_some(entry)
    }

    /// The manifest belongs to this fingerprint and names this worker source.
    fn binds(&self, manifest: &str, worker_source: &str) -> bool {
        serde_json::from_str::<BuilderManifestFile>(manifest).is_ok_and(|manifest| {
            manifest.fingerprint == self.fingerprint
                && manifest.worker_source_digest.as_deref()
                    == Some(worker_source_digest(worker_source.as_bytes()).as_str())
        })
    }

    /// Publishes the workspace pair the caller has just accepted.
    pub(super) fn publish(&self, manifest_path: &Path, worker_entrypoint: &Path) -> io::Result<()> {
        let manifest = fs::read_to_string(manifest_path)?;
        let worker_source = fs::read_to_string(worker_entrypoint)?;
        // The files could have been replaced since the caller validated them.
        if !self.binds(&manifest, &worker_source) {
            return Err(io::Error::other(
                "workspace manifest no longer matches its worker",
            ));
        }
        let entry = Entry {
            schema: SCHEMA,
            key: self.key.clone(),
            payload_digest: payload_digest(&manifest, &worker_source),
            manifest,
            worker_source,
        };
        crate::atomic_file::write_atomic_concurrent(
            &self.entry,
            &serde_json::to_vec(&entry).map_err(io::Error::other)?,
        )
    }
}

fn payload_digest(manifest: &str, worker_source: &str) -> String {
    compose_key(&[manifest.as_bytes(), worker_source.as_bytes()])
}

/// Length-prefixed so adjacent parts cannot be reinterpreted.
fn compose_key(parts: &[&[u8]]) -> String {
    let mut bytes = KEY_DOMAIN.to_vec();
    for part in parts {
        bytes.extend_from_slice(&(part.len() as u64).to_le_bytes());
        bytes.extend_from_slice(part);
    }
    digest_bytes(&bytes)
}

fn cache_key(options: &Options, workspace: &Workspace, fingerprint: &str) -> io::Result<String> {
    let sdk = dart_sdk_root_for_binary(options.dart_binary.as_deref().unwrap_or("dart"))?;
    let (sdk_version, experiments) = aot_sdk_identity(&sdk)?;
    let platform = digest_bytes(&fs::read(
        sdk.join("lib/_internal/vm_platform_strong.dill"),
    )?);
    let settings = serde_json::to_vec(&options.build_arguments).map_err(io::Error::other)?;
    let implementation =
        implementation_digest(workspace.package_root("build_runner_accelerator")?)?;
    Ok(compose_key(&[
        std::env::consts::OS.as_bytes(),
        std::env::consts::ARCH.as_bytes(),
        env!("CARGO_PKG_VERSION").as_bytes(),
        frontend_digest()?.as_bytes(),
        sdk_version.as_bytes(),
        experiments.as_bytes(),
        platform.as_bytes(),
        fingerprint.as_bytes(),
        &settings,
        std::env::var_os("BUILD_RUNNER_ACCELERATOR_HERMETIC_CACHE")
            .unwrap_or_default()
            .as_encoded_bytes(),
        implementation.as_bytes(),
    ]))
}

/// Development builds change the manifest contract without a version bump.
fn frontend_digest() -> io::Result<&'static str> {
    static DIGEST: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    DIGEST
        .get_or_init(|| {
            let executable = std::env::current_exe().ok()?;
            Some(digest_bytes(&fs::read(executable).ok()?))
        })
        .as_deref()
        .ok_or_else(|| io::Error::other("cannot read the frontend executable"))
}

/// The generator and catalog emitter run from the accelerator package source.
fn implementation_digest(package_root: &Path) -> io::Result<String> {
    let mut files = vec![package_root.join("pubspec.yaml")];
    for directory in ["bin", "lib", "tool"] {
        collect_dart_files(&package_root.join(directory), &mut files)?;
    }
    files.sort();
    let mut parts = Vec::with_capacity(files.len() * 2);
    for file in &files {
        let relative = file.strip_prefix(package_root).unwrap_or(file);
        parts.push(relative.to_string_lossy().replace('\\', "/").into_bytes());
        parts.push(fs::read(file)?);
    }
    Ok(compose_key(
        &parts.iter().map(Vec::as_slice).collect::<Vec<_>>(),
    ))
}

fn collect_dart_files(directory: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            return Err(io::Error::other("symlink in manifest implementation"));
        }
        if kind.is_dir() {
            collect_dart_files(&path, files)?;
        } else if path
            .extension()
            .is_some_and(|extension| extension == "dart")
        {
            files.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;

    const WORKER: &str = "// generated worker catalog";

    fn manifest(fingerprint: &str, worker_source: &str) -> String {
        serde_json::json!({
            "version": 11,
            "asset_sources": {},
            "fingerprint": fingerprint,
            "trigger_digest": "stock",
            "worker_entrypoint": "/another/checkout/dynamic_worker.dart",
            "worker_source_digest": worker_source_digest(worker_source.as_bytes()),
            "definitions": [],
            "builders": [],
        })
        .to_string()
    }

    struct Checkout {
        manifest: PathBuf,
        worker: PathBuf,
    }

    fn checkout(dir: &TempDir, name: &str) -> Checkout {
        let root = dir.path().join(name);
        Checkout {
            manifest: root.join("state/builder-manifest.json"),
            worker: root.join("state/dynamic_worker.dart"),
        }
    }

    fn generated(dir: &TempDir, name: &str, fingerprint: &str) -> Checkout {
        let checkout = checkout(dir, name);
        fs::create_dir_all(checkout.manifest.parent().unwrap()).unwrap();
        fs::write(&checkout.manifest, manifest(fingerprint, WORKER)).unwrap();
        fs::write(&checkout.worker, WORKER).unwrap();
        checkout
    }

    fn cache(dir: &TempDir, key: &str, fingerprint: &str) -> SharedManifest {
        SharedManifest::at(
            &dir.path().join("cache"),
            compose_key(&[key.as_bytes()]),
            fingerprint,
        )
    }

    #[test]
    fn is_off_unless_explicitly_enabled() {
        assert!(enabled_value(Some("1")));
        for value in [None, Some(""), Some("0"), Some("true")] {
            assert!(!enabled_value(value));
        }
    }

    #[test]
    fn published_pair_restores_into_a_fresh_checkout_through_existing_validation() {
        let dir = TempDir::new("shared-manifest-roundtrip");
        let source = generated(&dir, "first", "same");
        let cache = cache(&dir, "key", "same");
        cache.publish(&source.manifest, &source.worker).unwrap();

        let fresh = checkout(&dir, "second");
        assert!(cache.restore(&fresh.manifest, &fresh.worker));
        assert_eq!(fs::read_to_string(&fresh.worker).unwrap(), WORKER);
        let accepted = super::super::read_manifest(&fresh.manifest, "same", &fresh.worker)
            .unwrap()
            .unwrap();
        // The restored plan runs this checkout's catalog, not the publisher's.
        assert_eq!(accepted.worker_entrypoint, fresh.worker.to_string_lossy());
    }

    #[test]
    fn missing_or_foreign_entries_leave_the_workspace_untouched() {
        let dir = TempDir::new("shared-manifest-miss");
        let source = generated(&dir, "first", "same");
        let published = cache(&dir, "key", "same");
        let fresh = checkout(&dir, "second");
        assert!(!published.restore(&fresh.manifest, &fresh.worker));
        published.publish(&source.manifest, &source.worker).unwrap();

        // Changed configuration, toolchain or implementation: another key.
        let other = cache(&dir, "other key", "same");
        assert!(!other.restore(&fresh.manifest, &fresh.worker));
        // An entry copied under another key still names its original key.
        fs::create_dir_all(other.entry.parent().unwrap()).unwrap();
        fs::copy(&published.entry, &other.entry).unwrap();
        assert!(!other.restore(&fresh.manifest, &fresh.worker));
        // Same slot, manifest generated for another settings fingerprint.
        let refingerprinted =
            SharedManifest::at(&dir.path().join("cache"), published.key.clone(), "changed");
        assert!(!refingerprinted.restore(&fresh.manifest, &fresh.worker));

        assert!(!fresh.manifest.exists());
        assert!(!fresh.worker.exists());
    }

    #[test]
    fn corrupt_or_mispaired_entries_are_misses() {
        let dir = TempDir::new("shared-manifest-corrupt");
        let source = generated(&dir, "first", "same");
        let cache = cache(&dir, "key", "same");
        cache.publish(&source.manifest, &source.worker).unwrap();
        let fresh = checkout(&dir, "second");
        let published = fs::read(&cache.entry).unwrap();
        let rewrite = |edit: &dyn Fn(&mut Entry)| {
            let mut entry = serde_json::from_slice::<Entry>(&published).unwrap();
            edit(&mut entry);
            fs::write(&cache.entry, serde_json::to_vec(&entry).unwrap()).unwrap();
        };

        fs::write(&cache.entry, &published[..published.len() / 2]).unwrap();
        assert!(!cache.restore(&fresh.manifest, &fresh.worker));
        rewrite(&|entry| entry.schema += 1);
        assert!(!cache.restore(&fresh.manifest, &fresh.worker));
        // A catalog swapped in without updating the payload digest.
        rewrite(&|entry| entry.worker_source = "// another catalog".into());
        assert!(!cache.restore(&fresh.manifest, &fresh.worker));
        // A self-consistent entry whose manifest binds a different catalog.
        rewrite(&|entry| {
            entry.worker_source = "// another catalog".into();
            entry.payload_digest = payload_digest(&entry.manifest, &entry.worker_source);
        });
        assert!(!cache.restore(&fresh.manifest, &fresh.worker));
        assert!(!fresh.manifest.exists());
        assert!(!fresh.worker.exists());

        fs::write(&cache.entry, &published).unwrap();
        assert!(cache.restore(&fresh.manifest, &fresh.worker));
    }

    #[test]
    fn publish_refuses_a_workspace_pair_that_does_not_bind() {
        let dir = TempDir::new("shared-manifest-publish");
        let cache = cache(&dir, "key", "same");

        let mispaired = generated(&dir, "mispaired", "same");
        fs::write(&mispaired.worker, "// another catalog").unwrap();
        assert!(
            cache
                .publish(&mispaired.manifest, &mispaired.worker)
                .is_err()
        );
        let stale = generated(&dir, "stale", "older");
        assert!(cache.publish(&stale.manifest, &stale.worker).is_err());
        let missing = checkout(&dir, "missing");
        assert!(cache.publish(&missing.manifest, &missing.worker).is_err());
        assert!(!cache.entry.exists());
    }

    #[test]
    fn key_separates_parts_and_tracks_implementation_sources() {
        assert_ne!(compose_key(&[b"ab", b"c"]), compose_key(&[b"a", b"bc"]));
        assert_ne!(compose_key(&[b"a"]), compose_key(&[b"a", b""]));

        let dir = TempDir::new("shared-manifest-implementation");
        let package = dir.path();
        fs::create_dir_all(package.join("lib/src/manifest")).unwrap();
        fs::write(
            package.join("pubspec.yaml"),
            "name: build_runner_accelerator\n",
        )
        .unwrap();
        fs::write(package.join("lib/src/manifest/emitter.dart"), "// v1").unwrap();
        let original = implementation_digest(package).unwrap();
        assert_eq!(implementation_digest(package).unwrap(), original);
        fs::write(package.join("lib/src/manifest/notes.md"), "ignored").unwrap();
        assert_eq!(implementation_digest(package).unwrap(), original);

        fs::write(package.join("lib/src/manifest/emitter.dart"), "// v2").unwrap();
        let edited = implementation_digest(package).unwrap();
        assert_ne!(edited, original);
        fs::create_dir_all(package.join("tool")).unwrap();
        fs::write(package.join("tool/generate_builder_manifest.dart"), "").unwrap();
        assert_ne!(implementation_digest(package).unwrap(), edited);
        fs::remove_file(package.join("pubspec.yaml")).unwrap();
        assert!(implementation_digest(package).is_err());
    }
}
