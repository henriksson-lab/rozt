use super::super::{
    annotation_overlay, level_transform, portable_axis_aligned_transform, Annotation,
    AnnotationGeometry, AnnotationId, AnnotationOverlay, Arc, AtomicU64, HashMap, HashSet,
    LocalSession, Ordering, OverlayPrimitive, OverlayStyle, QuPathAnnotation, QuPathGeometry,
    SessionError,
};

impl LocalSession {
    pub fn annotation_voxel_points(
        &self,
        annotation: &Annotation,
    ) -> Result<Vec<[u64; 3]>, SessionError> {
        self.annotation_scene
            .annotation_voxel_points(&self.dataset_source, annotation)
    }

    pub fn remove_annotation(&mut self, id: AnnotationId) -> Result<Annotation, SessionError> {
        let removed = self.annotation_scene.remove_annotation(id)?;
        self.refresh_annotation_overlays();
        Ok(removed)
    }

    pub fn export_annotations(
        &self,
        path: impl AsRef<std::path::Path>,
    ) -> Result<(), SessionError> {
        self.annotation_scene
            .export_annotations(&self.dataset_source, path)
    }

    pub fn import_annotations(
        &mut self,
        path: impl AsRef<std::path::Path>,
    ) -> Result<(), SessionError> {
        self.annotation_scene
            .import_annotations(&self.dataset_source, path)?;
        self.refresh_annotation_overlays();
        Ok(())
    }

    pub fn merge_annotations(
        &mut self,
        path: impl AsRef<std::path::Path>,
    ) -> Result<(), SessionError> {
        self.annotation_scene
            .merge_annotations(&self.dataset_source, path)?;
        self.refresh_annotation_overlays();
        Ok(())
    }

    #[cfg(test)]
    pub fn add_point_annotation_physical(
        &mut self,
        label: impl Into<String>,
        physical: [f64; 3],
    ) -> Result<Annotation, SessionError> {
        let annotation = self
            .annotation_scene
            .add_point_annotation_physical(label, physical)?;
        self.refresh_annotation_overlays();
        Ok(annotation)
    }

    pub fn add_point_annotation(
        &mut self,
        label: impl Into<String>,
        voxel_xyz: [u64; 3],
    ) -> Result<Annotation, SessionError> {
        let annotation =
            self.annotation_scene
                .add_point_annotation(&self.dataset_source, label, voxel_xyz)?;
        self.refresh_annotation_overlays();
        Ok(annotation)
    }

    pub fn add_polygon_annotation(
        &mut self,
        label: impl Into<String>,
        voxel_points: impl IntoIterator<Item = [u64; 3]>,
    ) -> Result<Annotation, SessionError> {
        let annotation = self.annotation_scene.add_polygon_annotation(
            &self.dataset_source,
            label,
            voxel_points,
        )?;
        self.refresh_annotation_overlays();
        Ok(annotation)
    }

    pub fn add_rectangle_annotation(
        &mut self,
        label: impl Into<String>,
        first: [u64; 3],
        opposite: [u64; 3],
    ) -> Result<Annotation, SessionError> {
        let annotation = self.annotation_scene.add_rectangle_annotation(
            &self.dataset_source,
            label,
            first,
            opposite,
        )?;
        self.refresh_annotation_overlays();
        Ok(annotation)
    }

    pub fn add_ellipse_annotation(
        &mut self,
        label: impl Into<String>,
        first: [u64; 3],
        opposite: [u64; 3],
    ) -> Result<Annotation, SessionError> {
        let annotation = self.annotation_scene.add_ellipse_annotation(
            &self.dataset_source,
            label,
            first,
            opposite,
        )?;
        self.refresh_annotation_overlays();
        Ok(annotation)
    }

    pub fn annotations(&self) -> &[Annotation] {
        self.annotation_scene.scene.annotations()
    }

