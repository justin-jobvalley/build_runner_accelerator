//! Private compiler-source isolation. Builder-visible packages remain original.
use crate::digest::digest_bytes;
use crate::runner_compatibility::{collect, file_uri, publish};
use crate::workspace::{canonicalize, resolve_uri};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) const ENV: &str = "BUILD_RUNNER_ACCELERATOR_EXPERIMENTAL_COMPILE_ISOLATION";
pub(crate) const CONFIG: &str =
    ".dart_tool/build_runner_accelerator/compile-isolation-package_config.json";
const REUSE_CONFIG: &str = ".dart_tool/build_runner_accelerator/worker-reuse-package_config.json";
const LINK_CONFIG: &str = ".dart_tool/build_runner_accelerator/worker-link-package_config.json";
type Sources = BTreeMap<PathBuf, Vec<u8>>;

// One watch owns this frontend process. Keep the experiment local to that
// session and never change the environment inherited by builders.
static WATCH: AtomicBool = AtomicBool::new(false);
pub(crate) const WATCH_CONFIG: &str =
    ".dart_tool/build_runner_accelerator/worker-watch-package_config.json";
// Complete transformed analyzer 14.7.0 and dart_style 3.1.14 trees, including
// pubspecs and licenses. Revalidate on any change to the original or copy.
const WATCH_DIGEST: &str = "b3-758466abde38ac52b58feab353d68ca5422801071ecdcf6c9b78d63aa252f6e4";

pub(crate) fn automatic() -> bool {
    WATCH.load(Ordering::Relaxed)
}

pub(crate) fn start_watch(options: &crate::cli::Options) {
    if options.command != "watch"
        || options.worker.is_some()
        || options.settings.workspace
        || options.settings.force_jit
        || !options.settings.build_filters.is_empty()
        || crate::metrics::plan_only_enabled()
        || [
            ENV,
            "BUILD_RUNNER_ACCELERATOR_WORKER_KERNEL",
            "BUILD_RUNNER_ACCELERATOR_WORKER_AOT_PATH",
            "BUILD_RUNNER_ACCELERATOR_WORKER_AOT",
        ]
        .iter()
        .any(|key| std::env::var_os(key).is_some())
    {
        return;
    }
    if let Ok(workspace) = crate::workspace::Workspace::load(options.root.clone())
        && workspace.scheduling_graph().has_large_cluster()
    {
        WATCH.store(true, Ordering::Relaxed);
    }
}

pub(crate) fn enabled() -> bool {
    if automatic() {
        return true;
    }
    matches!(std::env::var(ENV).as_deref(), Ok("1" | "reuse" | "link"))
}

pub(crate) fn selector() -> &'static str {
    if automatic() {
        return WATCH_CONFIG;
    }
    match std::env::var(ENV).as_deref() {
        Ok("reuse") => REUSE_CONFIG,
        Ok("link") => LINK_CONFIG,
        _ => CONFIG,
    }
}

fn error(message: impl std::fmt::Display) -> io::Error {
    if automatic() {
        return io::Error::other(format!("automatic watch isolation: {message}"));
    }
    io::Error::other(format!(
        "experimental compile isolation: {message}; unset {ENV} to disable"
    ))
}

/// Called after the legacy resolver backport, before publishing the effective
/// config. Select the experimental view separately so default and experimental
/// prewarm processes cannot overwrite each other's compiler configuration.
pub(crate) fn prepare(root: &Path, config: Value) -> io::Result<PathBuf> {
    if !automatic() {
        return prepare_copy(root, config);
    }
    match prepare_copy(root, config) {
        Ok(path) => Ok(path),
        Err(reason) => {
            // Fall back before any builder runs. Never select a stale watch
            // copy after a resolution change, even if it is still on disk.
            WATCH.store(false, Ordering::Relaxed);
            eprintln!("Watch using standard worker: {reason}");
            crate::runner_compatibility::package_config(root)
        }
    }
}

