use super::{Workspace, digest_bytes};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use yaml_rust2::{Yaml, YamlEmitter, YamlLoader};

impl Workspace {
    /// A Rust-only change to a pinned Git package need not invalidate an
    /// unchanged Dart executable. Keep the full lock for discovery. This key
    /// selects a candidate only: the worker, SDK, executable and every compiler
    /// dependency are still checked against the current resolution on a hit.
    pub(super) fn worker_lock(&self, lock: &[u8]) -> Option<Vec<u8>> {
        let text = std::str::from_utf8(lock).ok()?;
        if !text.contains("source: git") {
            return None;
        }
        let mut docs = YamlLoader::load_from_str(text).ok()?;
        let [doc] = docs.as_mut_slice() else {
            return None;
        };
        let mut changed = false;
        let packages = doc
            .as_mut_hash()?
            .get_mut(&Yaml::String("packages".into()))?;
        for (name, entry) in packages.as_mut_hash()? {
            if entry["source"].as_str() != Some("git") {
                continue;
            }
            let description = &entry["description"];
            let Some(pin) = description["resolved-ref"].as_str() else {
                continue;
            };
            if pin.len() != 40
                || !pin.bytes().all(|b| b.is_ascii_hexdigit())
                || description["ref"].as_str() != Some(pin)
            {
                continue;
            }
            let root = self.compiler_packages.get(name.as_str()?)?;
            let digest = implementation_digest(root).ok()?;
            entry["description"]["ref"] = Yaml::String(digest.clone());
            entry["description"]["resolved-ref"] = Yaml::String(digest);
            changed = true;
        }
        if !changed {
            return None;
        }
        let mut result = String::new();
        YamlEmitter::new(&mut result).dump(doc).ok()?;
        Some(format!("git-dart-content-v1\0{result}").into_bytes())
    }
}

/// Hash a package by the paths and bytes of its Dart implementation.
pub(crate) fn implementation_digest(package_root: &Path) -> io::Result<String> {
    let mut files = vec![package_root.join("pubspec.yaml")];
    for directory in ["bin", "lib", "tool"] {
        collect_dart_files(&package_root.join(directory), &mut files)?;
    }
    files.sort();
    let mut bytes = b"dart-package-v1".to_vec();
    for file in files {
        if !fs::symlink_metadata(&file)?.is_file() {
            return Err(io::Error::other("expected regular package input"));
        }
        let relative = file.strip_prefix(package_root).map_err(io::Error::other)?;
        let name = relative
            .to_str()
            .ok_or_else(|| io::Error::other("non-UTF8 package path"))?;
        bytes.extend_from_slice(name.replace(std::path::MAIN_SEPARATOR, "/").as_bytes());
        bytes.push(0);
        bytes.extend_from_slice(digest_bytes(&fs::read(file)?).as_bytes());
    }
    Ok(digest_bytes(&bytes))
}

fn collect_dart_files(directory: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    if fs::symlink_metadata(directory).is_ok_and(|m| m.is_symlink()) {
        return Err(io::Error::other("symlink in package implementation"));
    }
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
            return Err(io::Error::other("symlink in package implementation"));
        }
        if kind.is_dir() {
            collect_dart_files(&path, files)?;
        } else if kind.is_file()
            && path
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

    #[test]
    fn only_fixed_git_revisions_with_the_same_dart_inputs_share_a_worker() {
        let dir = TempDir::new("git-worker-key");
        let root = dir.path();
        fs::create_dir_all(root.join(".dart_tool")).unwrap();
        fs::create_dir_all(root.join("dep/lib")).unwrap();
        fs::write(root.join("pubspec.yaml"), "name: app\n").unwrap();
        fs::write(root.join("dep/pubspec.yaml"), "name: dep\n").unwrap();
        fs::write(root.join(".dart_tool/package_config.json"),
          r#"{"configVersion":2,"packages":[{"name":"dep","rootUri":"../dep/","packageUri":"lib/"}]}"#).unwrap();
        let workspace = Workspace::load(root.to_owned()).unwrap();
        assert!(workspace.worker_lock(b"source: git").is_none());
        assert!(workspace.worker_lock(b"packages: [source: git]").is_none());
        let input = root.join("dep/lib/builder.dart");
        fs::write(&input, "// v1").unwrap();
        let pin = |revision: &str, url: &str| {
            fs::write(root.join("pubspec.lock"),format!(
                "packages:\n  dep:\n    source: git\n    description:\n      ref: {revision}\n      resolved-ref: {revision}\n      url: {url}\n")).unwrap();
            workspace.worker_resolution_fingerprint().unwrap()
        };
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        let first = pin(&a, "example");
        let manifest = workspace.builder_manifest_fingerprint().unwrap();
        fs::write(root.join("dep/native.rs"), "// change outside Dart").unwrap();
        assert_eq!(first, pin(&b, "example"));
        assert_ne!(manifest, workspace.builder_manifest_fingerprint().unwrap());
        assert_ne!(first, pin(&b, "other"));
        assert_ne!(pin("main", "example"), pin("dev", "example"));
        fs::write(&input, "// v2").unwrap();
        assert_ne!(first, pin(&b, "example"));
        fs::remove_file(root.join("dep/pubspec.yaml")).unwrap();
        assert_ne!(pin(&a, "example"), pin(&b, "example"));
    }
}