    pub fn annotation_overlays(&self) -> &[AnnotationOverlay] {
        &self.annotation_scene.overlays
    }

    pub fn world_graph_annotations(&self) -> Option<&palace_frame::NativeWorldAnnotationPacket> {
        self.annotation_scene.native_world.as_ref()
    }

    /// Whether any annotation still needs camera-dependent CPU projection. Trace-graph points
    /// and segments live in `world_graph_annotations` and are projected/clipped by the GPU.
    pub fn has_projected_annotation_fallback(&self) -> bool {
        self.annotations()
            .iter()
            .any(|annotation| self.graph_volume_mode(annotation.id).is_none())
    }

    /// Copy a revision-keyed, already validated annotation binding without rebuilding geometry.
    /// Image layers and camera/display state remain owned by `self`; only the annotation lane and
    /// its derived immutable packets are shared.
    pub fn install_prepared_annotation_binding(&mut self, prepared: &LocalSession) {
        self.annotation_scene
            .scene
            .replace_annotations_shared(prepared.annotation_scene.scene.shared_annotations());
        self.annotation_scene.next_id = prepared.annotation_scene.next_id;
        self.annotation_scene.landmark_ids = prepared.annotation_scene.landmark_ids.clone();
        self.annotation_scene.graph_volume_modes =
            prepared.annotation_scene.graph_volume_modes.clone();
        self.annotation_scene.source_ids = prepared.annotation_scene.source_ids.clone();
        self.annotation_scene.instance_owners = prepared.annotation_scene.instance_owners.clone();
        self.annotation_scene.overlays = prepared.annotation_scene.overlays.clone();
        self.annotation_scene.native_world = prepared.annotation_scene.native_world.clone();
        self.annotation_scene.portable_world = prepared.annotation_scene.portable_world.clone();
    }

    pub(super) fn refresh_annotation_overlays(&mut self) {
        const STYLE: OverlayStyle = OverlayStyle {
            point_radius: 0.5,
            line_radius: 0.25,
        };
        self.annotation_scene.overlays = Arc::new(
            self.annotation_scene
                .scene
                .annotations()
                .iter()
                .map(|annotation| annotation_overlay(annotation, STYLE))
                .collect(),
        );
        self.annotation_scene.native_world = self.build_world_graph_annotations();
        self.annotation_scene.portable_world = self.build_portable_world_annotations();
    }

    /// Marker/mask compatibility path keeps their established before-annotation ordering.
    pub fn with_deferred_portable_annotations(&self) -> Self {
        let mut result = self.clone();
        result.annotation_scene.defer_portable_fusion = true;
        result
    }
    pub fn portable_annotation_fusion_enabled(&self) -> bool {
        !self.annotation_scene.defer_portable_fusion
    }

    pub fn with_prepared_scene_overlay(
        &self,
        packet: palace_core::gpu::scene_overlay::SceneOverlayPacket,
    ) -> Self {
        let mut result = self.clone();
        result.annotation_scene.prepared_overlay = Some(Arc::new(packet));
        result
    }
    pub fn prepared_scene_overlay(
        &self,
    ) -> Option<&palace_core::gpu::scene_overlay::SceneOverlayPacket> {
        self.annotation_scene.prepared_overlay.as_deref()
    }

    pub fn portable_world_annotations(
        &self,
    ) -> Option<&palace_core::gpu::world_annotation::WorldAnnotationPacket> {
        self.annotation_scene.portable_world.as_ref()
    }

