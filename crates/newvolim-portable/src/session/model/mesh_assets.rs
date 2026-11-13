use super::{LocalSession, SessionError};
use newvolim_io::{decode_single_mesh_glb, DatasetReadPort};
use newvolim_scene::{Annotation, AnnotationGeometry, MeshAsset};
use palace_core::gpu::world_mesh::{
    IndexedWorldMeshPacket, MESH_STYLE_SMOOTH, MESH_STYLE_TWO_SIDED, MESH_STYLE_WIREFRAME,
};
use sha2::{Digest, Sha256};
use std::{cmp::Ordering, sync::Arc};

const PICK_LEAF_FACES: usize = 8;

#[derive(Clone, Copy, Debug)]
struct MeshPickNode {
    bounds_min: [f32; 3],
    bounds_max: [f32; 3],
    first: u32,
    count: u32,
    right: u32,
}

/// Retained geometry-only BVH for selecting mesh annotations without expanding them into the
/// sparse annotation path. Coordinates are physical XYZ even though the Palace packet stores
/// positions in physical ZYX order.
#[derive(Clone, Debug)]
pub(in crate::session) struct IndexedWorldMeshPickIndex {
    geometry_revision: u64,
    vertices: Arc<[u32]>,
    faces: Arc<[u32]>,
    face_order: Arc<[u32]>,
    nodes: Arc<[MeshPickNode]>,
}

impl IndexedWorldMeshPickIndex {
    fn new(packet: &IndexedWorldMeshPacket) -> Result<Self, SessionError> {
        let mut face_order = (0..packet.face_count()).collect::<Vec<_>>();
        let mut nodes = Vec::new();
        if !face_order.is_empty() {
            Self::build_node(
                packet.vertices(),
                packet.faces(),
                &mut face_order,
                &mut nodes,
                0,
                packet.face_count() as usize,
            )?;
        }
        Ok(Self {
            geometry_revision: packet.geometry_revision(),
            vertices: packet.vertices().clone(),
            faces: packet.faces().clone(),
            face_order: face_order.into(),
            nodes: nodes.into(),
        })
    }

    fn build_node(
        vertices: &[u32],
        faces: &[u32],
        order: &mut [u32],
        nodes: &mut Vec<MeshPickNode>,
        first: usize,
        count: usize,
    ) -> Result<u32, SessionError> {
        let node_index = u32::try_from(nodes.len())
            .map_err(|_| SessionError::Annotation("mesh pick index is too large".into()))?;
        nodes.push(MeshPickNode {
            bounds_min: [0.; 3],
            bounds_max: [0.; 3],
            first: 0,
            count: 0,
            right: 0,
        });
        let mut bounds_min = [f32::INFINITY; 3];
        let mut bounds_max = [f32::NEG_INFINITY; 3];
        let mut centroid_min = [f32::INFINITY; 3];
        let mut centroid_max = [f32::NEG_INFINITY; 3];
        for &face_index in &order[first..first + count] {
            let triangle = mesh_triangle(vertices, faces, face_index as usize)?;
            for axis in 0..3 {
                for vertex in triangle {
                    bounds_min[axis] = bounds_min[axis].min(vertex[axis]);
                    bounds_max[axis] = bounds_max[axis].max(vertex[axis]);
                }
                let centroid = (triangle[0][axis] + triangle[1][axis] + triangle[2][axis]) / 3.;
                centroid_min[axis] = centroid_min[axis].min(centroid);
                centroid_max[axis] = centroid_max[axis].max(centroid);
            }
        }
        if count <= PICK_LEAF_FACES {
            nodes[node_index as usize] = MeshPickNode {
                bounds_min,
                bounds_max,
                first: u32::try_from(first).map_err(|_| {
                    SessionError::Annotation("mesh pick leaf offset is too large".into())
                })?,
                count: u32::try_from(count).map_err(|_| {
                    SessionError::Annotation("mesh pick leaf count is too large".into())
                })?,
                right: 0,
            };
            return Ok(node_index);
        }
        let axis = (0..3)
            .max_by(|&left, &right| {
                (centroid_max[left] - centroid_min[left])
                    .partial_cmp(&(centroid_max[right] - centroid_min[right]))
                    .unwrap_or(Ordering::Equal)
            })
            .unwrap_or(0);
        order[first..first + count].sort_unstable_by(|left, right| {
            mesh_centroid_axis(vertices, faces, *left as usize, axis)
                .partial_cmp(&mesh_centroid_axis(vertices, faces, *right as usize, axis))
                .unwrap_or(Ordering::Equal)
        });
        let left_count = count / 2;
        let left = Self::build_node(vertices, faces, order, nodes, first, left_count)?;
        debug_assert_eq!(left, node_index + 1);
        let right = Self::build_node(
            vertices,
            faces,
            order,
            nodes,
            first + left_count,
            count - left_count,
        )?;
        nodes[node_index as usize] = MeshPickNode {
            bounds_min,
            bounds_max,
            first: 0,
            count: 0,
            right,
        };
        Ok(node_index)
    }

