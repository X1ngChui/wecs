//! Mod package metadata: `mod.toml` parsing, semver dependency resolution and
//! deterministic load ordering.
//!
//! ```toml
//! [mod]
//! id = "regen-addon"          # globally unique; namespaces components/events
//! name = "Regen Addon"
//! version = "0.1.0"
//! authors = ["someone"]
//!
//! [engine]
//! api = "^0.3"                # semver req against the wecs:host WIT world
//!
//! [dependencies]              # semver reqs on other mods
//! example = "^0.1"
//!
//! [capabilities]              # all off by default; enforced by the host
//! filesystem = "own-assets"
//! network = false
//!
//! [entry]
//! wasm = "target/wasm32-wasip2/release/addon.wasm"   # relative to mod.toml
//!
//! [assets]
//! dir = "assets"              # optional, defaults to "assets"
//! ```

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use semver::{Version, VersionReq};
use serde::Deserialize;

#[derive(Debug, thiserror::Error)]
pub enum ManifestError {
    #[error("failed to read `{path}`: {source}")]
    Io { path: PathBuf, source: std::io::Error },

    #[error("failed to parse `{path}`: {source}")]
    Parse { path: PathBuf, source: Box<toml::de::Error> },

    #[error("mod id `{0}` is invalid (allowed: [a-z0-9_-], non-empty)")]
    InvalidId(String),

    #[error("duplicate mod id `{0}`")]
    DuplicateId(String),

    #[error("mod `{who}` requires engine api {req}, but the host provides {have}")]
    EngineApiMismatch { who: String, req: VersionReq, have: Version },

    #[error("mod `{who}` depends on `{dep}`, which is not present")]
    MissingDependency { who: String, dep: String },

    #[error("mod `{who}` requires `{dep}` {req}, but {found} is present")]
    VersionConflict { who: String, dep: String, req: VersionReq, found: Version },

    #[error("dependency cycle involving mods: {0:?}")]
    Cycle(Vec<String>),
}

