//! Host-side error type.

use wecs_protocol::ProtocolError;

/// Errors surfaced by the host runtime. Guest-supplied data is never trusted:
/// every id, size and access right is validated and turns into one of these
/// instead of a panic.
#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[error("unknown component id {0}")]
    UnknownComponent(u32),

    #[error("unknown event id {0}")]
    UnknownEvent(u32),

    #[error("unknown system `{0}`")]
    UnknownSystem(String),

    #[error("component {comp} payload size mismatch: expected {expected}, got {got}")]
    SizeMismatch { comp: u32, expected: u32, got: u32 },

    #[error("system `{system}` wrote component {comp} without declaring write access")]
    WriteDenied { system: String, comp: u32 },

    #[error("spawn column {comp} data length {got} is not count {count} * size {size}")]
    BadSpawnColumn { comp: u32, count: u32, size: u32, got: usize },

    #[error("mutation buffer: {0}")]
    Protocol(#[from] ProtocolError),

    #[error("manifest: {0}")]
    Manifest(#[from] wecs_manifest::ManifestError),

    #[error("name `{0}` is already registered")]
    DuplicateName(String),

    #[error("`{0}` is not registered (imports use the full `<mod-id>::<name>` form)")]
    NameNotFound(String),

    #[error("invalid asset url `{0}` (expected `mod://<mod-id>/<relative-path>`)")]
    AssetUrl(String),

    #[error("asset io error for `{url}`: {source}")]
    AssetIo { url: String, source: std::io::Error },

    #[error("no mods found in `{0}`")]
    NoMods(std::path::PathBuf),

    #[error("registration is only allowed during init (attempted: {0})")]
    RegistrationSealed(&'static str),

    // `:#` renders the full cause chain (e.g. "wasm trap: interrupt" for an
    // epoch timeout), which is what quarantine reasons are built from.
    #[error("wasm error in `{context}`: {source:#}")]
    Wasm { context: String, source: wasmtime::Error },

    #[error("mod runtime is missing from the world (already taken or never inserted)")]
    RuntimeMissing,
}

impl HostError {
    pub(crate) fn wasm(context: impl Into<String>) -> impl FnOnce(wasmtime::Error) -> Self {
        let context = context.into();
        move |source| Self::Wasm { context, source }
    }
}
