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
    pub(in crate::session) fn resident_bytes(&self) -> usize {
        self.vertices.len() * 4
            + self.faces.len() * 4
            + self.face_order.len() * 4
            + self.nodes.len() * std::mem::size_of::<MeshPickNode>()
    }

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
        // A median partition is sufficient for the two child bounds. Sorting
        // the complete range at every node makes a large pick BVH O(n log² n).
        let left_count = count / 2;
        order[first..first + count].select_nth_unstable_by(left_count, |left, right| {
            mesh_centroid_axis(vertices, faces, *left as usize, axis)
                .partial_cmp(&mesh_centroid_axis(vertices, faces, *right as usize, axis))
                .unwrap_or(Ordering::Equal)
        });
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
        Ok(self
            .pick_hits(packet, ray, max_distance, false)?
            .into_iter()
            .next())
    }

    fn pick_hits(
        &self,
        packet: &IndexedWorldMeshPacket,
        ray: newvolim_render::PickRay,
        max_distance: f64,
        all: bool,
    ) -> Result<Vec<newvolim_render::AnnotationPick>, SessionError> {
        if packet.geometry_revision() != self.geometry_revision
            || max_distance.is_nan()
            || max_distance < 0.0
        {
            return Err(SessionError::Annotation(
                "mesh pick geometry revision or depth bound is invalid".into(),
            ));
        }
        let mut nearest: Option<newvolim_render::AnnotationPick> = None;
        let mut hits = std::collections::BTreeMap::<newvolim_scene::AnnotationId, f64>::new();
        let mut stack = vec![0_u32];
        while let Some(index) = stack.pop() {
            let node = self
                .nodes
                .get(index as usize)
                .ok_or_else(|| SessionError::Annotation("mesh pick index is malformed".into()))?;
            let bound = if all {
                max_distance
            } else {
                nearest.map_or(max_distance, |hit| hit.distance.min(max_distance))
            };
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
                hits.entry(annotation_id)
                    .and_modify(|old| *old = old.min(distance))
                    .or_insert(distance);
                if nearest.is_none_or(|current| {
                    candidate.distance < current.distance
                        || (candidate.distance == current.distance
                            && candidate.annotation_id < current.annotation_id)
                }) {
                    nearest = Some(candidate);
                }
            }
        }
        if !all {
            return Ok(nearest.into_iter().collect());
        }
        let mut hits = hits
            .into_iter()
            .map(
                |(annotation_id, distance)| newvolim_render::AnnotationPick {
                    annotation_id,
                    distance,
                },
            )
            .collect::<Vec<_>>();
        hits.sort_by(|a, b| {
            a.distance
                .total_cmp(&b.distance)
                .then(a.annotation_id.cmp(&b.annotation_id))
        });
        Ok(hits)
    }
}

impl LocalSession {
    /// GPU mesh positions are reference-voxel XYZ multiplied by renderer spacing,
    /// not dataset-world XYZ. Bridge world rays into that frame and retain the
    /// length conversion so all public pick distances stay in world units.
    fn mesh_pick_ray(&self, ray: newvolim_render::PickRay)
        -> Result<(newvolim_render::PickRay, f64),SessionError> {
        let calibration=self.portable_level_transform(0).map_err(|e|SessionError::Annotation(e.to_string()))?;
        let spacing=self.portable_level_spacings().map_err(|e|SessionError::Annotation(e.to_string()))?
            .into_iter().next().ok_or_else(||SessionError::Annotation("mesh pick needs reference spacing".into()))?;
        let origin=calibration.world_to_voxel(ray.origin);
        let direction=calibration.world_direction_to_voxel(ray.direction);
        let origin=std::array::from_fn(|d|origin[d]*f64::from(spacing[d]));
        let direction:[f64;3]=std::array::from_fn(|d|direction[d]*f64::from(spacing[d]));
        let scale=direction.iter().map(|x|x*x).sum::<f64>().sqrt();
        if !scale.is_finite()||scale<=0. {return Err(SessionError::Annotation("invalid mesh pick direction transform".into()));}
        let packed=newvolim_render::PickRay::new(origin,direction).map_err(|e|SessionError::Annotation(e.to_string()))?;
        Ok((packed,scale))
    }