    pub(super) fn build_portable_world_annotations(
        &self,
    ) -> Option<palace_core::gpu::world_annotation::WorldAnnotationPacket> {
        use palace_core::gpu::world_annotation::{
            WorldAnnotationPacket, LANDMARK_GLYPH, SHOW_THROUGH_VOLUME,
        };
        static NEXT_REVISION: AtomicU64 = AtomicU64::new(1);
        let calibration = self.portable_level_transform(0).ok()?;
        let spacing = self.portable_level_spacings().ok()?.into_iter().next()?;
        let physical = |position| {
            let [x, y, z] = calibration.world_to_voxel(position);
            [
                z as f32 * spacing[2],
                y as f32 * spacing[1],
                x as f32 * spacing[0],
            ]
        };
        let mut words = Vec::new();
        for (annotation, overlay) in self
            .annotations()
            .iter()
            .zip(self.annotation_scene.overlays.iter())
        {
            let id = u32::try_from(annotation.id.0.checked_add(1)?).ok()?;
            let show = self.graph_volume_mode(annotation.id) == Some(true)
                || annotation.label.starts_with("\0rozt-object:");
            for primitive in &overlay.primitives {
                let (kind, color, radius, a, b, c) = match *primitive {
                    OverlayPrimitive::Point {
                        center,
                        radius,
                        color_srgb,
                    } => (1, color_srgb, radius, center, center, center),
                    OverlayPrimitive::Segment {
                        start,
                        end,
                        radius,
                        color_srgb,
                    } => (2, color_srgb, radius, start, end, end),
                    OverlayPrimitive::Triangle {
                        vertices: [a, b, c],
                        color_srgb,
                    } => (3, color_srgb, 0., a, b, c),
                };
                let flags = kind
                    | if show { SHOW_THROUGH_VOLUME } else { 0 }
                    | if kind == 1 && self.is_landmark_annotation(annotation.id) {
                        LANDMARK_GLYPH
                    } else {
                        0
                    };
                let color = u32::from_be_bytes([
                    ((1. - annotation.opacity) * 255.).round() as u8,
                    color[0],
                    color[1],
                    color[2],
                ]);
                words.extend([flags, id, color, radius.to_bits()]);
                words.extend([a, b, c].into_iter().flat_map(physical).map(f32::to_bits));
            }
        }
        if words.is_empty() {
            return None;
        }
        WorldAnnotationPacket::new(NEXT_REVISION.fetch_add(1, Ordering::Relaxed), words.into()).ok()
    }

    pub(super) fn build_world_graph_annotations(
        &self,
    ) -> Option<palace_frame::NativeWorldAnnotationPacket> {
        static NEXT_CACHE_ID: AtomicU64 = AtomicU64::new(1);
        let spacing = self.portable_level_spacings().ok()?.into_iter().next()?;
        let spacing_zyx = [spacing[2], spacing[1], spacing[0]];
        let physical_zyx = |position: [f64; 3]| {
            let [x, y, z] = self.physical_point_voxel_xyz_f64(position).ok()?;
            Some([
                z as f32 * spacing_zyx[0],
                y as f32 * spacing_zyx[1],
                x as f32 * spacing_zyx[2],
            ])
        };
        let mut words = Vec::new();
        let mut count = 0_u32;
        for (annotation, overlay) in self
            .annotations()
            .iter()
            .zip(self.annotation_scene.overlays.iter())
        {
            let Some(show_through) = self.graph_volume_mode(annotation.id) else {
                continue;
            };
            let renderer_id = annotation
                .id
                .0
                .checked_add(1)
                .and_then(|id| u32::try_from(id).ok())?;
            let transparency = ((1.0 - annotation.opacity) * 255.0).round() as u8;
            for primitive in &overlay.primitives {
                let (kind, color, radius, a, b) = match *primitive {
                    OverlayPrimitive::Point {
                        center, color_srgb, ..
                    } => (1_u32, color_srgb, 1.5_f32, center, center),
                    OverlayPrimitive::Segment {
                        start,
                        end,
                        color_srgb,
                        ..
                    } => (2_u32, color_srgb, 1.0_f32, start, end),
                    // Typed trace graphs expand only to points and segments. Other physical
                    // annotations remain on the projected fallback path.
                    OverlayPrimitive::Triangle { .. } => continue,
                };
                let a = physical_zyx(a)?;
                let b = physical_zyx(b)?;
                let flags = kind | if show_through { 1_u32 << 31 } else { 0 };
                let color = u32::from_be_bytes([transparency, color[0], color[1], color[2]]);
                words.extend([
                    flags,
                    renderer_id,
                    color,
                    radius.to_bits(),
                    a[0].to_bits(),
                    a[1].to_bits(),
                    a[2].to_bits(),
                    b[0].to_bits(),
                    b[1].to_bits(),
                    b[2].to_bits(),
                    b[0].to_bits(),
                    b[1].to_bits(),
                    b[2].to_bits(),
                ]);
                count = count.checked_add(1)?;
            }
        }
        (count > 0).then(|| palace_frame::NativeWorldAnnotationPacket {
            cache_id: NEXT_CACHE_ID.fetch_add(1, Ordering::Relaxed),
            primitive_count: count,
            words: words.into(),
        })
    }