fn prepare_copy(root: &Path, mut config: Value) -> io::Result<PathBuf> {
    let incoming = serde_json::to_vec(&config)?;
    let packages = config["packages"]
        .as_array_mut()
        .ok_or_else(|| error("missing packages"))?;
    let config_dir = crate::workspace_discovery::pub_resolution_root(root)?.join(".dart_tool");
    let mut roots = BTreeMap::new();
    for package in packages.iter() {
        let name = package["name"]
            .as_str()
            .ok_or_else(|| error("missing package name"))?;
        let uri = package["rootUri"]
            .as_str()
            .ok_or_else(|| error("missing package rootUri"))?;
        if roots
            .insert(
                name.to_owned(),
                canonicalize(resolve_uri(&config_dir, uri))?,
            )
            .is_some()
        {
            return Err(error(format!("duplicate package {name}")));
        }
    }
    let link_patch = matches!(selector(), LINK_CONFIG | WATCH_CONFIG)
        .then_some(crate::dependency_patches::ANALYZER_LINK);
    let reuse = matches!(selector(), REUSE_CONFIG | LINK_CONFIG | WATCH_CONFIG);
    let selections: &[_] = if reuse {
        &crate::dependency_patches::WORKER_REUSE
    } else {
        &crate::dependency_patches::ISOLATION
    };
    // Bind reuse to the complete incoming resolution and canonical package roots.
    let input = digest_bytes(&serde_json::to_vec(&(
        crate::dependency_patches::isolation_identity(reuse),
        link_patch.map(|patch| digest_bytes(patch.as_bytes())),
        automatic().then_some(WATCH_DIGEST),
        &incoming,
        &roots,
    ))?);
    if validation::reuse(root, &input) {
        return Ok(root.join(selector()));
    }
    let watched = selections
        .iter()
        .filter_map(|package| roots.get(package.name))
        .cloned()
        .collect::<Vec<_>>();
    let before = validation::sources(&watched);
    let mut files = Sources::new();
    for package in selections {
        let name = package.name;
        let source = roots
            .get(name)
            .ok_or_else(|| error(format!("missing {name}")))?;
        if source == root {
            return Err(error(
                "use a consumer workspace, not a compiler package's own root",
            ));
        }
        let spec = fs::read(source.join("pubspec.yaml"))?;
        let spec_text = std::str::from_utf8(&spec).map_err(error)?;
        let version = spec_text
            .lines()
            .find_map(|line| line.strip_prefix("version: "))
            .map(str::trim)
            .unwrap_or("");
        if reuse && !package.supports(version) {
            return Err(error(format!(
                "unsupported {name} {version} for worker reuse"
            )));
        }
        // Preserve the default session contract. A builder can mutate a
        // returned AST, so only explicit experiments share parsed objects.
        let patch = if automatic() && name == "analyzer" {
            include_str!("../patches/analyzer-worker-imports.patch")
        } else {
            package.select(version)
        };
        let mut package_files = Sources::new();
        collect(source, Path::new("lib"), &mut package_files)?;
        package_files.insert(PathBuf::from("pubspec.yaml"), spec);
        crate::runner_compatibility::collect_license(source, &mut package_files)?;
        for (relative, contents) in package_files {
            files.insert(Path::new(name).join(relative), contents);
        }
        crate::dependency_patches::apply(&mut files, patch).map_err(error)?;
    }
    if let Some(patch) = link_patch {
        crate::dependency_patches::apply(&mut files, patch).map_err(error)?;
    }
    let digests = files
        .iter()
        .map(|(path, bytes)| (path, digest_bytes(bytes)))
        .collect::<BTreeMap<_, _>>();
    let mut identity = b"experimental-compile-isolation-v1\0".to_vec();
    identity.extend_from_slice(&serde_json::to_vec(&digests)?);
    let identity = digest_bytes(&identity);
    if automatic() && identity != WATCH_DIGEST {
        return Err(error("unverified watch compiler sources"));
    }
    let slot = root
        .join(".dart_tool/build_runner_accelerator/compile-isolation")
        .join(&identity);
    publish(&slot, &files).map_err(|e| error(format!("{}: {e}", slot.display())))?;
    for package in packages {
        let name = package["name"].as_str().unwrap();
        let path = if selections.iter().any(|package| package.name == name) {
            slot.join(name)
        } else {
            roots[name].clone()
        };
        package["rootUri"] = Value::String(file_uri(&path));
    }
    config["buildRunnerAcceleratorCompileIsolation"] = Value::String(identity);
    let path = crate::runner_compatibility::publish_config_at(root, selector(), &config)?;
    validation::save(root, input, before, &slot, &files, &config);
    Ok(path)
}