    /// Apply scene-local display overrides without rereading geometry or rebuilding the pick BVH.
    pub fn apply_mesh_layer_states(&mut self, states: &[newvolim_protocol::MovieLayerState]) -> Result<(),SessionError> {
        let mut annotations=self.annotation_scene.scene.annotations().iter()
            .filter(|a|a.id.0 >= (1_u64<<31)).cloned().collect::<Vec<_>>();
        let old=annotations.clone();
        for state in states.iter().filter(|s|s.kind==newvolim_protocol::MovieLayerKind::Mesh) {
            for a in &mut annotations {newvolim_scene::apply_mesh_layer_state(a,state)
                .map_err(|e|SessionError::Annotation(e.to_string()))?;}
        }
        if old==annotations {return Ok(());}
        let packet=self.annotation_scene.portable_mesh.as_ref()
            .map(|p|p.with_styles(mesh_styles(&annotations).into())).transpose().map_err(SessionError::Annotation)?;
        let pick=self.annotation_scene.mesh_pick.clone();
        self.install_registered_surfaces(annotations)?;
        self.annotation_scene.portable_mesh=packet;
        self.annotation_scene.mesh_pick=pick;
        Ok(())
    }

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
        let resource_key = shared_mesh_key(self, &annotations, source)?;
        let shared = resource_key.and_then(|key| {
            self.chunk_runtime
                .renderer()
                .mesh_resources
                .lock()
                .ok()?
                .get(&key)
        });
        let reused = shared.is_some();
        let packing_started = std::time::Instant::now();
        let packet = if let Some(resources) = &shared {
            Some(
                resources
                    .packet
                    .with_styles(mesh_styles(&annotations).into())
                    .map_err(SessionError::Annotation)?,
            )
        } else if same_mesh_resources(&old, &annotations) {
            self.annotation_scene
                .portable_mesh
                .as_ref()
                .map(|packet| packet.with_styles(mesh_styles(&annotations).into()))
                .transpose()
                .map_err(SessionError::Annotation)?
        } else {
            build_mesh_packet(self, &annotations, source)?
        };
        let packing_ms = packing_started.elapsed().as_secs_f64() * 1000.;
        let pick_started = std::time::Instant::now();
        let pick_index = if let Some(resources) = shared {
            Some(resources.pick)
        } else {
            match (&packet, &self.annotation_scene.mesh_pick) {
                (Some(packet), Some(index))
                    if index.geometry_revision == packet.geometry_revision() =>
                {
                    Some(index.clone())
                }
                (Some(packet), _) => Some(Arc::new(IndexedWorldMeshPickIndex::new(packet)?)),
                (None, _) => None,
            }
        };
        let pick_ms = pick_started.elapsed().as_secs_f64() * 1000.;
        if packing_ms + pick_ms >= 100. {
            eprintln!("retained mesh preparation packing_ms={packing_ms:.1} pick_ms={pick_ms:.1} vertices={} faces={}",
                packet.as_ref().map_or(0, |p| p.vertex_count()), packet.as_ref().map_or(0, |p| p.face_count()));
        }
        self.install_registered_surfaces(annotations)?;
        if let (Some(key), Some(packet), Some(pick)) = (resource_key, &packet, &pick_index) {
            if !reused {
                if let Ok(mut cache) = self.chunk_runtime.renderer().mesh_resources.lock() {
                    cache.insert(
                        key,
                        crate::session::mesh_resources::MeshResources {
                            packet: packet.clone(),
                            pick: pick.clone(),
                        },
                    );
                }
            }
        }
        eprintln!("retained mesh shared_resource_hit={reused}");
        self.annotation_scene.portable_mesh = packet;
        self.annotation_scene.mesh_pick = pick_index;
        Ok(())
    }

    /// All visible mesh objects intersected by a ray, once each, in front-to-back order.
    /// This deliberately does not clip to volume depth: transparent foreground objects must
    /// not prevent selecting a surface behind them.
    pub fn pick_world_mesh_candidates(
        &self,
        ray: newvolim_render::PickRay,
    ) -> Result<Vec<newvolim_render::AnnotationPick>, SessionError> {
        let mut hits = match (
            &self.annotation_scene.portable_mesh,
            &self.annotation_scene.mesh_pick,
        ) {
            (Some(packet), Some(index)) => {
                let (packed,scale)=self.mesh_pick_ray(ray)?;
                index.pick_hits(packet,packed,f64::INFINITY,true).map(|hits|hits.into_iter().map(|mut hit|{hit.distance/=scale;hit}).collect())
            },
            (None, None) => Ok(Vec::new()),
            _ => Err(SessionError::Annotation(
                "mesh geometry and pick index are out of sync".into(),
            )),
        }?;
        // Inline physical triangle surfaces share this picker too. Large retained GLBs use
        // the BVH above; these legacy inline meshes are normally small authored overlays.
        for annotation in self
            .annotations()
            .iter()
            .filter(|a| a.id.0 >= (1_u64 << 31) && a.visible && a.opacity() > 0.)
        {
            if let AnnotationGeometry::TriangleMesh {
                vertices,
                triangles,
                ..
            } = &annotation.geometry
            {
                let nearest = triangles
                    .iter()
                    .filter_map(|triangle| {
                        let points = triangle.map(|i| vertices[i as usize].map(|v| v as f32));
                        pick_triangle(ray, points)
                    })
                    .min_by(f64::total_cmp);
                if let Some(distance) = nearest {
                    hits.push(newvolim_render::AnnotationPick {
                        annotation_id: annotation.id,
                        distance,
                    });
                }
            }
        }
        hits.sort_by(|a, b| {
            a.distance
                .total_cmp(&b.distance)
                .then(a.annotation_id.cmp(&b.annotation_id))
        });
        Ok(hits)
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
            (Some(packet), Some(index)) => {
                let (packed,scale)=self.mesh_pick_ray(ray)?;
                index.pick(packet,packed,maximum_physical_distance*scale)
                    .map(|hit|hit.map(|mut hit|{hit.distance/=scale;hit}))
            },
            (None, None) => Ok(None),
            _ => Err(SessionError::Annotation(
                "mesh geometry and its pick index are out of sync".into(),
            )),
        }
    }
}

