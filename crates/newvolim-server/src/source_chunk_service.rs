//! Immutable source-chunk access shared by the 2-D and 3-D browser transports.
//!
//! Display recipes are deliberately absent. A source request validates one layer/channel identity
//! and may select a timepoint on the request-local session clone, but never enables a channel or
//! changes its LUT just to make source pixels readable.

use std::sync::OnceLock;

use newvolim_portable::{
    routes::{layer_chunk_native_plane, layer_chunk_words},
    session::{LocalSession, NativeChunkScalar},
};
use newvolim_protocol::{SceneChunksRequest, SourcePlaneChunksRequest, Xyz};
use rayon::prelude::*;

pub const MAX_CHUNKS_PER_REQUEST: usize = 256;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceSelector {
    pub layer_id: u64,
    pub source_key: Option<String>,
    pub level: u32,
    pub source_index: u32,
    pub timepoint: Option<u32>,
}

impl From<&SceneChunksRequest> for SourceSelector {
    fn from(request: &SceneChunksRequest) -> Self {
        Self {
            layer_id: request.layer_id,
            source_key: request.source_key.clone(),
            level: request.level,
            source_index: request.source_index,
            timepoint: request.timepoint,
        }
    }
}

impl From<&SourcePlaneChunksRequest> for SourceSelector {
    fn from(request: &SourcePlaneChunksRequest) -> Self {
        Self {
            layer_id: request.layer_id,
            source_key: request.source_key.clone(),
            level: request.level,
            source_index: request.source_index,
            timepoint: request.timepoint,
        }
    }
}

pub fn validate_chunk_count(count: usize) -> Result<(), String> {
    if (1..=MAX_CHUNKS_PER_REQUEST).contains(&count) {
        Ok(())
    } else {
        Err(format!(
            "ask for 1..={MAX_CHUNKS_PER_REQUEST} chunks per request"
        ))
    }
}

/// Apply request-scoped time selection and prove that the immutable source identity still matches
/// the plan from which the browser obtained its chunk coordinates.
pub fn prepare(session: &mut LocalSession, selector: &SourceSelector) -> Result<(), String> {
    if let Some(timepoint) = selector.timepoint {
        session
            .set_timepoint(timepoint)
            .map_err(|error| error.to_string())?;
    }
    let source = session
        .layer_channels()
        .into_iter()
        .find(|layer| layer.layer_id == selector.layer_id)
        .ok_or("chunk source instance is absent")?;
    if !source
        .channels
        .iter()
        .any(|channel| channel.source_index as u32 == selector.source_index)
    {
        return Err("chunk source channel is absent".into());
    }
    if let Some(expected) = selector.source_key.as_deref() {
        let actual = serde_json::to_string(&(
            source.dataset_id,
            source.source_revision,
            session.timepoint(),
        ))
        .map_err(|error| error.to_string())?;
        if expected != actual {
            return Err("chunk source identity changed; replan the frame".into());
        }
    }
    Ok(())
}

pub fn read_words(
    session: &mut LocalSession,
    request: &SceneChunksRequest,
) -> Result<Vec<Vec<u32>>, String> {
    validate_chunk_count(request.chunks.len())?;
    prepare(session, &SourceSelector::from(request))?;
    layer_chunk_words(
        session,
        request.layer_id,
        request.level,
        request.source_index,
        &request.chunks,
    )
}

fn decode_pool() -> &'static rayon::ThreadPool {
    static POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(8)
            .thread_name(|index| format!("rozt-source-chunk-{index}"))
            .build()
            .expect("fixed source chunk pool")
    })
}

pub fn read_plane(
    session: &mut LocalSession,
    request: &SourcePlaneChunksRequest,
) -> Result<(NativeChunkScalar, Vec<Vec<u8>>), String> {
    validate_chunk_count(request.chunks.len())?;
    prepare(session, &SourceSelector::from(request))?;
    let frame = request.plane.frame();
    let pool = decode_pool();
    let group_size = request
        .chunks
        .len()
        .div_ceil(pool.current_num_threads())
        .max(1);
    let groups = pool.install(|| {
        request
            .chunks
            .par_chunks(group_size)
            .map(|group| {
                // JSON keeps the established array wire shape. This is the sole conversion into
                // the typed XYZ source boundary used below.
                let chunks_xyz = group.iter().copied().map(Xyz::from).collect::<Vec<_>>();
                layer_chunk_native_plane(
                    session,
                    request.layer_id,
                    request.level,
                    request.source_index,
                    &chunks_xyz,
                    frame,
                    request.cut,
                )
            })
            .collect::<Result<Vec<_>, _>>()
    })?;
    let scalar = groups
        .first()
        .map(|group| group.0)
        .ok_or("native chunk request produced no groups")?;
    let mut chunks = Vec::with_capacity(request.chunks.len());
    for (group_scalar, group_chunks) in groups {
        if group_scalar != scalar {
            return Err("native chunk groups disagree on scalar type".into());
        }
        chunks.extend(group_chunks);
    }
    Ok((scalar, chunks))
}

#[cfg(test)]
mod tests {
    use newvolim_protocol::{Axis3, OrthogonalPlane};

    #[test]
    fn planes_have_one_axis_per_role() {
        for plane in [
            OrthogonalPlane::Xy,
            OrthogonalPlane::Xz,
            OrthogonalPlane::Yz,
        ] {
            let frame = plane.frame();
            assert_ne!(frame.horizontal, frame.vertical);
            assert_ne!(frame.horizontal, frame.cut);
            assert_ne!(frame.vertical, frame.cut);
            let xyz = frame.plane_to_xyz_typed([11, 22], 33);
            assert_eq!(frame.xyz_to_plane_typed(xyz), ([11, 22], 33));
            assert_eq!(
                [xyz[Axis3::X], xyz[Axis3::Y], xyz[Axis3::Z]],
                xyz.into_array()
            );
        }
    }
}