// Metadata reuse is limited to Unix change-time semantics. Other platforms keep
// the byte-validation path. A receipt is disposable evidence, never authority
// to repair or ignore damaged compiler copies.
#[cfg(unix)]
mod validation {
    use super::*;
    use crate::file_stamp::stamp;
    use serde::{Deserialize, Serialize};

    const RECEIPT: &str = ".dart_tool/build_runner_accelerator/compile-isolation-validation.json";
    type Stamp = [u64; 8];

    #[derive(Deserialize, Serialize)]
    pub(super) struct Snapshot(Vec<(PathBuf, Stamp)>);

    #[derive(Deserialize, Serialize)]
    struct Receipt {
        input: String,
        sources: Snapshot,
        outputs: Snapshot,
    }

    impl Snapshot {
        fn current(&self) -> bool {
            self.0
                .iter()
                .all(|(p, expected)| stamp(p).is_ok_and(|s| s == *expected))
        }

        fn tree(&mut self, path: &Path) -> io::Result<()> {
            self.0.push((path.to_owned(), stamp(path)?));
            for entry in fs::read_dir(path)? {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    self.tree(&entry.path())?;
                } else {
                    self.0.push((entry.path(), stamp(&entry.path())?));
                }
            }
            Ok(())
        }
    }

    pub(super) fn sources(roots: &[PathBuf]) -> Option<Snapshot> {
        let mut snapshot = Snapshot(Vec::new());
        for root in roots {
            snapshot.tree(&root.join("lib")).ok()?;
            let spec = root.join("pubspec.yaml");
            snapshot.0.push((spec.clone(), stamp(&spec).ok()?));
            let license = root.join("LICENSE");
            match stamp(&license) {
                Ok(value) => snapshot.0.push((license, value)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    // Observe creation of an initially absent optional license.
                    snapshot.0.push((root.clone(), stamp(root).ok()?));
                }
                Err(_) => return None,
            }
        }
        Some(snapshot)
    }

    pub(super) fn reuse(root: &Path, input: &str) -> bool {
        let Ok(bytes) = fs::read(root.join(RECEIPT)) else {
            return false;
        };
        let Ok(receipt) = serde_json::from_slice::<Receipt>(&bytes) else {
            return false;
        };
        receipt.input == input && receipt.sources.current() && receipt.outputs.current()
    }

    pub(super) fn save(
        root: &Path,
        input: String,
        sources: Option<Snapshot>,
        slot: &Path,
        files: &Sources,
        config: &Value,
    ) {
        let Some(sources) = sources else {
            return;
        };
        let save = || -> io::Result<()> {
            let mut outputs = Snapshot(Vec::new());
            outputs.tree(slot)?;
            let selector = root.join(selector());
            outputs.0.push((selector.clone(), stamp(&selector)?));
            // Capture metadata before validating bytes, then check it again.
            // A racing source/copy edit must never mint a reusable receipt.
            for (path, bytes) in files {
                if fs::read(slot.join(path))? != *bytes {
                    return Ok(());
                }
            }
            if fs::read(selector)? != serde_json::to_vec(config)?
                || !sources.current()
                || !outputs.current()
            {
                return Ok(());
            }
            let receipt = Receipt {
                input: input.clone(),
                sources,
                outputs,
            };
            crate::runner_compatibility::publish_config_at(
                root,
                RECEIPT,
                &serde_json::to_value(receipt)?,
            )?;
            Ok(())
        };
        // Missing/unwritable receipt only disables this optimization. Compiler
        // sources and the selector have already passed normal validation.
        let _ = save();
    }
}