    /// Attach server-owned physical meshes in a reserved, JS-exact ID namespace.
    /// QuPath synchronization preserves these objects independently of its display copy.
    pub fn set_registered_surfaces(
        &mut self,
        annotations: Vec<Annotation>,
    ) -> Result<(), SessionError> {
        let mut next_annotations = self
            .annotation_scene
            .scene
            .annotations()
            .iter()
            .filter(|annotation| annotation.id.0 < (1_u64 << 31))
            .cloned()
            .collect::<Vec<_>>();
        next_annotations.reserve(annotations.len());
        for item in annotations {
            if item.id.0 < (1_u64 << 31)
                || item.id.0 >= ((1_u64 << 32) - 1)
                || !matches!(item.geometry, AnnotationGeometry::TriangleMesh { .. })
            {
                return Err(SessionError::Annotation(
                    "invalid registered surface ID/geometry".into(),
                ));
            }
            item.geometry
                .validate()
                .map_err(|e| SessionError::Annotation(e.to_string()))?;
            next_annotations.push(item);
        }
        self.annotation_scene
            .scene
            .replace_annotations(next_annotations)
            .map_err(|e| SessionError::Annotation(e.to_string()))?;
        self.refresh_annotation_overlays();
        Ok(())
    }

    /// Project QuPath's level-zero XY annotations into this session's physical scene. The
    /// browser editor keeps QuPath GeoJSON as the authority; the scene is the 3D display copy.
    pub fn set_qupath_annotations(
        &mut self,
        items: &[QuPathAnnotation],
    ) -> Result<(), SessionError> {
        let mut next_annotations = self
            .annotation_scene
            .scene
            .annotations()
            .iter()
            .filter(|annotation| annotation.id.0 >= (1_u64 << 31))
            .cloned()
            .collect::<Vec<_>>();
        self.annotation_scene.landmark_ids = Arc::new(HashSet::new());
        self.annotation_scene.graph_volume_modes = Arc::new(HashMap::new());
        self.annotation_scene.source_ids = Arc::new(HashMap::new());
        self.annotation_scene.instance_owners = Arc::new(HashMap::new());
        let mut next_id = 0_u64;
        for item in items {
            if let Some(newvolim_protocol::AnnotationSemantic::Graph(graph)) = &item.semantic {
                let geometries = newvolim_scene::trace_graph::physical_geometry(graph, |p| {
                    self.voxel_point_physical_f64(p).map_err(|e| e.to_string())
                })
                .map_err(SessionError::Annotation)?;
                for geometry in geometries {
                    if next_id >= (1_u64 << 31) {
                        return Err(SessionError::Annotation(
                            "trace display ID namespace exhausted".into(),
                        ));
                    }
                    let id = AnnotationId(next_id);
                    let converted = Annotation::new(
                        id,
                        item.display_name(),
                        geometry,
                        item.effective_color().unwrap_or([51, 230, 255]),
                    )
                    .map_err(|e| SessionError::Annotation(e.to_string()))?;
                    next_annotations.push(converted);
                    Arc::make_mut(&mut self.annotation_scene.source_ids).insert(id, item.id);
                    Arc::make_mut(&mut self.annotation_scene.graph_volume_modes)
                        .insert(id, graph.show_through_volume);
                    next_id += 1;
                }
                continue;
            }
            if let Some(newvolim_protocol::AnnotationSemantic::Landmark(landmark)) = &item.semantic
            {
                if !landmark.enabled {
                    continue;
                }
                let xyz = match landmark.position {
                    newvolim_protocol::LandmarkPosition::D2 { coordinates } => {
                        [coordinates[0], coordinates[1], 0.0]
                    }
                    newvolim_protocol::LandmarkPosition::D3 { coordinates } => coordinates,
                };
                let physical = match landmark.coordinate_system.space {
                    newvolim_protocol::LandmarkCoordinateSpace::LevelZeroVoxelCenter => {
                        self.voxel_point_physical_f64(xyz)?
                    }
                    newvolim_protocol::LandmarkCoordinateSpace::Physical => xyz,
                };
                let converted = Annotation::new(
                    AnnotationId(next_id),
                    item.display_name(),
                    AnnotationGeometry::Point(physical),
                    item.effective_color().unwrap_or([51, 230, 255]),
                )
                .map_err(|error| SessionError::Annotation(error.to_string()))?;
                next_annotations.push(converted);
                Arc::make_mut(&mut self.annotation_scene.source_ids)
                    .insert(AnnotationId(next_id), item.id);
                Arc::make_mut(&mut self.annotation_scene.landmark_ids)
                    .insert(AnnotationId(next_id));
                next_id = next_id
                    .checked_add(1)
                    .ok_or_else(|| SessionError::Annotation("annotation IDs exhausted".into()))?;
                continue;
            }
            let frame = item.orthogonal_plane.frame();
            let cut_axis = frame.cut.index();
            let shape_cut = self
                .dataset_source
                .voxel_shape_xyz()
                .map(|shape| shape[cut_axis])
                .unwrap_or(0);
            if item.plane.z < 0 || item.plane.z as u64 >= shape_cut {
                continue;
            }
            let cut = item.plane.z as f64 + 0.5;
            let end_plane = (item.plane.z as u64 + item.z_extent as u64).min(shape_cut - 1);
            let end_cut = end_plane as f64 + 0.5;
            for geometry in std::iter::once(&item.geometry).chain(item.nucleus.iter()) {
                let mut display = self.qupath_scene_geometry(geometry, frame, cut)?;
                if end_cut > cut {
                    display.extend(self.qupath_scene_geometry(geometry, frame, end_cut)?);
                    display.extend(self.qupath_span_connectors(geometry, frame, cut, end_cut)?);
                }
                for geometry in display {
                    Arc::make_mut(&mut self.annotation_scene.source_ids)
                        .insert(AnnotationId(next_id), item.id);
                    if next_id >= (1_u64 << 31) {
                        return Err(SessionError::Annotation(
                            "QuPath display ID namespace exhausted".into(),
                        ));
                    }
                    let converted = Annotation::new(
                        AnnotationId(next_id),
                        item.display_name(),
                        geometry,
                        item.effective_color().unwrap_or([51, 230, 255]),
                    )
                    .map_err(|error| SessionError::Annotation(error.to_string()))?;
                    next_annotations.push(converted);
                    next_id = next_id.checked_add(1).ok_or_else(|| {
                        SessionError::Annotation("annotation IDs exhausted".into())
                    })?;
                }
            }
        }
        self.annotation_scene
            .scene
            .replace_annotations(next_annotations)
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        self.refresh_annotation_overlays();
        self.annotation_scene.next_id = next_id;
        Ok(())
    }