/// Cache only an authorized, publication-pinned source. Asset stat revisions are checked
/// even on hits, so replacing bytes under the same path forces SHA validation on a miss.
fn shared_mesh_key(
    session: &LocalSession,
    annotations: &[Annotation],
    source: &dyn DatasetReadPort,
) -> Result<Option<[u8; 32]>, SessionError> {
    let Some(root) = session.dataset_source.root() else {
        return Ok(None);
    };
    let mut identities = session
        .layer_scene
        .datasets
        .values()
        .filter(|d| d.root == root)
        .map(|d| {
            (
                d.dataset_id.clone(),
                d.publication.get(),
                d.source_revision.clone(),
                d.cache_publication,
            )
        })
        .collect::<Vec<_>>();
    if identities.is_empty()
        || identities.iter().any(|d| {
            d.0.is_empty()
                || d.2.is_empty()
                || d.3 != super::CachePublicationProof::PinnedPublication
        })
    {
        return Ok(None);
    }
    identities.sort_by(|a, b| (&a.0, a.1, &a.2).cmp(&(&b.0, b.1, &b.2)));
    let identities = identities
        .into_iter()
        .map(|d| (d.0, d.1, d.2))
        .collect::<Vec<_>>();
    let mut descriptors = Vec::new();
    for annotation in annotations {
        for asset in annotation.geometry.mesh_assets() {
        asset.validate().map_err(SessionError::Annotation)?;
        let stat = source
            .stat(&asset.path)
            .map_err(|e| SessionError::Annotation(e.to_string()))?;
        let Some(revision) = stat.revision else {
            return Ok(None);
        };
        descriptors.push(serde_json::json!([
            annotation.id.0,
            asset.path,
            asset.content_sha256,
            asset.physical_units_per_asset_unit,
            asset.placement,
            stat.byte_len,
            revision
        ]));
    }
    }
    if descriptors.is_empty() {
        return Ok(None);
    }
    let bytes = serde_json::to_vec(&(
        root,
        identities,
        session.dataset_source.metadata(),
        descriptors,
    ))
    .map_err(|e| SessionError::Annotation(e.to_string()))?;
    Ok(Some(Sha256::digest(bytes).into()))
}

