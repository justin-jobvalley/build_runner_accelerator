//! Exact-input replay for hermetic, immutable CI checkouts. See ADR 0076.
//! One bounded slot per workspace. The cache is trusted like the worker AOT
//! cache, but a corrupt entry or changed input must never authorize a write.
use super::{graph_path, recovery};
use crate::cli::Options;
use crate::graph::GraphState;
use crate::worker_kernel::{aot_sdk_identity, dart_sdk_root_for_binary, shared_cache_root};
use crate::workspace::Workspace;
use blake3::{Hash, Hasher};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

const CACHE: &str = ".dart_tool/build_runner_accelerator/cache";
const MAX_BYTES: usize = 64 * 1024 * 1024;
type Tree = BTreeMap<PathBuf, Hash>;

fn field(hash: &mut Hasher, bytes: &[u8]) {
    hash.update(&(bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

// Include checked-in generated files, build scripts, lockfiles, assets,
// in-tree path packages, and the complete set of names (including additions).
fn inputs(root: &Path, jobs: usize) -> io::Result<Tree> {
    let _scan = crate::wall::Span::new("result_inputs");
    // Open and hash files while enumeration is still in flight. One bounded
    // queue per reader keeps traversal independent of the final hash order.
    std::thread::scope(|scope| {
        let mut readers = vec![];
        let mut queues = vec![];
        for _ in 0..jobs.clamp(1, 8) {
            let (tx, rx) = std::sync::mpsc::sync_channel::<(PathBuf, bool)>(128);
            queues.push(tx);
            readers.push(scope.spawn(move || {
                let mut entries = Vec::new();
                for (relative, link) in rx {
                    let path = root.join(&relative);
                    let mut h = Hasher::new();
                    h.update(&[u8::from(link)]);
                    if link {
                        // In-tree targets are hashed separately. External targets
                        // must be immutable for the caller's cache namespace.
                        h.update(fs::read_link(path)?.as_os_str().as_encoded_bytes());
                    } else {
                        h.update(&fs::read(path)?);
                    }
                    entries.push((relative, h.finalize()));
                }
                Ok::<_, io::Error>(entries)
            }));
        }
        let mut next = 0;
        let mut enqueue = |path, link| {
            let tx = &queues[next];
            next = (next + 1) % queues.len();
            tx.send((path, link))
                .map_err(|_| io::Error::other("input scan failed"))
        };
        let mut dirs = vec![PathBuf::new()];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(root.join(&dir))? {
                let entry = entry?;
                let path = dir.join(entry.file_name());
                if path == Path::new(".git") || path == Path::new(".dart_tool") {
                    continue;
                }
                let kind = entry.file_type()?;
                if kind.is_dir() {
                    dirs.push(path);
                } else if kind.is_file() || kind.is_symlink() {
                    enqueue(path, kind.is_symlink())?;
                } else {
                    return Err(io::Error::other("non-regular input"));
                }
            }
        }
        for name in [
            ".dart_tool/package_config.json",
            ".dart_tool/package_graph.json",
        ] {
            enqueue(PathBuf::from(name), false)?;
        }
        drop(queues);
        let mut tree = Tree::new();
        for reader in readers {
            tree.extend(
                reader
                    .join()
                    .map_err(|_| io::Error::other("input scan failed"))??,
            );
        }
        Ok(tree)
    })
}

fn key(mut h: Hasher, tree: &Tree) -> Hash {
    for (path, digest) in tree {
        field(&mut h, path.as_os_str().as_encoded_bytes());
        h.update(digest.as_bytes());
    }
    h.finalize()
}

pub(super) struct ResultCache {
    workspace: Workspace,
    jobs: usize,
    slot: PathBuf,
    tree: Tree,
    extra_outputs: Vec<PathBuf>,
    key: Hash,
}

impl ResultCache {
    pub(super) fn probe(options: &Options, workspace: &Workspace) -> Option<Self> {
        let scope = std::env::var("BUILD_RUNNER_ACCELERATOR_HERMETIC_CACHE").ok()?;
        let root = &workspace.root;
        if scope.is_empty()
            || scope == "0"
            || options.command != "build"
            || !options.build_arguments.is_empty()
            || options.worker.is_some()
            || !options.api_cutoff.is_empty()
            || workspace.pub_resolution_root() != root
            || ["PLAN_ONLY", "WORKER_KERNEL", "WORKER_AOT_PATH"]
                .iter()
                .any(|name| std::env::var_os(format!("BUILD_RUNNER_ACCELERATOR_{name}")).is_some())
            || !root.join("pubspec.lock").is_file()
            || [
                graph_path(workspace),
                root.join(CACHE),
                root.join(crate::frontend::STOCK_OUTPUT_POLICY_STATE),
            ]
            .iter()
            .any(|p| !absent(p))
        {
            return None;
        }
        let _lookup = crate::wall::Span::new("result_lookup");
        let cache = shared_cache_root(root)?;
        if cache.starts_with(root) {
            return None;
        }
        let mut h = Hasher::new();
        field(&mut h, b"hermetic-build-v1");
        field(&mut h, root.as_os_str().as_encoded_bytes());
        field(&mut h, scope.as_bytes());
        let slot = cache.join("results").join(h.finalize().to_hex().as_str());
        let extra =
            std::env::var("BUILD_RUNNER_ACCELERATOR_EXTRA_OUTPUTS").unwrap_or_else(|_| "[]".into());
        let extra_outputs: Vec<PathBuf> = serde_json::from_str(&extra).ok()?;
        if extra_outputs
            .iter()
            .any(|p| !safe_output(p) || p.starts_with(CACHE))
        {
            return None;
        }
        field(&mut h, extra.as_bytes());
        let sdk =
            dart_sdk_root_for_binary(options.dart_binary.as_deref().unwrap_or("dart")).ok()?;
        let (version, experiments) = aot_sdk_identity(&sdk).ok()?;
        field(&mut h, sdk.as_os_str().as_encoded_bytes());
        field(&mut h, version.as_bytes());
        field(&mut h, experiments.as_bytes());
        field(&mut h, &fs::read(sdk.join("revision")).ok()?);
        field(
            &mut h,
            blake3::hash(&fs::read(std::env::current_exe().ok()?).ok()?).as_bytes(),
        );
        let tree = inputs(root, options.jobs).ok()?;
        Some(Self {
            workspace: workspace.clone(),
            jobs: options.jobs,
            slot,
            key: key(h, &tree),
            extra_outputs,
            tree,
        })
    }

    pub(super) fn restore(&self) -> io::Result<Option<usize>> {
        let verify = crate::wall::Span::new("result_verify");
        let Some(bytes) = read_entry(&self.slot) else {
            return Ok(None);
        };
        let Some((graph, files)) = decode(&bytes, self.key) else {
            return Ok(None);
        };
        drop(verify);
        let _publish = crate::wall::Span::new("result_publish");
        let state_path = graph_path(&self.workspace);
        let mut changes = BTreeMap::new();
        for (path, data) in &files {
            let path = self.workspace.root.join(path);
            // Never replace a file, even if it appeared during lookup.
            if !absent(&path) {
                return Ok(None);
            }
            changes.insert(
                path,
                recovery::Change::Write {
                    bytes: data,
                    digest: crate::digest::digest_bytes(data),
                    remove_first: false,
                },
            );
        }
        if !absent(&state_path) {
            return Ok(None);
        }
        // After journal creation, publication errors propagate. Do not retry
        // via a normal build against partially published files.
        recovery::prepare(&state_path, changes, None)?;
        for (path, data) in &files {
            recovery::write_output(&self.workspace.root.join(path), data)?;
        }
        if files.is_empty() {
            crate::atomic_file::write_atomic(&state_path, graph)?;
        } else {
            recovery::write_output(&state_path, graph)?;
            recovery::finish(&state_path)?;
        }
        Ok(Some(files.len()))
    }

    pub(super) fn save(&self, state: &GraphState) -> io::Result<()> {
        let root = &self.workspace.root;
        let mut after = inputs(root, self.jobs)?;
        let mut files = BTreeMap::new();
        for action in state.actions.values() {
            for (asset, digest) in &action.output_digests {
                let path = match state.output_locations.get(asset) {
                    Some(true) => self.workspace.cache_path_for_asset(asset)?,
                    Some(false) => self.workspace.path_for_asset(asset)?,
                    None => return Ok(()),
                };
                let relative = path.strip_prefix(root).map_err(io::Error::other)?;
                if self.tree.contains_key(relative) {
                    continue;
                }
                if !safe_output(relative) || !fs::symlink_metadata(&path)?.is_file() {
                    return Ok(());
                }
                let bytes = fs::read(&path)?;
                if crate::digest::digest_bytes(&bytes) != *digest {
                    return Ok(());
                }
                after.remove(relative);
                files.insert(relative.to_owned(), bytes);
            }
        }
        // Some generators write side files directly. Only the caller can
        // declare these, and only newly created regular files may be replayed.
        for path in &self.extra_outputs {
            if self.tree.contains_key(path) || !after.contains_key(path) {
                continue;
            }
            let file = root.join(path);
            if !fs::symlink_metadata(&file)?.is_file() {
                return Ok(());
            }
            files.insert(path.clone(), fs::read(file)?);
            after.remove(path);
        }
        // Never learn edits or deletions of existing inputs, or unrelated
        // changes made while actions were running.
        if after != self.tree {
            return Ok(());
        }
        let graph = fs::read(graph_path(&self.workspace))?;
        if state.verified_disk_hash() != Some(blake3::hash(&graph).as_bytes()) {
            return Ok(());
        }
        if let Some(data) = encode(self.key, &graph, &files) {
            crate::atomic_file::write_atomic_concurrent(&self.slot, &data)?;
            eprintln!("Hermetic build cache: stored {} outputs", files.len());
        }
        Ok(())
    }
}

fn absent(path: &Path) -> bool {
    matches!(fs::symlink_metadata(path), Err(e) if e.kind() == io::ErrorKind::NotFound)
}

fn safe_output(path: &Path) -> bool {
    let cached = path.strip_prefix(CACHE).ok();
    let relative = cached.unwrap_or(path);
    !relative.as_os_str().is_empty()
        && relative.components().all(|component| {
            let Component::Normal(name) = component else {
                return false;
            };
            name.to_str().is_some_and(|s| {
                (cached.is_some() || !s.starts_with('.')) && !s.contains(['\\', ':', '\0'])
            })
        })
}

fn read_entry(path: &Path) -> Option<Vec<u8>> {
    if !fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let size = usize::try_from(file.metadata().ok()?.len()).ok()?;
    if size > MAX_BYTES {
        return None;
    }
    let mut data = Vec::with_capacity(size);
    file.take(size as u64).read_to_end(&mut data).ok()?;
    Some(data)
}

// Checksum covers the input key, graph and every length-delimited path and
// output. Decode borrows payloads from the bounded entry, never from disk.
fn encode(key: Hash, graph: &[u8], files: &BTreeMap<PathBuf, Vec<u8>>) -> Option<Vec<u8>> {
    let mut bytes = key.as_bytes().to_vec();
    let mut append = |data: &[u8]| {
        if data.len() > MAX_BYTES.saturating_sub(bytes.len() + 4 + 32) {
            return None;
        }
        bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
        bytes.extend_from_slice(data);
        Some(())
    };
    append(graph)?;
    for (path, data) in files {
        append(path.to_str()?.as_bytes())?;
        append(data)?;
    }
    bytes.extend_from_slice(blake3::hash(&bytes).as_bytes());
    Some(bytes)
}

fn take<'a>(input: &mut &'a [u8]) -> Option<&'a [u8]> {
    let len = u32::from_le_bytes(input.first_chunk().copied()?) as usize;
    let (data, rest) = input[4..].split_at_checked(len)?;
    *input = rest;
    Some(data)
}