    pub fn source_annotation_id(&self, id: AnnotationId) -> Option<u64> {
        self.annotation_scene.source_ids.get(&id).copied()
    }

    pub fn instance_annotation_owners(
        &self,
    ) -> &HashMap<AnnotationId, newvolim_protocol::ImageAnnotationOwner> {
        &self.annotation_scene.instance_owners
    }

    /// Replace only ephemeral source-annotation display records. Registered physical
    /// surfaces have a separate namespace and remain intact. Source stores are never edited.
    pub fn set_instance_annotation_display(
        &mut self,
        items: Vec<(
            Annotation,
            bool,
            Option<bool>,
            newvolim_protocol::ImageAnnotationOwner,
        )>,
    ) -> Result<(), SessionError> {
        let mut next_annotations = self
            .annotation_scene
            .scene
            .annotations()
            .iter()
            .filter(|annotation| annotation.id.0 >= (1_u64 << 31))
            .cloned()
            .collect::<Vec<_>>();
        next_annotations.reserve(items.len());
        let mut landmarks = HashSet::new();
        let mut graph_modes = HashMap::new();
        let mut sources = HashMap::new();
        let mut owners = HashMap::new();
        for (index, (mut annotation, is_landmark, show_through_volume, owner)) in
            items.into_iter().enumerate()
        {
            if index as u64 >= (1u64 << 31) {
                return Err(SessionError::Annotation(
                    "instance annotation namespace exhausted".into(),
                ));
            }
            let id = AnnotationId(index as u64);
            annotation.id = id;
            annotation
                .geometry
                .validate()
                .map_err(|e| SessionError::Annotation(e.to_string()))?;
            sources.insert(id, owner.annotation_id);
            owners.insert(id, owner);
            if is_landmark {
                landmarks.insert(id);
            }
            if let Some(mode) = show_through_volume {
                graph_modes.insert(id, mode);
            }
            next_annotations.push(annotation);
        }
        self.annotation_scene
            .scene
            .replace_annotations(next_annotations)
            .map_err(|e| SessionError::Annotation(e.to_string()))?;
        self.annotation_scene.landmark_ids = Arc::new(landmarks);
        self.annotation_scene.graph_volume_modes = Arc::new(graph_modes);
        self.annotation_scene.source_ids = Arc::new(sources);
        self.annotation_scene.instance_owners = Arc::new(owners);
        self.refresh_annotation_overlays();
        Ok(())
    }