/// Filesystem access requested by a mod (enforcement is the host's job).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FilesystemCapability {
    #[default]
    None,
    /// Read-only access to the mod's own assets directory.
    OwnAssets,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capabilities {
    #[serde(default)]
    pub filesystem: FilesystemCapability,
    #[serde(default)]
    pub network: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    #[serde(rename = "mod")]
    mod_: RawMod,
    engine: RawEngine,
    #[serde(default)]
    dependencies: BTreeMap<String, VersionReq>,
    #[serde(default)]
    capabilities: Capabilities,
    entry: RawEntry,
    #[serde(default)]
    assets: RawAssets,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMod {
    id: String,
    #[serde(default)]
    name: String,
    version: Version,
    #[serde(default)]
    authors: Vec<String>,
    /// Soft ordering: load after these mods *if present*, without requiring
    /// them (for `try-import` integrations).
    #[serde(default, rename = "load-after")]
    load_after: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEngine {
    api: VersionReq,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEntry {
    wasm: PathBuf,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAssets {
    dir: PathBuf,
}

impl Default for RawAssets {
    fn default() -> Self {
        Self { dir: PathBuf::from("assets") }
    }
}

/// A parsed and path-resolved mod manifest.
#[derive(Debug, Clone)]
pub struct ModManifest {
    pub id: String,
    pub name: String,
    pub version: Version,
    pub authors: Vec<String>,
    pub engine_api: VersionReq,
    pub dependencies: BTreeMap<String, VersionReq>,
    /// Optional mods to load after when present (soft dependencies).
    pub load_after: Vec<String>,
    pub capabilities: Capabilities,
    /// Absolute path to the wasm component.
    pub wasm: PathBuf,
    /// Absolute path to the assets directory (may not exist if the mod ships
    /// no assets).
    pub assets: PathBuf,
    /// Directory containing mod.toml.
    pub root: PathBuf,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

impl ModManifest {
    /// Load and validate `<dir>/mod.toml`, resolving relative paths against
    /// `dir`.
    pub fn load(dir: &Path) -> Result<Self, ManifestError> {
        let path = dir.join("mod.toml");
        let text = std::fs::read_to_string(&path)
            .map_err(|source| ManifestError::Io { path: path.clone(), source })?;
        let raw: RawManifest = toml::from_str(&text)
            .map_err(|source| ManifestError::Parse { path, source: Box::new(source) })?;
        if !valid_id(&raw.mod_.id) {
            return Err(ManifestError::InvalidId(raw.mod_.id));
        }
        Ok(Self {
            name: if raw.mod_.name.is_empty() { raw.mod_.id.clone() } else { raw.mod_.name },
            id: raw.mod_.id,
            version: raw.mod_.version,
            authors: raw.mod_.authors,
            engine_api: raw.engine.api,
            dependencies: raw.dependencies,
            load_after: raw.mod_.load_after,
            capabilities: raw.capabilities,
            wasm: dir.join(raw.entry.wasm),
            assets: dir.join(raw.assets.dir),
            root: dir.to_path_buf(),
        })
    }
}

/// Validate a set of manifests against the host engine api and each other,
/// returning indices in dependency-respecting, deterministic load order
/// (Kahn's algorithm; ties broken by mod id).
pub fn resolve_load_order(
    mods: &[ModManifest],
    engine_api: &Version,
) -> Result<Vec<usize>, ManifestError> {
    // Uniqueness + engine api.
    let mut by_id: HashMap<&str, usize> = HashMap::with_capacity(mods.len());
    for (i, m) in mods.iter().enumerate() {
        if by_id.insert(m.id.as_str(), i).is_some() {
            return Err(ManifestError::DuplicateId(m.id.clone()));
        }
        if !m.engine_api.matches(engine_api) {
            return Err(ManifestError::EngineApiMismatch {
                who: m.id.clone(),
                req: m.engine_api.clone(),
                have: engine_api.clone(),
            });
        }
    }

    // Dependency presence + version match; build in-degree table.
    let mut indegree = vec![0usize; mods.len()];
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); mods.len()];
    for (i, m) in mods.iter().enumerate() {
        for (dep, req) in &m.dependencies {
            let Some(&j) = by_id.get(dep.as_str()) else {
                return Err(ManifestError::MissingDependency {
                    who: m.id.clone(),
                    dep: dep.clone(),
                });
            };
            if !req.matches(&mods[j].version) {
                return Err(ManifestError::VersionConflict {
                    who: m.id.clone(),
                    dep: dep.clone(),
                    req: req.clone(),
                    found: mods[j].version.clone(),
                });
            }
            indegree[i] += 1;
            dependents[j].push(i);
        }
        // Soft ordering edges: only if the other mod is actually present.
        for dep in &m.load_after {
            if let Some(&j) = by_id.get(dep.as_str()) {
                indegree[i] += 1;
                dependents[j].push(i);
            }
        }
    }

    // Kahn with a sorted ready set for deterministic output.
    let mut ready: Vec<usize> =
        (0..mods.len()).filter(|&i| indegree[i] == 0).collect();
    let mut order = Vec::with_capacity(mods.len());
    while !ready.is_empty() {
        ready.sort_by(|&a, &b| mods[b].id.cmp(&mods[a].id)); // pop smallest id
        let next = ready.pop().expect("non-empty");
        order.push(next);
        for &dependent in &dependents[next] {
            indegree[dependent] -= 1;
            if indegree[dependent] == 0 {
                ready.push(dependent);
            }
        }
    }

    if order.len() != mods.len() {
        let stuck: Vec<String> = (0..mods.len())
            .filter(|&i| indegree[i] > 0)
            .map(|i| mods[i].id.clone())
            .collect();
        return Err(ManifestError::Cycle(stuck));
    }
    Ok(order)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(id: &str, version: &str, deps: &[(&str, &str)]) -> ModManifest {
        ModManifest {
            id: id.into(),
            name: id.into(),
            version: Version::parse(version).unwrap(),
            authors: vec![],
            engine_api: VersionReq::parse("^0.3").unwrap(),
            dependencies: deps
                .iter()
                .map(|(d, r)| (d.to_string(), VersionReq::parse(r).unwrap()))
                .collect(),
            load_after: vec![],
            capabilities: Capabilities::default(),
            wasm: PathBuf::new(),
            assets: PathBuf::new(),
            root: PathBuf::new(),
        }
    }

    fn api() -> Version {
        Version::parse("0.3.0").unwrap()
    }

    #[test]
    fn orders_dependencies_first() {
        // Alphabetical order (addon < base) must be overridden by deps.
        let mods = [manifest("addon", "0.1.0", &[("base", "^1")]), manifest("base", "1.2.0", &[])];
        assert_eq!(resolve_load_order(&mods, &api()).unwrap(), vec![1, 0]);
    }

    #[test]
    fn deterministic_tie_break_by_id() {
        let mods = [manifest("b", "0.1.0", &[]), manifest("a", "0.1.0", &[])];
        assert_eq!(resolve_load_order(&mods, &api()).unwrap(), vec![1, 0]);
    }

    #[test]
    fn rejects_missing_and_conflicting_deps() {
        let mods = [manifest("a", "0.1.0", &[("ghost", "^1")])];
        assert!(matches!(
            resolve_load_order(&mods, &api()),
            Err(ManifestError::MissingDependency { .. })
        ));

        let mods =
            [manifest("a", "0.1.0", &[("b", "^2")]), manifest("b", "1.0.0", &[])];
        assert!(matches!(
            resolve_load_order(&mods, &api()),
            Err(ManifestError::VersionConflict { .. })
        ));
    }

    #[test]
    fn rejects_cycles_and_duplicates() {
        let mods = [
            manifest("a", "0.1.0", &[("b", "^0.1")]),
            manifest("b", "0.1.0", &[("a", "^0.1")]),
        ];
        assert!(matches!(resolve_load_order(&mods, &api()), Err(ManifestError::Cycle(_))));

        let mods = [manifest("a", "0.1.0", &[]), manifest("a", "0.2.0", &[])];
        assert!(matches!(
            resolve_load_order(&mods, &api()),
            Err(ManifestError::DuplicateId(_))
        ));
    }

    #[test]
    fn soft_ordering_applies_only_when_present() {
        // b soft-orders after c, which exists: c must come first.
        let mut b = manifest("b", "0.1.0", &[]);
        b.load_after = vec!["c".into()];
        let mods = [b.clone(), manifest("c", "0.1.0", &[])];
        assert_eq!(resolve_load_order(&mods, &api()).unwrap(), vec![1, 0]);

        // c absent: the soft edge simply vanishes.
        let mods = [b];
        assert_eq!(resolve_load_order(&mods, &api()).unwrap(), vec![0]);
    }

    #[test]
    fn rejects_engine_mismatch() {
        let mut m = manifest("a", "0.1.0", &[]);
        m.engine_api = VersionReq::parse("^1.0").unwrap();
        assert!(matches!(
            resolve_load_order(&[m], &api()),
            Err(ManifestError::EngineApiMismatch { .. })
        ));
    }
}
