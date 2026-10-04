//! Bounded, identity-scoped sparse tri-state mask prompts.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use newvolim_protocol::{
    SamMaskPatch, SamMaskSessionRef, SamMaskSessionState, SamMaskTilePlanes, SAM_MASK_TILE_SIDE,
};
use uuid::Uuid;

const MAX_SESSIONS: usize = 64;
const MAX_TILES_PER_SESSION: usize = 2_048;

#[derive(Clone, Default)]
pub struct SamMaskStore {
    sessions: Arc<Mutex<HashMap<String, Session>>>,
}

struct Session {
    owner: String,
    dataset: String,
    revision: u64,
    z: u32,
    tiles: HashMap<(u32, u32), Tile>,
}

#[derive(Clone)]
struct Tile {
    width: u32,
    height: u32,
    planes: SamMaskTilePlanes,
}

impl SamMaskStore {
    pub fn create(
        &self,
        owner: String,
        dataset: String,
        z: u32,
    ) -> Result<SamMaskSessionState, String> {
        let mut sessions = self.lock()?;
        if sessions.len() >= MAX_SESSIONS {
            return Err("too many active SAM mask sessions".into());
        }
        let id = Uuid::new_v4().to_string();
        sessions.insert(
            id.clone(),
            Session {
                owner,
                dataset,
                revision: 0,
                z,
                tiles: HashMap::new(),
            },
        );
        Ok(SamMaskSessionState {
            id,
            revision: 0,
            z,
            tile_size: SAM_MASK_TILE_SIDE,
            tile_count: 0,
        })
    }

    pub fn patch(
        &self,
        owner: &str,
        dataset: &str,
        id: &str,
        patch: SamMaskPatch,
    ) -> Result<SamMaskSessionState, String> {
        let mut sessions = self.lock()?;
        let session = owned_session_mut(&mut sessions, owner, dataset, id)?;
        if patch.header.expected_revision != session.revision {
            return Err(format!(
                "SAM mask revision changed: expected {}, current {}",
                patch.header.expected_revision, session.revision
            ));
        }
        if patch.header.z != session.z || patch.header.tile_size != SAM_MASK_TILE_SIDE {
            return Err("SAM mask patch plane or tile size differs from its session".into());
        }
        let new_keys = patch
            .header
            .tiles
            .iter()
            .filter(|tile| !session.tiles.contains_key(&(tile.tile_x, tile.tile_y)))
            .count();
        if session.tiles.len().saturating_add(new_keys) > MAX_TILES_PER_SESSION {
            return Err("SAM mask session exceeds its tile limit".into());
        }
        for (descriptor, planes) in patch.header.tiles.into_iter().zip(patch.planes) {
            let key = (descriptor.tile_x, descriptor.tile_y);
            if planes.foreground.iter().all(|byte| *byte == 0)
                && planes.background.iter().all(|byte| *byte == 0)
            {
                session.tiles.remove(&key);
            } else {
                session.tiles.insert(
                    key,
                    Tile {
                        width: descriptor.width,
                        height: descriptor.height,
                        planes,
                    },
                );
            }
        }
        session.revision = session
            .revision
            .checked_add(1)
            .ok_or("SAM mask revision overflow")?;
        Ok(state(id, session))
    }

    pub fn delete(&self, owner: &str, dataset: &str, id: &str) -> Result<(), String> {
        let mut sessions = self.lock()?;
        owned_session_mut(&mut sessions, owner, dataset, id)?;
        sessions.remove(id);
        Ok(())
    }

    pub fn bounds(
        &self,
        owner: &str,
        dataset: &str,
        reference: &SamMaskSessionRef,
        z: u32,
    ) -> Result<Option<[f64; 4]>, String> {
        let sessions = self.lock()?;
        let session = owned_session(&sessions, owner, dataset, &reference.id)?;
        verify_reference(session, reference, z)?;
        let mut bounds: Option<[u64; 4]> = None;
        for (&(tile_x, tile_y), tile) in &session.tiles {
            for index in 0..u64::from(tile.width) * u64::from(tile.height) {
                if !bit(&tile.planes.foreground, index) && !bit(&tile.planes.background, index) {
                    continue;
                }
                let local_x = index % u64::from(tile.width);
                let local_y = index / u64::from(tile.width);
                let x = u64::from(tile_x) * u64::from(SAM_MASK_TILE_SIDE) + local_x;
                let y = u64::from(tile_y) * u64::from(SAM_MASK_TILE_SIDE) + local_y;
                if let Some(bounds) = &mut bounds {
                    bounds[0] = bounds[0].min(x);
                    bounds[1] = bounds[1].min(y);
                    bounds[2] = bounds[2].max(x + 1);
                    bounds[3] = bounds[3].max(y + 1);
                } else {
                    bounds = Some([x, y, x + 1, y + 1]);
                }
            }
        }
        Ok(bounds.map(|bounds| bounds.map(|value| value as f64)))
    }