    pub(in crate::session) fn pick(
        &self,
        packet: &IndexedWorldMeshPacket,
        ray: newvolim_render::PickRay,
        max_distance: f64,
    ) -> Result<Option<newvolim_render::AnnotationPick>, SessionError> {
        if packet.geometry_revision() != self.geometry_revision
            || max_distance.is_nan()
            || max_distance < 0.0
        {
            return Err(SessionError::Annotation(
                "mesh pick geometry revision or depth bound is invalid".into(),
            ));
        }
        let mut nearest: Option<newvolim_render::AnnotationPick> = None;
        let mut stack = vec![0_u32];
        while let Some(index) = stack.pop() {
            let node = self
                .nodes
                .get(index as usize)
                .ok_or_else(|| SessionError::Annotation("mesh pick index is malformed".into()))?;
            let bound = nearest.map_or(max_distance, |hit| hit.distance.min(max_distance));
            if !ray_intersects_bounds(ray, node.bounds_min, node.bounds_max, bound) {
                continue;
            }
            if node.count == 0 {
                stack.push(node.right);
                stack.push(index + 1);
                continue;
            }
            for &face_index in
                &self.face_order[node.first as usize..(node.first + node.count) as usize]
            {
                let face = self
                    .faces
                    .chunks_exact(4)
                    .nth(face_index as usize)
                    .ok_or_else(|| SessionError::Annotation("mesh face is missing".into()))?;
                let style = packet
                    .styles()
                    .chunks_exact(4)
                    .nth(face[3] as usize)
                    .ok_or_else(|| SessionError::Annotation("mesh style is missing".into()))?;
                // The high byte is transparency in Palace's established ARGB packet contract.
                if style[1] >> 24 == 255 {
                    continue;
                }
                let triangle = mesh_triangle(&self.vertices, &self.faces, face_index as usize)?;
                let Some(distance) =
                    pick_triangle(ray, triangle).filter(|distance| *distance <= max_distance)
                else {
                    continue;
                };
                let annotation_id = newvolim_scene::AnnotationId(u64::from(style[0] - 1));
                let candidate = newvolim_render::AnnotationPick {
                    annotation_id,
                    distance,
                };
                if nearest.is_none_or(|current| {
                    candidate.distance < current.distance
                        || (candidate.distance == current.distance
                            && candidate.annotation_id < current.annotation_id)
                }) {
                    nearest = Some(candidate);
                }
            }
        }
        Ok(nearest)
    }
}

impl LocalSession {
    /// Resolve retained mesh annotations through the opened dataset's authorized asset port.
    /// Publication is atomic: a missing, stale or malformed asset leaves the old scene untouched.
    pub fn set_registered_surfaces_from_source(
        &mut self,
        annotations: Vec<Annotation>,
        source: &dyn DatasetReadPort,
    ) -> Result<(), SessionError> {
        let old = self
            .annotation_scene
            .scene
            .annotations()
            .iter()
            .filter(|annotation| annotation.id.0 >= (1_u64 << 31))
            .cloned()
            .collect::<Vec<_>>();
        if old == annotations {
            return Ok(());
        }
        let packet = if same_mesh_resources(&old, &annotations) {
            self.annotation_scene
                .portable_mesh
                .as_ref()
                .map(|packet| packet.with_styles(mesh_styles(&annotations).into()))
                .transpose()
                .map_err(SessionError::Annotation)?
        } else {
            build_mesh_packet(self, &annotations, source)?
        };
        let pick_index = match (&packet, &self.annotation_scene.mesh_pick) {
            (Some(packet), Some(index))
                if index.geometry_revision == packet.geometry_revision() =>
            {
                Some(index.clone())
            }
            (Some(packet), _) => Some(Arc::new(IndexedWorldMeshPickIndex::new(packet)?)),
            (None, _) => None,
        };
        self.install_registered_surfaces(annotations)?;
        self.annotation_scene.portable_mesh = packet;
        self.annotation_scene.mesh_pick = pick_index;
        Ok(())
    }

