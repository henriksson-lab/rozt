//! Process-owned immutable CPU mesh resources, independent of session display state.
use super::model::mesh_assets::IndexedWorldMeshPickIndex;
use palace_core::gpu::world_mesh::IndexedWorldMeshPacket;
use std::{collections::VecDeque, sync::Arc};

#[derive(Clone, Debug)]
pub(super) struct MeshResources {
    pub packet: IndexedWorldMeshPacket,
    pub pick: Arc<IndexedWorldMeshPickIndex>,
}

/// Bounded strong retention avoids rebuilding large BVHs between browser scopes. Sessions
/// retain their own styles, annotation ownership and view state; only immutable geometry is shared.
#[derive(Debug)]
pub(super) struct MeshResourceCache {
    pub(super) entries: VecDeque<([u8; 32], MeshResources, usize)>,
    pub(super) bytes: usize,
    pub(super) max_bytes: usize,
}
impl Default for MeshResourceCache {
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
            bytes: 0,
            max_bytes: 1 << 30,
        }
    }
}
impl MeshResourceCache {
    pub fn get(&mut self, key: &[u8; 32]) -> Option<MeshResources> {
        let i = self.entries.iter().position(|entry| &entry.0 == key)?;
        let entry = self.entries.remove(i)?;
        let resource = entry.1.clone();
        self.entries.push_back(entry);
        Some(resource)
    }
    pub fn insert(&mut self, key: [u8; 32], resource: MeshResources) {
        let bytes = resource.pick.resident_bytes();
        if bytes > self.max_bytes {
            return;
        }
        if let Some(i) = self.entries.iter().position(|entry| entry.0 == key) {
            self.bytes -= self.entries.remove(i).unwrap().2;
        }
        while self.entries.len() >= 4 || self.bytes + bytes > self.max_bytes {
            let Some((_, _, old)) = self.entries.pop_front() else {
                break;
            };
            self.bytes -= old;
        }
        self.bytes += bytes;
        self.entries.push_back((key, resource, bytes));
    }
}