    pub fn logits(
        &self,
        owner: &str,
        dataset: &str,
        reference: &SamMaskSessionRef,
        z: u32,
        crop_origin: [f64; 2],
        crop_extent: [f64; 2],
    ) -> Result<Vec<f32>, String> {
        const SIDE: usize = 256;
        let sessions = self.lock()?;
        let session = owned_session(&sessions, owner, dataset, &reference.id)?;
        verify_reference(session, reference, z)?;
        let mut logits = vec![0.0; SIDE * SIDE];
        for out_y in 0..SIDE {
            for out_x in 0..SIDE {
                let x = crop_origin[0] + (out_x as f64 + 0.5) * crop_extent[0] / SIDE as f64;
                let y = crop_origin[1] + (out_y as f64 + 0.5) * crop_extent[1] / SIDE as f64;
                if x < 0.0 || y < 0.0 {
                    continue;
                }
                let x = x.floor() as u64;
                let y = y.floor() as u64;
                let tile_x = (x / u64::from(SAM_MASK_TILE_SIDE)) as u32;
                let tile_y = (y / u64::from(SAM_MASK_TILE_SIDE)) as u32;
                let Some(tile) = session.tiles.get(&(tile_x, tile_y)) else {
                    continue;
                };
                let local_x = x % u64::from(SAM_MASK_TILE_SIDE);
                let local_y = y % u64::from(SAM_MASK_TILE_SIDE);
                if local_x >= u64::from(tile.width) || local_y >= u64::from(tile.height) {
                    continue;
                }
                let index = local_y * u64::from(tile.width) + local_x;
                logits[out_y * SIDE + out_x] = if bit(&tile.planes.foreground, index) {
                    8.0
                } else if bit(&tile.planes.background, index) {
                    -8.0
                } else {
                    0.0
                };
            }
        }
        Ok(logits)
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, HashMap<String, Session>>, String> {
        self.sessions
            .lock()
            .map_err(|_| "SAM mask store is unavailable".into())
    }
}

fn state(id: &str, session: &Session) -> SamMaskSessionState {
    SamMaskSessionState {
        id: id.into(),
        revision: session.revision,
        z: session.z,
        tile_size: SAM_MASK_TILE_SIDE,
        tile_count: session.tiles.len().try_into().unwrap_or(u32::MAX),
    }
}

fn owned_session<'a>(
    sessions: &'a HashMap<String, Session>,
    owner: &str,
    dataset: &str,
    id: &str,
) -> Result<&'a Session, String> {
    sessions
        .get(id)
        .filter(|session| session.owner == owner && session.dataset == dataset)
        .ok_or_else(|| "SAM mask session does not exist".into())
}

fn owned_session_mut<'a>(
    sessions: &'a mut HashMap<String, Session>,
    owner: &str,
    dataset: &str,
    id: &str,
) -> Result<&'a mut Session, String> {
    sessions
        .get_mut(id)
        .filter(|session| session.owner == owner && session.dataset == dataset)
        .ok_or_else(|| "SAM mask session does not exist".into())
}

fn verify_reference(
    session: &Session,
    reference: &SamMaskSessionRef,
    z: u32,
) -> Result<(), String> {
    if session.revision != reference.revision {
        return Err(format!(
            "SAM mask revision changed: expected {}, current {}",
            reference.revision, session.revision
        ));
    }
    if session.z != z {
        return Err("SAM mask session belongs to another z plane".into());
    }
    Ok(())
}

fn bit(plane: &[u8], index: u64) -> bool {
    usize::try_from(index / 8)
        .ok()
        .and_then(|byte| plane.get(byte))
        .is_some_and(|byte| byte & (1 << (index % 8)) != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use newvolim_protocol::{SamMaskPatchHeader, SamMaskTileDescriptor};

    #[test]
    fn patch_is_revisioned_and_composes_only_the_addressed_tri_state_pixels() {
        let store = SamMaskStore::default();
        let session = store.create("alice".into(), "cells".into(), 3).unwrap();
        let state = store
            .patch(
                "alice",
                "cells",
                &session.id,
                SamMaskPatch {
                    header: SamMaskPatchHeader {
                        expected_revision: 0,
                        z: 3,
                        tile_size: SAM_MASK_TILE_SIDE,
                        tiles: vec![SamMaskTileDescriptor {
                            tile_x: 1,
                            tile_y: 2,
                            width: 2,
                            height: 1,
                        }],
                    },
                    planes: vec![SamMaskTilePlanes {
                        foreground: vec![0b01],
                        background: vec![0b10],
                    }],
                },
            )
            .unwrap();
        assert_eq!(state.revision, 1);
        assert_eq!(
            store
                .bounds(
                    "alice",
                    "cells",
                    &SamMaskSessionRef {
                        id: session.id.clone(),
                        revision: 1,
                    },
                    3,
                )
                .unwrap(),
            Some([256.0, 512.0, 258.0, 513.0])
        );
        let logits = store
            .logits(
                "alice",
                "cells",
                &SamMaskSessionRef {
                    id: session.id.clone(),
                    revision: 1,
                },
                3,
                [256.0, 512.0],
                [2.0, 1.0],
            )
            .unwrap();
        assert!(logits.iter().any(|value| *value == 8.0));
        assert!(logits.iter().any(|value| *value == -8.0));
        assert!(store
            .patch(
                "alice",
                "cells",
                &session.id,
                SamMaskPatch {
                    header: SamMaskPatchHeader {
                        expected_revision: 0,
                        z: 3,
                        tile_size: SAM_MASK_TILE_SIDE,
                        tiles: vec![SamMaskTileDescriptor {
                            tile_x: 0,
                            tile_y: 0,
                            width: 1,
                            height: 1,
                        }],
                    },
                    planes: vec![SamMaskTilePlanes {
                        foreground: vec![1],
                        background: vec![0],
                    }],
                },
            )
            .unwrap_err()
            .contains("revision changed"));
        assert!(store.delete("bob", "cells", &session.id).is_err());
    }
}
