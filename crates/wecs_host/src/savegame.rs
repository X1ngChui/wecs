//! Savegame format v1: a schema-checked dump of every dynamic (mod-defined)
//! component in the world.
//!
//! Layout (little-endian, unaligned):
//! ```text
//! magic:u32 "WSAV"  version:u8
//! ncomps:u32 { name_len:u32 name[..] size:u32 } * ncomps
//! nents:u32 { entity:u64 ncomps:u32 { comp_idx:u32 len:u32 bytes[len] } * } *
//! ```
//!
//! The component table doubles as the schema record: on restore, a size
//! mismatch against the current registration triggers the owning mod's
//! `migrate-component` export; an unknown name is skipped with a warning.
//!
//! Known limitation (documented): entity ids are not preserved across restore
//! — components must not store entity ids if they are meant to survive saves.

use crate::error::HostError;
use wecs_protocol::ProtocolError;

pub const SAVE_MAGIC: u32 = 0x5753_4156; // "WSAV"
pub const SAVE_VERSION: u8 = 1;

/// One saved component instance: `(index into the components table, bytes)`.
pub type SavedComponent = (u32, Vec<u8>);

/// In-memory savegame. `entities` holds `(old entity bits, components)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveFile {
    pub components: Vec<(String, u32)>,
    pub entities: Vec<(u64, Vec<SavedComponent>)>,
}

/// What happened during a restore.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RestoreReport {
    /// Entities spawned from the save.
    pub entities: usize,
    /// Component instances migrated by a mod's `migrate-component` hook.
    pub migrated: usize,
    /// Component instances dropped (migration declined/failed or owner
    /// quarantined).
    pub dropped: usize,
    /// Component instances skipped because the component name is no longer
    /// registered (mod removed).
    pub unknown: usize,
}

impl SaveFile {
    pub fn encode(&self) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&SAVE_MAGIC.to_le_bytes());
        buf.push(SAVE_VERSION);
        buf.extend_from_slice(&(self.components.len() as u32).to_le_bytes());
        for (name, size) in &self.components {
            buf.extend_from_slice(&(name.len() as u32).to_le_bytes());
            buf.extend_from_slice(name.as_bytes());
            buf.extend_from_slice(&size.to_le_bytes());
        }
        buf.extend_from_slice(&(self.entities.len() as u32).to_le_bytes());
        for (entity, comps) in &self.entities {
            buf.extend_from_slice(&entity.to_le_bytes());
            buf.extend_from_slice(&(comps.len() as u32).to_le_bytes());
            for (idx, bytes) in comps {
                buf.extend_from_slice(&idx.to_le_bytes());
                buf.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
                buf.extend_from_slice(bytes);
            }
        }
        buf
    }

    pub fn decode(buf: &[u8]) -> Result<Self, HostError> {
        let trunc = || HostError::Protocol(ProtocolError::Truncated("savegame"));
        let mut off = 0usize;
        let mut take = |n: usize| -> Result<&[u8], HostError> {
            let s = buf.get(off..off + n).ok_or_else(trunc)?;
            off += n;
            Ok(s)
        };
        let magic = u32::from_le_bytes(take(4)?.try_into().expect("len"));
        if magic != SAVE_MAGIC {
            return Err(HostError::Protocol(ProtocolError::BadMagic));
        }
        let version = take(1)?[0];
        if version != SAVE_VERSION {
            return Err(HostError::Protocol(ProtocolError::UnsupportedVersion(version)));
        }

        let ncomps = u32::from_le_bytes(take(4)?.try_into().expect("len")) as usize;
        let mut components = Vec::with_capacity(ncomps.min(1024));
        for _ in 0..ncomps {
            let name_len = u32::from_le_bytes(take(4)?.try_into().expect("len")) as usize;
            let name = String::from_utf8_lossy(take(name_len)?).into_owned();
            let size = u32::from_le_bytes(take(4)?.try_into().expect("len"));
            components.push((name, size));
        }

        let nents = u32::from_le_bytes(take(4)?.try_into().expect("len")) as usize;
        let mut entities = Vec::with_capacity(nents.min(1 << 20));
        for _ in 0..nents {
            let entity = u64::from_le_bytes(take(8)?.try_into().expect("len"));
            let n = u32::from_le_bytes(take(4)?.try_into().expect("len")) as usize;
            let mut comps = Vec::with_capacity(n.min(256));
            for _ in 0..n {
                let idx = u32::from_le_bytes(take(4)?.try_into().expect("len"));
                let len = u32::from_le_bytes(take(4)?.try_into().expect("len")) as usize;
                comps.push((idx, take(len)?.to_vec()));
            }
            entities.push((entity, comps));
        }
        Ok(Self { components, entities })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_decode_roundtrip() {
        let save = SaveFile {
            components: vec![("m::A".into(), 8), ("m::B".into(), 4)],
            entities: vec![
                (7, vec![(0, vec![1; 8]), (1, vec![2; 4])]),
                (9, vec![(1, vec![3; 4])]),
            ],
        };
        let decoded = SaveFile::decode(&save.encode()).unwrap();
        assert_eq!(save, decoded);
    }

    #[test]
    fn rejects_garbage() {
        assert!(SaveFile::decode(&[]).is_err());
        assert!(SaveFile::decode(&[0, 1, 2, 3, 4]).is_err());
    }
}
