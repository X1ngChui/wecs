//! `mod://<mod-id>/<path>` asset routing.
//!
//! Each mod's `assets/` directory is mounted under its id. This router is the
//! single resolution point for both guest-side `read-asset` calls and (later)
//! the engine-side `bevy_asset` source.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use crate::error::HostError;

#[derive(Debug, Default)]
pub struct AssetRouter {
    roots: HashMap<String, PathBuf>,
}

impl AssetRouter {
    pub fn new(mounts: impl IntoIterator<Item = (String, PathBuf)>) -> Self {
        Self { roots: mounts.into_iter().collect() }
    }

    /// Resolve a `mod://<mod-id>/<path>` url to a filesystem path.
    /// Rejects unknown mods, absolute paths and any `..` traversal.
    pub fn resolve(&self, url: &str) -> Result<PathBuf, HostError> {
        let bad = || HostError::AssetUrl(url.to_owned());
        let rest = url.strip_prefix("mod://").ok_or_else(bad)?;
        let (mod_id, rel) = rest.split_once('/').ok_or_else(bad)?;
        let root = self.roots.get(mod_id).ok_or_else(bad)?;

        let rel_path = Path::new(rel);
        let clean = rel_path
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
        if rel.is_empty() || !clean {
            return Err(bad());
        }
        Ok(root.join(rel_path))
    }

    /// Read an asset fully into memory. `Ok(None)` means "does not exist";
    /// other io failures are errors.
    pub fn read(&self, url: &str) -> Result<Option<Vec<u8>>, HostError> {
        let path = self.resolve(url)?;
        match std::fs::read(&path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(HostError::AssetIo { url: url.to_owned(), source }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn router() -> AssetRouter {
        AssetRouter::new([("demo".to_string(), PathBuf::from("/tmp/demo_assets"))])
    }

    #[test]
    fn resolves_normal_paths() {
        let r = router();
        assert!(r.resolve("mod://demo/data/a.txt").is_ok());
    }

    #[test]
    fn rejects_bad_urls() {
        let r = router();
        for url in [
            "mod://demo",              // no path
            "mod://demo/",             // empty path
            "mod://other/a.txt",       // unknown mod
            "mod://demo/../secret",    // traversal
            "http://demo/a.txt",       // wrong scheme
            "mod://demo/a/../../b",    // nested traversal
        ] {
            assert!(r.resolve(url).is_err(), "should reject {url}");
        }
    }
}