fn build_mesh_packet(
    session: &LocalSession,
    annotations: &[Annotation],
    source: &dyn DatasetReadPort,
) -> Result<Option<IndexedWorldMeshPacket>, SessionError> {
    let mesh_annotations = annotations.iter().flat_map(|annotation| annotation.geometry.mesh_assets().iter().map(move |asset|(annotation,asset))).collect::<Vec<_>>();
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
                .filter(|candidate| matches!(candidate.geometry, AnnotationGeometry::MeshAsset(_) | AnnotationGeometry::MeshAssets(_)))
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
        let Some(asset)=annotation.geometry.mesh_assets().first() else {continue;};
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

fn same_mesh_resources(old:&[Annotation],new:&[Annotation])->bool {
    let resources=|items:&[Annotation]|items.iter().flat_map(|a|a.geometry.mesh_assets().iter().map(move |asset|(a.id,asset.path.clone(),asset.content_sha256.clone(),asset.physical_units_per_asset_unit.to_bits(),asset.placement))).collect::<Vec<_>>();
    resources(old)==resources(new)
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

    #[test]
    fn context_pick_retains_rear_mesh_and_deduplicates_faces() {
        let mut vertices = Vec::new();
        for z in [0f32, 1.] {
            for [x, y] in [[0f32, 0.], [1., 0.], [0., 1.]] {
                vertices.extend([z.to_bits(), y.to_bits(), x.to_bits(), 1f32.to_bits(), 0, 0]);
            }
        }
        let packet = IndexedWorldMeshPacket::new(
            117,
            vertices.into(),
            [0, 1, 2, 0, 0, 1, 2, 0, 3, 4, 5, 1].into(),
            [
                0x80000001,
                0x8000ff00,
                MESH_STYLE_TWO_SIDED,
                0,
                0x80000002,
                0x000000ff,
                MESH_STYLE_TWO_SIDED,
                0,
            ]
            .into(),
        )
        .unwrap();
        let index = IndexedWorldMeshPickIndex::new(&packet).unwrap();
        let ray = newvolim_render::PickRay::new([0.2, 0.2, -2.], [0., 0., 1.]).unwrap();
        let hits = index.pick_hits(&packet, ray, f64::INFINITY, true).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(
            hits.iter().map(|h| h.annotation_id.0).collect::<Vec<_>>(),
            vec![1u64 << 31, (1u64 << 31) + 1]
        );
        assert!((hits[0].distance - 2.).abs() < 1e-6 && (hits[1].distance - 3.).abs() < 1e-6);
        assert_eq!(
            index
                .pick(&packet, ray, f64::INFINITY)
                .unwrap()
                .unwrap()
                .annotation_id,
            hits[0].annotation_id
        );
        let hidden = packet
            .with_styles(
                [
                    0x80000001,
                    0xff00ff00,
                    MESH_STYLE_TWO_SIDED,
                    0,
                    0x80000002,
                    0x000000ff,
                    MESH_STYLE_TWO_SIDED,
                    0,
                ]
                .into(),
            )
            .unwrap();
        let remaining = index.pick_hits(&hidden, ray, f64::INFINITY, true).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].annotation_id, hits[1].annotation_id);
        assert!(index
            .pick_hits(
                &packet,
                newvolim_render::PickRay::new([2., 2., -2.], [0., 0., 1.]).unwrap(),
                f64::INFINITY,
                true
            )
            .unwrap()
            .is_empty());
    }

    #[derive(Clone)]
    struct CountingSource {
        bytes: Arc<[u8]>,
        reads: Arc<AtomicUsize>,
        revision: String,
    }

    impl DatasetReadPort for CountingSource {
        fn stat(&self, asset: &str) -> Result<DatasetAssetStat, DatasetReadError> {
            if asset != "annotations/cell.glb" {
                return Err(DatasetReadError::NotFound(asset.into()));
            }
            Ok(DatasetAssetStat {
                byte_len: self.bytes.len() as u64,
                revision: Some(self.revision.clone()),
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
    fn retained_mesh_picks_bridge_translated_anisotropic_reference_frame() {
        let root=tempfile::tempdir().unwrap();
        crate::session::write_placement_test_store_with_translation(root.path(),1,1,[2.,3.,4.],[10.,20.,30.]);
        let mut session=LocalSession::default();session.open_local_omezarr(root.path()).unwrap();session.prepare_default_portable_image_layer().unwrap();
        let bytes:Arc<[u8]>=triangle_glb().into();let source=CountingSource{bytes:bytes.clone(),reads:Arc::new(AtomicUsize::new(0)),revision:"translated".into()};
        let annotation=Annotation::new(newvolim_scene::AnnotationId(1u64<<31),"world triangle",AnnotationGeometry::MeshAsset(MeshAsset{
            path:"annotations/cell.glb".into(),content_sha256:format!("{:x}",Sha256::digest(&bytes)),physical_units_per_asset_unit:1.,placement:newvolim_scene::RigidPlacement::IDENTITY,smooth_shading:true,two_sided:true,wireframe:false}),[1,2,3]).unwrap();
        session.set_registered_surfaces_from_source(vec![annotation],&source).unwrap();
        let ray=newvolim_render::PickRay::new([0.2,0.2,-2.],[0.,0.,1.]).unwrap();
        let hits=session.pick_world_mesh_candidates(ray).unwrap();assert_eq!(hits.len(),1);assert!((hits[0].distance-2.).abs()<1e-6);
        let point=std::array::from_fn::<_,3,_>(|d|ray.origin[d]+ray.direction[d]*hits[0].distance);
        assert!((point[2]).abs()<1e-6,"returned hit must be actual dataset-world surface, not origin-shifted GPU coordinates");
        assert!(session.pick_world_mesh_annotation(ray,1.).unwrap().is_none());
        assert!(session.pick_world_mesh_annotation(ray,3.).unwrap().is_some());
    }

    #[test]
    fn independent_scopes_share_geometry_not_styles_and_epoch_changes_miss() {
        let root = tempfile::tempdir().unwrap();
        crate::session::write_placement_test_store(root.path(), 1, 1, [1.; 3]);
        let context = crate::session::PortableRendererContext::default();
        let open = |epoch: &str| {
            let mut session = LocalSession::with_dataset_pixels_and_renderer(
                crate::session::DatasetPixels::default(),
                context.clone(),
            );
            session.open_local_omezarr(root.path()).unwrap();
            session.prepare_default_portable_image_layer().unwrap();
            for dataset in session.layer_scene.datasets.values_mut() {
                dataset.dataset_id = "source-authority".into();
                dataset.source_revision = epoch.into();
                dataset.cache_publication = super::super::CachePublicationProof::PinnedPublication;
            }
            session
        };
        let bytes: Arc<[u8]> = triangle_glb().into();
        let source = CountingSource {
            bytes: bytes.clone(),
            reads: Arc::new(AtomicUsize::new(0)),
            revision: "fixture".into(),
        };
        let annotation = Annotation::new(
            newvolim_scene::AnnotationId(1_u64 << 31),
            "mesh",
            AnnotationGeometry::MeshAsset(MeshAsset {
                path: "annotations/cell.glb".into(),
                content_sha256: format!("{:x}", Sha256::digest(&bytes)),
                physical_units_per_asset_unit: 1.,
                placement: newvolim_scene::RigidPlacement::IDENTITY,
                smooth_shading: true,
                two_sided: true,
                wireframe: false,
            }),
            [51, 230, 255],
        )
        .unwrap();
        let mut first = open("epoch1");
        first
            .set_registered_surfaces_from_source(vec![annotation.clone()], &source)
            .unwrap();
        let mut second = open("epoch1");
        let mut hidden = annotation.clone();
        hidden.visible = false;
        second
            .set_registered_surfaces_from_source(vec![hidden], &source)
            .unwrap();
        assert_eq!(
            source.reads.load(AtomicOrdering::Relaxed),
            1,
            "new scope avoids GLB decode"
        );
        assert!(Arc::ptr_eq(
            first.portable_world_mesh().unwrap().vertices(),
            second.portable_world_mesh().unwrap().vertices()
        ));
        assert!(Arc::ptr_eq(
            first.annotation_scene.mesh_pick.as_ref().unwrap(),
            second.annotation_scene.mesh_pick.as_ref().unwrap()
        ));
        let ray = newvolim_render::PickRay::new([0.2, 0.2, -1.], [0., 0., 1.]).unwrap();
        assert!(first.pick_world_mesh_candidates(ray).unwrap().len() == 1);
        assert!(
            second.pick_world_mesh_candidates(ray).unwrap().is_empty(),
            "styles never leak"
        );
        let mut third = open("epoch2");
        third
            .set_registered_surfaces_from_source(vec![annotation.clone()], &source)
            .unwrap();
        assert_eq!(
            source.reads.load(AtomicOrdering::Relaxed),
            2,
            "source epoch invalidates reuse"
        );
        let mut altered = annotation;
        if let AnnotationGeometry::MeshAsset(ref mut asset) = altered.geometry {
            asset.physical_units_per_asset_unit = 2.;
        }
        let key1 = shared_mesh_key(&first, first.annotations(), &source).unwrap();
        let mut replaced_source = source.clone();
        replaced_source.revision = "replaced-asset".into();
        assert_ne!(
            key1,
            shared_mesh_key(&first, first.annotations(), &replaced_source).unwrap(),
            "asset revision invalidates reuse even with the same declared SHA"
        );
        let key2 = shared_mesh_key(&first, &[altered], &source).unwrap();
        assert_ne!(
            key1, key2,
            "calibration/descriptor changes invalidate reuse"
        );
        let mut cache = context.mesh_resources.lock().unwrap();
        let resource = cache.get(&key1.unwrap()).unwrap();
        let size = resource.pick.resident_bytes();
        cache.max_bytes = size * 2;
        for n in 3..9 {
            cache.insert([n; 32], resource.clone());
        }
        assert!(
            cache.bytes <= size * 2 && cache.entries.len() <= 2,
            "bounded strong retention"
        );
        assert!(cache.get(&[3; 32]).is_none());
    }

    #[test]
    fn multipart_surface_has_one_style_identity_and_atomic_asset_updates() {
        let root=tempfile::tempdir().unwrap();
        crate::session::write_placement_test_store(root.path(),1,1,[1.;3]);
        let mut session=LocalSession::default();session.open_local_omezarr(root.path()).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let bytes:Arc<[u8]>=triangle_glb().into();
        let source=CountingSource {bytes:bytes.clone(),reads:Arc::new(AtomicUsize::new(0)),revision:"multipart".into()};
        let first=MeshAsset {path:"annotations/cell.glb".into(),content_sha256:format!("{:x}",Sha256::digest(&bytes)),physical_units_per_asset_unit:1.,placement:newvolim_scene::RigidPlacement::IDENTITY,smooth_shading:true,two_sided:true,wireframe:false};
        let mut second=first.clone();second.placement.translation_xyz=[0.,0.,0.5];
        let annotation=Annotation::new(newvolim_scene::AnnotationId(1u64<<31),"whole specimen",AnnotationGeometry::MeshAssets(vec![first,second]),[100,150,200]).unwrap();
        session.set_registered_surfaces_from_source(vec![annotation.clone()],&source).unwrap();
        let packet=session.portable_world_mesh().unwrap();assert_eq!(packet.face_count(),2);assert_eq!(packet.styles().len(),4);
        assert!(packet.faces().chunks_exact(4).all(|face|face[3]==0));
        let vertices=packet.vertices().clone();
        let ray=newvolim_render::PickRay::new([0.2,0.2,-1.],[0.,0.,1.]).unwrap();
        let hits=session.pick_world_mesh_candidates(ray).unwrap();assert_eq!(hits.len(),1);assert_eq!(hits[0].annotation_id,annotation.id);
        let mut hidden=annotation.clone();hidden.visible=false;
        session.set_registered_surfaces_from_source(vec![hidden],&source).unwrap();
        assert_eq!(source.reads.load(AtomicOrdering::Relaxed),2,"style changes do not decode either part again");
        assert!(Arc::ptr_eq(&vertices,session.portable_world_mesh().unwrap().vertices()));
        assert!(session.pick_world_mesh_candidates(ray).unwrap().is_empty());
        let pick=session.annotation_scene.mesh_pick.as_ref().unwrap().clone();
        let mut state=newvolim_scene::mesh_layer_state(&annotation).unwrap();
        state.visible=true;state.opacity=0.7;state.mesh_style.as_mut().unwrap().wireframe=true;
        session.apply_mesh_layer_states(&[state.clone()]).unwrap();
        assert!(Arc::ptr_eq(&pick,session.annotation_scene.mesh_pick.as_ref().unwrap()));
        assert!(Arc::ptr_eq(&vertices,session.portable_world_mesh().unwrap().vertices()));
        assert_eq!(session.pick_world_mesh_candidates(ray).unwrap().len(),1);
        assert!(session.annotations()[0].geometry.mesh_assets().iter().all(|a|a.wireframe));
        state.visible=false;session.apply_mesh_layer_states(&[state]).unwrap();
        assert!(session.pick_world_mesh_candidates(ray).unwrap().is_empty(),"saved visibility governs picks");
        assert_eq!(source.reads.load(AtomicOrdering::Relaxed),2,"scene changes do not reread GLB");
        let before=session.annotations().to_vec();let mut corrupt=annotation;
        corrupt.geometry.mesh_assets_mut()[1].content_sha256="0".repeat(64);
        assert!(session.set_registered_surfaces_from_source(vec![corrupt],&source).is_err());
        assert_eq!(session.annotations(),before,"no partial import on second-part failure");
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
            revision: "fixture".into(),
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