    pub(crate) fn pick_world_mesh_annotation(
        &self,
        ray: newvolim_render::PickRay,
        maximum_physical_distance: f64,
    ) -> Result<Option<newvolim_render::AnnotationPick>, SessionError> {
        match (
            self.annotation_scene.portable_mesh.as_ref(),
            self.annotation_scene.mesh_pick.as_deref(),
        ) {
            (Some(packet), Some(index)) => index.pick(packet, ray, maximum_physical_distance),
            (None, None) => Ok(None),
            _ => Err(SessionError::Annotation(
                "mesh geometry and its pick index are out of sync".into(),
            )),
        }
    }
}

fn build_mesh_packet(
    session: &LocalSession,
    annotations: &[Annotation],
    source: &dyn DatasetReadPort,
) -> Result<Option<IndexedWorldMeshPacket>, SessionError> {
    let mesh_annotations = annotations
        .iter()
        .filter_map(|annotation| match &annotation.geometry {
            AnnotationGeometry::MeshAsset(asset) => Some((annotation, asset)),
            _ => None,
        })
        .collect::<Vec<_>>();
    if mesh_annotations.is_empty() {
        return Ok(None);
    }
    let calibration = session
        .portable_level_transform(0)
        .map_err(|error| SessionError::Annotation(error.to_string()))?;
    let spacing = session
        .portable_level_spacings()
        .map_err(|error| SessionError::Annotation(error.to_string()))?
        .into_iter()
        .next()
        .ok_or_else(|| {
            SessionError::Annotation("mesh annotation needs level-zero spacing".into())
        })?;
    let physical_position = |position: [f64; 3]| {
        let [x, y, z] = calibration.world_to_voxel(position);
        [
            (z * f64::from(spacing[2])) as f32,
            (y * f64::from(spacing[1])) as f32,
            (x * f64::from(spacing[0])) as f32,
        ]
    };
    let physical_normal = |normal: [f64; 3]| -> Result<[f32; 3], SessionError> {
        let [x, y, z] = calibration.world_direction_to_voxel(normal);
        let mut value = [
            (z * f64::from(spacing[2])) as f32,
            (y * f64::from(spacing[1])) as f32,
            (x * f64::from(spacing[0])) as f32,
        ];
        let length = value
            .iter()
            .map(|component| component * component)
            .sum::<f32>()
            .sqrt();
        if !length.is_finite() || length <= f32::EPSILON {
            return Err(SessionError::Annotation(
                "mesh normal transform is singular".into(),
            ));
        }
        value.iter_mut().for_each(|component| *component /= length);
        Ok(value)
    };
    let mut vertex_words = Vec::new();
    let mut face_words = Vec::new();
    let style_words = mesh_styles(annotations);
    for (annotation, asset) in mesh_annotations {
        asset.validate().map_err(SessionError::Annotation)?;
        let bytes = source
            .read_bounded(&asset.path, MeshAsset::MAX_ASSET_BYTES)
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        let actual = format!("{:x}", Sha256::digest(&bytes));
        if actual != asset.content_sha256 {
            return Err(SessionError::Annotation(format!(
                "mesh asset {} content hash differs from its annotation revision",
                asset.path
            )));
        }
        let decoded =
            decode_single_mesh_glb(&bytes, MeshAsset::MAX_VERTICES, MeshAsset::MAX_TRIANGLES)
                .map_err(|error| SessionError::Annotation(error.to_string()))?;
        let vertex_base = u32::try_from(vertex_words.len() / 6)
            .map_err(|_| SessionError::Annotation("combined mesh vertex count overflows".into()))?;
        let style_index = u32::try_from(
            annotations
                .iter()
                .filter(|candidate| matches!(candidate.geometry, AnnotationGeometry::MeshAsset(_)))
                .position(|candidate| candidate.id == annotation.id)
                .ok_or_else(|| SessionError::Annotation("mesh style index is missing".into()))?,
        )
        .map_err(|_| SessionError::Annotation("combined mesh style count overflows".into()))?;
        for (position, normal) in decoded.positions.into_iter().zip(decoded.normals) {
            let local =
                position.map(|value| f64::from(value) * asset.physical_units_per_asset_unit);
            let position = physical_position(asset.placement.transform_point(local));
            let normal = physical_normal(asset.placement.rotate(normal.map(f64::from)))?;
            vertex_words.extend(position.into_iter().chain(normal).map(f32::to_bits));
        }
        for triangle in decoded.triangles {
            for index in triangle {
                face_words.push(index.checked_add(vertex_base).ok_or_else(|| {
                    SessionError::Annotation("combined mesh index overflows".into())
                })?);
            }
            face_words.push(style_index);
        }
    }
    let mut revision = Sha256::new();
    revision.update(words_as_bytes(&vertex_words));
    revision.update(words_as_bytes(&face_words));
    let digest = revision.finalize();
    let mut id = u64::from_le_bytes(digest[..8].try_into().unwrap());
    if id == 0 {
        id = 1;
    }
    IndexedWorldMeshPacket::new(
        id,
        vertex_words.into(),
        face_words.into(),
        style_words.into(),
    )
    .map(Some)
    .map_err(SessionError::Annotation)
}