#[cfg(not(unix))]
mod validation {
    use super::*;
    pub(super) fn sources(_: &[PathBuf]) -> Option<()> {
        None
    }
    pub(super) fn reuse(_: &Path, _: &str) -> bool {
        false
    }
    pub(super) fn save(_: &Path, _: String, _: Option<()>, _: &Path, _: &Sources, _: &Value) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;
    use crate::workspace::Workspace;
    use std::process::Command;

    impl TempDir {
        fn isolation_fixture() -> Self {
            let mut dir = TempDir::new("compile isolation ü #");
            dir.0 = canonicalize(dir.path()).unwrap();
            let root = dir.path();
            fs::create_dir_all(root.join(".dart_tool")).unwrap();
            fs::write(root.join("pubspec.yaml"), "name: app\n").unwrap();
            let mut entries =
                vec![serde_json::json!({"name":"app","rootUri":"../","packageUri":"lib/"})];
            for (name, version) in [
                ("analyzer", "14.7.0"),
                ("build_runner", "2.16.2"),
                ("dart_style", "3.1.14"),
                ("build_runner_accelerator", "0.17.1"),
            ] {
                let dir = root.join(name);
                fs::create_dir_all(dir.join("lib")).unwrap();
                fs::write(
                    dir.join("pubspec.yaml"),
                    format!("name: {name}\nversion: {version}\n"),
                )
                .unwrap();
                fs::write(dir.join("LICENSE"), "preserve upstream license").unwrap();
                entries.push(
                    serde_json::json!({"name":name,"rootUri":file_uri(&dir),"packageUri":"lib/"}),
                );
            }
            let files = crate::dependency_patches::preimages(
                &crate::dependency_patches::ISOLATION
                    .iter()
                    .map(|package| package.select(""))
                    .collect::<Vec<_>>(),
            );
            for (path, bytes) in files {
                let path = root.join(path);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, bytes).unwrap();
            }
            fs::write(
                root.join(".dart_tool/package_config.json"),
                serde_json::to_vec(&serde_json::json!({"configVersion":2,"packages":entries}))
                    .unwrap(),
            )
            .unwrap();
            dir
        }