    /// Whether a renderer annotation was created from a typed landmark observation.
    pub fn has_embedded_graph_annotations(&self) -> bool {
        self.annotation_scene
            .graph_volume_modes
            .values()
            .any(|mode| !mode)
    }

    pub fn graph_volume_mode(&self, id: AnnotationId) -> Option<bool> {
        self.annotation_scene.graph_volume_modes.get(&id).copied()
    }

    pub fn is_landmark_annotation(&self, id: AnnotationId) -> bool {
        self.annotation_scene.landmark_ids.contains(&id)
    }

    /// A Z-spanning QuPath shape becomes two planar end caps and vertical edges in the 3D
    /// overlay. A long freehand path uses sampled vertical edges to keep the projected packet
    /// bounded independently of the number of Z slices it covers.
    pub(super) fn qupath_span_connectors(
        &self,
        geometry: &QuPathGeometry,
        frame: newvolim_protocol::PlaneFrame,
        cut0: f64,
        cut1: f64,
    ) -> Result<Vec<AnnotationGeometry>, SessionError> {
        let mut points = geometry.markers();
        for path in geometry.outlines() {
            let vertices = if path.len() > 1 && path.first() == path.last() {
                &path[..path.len() - 1]
            } else {
                &path[..]
            };
            if vertices.is_empty() {
                continue;
            }
            let stride = vertices.len().div_ceil(64);
            points.extend(vertices.iter().step_by(stride).copied());
        }
        points
            .into_iter()
            .map(|point| {
                Ok(AnnotationGeometry::Polyline(vec![
                    self.voxel_point_physical_f64(frame.plane_to_xyz(point, cut0))?,
                    self.voxel_point_physical_f64(frame.plane_to_xyz(point, cut1))?,
                ]))
            })
            .collect()
    }