fn mesh_styles(annotations: &[Annotation]) -> Vec<u32> {
    let mut words = Vec::new();
    for annotation in annotations {
        let AnnotationGeometry::MeshAsset(asset) = &annotation.geometry else {
            continue;
        };
        let renderer_id = u32::try_from(annotation.id.0.saturating_add(1)).unwrap_or(u32::MAX);
        let color = annotation
            .color_override_srgb
            .unwrap_or(annotation.color_srgb);
        let transparency = if annotation.visible {
            ((1.0 - annotation.opacity()) * 255.0).round() as u8
        } else {
            255
        };
        let color = u32::from_be_bytes([transparency, color[0], color[1], color[2]]);
        let flags = u32::from(asset.two_sided) * MESH_STYLE_TWO_SIDED
            | u32::from(asset.smooth_shading) * MESH_STYLE_SMOOTH
            | u32::from(asset.wireframe) * MESH_STYLE_WIREFRAME;
        words.extend([renderer_id, color, flags, 0]);
    }
    words
}

fn same_mesh_resources(old: &[Annotation], new: &[Annotation]) -> bool {
    let resources = |items: &[Annotation]| {
        items
            .iter()
            .filter_map(|annotation| {
                let AnnotationGeometry::MeshAsset(asset) = &annotation.geometry else {
                    return None;
                };
                Some((
                    annotation.id,
                    asset.path.clone(),
                    asset.content_sha256.clone(),
                    asset.physical_units_per_asset_unit.to_bits(),
                    asset.placement,
                ))
            })
            .collect::<Vec<_>>()
    };
    resources(old) == resources(new)
}

fn words_as_bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

fn mesh_vertex(vertices: &[u32], index: usize) -> Result<[f32; 3], SessionError> {
    let vertex = vertices
        .chunks_exact(6)
        .nth(index)
        .ok_or_else(|| SessionError::Annotation("mesh vertex is missing".into()))?;
    // Palace consumes ZYX; annotation rays and persistent physical coordinates use XYZ.
    Ok([
        f32::from_bits(vertex[2]),
        f32::from_bits(vertex[1]),
        f32::from_bits(vertex[0]),
    ])
}

fn mesh_triangle(
    vertices: &[u32],
    faces: &[u32],
    index: usize,
) -> Result<[[f32; 3]; 3], SessionError> {
    let face = faces
        .chunks_exact(4)
        .nth(index)
        .ok_or_else(|| SessionError::Annotation("mesh face is missing".into()))?;
    Ok([
        mesh_vertex(vertices, face[0] as usize)?,
        mesh_vertex(vertices, face[1] as usize)?,
        mesh_vertex(vertices, face[2] as usize)?,
    ])
}

fn mesh_centroid_axis(vertices: &[u32], faces: &[u32], face: usize, axis: usize) -> f32 {
    mesh_triangle(vertices, faces, face)
        .map(|triangle| (triangle[0][axis] + triangle[1][axis] + triangle[2][axis]) / 3.0)
        .unwrap_or(0.0)
}

fn ray_intersects_bounds(
    ray: newvolim_render::PickRay,
    minimum: [f32; 3],
    maximum: [f32; 3],
    max_distance: f64,
) -> bool {
    let mut near = 0.0_f64;
    let mut far = max_distance;
    for axis in 0..3 {
        let origin = ray.origin[axis];
        let direction = ray.direction[axis];
        if direction.abs() <= f64::EPSILON {
            if origin < f64::from(minimum[axis]) || origin > f64::from(maximum[axis]) {
                return false;
            }
            continue;
        }
        let inverse = 1.0 / direction;
        let mut first = (f64::from(minimum[axis]) - origin) * inverse;
        let mut second = (f64::from(maximum[axis]) - origin) * inverse;
        if first > second {
            std::mem::swap(&mut first, &mut second);
        }
        near = near.max(first);
        far = far.min(second);
        if near > far {
            return false;
        }
    }
    far >= 0.0
}