        fn config(&self) -> Value {
            serde_json::from_slice(
                &fs::read(self.0.join(".dart_tool/package_config.json")).unwrap(),
            )
            .unwrap()
        }
    }

    fn copied_root(config: &Value, name: &str) -> PathBuf {
        let entry = config["packages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == name)
            .unwrap();
        resolve_uri(Path::new("/"), entry["rootUri"].as_str().unwrap())
    }

    #[test]
    fn automatic_watch_respects_overrides_and_ignores_stale_copies() {
        const CHILD: &str = "BRA_AUTO_WATCH_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            for mode in [None, Some("0")] {
                let mut child = Command::new(std::env::current_exe().unwrap());
                child.args(["--exact", "compile_isolation::tests::automatic_watch_respects_overrides_and_ignores_stale_copies"])
                    .env(CHILD,"1").env_remove(ENV)
                    .env_remove("BUILD_RUNNER_ACCELERATOR_WORKER_AOT")
                    .env_remove("BUILD_RUNNER_ACCELERATOR_WORKER_KERNEL")
                    .env_remove("BUILD_RUNNER_ACCELERATOR_WORKER_AOT_PATH")
                    .env_remove("BUILD_RUNNER_ACCELERATOR_PLAN_ONLY");
                if let Some(value) = mode {
                    child.env(ENV, value);
                }
                assert!(child.status().unwrap().success());
            }
            return;
        }
        let fixture = TempDir::isolation_fixture();
        let root = fixture.path();
        let watch = crate::cli::Options::parse(
            [
                "watch".to_owned(),
                "--root".to_owned(),
                root.display().to_string(),
            ]
            .into_iter(),
        )
        .unwrap();
        start_watch(&watch);
        assert!(!automatic());
        fs::create_dir_all(root.join("lib")).unwrap();
        fs::write(root.join("lib/hub.dart"), "export 'f0.dart';").unwrap();
        for i in 0..127 {
            fs::write(root.join(format!("lib/f{i}.dart")), "import 'hub.dart';").unwrap();
        }
        let mut custom = watch;
        custom.worker = Some("custom:worker".to_owned());
        start_watch(&custom);
        assert!(!automatic());
        custom.worker = None;
        start_watch(&custom);
        assert_eq!(automatic(), std::env::var_os(ENV).is_none());
        let stale = root.join(WATCH_CONFIG);
        fs::create_dir_all(stale.parent().unwrap()).unwrap();
        fs::write(stale, "obsolete").unwrap();
        // Compatible version numbers alone cannot authorize different sources.
        let mut patches = crate::dependency_patches::WORKER_REUSE
            .iter()
            .map(|package| package.select(""))
            .collect::<Vec<_>>();
        patches.push(crate::dependency_patches::ANALYZER_LINK);
        for (path, data) in crate::dependency_patches::preimages(&patches) {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, data).unwrap();
        }
        let workspace = Workspace::load(root.to_path_buf()).unwrap();
        assert!(!automatic());
        let original = root.join(".dart_tool/package_config.json");
        assert_eq!(workspace.compiler_package_config().0, original);
        assert_eq!(
            crate::runner_compatibility::package_config(root).unwrap(),
            original
        );
    }

    #[test]
    fn worker_reuse_isolates_patches_and_rejects_untested_versions() {
        const CHILD: &str = "BRA_REUSE_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            for (mode, config) in [("reuse", REUSE_CONFIG), ("link", LINK_CONFIG)] {
                assert!(Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "compile_isolation::tests::worker_reuse_isolates_patches_and_rejects_untested_versions"])
                .env(CHILD, config).env(ENV, mode).status().unwrap().success());
            }
            return;
        }
        let fixture = TempDir::isolation_fixture();
        let mut patches = crate::dependency_patches::WORKER_REUSE
            .iter()
            .map(|package| package.select(""))
            .collect::<Vec<_>>();
        let expected = std::env::var(CHILD).unwrap();
        if expected == LINK_CONFIG {
            patches.push(crate::dependency_patches::ANALYZER_LINK);
        }
        let originals = crate::dependency_patches::preimages(&patches);
        for (path, data) in &originals {
            let path = fixture.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, data).unwrap();
        }
        let workspace = Workspace::load(fixture.0.clone()).unwrap();
        let (path, contents) = workspace.compiler_package_config();
        assert_eq!(path, fixture.0.join(expected));
        assert_eq!(
            crate::runner_compatibility::package_config(&fixture.0).unwrap(),
            path
        );
        let config: Value = serde_json::from_str(contents).unwrap();
        for (path, original) in originals {
            let name = path.iter().next().unwrap().to_str().unwrap();
            let copy = copied_root(&config, name).join(path.strip_prefix(name).unwrap());
            assert_ne!(fs::read(copy).unwrap(), original);
            assert_eq!(fs::read(fixture.0.join(path)).unwrap(), original);
        }
        assert!(!fixture.0.join(CONFIG).exists());
        fs::write(
            fixture.0.join("analyzer/pubspec.yaml"),
            "name: analyzer\nversion: 99.0.0\n",
        )
        .unwrap();
        assert!(
            Workspace::load(fixture.0.clone())
                .unwrap_err()
                .to_string()
                .contains("unsupported analyzer")
        );
    }

    #[test]
    fn source_copies_are_immutable_content_keyed_and_fail_closed_on_damage() {
        let fixture = TempDir::isolation_fixture();
        let original = fixture.config();
        let original_process = fs::read(
            fixture
                .0
                .join("build_runner/lib/src/bootstrap/processes.dart"),
        )
        .unwrap();
        let path = prepare(&fixture.0, original.clone()).unwrap();
        let first: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let runner = copied_root(&first, "build_runner");
        assert!(
            fs::read_to_string(runner.join("lib/src/bootstrap/processes.dart"))
                .unwrap()
                .contains("exit(64)")
        );
        assert_eq!(
            fs::read(runner.join("LICENSE")).unwrap(),
            b"preserve upstream license"
        );
        let analyzer = copied_root(&first, "analyzer");
        assert!(
            fs::read_to_string(analyzer.join("lib/dart/analysis/utilities.dart"))
                .unwrap()
                .contains("Return the result of resolving")
        );
        assert!(
            fs::read_to_string(
                analyzer.join("lib/src/clients/build_resolvers/parse_utilities.dart")
            )
            .unwrap()
            .contains("parseFile")
        );
        prepare(&fixture.0, original.clone()).unwrap();
        assert_eq!(
            first,
            serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap()
        );
        assert_eq!(original, fixture.config());
        assert_eq!(
            original_process,
            fs::read(
                fixture
                    .0
                    .join("build_runner/lib/src/bootstrap/processes.dart")
            )
            .unwrap()
        );
        fs::write(
            analyzer.join("lib/src/clients/build_resolvers/parse_utilities.dart"),
            "damaged",
        )
        .unwrap();
        assert!(
            prepare(&fixture.0, original)
                .unwrap_err()
                .to_string()
                .contains("invalid runner-compat cache")
        );
    }

    #[test]
    fn unknown_versions_try_latest_patch_and_changed_context_fails_closed() {
        let fixture = TempDir::isolation_fixture();
        for package in crate::dependency_patches::ISOLATION {
            fs::write(
                fixture.0.join(package.name).join("pubspec.yaml"),
                "version: 99.0.0\n",
            )
            .unwrap();
        }
        let config = fixture.config();
        prepare(&fixture.0, config.clone()).unwrap();
        let selected = fs::read(fixture.0.join(CONFIG)).unwrap();
        fs::write(
            fixture.0.join("dart_style/lib/src/dart_formatter.dart"),
            "changed import\n",
        )
        .unwrap();
        assert!(
            prepare(&fixture.0, config)
                .unwrap_err()
                .to_string()
                .contains("source context differs")
        );
        assert_eq!(fs::read(fixture.0.join(CONFIG)).unwrap(), selected);

        let fresh = TempDir::isolation_fixture();
        fs::write(
            fresh.0.join("dart_style/lib/src/dart_formatter.dart"),
            "changed import\n",
        )
        .unwrap();
        assert!(prepare(&fresh.0, fresh.config()).is_err());
        assert!(!fresh.0.join(CONFIG).exists());
    }

    #[test]
    fn optional_license_is_copied_when_present_and_absence_is_reusable() {
        let fixture = TempDir::isolation_fixture();
        let original = fixture.config();
        let license = fixture.0.join("build_runner_accelerator/LICENSE");
        fs::remove_file(&license).unwrap();
        let selector = prepare(&fixture.0, original.clone()).unwrap();
        let config: Value = serde_json::from_slice(&fs::read(&selector).unwrap()).unwrap();
        assert!(
            !copied_root(&config, "build_runner_accelerator")
                .join("LICENSE")
                .exists()
        );
        #[cfg(unix)]
        {
            let key = receipt_input(&fixture.0);
            assert!(validation::reuse(&fixture.0, &key));
            fs::write(&license, "added license").unwrap();
            assert!(!validation::reuse(&fixture.0, &key));
        }
        #[cfg(not(unix))]
        fs::write(&license, "added license").unwrap();
        prepare(&fixture.0, original.clone()).unwrap();
        let config: Value = serde_json::from_slice(&fs::read(&selector).unwrap()).unwrap();
        assert_eq!(
            fs::read(copied_root(&config, "build_runner_accelerator").join("LICENSE")).unwrap(),
            b"added license"
        );
        fs::remove_file(&license).unwrap();
        prepare(&fixture.0, original).unwrap();
        let config: Value = serde_json::from_slice(&fs::read(selector).unwrap()).unwrap();
        assert!(
            !copied_root(&config, "build_runner_accelerator")
                .join("LICENSE")
                .exists()
        );
    }

    #[test]
    fn source_edits_select_another_generation() {
        let fixture = TempDir::isolation_fixture();
        let path = prepare(&fixture.0, fixture.config()).unwrap();
        let before = fs::read(&path).unwrap();
        let source = fixture.0.join("analyzer/lib/src/dart/sdk/sdk.dart");
        fs::write(
            &source,
            format!("// edited\n{}", fs::read_to_string(&source).unwrap()),
        )
        .unwrap();
        prepare(&fixture.0, fixture.config()).unwrap();
        assert_ne!(before, fs::read(path).unwrap());
    }

    #[cfg(unix)]
    fn receipt_input(root: &Path) -> String {
        let receipt: Value = serde_json::from_slice(
            &fs::read(
                root.join(".dart_tool/build_runner_accelerator/compile-isolation-validation.json"),
            )
            .unwrap(),
        )
        .unwrap();
        receipt["input"].as_str().unwrap().to_owned()
    }

    #[cfg(unix)]
    #[test]
    fn warm_receipt_detects_same_size_edits_even_with_restored_mtime() {
        for copied in [false, true] {
            let fixture = TempDir::isolation_fixture();
            fs::write(fixture.0.join("analyzer/lib/stamp.txt"), "before").unwrap();
            let selector = prepare(&fixture.0, fixture.config()).unwrap();
            let key = receipt_input(&fixture.0);
            assert!(validation::reuse(&fixture.0, &key));
            prepare(&fixture.0, fixture.config()).unwrap();
            assert!(validation::reuse(&fixture.0, &key));
            let config: Value = serde_json::from_slice(&fs::read(selector).unwrap()).unwrap();
            let path = if copied {
                copied_root(&config, "analyzer")
            } else {
                fixture.0.join("analyzer")
            }
            .join("lib/stamp.txt");
            let modified = fs::metadata(&path).unwrap().modified().unwrap();
            let bytes = fs::read_to_string(&path)
                .unwrap()
                .replace("before", "after!");
            let file = fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(&path)
                .unwrap();
            fs::write(&path, bytes).unwrap();
            file.set_times(fs::FileTimes::new().set_modified(modified))
                .unwrap();
            assert!(!validation::reuse(&fixture.0, &key));
            // Copy damage still fails closed; a source edit gets a new identity.
            assert_eq!(prepare(&fixture.0, fixture.config()).is_err(), copied);
        }
    }

    #[cfg(unix)]
    #[test]
    fn warm_receipt_detects_membership_and_selector_changes() {
        for change in ["add", "delete", "replace", "selector", "config"] {
            let fixture = TempDir::isolation_fixture();
            let selector = prepare(&fixture.0, fixture.config()).unwrap();
            let key = receipt_input(&fixture.0);
            let source = fixture.0.join("analyzer/lib/src/dart/sdk/sdk.dart");
            match change {
                "add" => fs::write(source.with_file_name("new.dart"), "new").unwrap(),
                "delete" => fs::remove_file(&source).unwrap(),
                "replace" => {
                    let bytes = fs::read(&source).unwrap();
                    fs::remove_file(&source).unwrap();
                    fs::write(&source, bytes).unwrap();
                }
                "selector" => fs::write(&selector, "{}").unwrap(),
                "config" => {} // Incoming resolution is part of the reuse key.
                _ => unreachable!(),
            }
            assert!(!validation::reuse(
                &fixture.0,
                if change == "config" { "changed" } else { &key }
            ));
            if change != "delete" {
                prepare(&fixture.0, fixture.config()).unwrap();
                assert!(validation::reuse(&fixture.0, &receipt_input(&fixture.0)));
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn missing_or_malformed_receipt_revalidates_without_changing_identity() {
        let fixture = TempDir::isolation_fixture();
        let selector = prepare(&fixture.0, fixture.config()).unwrap();
        let expected = fs::read(&selector).unwrap();
        let receipt = fixture
            .0
            .join(".dart_tool/build_runner_accelerator/compile-isolation-validation.json");
        for missing in [true, false] {
            if missing {
                fs::remove_file(&receipt).unwrap();
            } else {
                fs::write(&receipt, "incomplete").unwrap();
            }
            prepare(&fixture.0, fixture.config()).unwrap();
            assert_eq!(fs::read(&selector).unwrap(), expected);
            assert!(validation::reuse(&fixture.0, &receipt_input(&fixture.0)));
        }
    }

    #[test]
    fn environment_switch_keeps_original_assets_and_separates_identity() {
        const CHILD: &str = "COMPILE_ISOLATION_TEST_CHILD";
        if let Some(root) = std::env::var_os(CHILD) {
            let root = PathBuf::from(root);
            let on = Workspace::load(root.clone()).unwrap();
            let selected = crate::runner_compatibility::package_config(&root).unwrap();
            let config: Value = serde_json::from_slice(&fs::read(&selected).unwrap()).unwrap();
            let copy = copied_root(&config, "analyzer").join("lib/dart/analysis/utilities.dart");
            let key = on.compiler_roots().logical_dependency_key(&copy).unwrap();
            assert_eq!(key, "package:analyzer:lib/dart/analysis/utilities.dart");
            assert_eq!(on.resolve_logical_dependency(&key).unwrap(), copy);
            let warm = Workspace::load(root.clone()).unwrap();
            assert_eq!(warm.package_config_identity(), on.package_config_identity());
            assert_eq!(warm.resolve_logical_dependency(&key).unwrap(), copy);
            assert_eq!(
                warm.path_for_asset("analyzer|lib/dart/analysis/utilities.dart")
                    .unwrap(),
                root.join("analyzer/lib/dart/analysis/utilities.dart")
            );
            assert_eq!(
                on.path_for_asset("analyzer|lib/dart/analysis/utilities.dart")
                    .unwrap(),
                root.join("analyzer/lib/dart/analysis/utilities.dart")
            );
            // This test runs alone in its own process, so changing its environment
            // cannot race other tests or application threads.
            unsafe {
                std::env::remove_var(ENV);
            }
            let off = Workspace::load(root.clone()).unwrap();
            assert_ne!(on.package_config_identity(), off.package_config_identity());
            assert_ne!(
                on.builder_manifest_fingerprint().unwrap(),
                off.builder_manifest_fingerprint().unwrap()
            );
            assert_eq!(
                crate::runner_compatibility::package_config(&root).unwrap(),
                root.join(".dart_tool/package_config.json")
            );
            return;
        }
        let fixture = TempDir::isolation_fixture();
        assert!(Command::new(std::env::current_exe().unwrap()).args(["--exact", "compile_isolation::tests::environment_switch_keeps_original_assets_and_separates_identity", "--nocapture"]).env(CHILD, &fixture.0).env(ENV, "1").status().unwrap().success());
    }
}