    pub(super) fn qupath_scene_geometry(
        &self,
        geometry: &QuPathGeometry,
        frame: newvolim_protocol::PlaneFrame,
        cut: f64,
    ) -> Result<Vec<AnnotationGeometry>, SessionError> {
        let physical =
            |point: [f64; 2]| self.voxel_point_physical_f64(frame.plane_to_xyz(point, cut));
        let line = |points: &[[f64; 2]]| {
            points
                .iter()
                .copied()
                .map(physical)
                .collect::<Result<Vec<_>, _>>()
        };
        let mut out = Vec::new();
        match geometry {
            QuPathGeometry::Point(point) => out.push(AnnotationGeometry::Point(physical(*point)?)),
            QuPathGeometry::MultiPoint(points) => {
                for point in points {
                    out.push(AnnotationGeometry::Point(physical(*point)?));
                }
            }
            QuPathGeometry::LineString(points) => {
                if points.len() >= 2 {
                    out.push(AnnotationGeometry::Polyline(line(points)?));
                }
            }
            QuPathGeometry::MultiLineString(lines) => {
                for points in lines {
                    if points.len() >= 2 {
                        out.push(AnnotationGeometry::Polyline(line(points)?));
                    }
                }
            }
            QuPathGeometry::Polygon(rings) => {
                for (index, ring) in rings.iter().enumerate() {
                    if ring.len() >= 3 {
                        let points = line(ring)?;
                        out.push(if index == 0 {
                            AnnotationGeometry::Polygon(points)
                        } else {
                            AnnotationGeometry::Polyline(points)
                        });
                    }
                }
            }
            QuPathGeometry::MultiPolygon(polygons) => {
                for rings in polygons {
                    out.extend(self.qupath_scene_geometry(
                        &QuPathGeometry::Polygon(rings.clone()),
                        frame,
                        cut,
                    )?);
                }
            }
        }
        Ok(out)
    }

    /// Map a continuous level-zero XYZ voxel coordinate through the declared NGFF transform.
    pub fn voxel_point_physical_f64(&self, voxel_xyz: [f64; 3]) -> Result<[f64; 3], SessionError> {
        let metadata = self
            .dataset_source
            .metadata()
            .ok_or_else(|| SessionError::Annotation("open an OME-Zarr dataset first".into()))?;
        let multiscale = metadata
            .multiscales
            .first()
            .ok_or_else(|| SessionError::Annotation("dataset has no multiscale metadata".into()))?;
        let axis = |name: &str| {
            multiscale
                .axes
                .iter()
                .position(|axis| axis.name.eq_ignore_ascii_case(name))
        };
        let (x, y, z) = (
            axis("x")
                .ok_or_else(|| SessionError::Annotation("multiscale lacks an x axis".into()))?,
            axis("y")
                .ok_or_else(|| SessionError::Annotation("multiscale lacks a y axis".into()))?,
            axis("z"),
        );
        let mut point = vec![0.0; multiscale.axes.len()];
        point[x] = voxel_xyz[0];
        point[y] = voxel_xyz[1];
        if let Some(z) = z {
            point[z] = voxel_xyz[2];
        }
        let transformed = level_transform(multiscale, 0)
            .and_then(|transform| transform.apply(&point))
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        let physical_z = match z {
            Some(z) => transformed[z],
            None => {
                voxel_xyz[2]
                    * portable_axis_aligned_transform(multiscale, 0)
                        .map_err(|error| SessionError::Annotation(error.to_string()))?
                        .scale[2]
            }
        };
        Ok([transformed[x], transformed[y], physical_z])
    }
}