fn pick_triangle(ray: newvolim_render::PickRay, vertices: [[f32; 3]; 3]) -> Option<f64> {
    let vertices = vertices.map(|vertex| vertex.map(f64::from));
    let sub =
        |left: [f64; 3], right: [f64; 3]| std::array::from_fn(|axis| left[axis] - right[axis]);
    let dot = |left: [f64; 3], right: [f64; 3]| {
        left[0] * right[0] + left[1] * right[1] + left[2] * right[2]
    };
    let cross = |left: [f64; 3], right: [f64; 3]| {
        [
            left[1] * right[2] - left[2] * right[1],
            left[2] * right[0] - left[0] * right[2],
            left[0] * right[1] - left[1] * right[0],
        ]
    };
    let edge_one = sub(vertices[1], vertices[0]);
    let edge_two = sub(vertices[2], vertices[0]);
    let perpendicular = cross(ray.direction, edge_two);
    let determinant = dot(edge_one, perpendicular);
    if determinant.abs() <= 1e-9 {
        return None;
    }
    let inverse = 1.0 / determinant;
    let origin_offset = sub(ray.origin, vertices[0]);
    let u = dot(origin_offset, perpendicular) * inverse;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = cross(origin_offset, edge_one);
    let v = dot(ray.direction, q) * inverse;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let distance = dot(edge_two, q) * inverse;
    (distance >= 0.0).then_some(distance)
}

#[cfg(test)]
mod tests {
    use super::*;
    use newvolim_io::{DatasetAssetEntry, DatasetAssetStat, DatasetReadError};
    use palace_core::gpu::world_mesh::MESH_STYLE_SMOOTH;
    use std::{
        ops::Range,
        sync::atomic::{AtomicUsize, Ordering as AtomicOrdering},
    };

    fn grid_packet(transparency: u8) -> IndexedWorldMeshPacket {
        let mut vertices = Vec::new();
        let mut faces = Vec::new();
        for y in 0..=100_u32 {
            for x in 0..=100_u32 {
                // Palace physical position and normal order is ZYX.
                vertices.extend([
                    0.0_f32.to_bits(),
                    (y as f32).to_bits(),
                    (x as f32).to_bits(),
                    1.0_f32.to_bits(),
                    0.0_f32.to_bits(),
                    0.0_f32.to_bits(),
                ]);
            }
        }
        for y in 0..100_u32 {
            for x in 0..100_u32 {
                let a = y * 101 + x;
                let b = a + 1;
                let c = a + 101;
                let d = c + 1;
                faces.extend([a, b, d, 0, a, d, c, 0]);
            }
        }
        let renderer_id = (1_u32 << 31) + 8;
        let color = u32::from_be_bytes([transparency, 51, 230, 255]);
        IndexedWorldMeshPacket::new(
            71,
            vertices.into(),
            faces.into(),
            [renderer_id, color, MESH_STYLE_SMOOTH, 0].into(),
        )
        .unwrap()
    }

    #[test]
    fn retained_mesh_bvh_picks_twenty_thousand_faces_and_obeys_visibility() {
        let packet = grid_packet(0);
        let index = IndexedWorldMeshPickIndex::new(&packet).unwrap();
        let ray = newvolim_render::PickRay::new([50.25, 50.25, -2.0], [0.0, 0.0, 1.0]).unwrap();
        let hit = index.pick(&packet, ray, 3.0).unwrap().unwrap();
        assert_eq!(hit.annotation_id.0, (1_u64 << 31) + 7);
        assert!((hit.distance - 2.0).abs() < 1e-6);
        assert!(index.pick(&packet, ray, 1.9).unwrap().is_none());

        let hidden = grid_packet(255);
        assert!(index.pick(&hidden, ray, 3.0).unwrap().is_none());
    }

    #[derive(Clone)]
    struct CountingSource {
        bytes: Arc<[u8]>,
        reads: Arc<AtomicUsize>,
    }

    impl DatasetReadPort for CountingSource {
        fn stat(&self, asset: &str) -> Result<DatasetAssetStat, DatasetReadError> {
            if asset != "annotations/cell.glb" {
                return Err(DatasetReadError::NotFound(asset.into()));
            }
            Ok(DatasetAssetStat {
                byte_len: self.bytes.len() as u64,
                revision: Some("fixture".into()),
            })
        }

