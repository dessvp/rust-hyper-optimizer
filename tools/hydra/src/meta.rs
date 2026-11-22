//! What cargo says about the workspace (`cargo metadata --no-deps`): packages, their
//! features, targets, editions, dependencies and `[package.metadata.kit]`. One read, the same
//! the gate makes, kept in the state directory until a manifest changes, so hydra and the
//! gate never disagree about the manifests and no part of hydra parses one by hand.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

/// The packages of a workspace, as cargo describes them.
pub(crate) struct Meta {
    pub(crate) packages: Vec<Package>,
}

/// One package.
pub(crate) struct Package {
    pub(crate) name: String,
    /// Its directory, relative to the repository (`""` for the root package).
    pub(crate) dir: String,
    pub(crate) edition: String,
    /// Each feature and what it turns on, the implicit ones of optional dependencies included.
    pub(crate) features: BTreeMap<String, Vec<String>>,
    /// Target kinds (`lib`, `bin`, `test`, `bench`, `proc-macro` …).
    pub(crate) kinds: BTreeSet<String>,
    /// Dependency names, of every kind.
    pub(crate) dependencies: BTreeSet<String>,
    /// `[package.metadata.kit]`.
    pub(crate) kit: Value,
}

impl Package {
    /// Its features, `default` left out.
    pub(crate) fn feature_names(&self) -> Vec<String> {
        self.features
            .keys()
            .filter(|name| *name != "default")
            .cloned()
            .collect()
    }

    /// Whether it has a target doc tests run in.
    pub(crate) fn has_library(&self) -> bool {
        self.kinds
            .iter()
            .any(|kind| matches!(kind.as_str(), "lib" | "rlib" | "proc-macro"))
    }
}

impl Meta {
    /// The package whose directory holds `path` (the deepest one).
    pub(crate) fn owner_of(&self, path: &str) -> Option<&Package> {
        self.packages
            .iter()
            .filter(|package| {
                package.dir.is_empty()
                    || path == package.dir
                    || path.starts_with(&format!("{}/", package.dir))
            })
            .max_by_key(|package| package.dir.len())
    }

    pub(crate) fn has_library(&self) -> bool {
        self.packages.iter().any(Package::has_library)
    }

    pub(crate) fn depends_on(&self, name: &str) -> bool {
        self.packages
            .iter()
            .any(|package| package.dependencies.contains(name))
    }
}

/// The workspace's metadata, from the state directory while no manifest changed, else from
/// cargo. `None` when cargo cannot read the manifests.
pub(crate) fn of(repo: &Path) -> Option<Meta> {
    let key = manifests_key(repo);
    let cache = crate::state::dir_for(repo)
        .ok()
        .map(|dir| dir.join("metadata.json"));
    let cached = cache
        .as_ref()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| {
            let (stored_key, json) = text.split_once('\n')?;
            (stored_key == key).then(|| json.to_owned())
        });
    let json = if let Some(json) = cached {
        json
    } else {
        let output = Command::new("cargo")
            .args(["metadata", "--format-version", "1", "--no-deps"])
            .current_dir(repo)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let json = String::from_utf8_lossy(&output.stdout).into_owned();
        if let Some(path) = &cache {
            // A cache that cannot be written costs a cargo call next time, nothing more.
            drop(std::fs::write(path, format!("{key}\n{json}")));
        }
        json
    };
    parse(repo, &json)
}

/// The manifests' contents, hashed: the metadata holds while they are the same.
fn manifests_key(repo: &Path) -> String {
    let mut hasher = blake3::Hasher::new();
    for relative in crate::walk::files(repo, |path| {
        path.file_name().is_some_and(|name| name == "Cargo.toml")
    }) {
        hasher.update(relative.to_string_lossy().as_bytes());
        if let Ok(bytes) = std::fs::read(repo.join(&relative)) {
            hasher.update(&bytes);
        }
    }
    hasher.finalize().to_hex().to_string()
}

fn parse(repo: &Path, json: &str) -> Option<Meta> {
    let value: Value = serde_json::from_str(json).ok()?;
    let root: PathBuf = repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf());
    let strings = |value: &Value| -> Vec<String> {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    };
    let packages = value
        .get("packages")?
        .as_array()?
        .iter()
        .filter_map(|package| {
            let manifest = PathBuf::from(package.get("manifest_path")?.as_str()?);
            let dir = manifest.parent()?;
            let dir = dir
                .strip_prefix(&root)
                .map_or_else(|_| String::new(), |d| d.to_string_lossy().into_owned());
            let features = package
                .get("features")
                .and_then(Value::as_object)
                .map_or_else(BTreeMap::new, |map| {
                    map.iter()
                        .map(|(name, enables)| (name.clone(), strings(enables)))
                        .collect()
                });
            let kinds = package
                .get("targets")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .flat_map(|target| strings(target.get("kind").unwrap_or(&Value::Null)))
                .collect();
            let dependencies = package
                .get("dependencies")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|dep| dep.get("name")?.as_str().map(str::to_owned))
                .collect();
            Some(Package {
                name: package.get("name")?.as_str()?.to_owned(),
                dir,
                edition: package
                    .get("edition")
                    .and_then(Value::as_str)
                    .unwrap_or("2021")
                    .to_owned(),
                features,
                kinds,
                dependencies,
                kit: package
                    .get("metadata")
                    .and_then(|m| m.get("kit"))
                    .cloned()
                    .unwrap_or(Value::Null),
            })
        })
        .collect();
    Some(Meta { packages })
}

#[cfg(test)]
mod tests {
    #[test]
    fn cargo_says_features_targets_dependencies_and_the_kit_metadata() {
        let json = r#"{"packages":[{"name":"a","manifest_path":"/r/Cargo.toml","edition":"2021",
            "features":{"default":["std"],"std":["alloc"],"alloc":[],"tls":["dep:rustls","native"],"native":[]},
            "targets":[{"kind":["bin"]}],"dependencies":[{"name":"criterion"}],"metadata":{"kit":{"unsafe":"audited"}}}]}"#;
        let meta = super::parse(std::path::Path::new("/r"), json).unwrap();
        let package = meta.packages.first().unwrap();
        assert_eq!(
            package.feature_names(),
            vec!["alloc", "native", "std", "tls"]
        );
        assert!(!package.has_library());
        assert!(meta.depends_on("criterion"));
        assert_eq!(
            package.kit.get("unsafe").and_then(|v| v.as_str()),
            Some("audited")
        );
    }
}