type Entry<'a> = (&'a [u8], BTreeMap<&'a Path, &'a [u8]>);
fn decode(bytes: &[u8], key: Hash) -> Option<Entry<'_>> {
    let (payload, checksum) = bytes.split_at_checked(bytes.len().checked_sub(32)?)?;
    let mut input = payload.strip_prefix(key.as_bytes())?;
    if blake3::hash(payload).as_bytes() != checksum {
        return None;
    }
    let graph = take(&mut input)?;
    if graph.is_empty() {
        return None;
    }
    let mut files = BTreeMap::new();
    while !input.is_empty() {
        let path = Path::new(std::str::from_utf8(take(&mut input)?).ok()?);
        if !safe_output(path) || files.insert(path, take(&mut input)?).is_some() {
            return None;
        }
    }
    Some((graph, files))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;

    fn fixture() -> (TempDir, ResultCache) {
        let (temp, workspace) = TempDir::workspace("replay", "fixture").unwrap();
        fs::write(workspace.root.join(".dart_tool/package_graph.json"), "{}").unwrap();
        let tree = inputs(&workspace.root, 2).unwrap();
        let cache = ResultCache {
            slot: workspace.root.join(".dart_tool/test-slot"),
            workspace,
            key: key(Hasher::new(), &tree),
            tree,
            jobs: 2,
            extra_outputs: vec!["lib/side.dart".into()],
        };
        (temp, cache)
    }

    #[test]
    fn input_identity_tracks_content_names_and_config_not_job_count() {
        let (_temp, cache) = fixture();
        let root = &cache.workspace.root;
        let hash = || key(Hasher::new(), &inputs(root, 1).unwrap());
        assert_eq!(hash(), cache.key);
        let source = root.join("lib/a.dart");
        fs::write(&source, b"a").unwrap();
        let added = hash();
        assert_ne!(added, cache.key);
        fs::write(&source, b"b").unwrap();
        assert_ne!(hash(), added);
        fs::write(&source, b"a").unwrap();
        fs::rename(&source, root.join("lib/b.dart")).unwrap();
        assert_ne!(hash(), added);
        fs::remove_file(root.join("lib/b.dart")).unwrap();
        assert_eq!(hash(), cache.key);
        fs::write(
            root.join(".dart_tool/package_graph.json"),
            br#"{"roots":[]}"#,
        )
        .unwrap();
        assert_ne!(hash(), cache.key);
    }

    #[test]
    fn corrupt_truncated_or_miskeyed_entries_do_not_publish() {
        let (_temp, cache) = fixture();
        let files = BTreeMap::from([(PathBuf::from("lib/a.dart"), vec![1, 2, 3])]);
        let mut bytes = encode(cache.key, b"graph", &files).unwrap();
        for end in 0..bytes.len() {
            assert!(decode(&bytes[..end], cache.key).is_none());
        }
        assert!(decode(&bytes, blake3::hash(b"other")).is_none());
        bytes[42] ^= 1;
        fs::write(&cache.slot, bytes).unwrap();
        assert_eq!(cache.restore().unwrap(), None);
        assert!(!graph_path(&cache.workspace).exists());
        assert!(!cache.workspace.root.join("lib/a.dart").exists());
    }

    #[test]
    fn unsafe_destinations_rejected_even_with_valid_checksum() {
        let key = blake3::hash(b"test");
        for bad in [
            "",
            "../a",
            "/abs",
            "lib/../../a",
            "C:\\bad",
            ".git/config",
            ".dart_tool/package_config.json",
            ".dart_tool/build_runner_accelerator/cache/../graph-v3.bin",
        ] {
            let files = BTreeMap::from([(PathBuf::from(bad), vec![1])]);
            let bytes = encode(key, b"graph", &files).unwrap();
            assert!(decode(&bytes, key).is_none(), "{bad}");
        }
    }

    #[test]
    fn restores_declared_outputs_and_graph_without_clobbering_files() {
        let (_temp, cache) = fixture();
        let graph = graph_path(&cache.workspace);
        let mut state = GraphState::default();
        let side = cache.workspace.root.join("lib/side.dart");
        let output = cache
            .workspace
            .cache_path_for_asset("fixture|.part")
            .unwrap();
        fs::create_dir_all(output.parent().unwrap()).unwrap();
        fs::write(&output, b"part").unwrap();
        fs::write(&side, b"side").unwrap();
        state.output_locations.insert("fixture|.part".into(), true);
        let action = state.actions.entry("builder".into()).or_default();
        action
            .output_digests
            .insert("fixture|.part".into(), crate::digest::digest_bytes(b"part"));
        state.save(&graph).unwrap();
        let original = fs::read(&graph).unwrap();
        cache.save(&state).unwrap();
        assert!(cache.slot.is_file());
        fs::remove_file(&graph).unwrap();
        fs::remove_file(&output).unwrap();
        fs::write(&side, b"manual").unwrap();
        assert_eq!(cache.restore().unwrap(), None);
        assert_eq!(fs::read(&side).unwrap(), b"manual");
        assert!(!output.exists());
        fs::remove_file(&side).unwrap();
        assert_eq!(cache.restore().unwrap(), Some(2));
        assert_eq!(fs::read(output).unwrap(), b"part");
        assert_eq!(fs::read(side).unwrap(), b"side");
        assert_eq!(fs::read(&graph).unwrap(), original);
        assert!(!recovery::pending(&graph));
    }

    #[test]
    fn changes_during_build_do_not_seed_cache() {
        let (_temp, cache) = fixture();
        let graph = graph_path(&cache.workspace);
        let mut state = GraphState::default();
        state.save(&graph).unwrap();
        fs::write(cache.workspace.root.join("lib/undeclared.dart"), b"new").unwrap();
        cache.save(&state).unwrap();
        assert!(!cache.slot.exists());
        fs::remove_file(cache.workspace.root.join("lib/undeclared.dart")).unwrap();
        fs::write(cache.workspace.root.join("pubspec.yaml"), b"changed").unwrap();
        cache.save(&state).unwrap();
        assert!(!cache.slot.exists());
    }
}