        fn read_range(
            &self,
            asset: &str,
            range: Range<u64>,
            max_bytes: u64,
        ) -> Result<Vec<u8>, DatasetReadError> {
            self.stat(asset)?;
            if range.end < range.start || range.end - range.start > max_bytes {
                return Err(DatasetReadError::InvalidRange {
                    start: range.start,
                    end: range.end,
                });
            }
            self.reads.fetch_add(1, AtomicOrdering::Relaxed);
            Ok(self.bytes[range.start as usize..range.end as usize].to_vec())
        }

        fn list(
            &self,
            _prefix: &str,
            _max_entries: usize,
        ) -> Result<Vec<DatasetAssetEntry>, DatasetReadError> {
            Ok(Vec::new())
        }
    }

    fn triangle_glb() -> Vec<u8> {
        let mut bin = Vec::new();
        for position in [[0_f32, 0., 0.], [1., 0., 0.], [0., 1., 0.]] {
            for value in position {
                bin.extend_from_slice(&value.to_le_bytes());
            }
        }
        for index in [0_u16, 1, 2] {
            bin.extend_from_slice(&index.to_le_bytes());
        }
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let mut json = format!(
            r#"{{"asset":{{"version":"2.0"}},"buffers":[{{"byteLength":{}}}],"bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":36}},{{"buffer":0,"byteOffset":36,"byteLength":6}}],"accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"}},{{"bufferView":1,"componentType":5123,"count":3,"type":"SCALAR"}}],"meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}},"indices":1,"mode":4}}]}}],"nodes":[{{"mesh":0}}],"scenes":[{{"nodes":[0]}}],"scene":0}}"#,
            bin.len()
        )
        .into_bytes();
        while json.len() % 4 != 0 {
            json.push(b' ');
        }
        let total = 12 + 8 + json.len() + 8 + bin.len();
        let mut glb = Vec::with_capacity(total);
        glb.extend_from_slice(&0x4654_6c67_u32.to_le_bytes());
        glb.extend_from_slice(&2_u32.to_le_bytes());
        glb.extend_from_slice(&(total as u32).to_le_bytes());
        glb.extend_from_slice(&(json.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x4e4f_534a_u32.to_le_bytes());
        glb.extend(json);
        glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x004e_4942_u32.to_le_bytes());
        glb.extend(bin);
        glb
    }

    #[test]
    fn provider_port_is_read_once_style_edits_reuse_geometry_and_failure_is_atomic() {
        let root = tempfile::tempdir().unwrap();
        crate::session::write_placement_test_store(root.path(), 1, 1, [1.; 3]);
        let mut session = LocalSession::default();
        session.open_local_omezarr(root.path()).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let bytes: Arc<[u8]> = triangle_glb().into();
        let source = CountingSource {
            bytes: bytes.clone(),
            reads: Arc::new(AtomicUsize::new(0)),
        };
        let digest = format!("{:x}", Sha256::digest(&bytes));
        let annotation = Annotation::new(
            newvolim_scene::AnnotationId(1_u64 << 31),
            "external mesh",
            AnnotationGeometry::MeshAsset(MeshAsset {
                path: "annotations/cell.glb".into(),
                content_sha256: digest,
                physical_units_per_asset_unit: 1.0,
                placement: newvolim_scene::RigidPlacement::IDENTITY,
                smooth_shading: true,
                two_sided: true,
                wireframe: false,
            }),
            [51, 230, 255],
        )
        .unwrap();
        session
            .set_registered_surfaces_from_source(vec![annotation.clone()], &source)
            .unwrap();
        assert_eq!(source.reads.load(AtomicOrdering::Relaxed), 1);
        let first_vertices = session.portable_world_mesh().unwrap().vertices().clone();

        let mut restyled = annotation.clone();
        restyled.color_override_srgb = Some([255, 128, 0]);
        session
            .set_registered_surfaces_from_source(vec![restyled], &source)
            .unwrap();
        assert_eq!(source.reads.load(AtomicOrdering::Relaxed), 1);
        assert!(Arc::ptr_eq(
            &first_vertices,
            session.portable_world_mesh().unwrap().vertices()
        ));

        let before = session.annotations().to_vec();
        let mut stale = annotation;
        let AnnotationGeometry::MeshAsset(asset) = &mut stale.geometry else {
            unreachable!()
        };
        asset.content_sha256 = "0".repeat(64);
        assert!(session
            .set_registered_surfaces_from_source(vec![stale], &source)
            .is_err());
        assert_eq!(session.annotations(), before);
    }
}
