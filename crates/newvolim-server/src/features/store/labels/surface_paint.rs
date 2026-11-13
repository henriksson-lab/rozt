//! Dense visible-surface edits reuse the same CAS sidecar and whole-drag history as 2D.
use super::*;
use crate::features::FeatureMutationError as Error;
use newvolim_protocol::{LabelSurfacePaintRequest, LabelSurfacePaintTarget};
use std::collections::{BTreeMap, BTreeSet};

impl SegmentMapFeatures {
    pub(crate) fn surface_label_shape(
        &self,
        root: &Path,
        name: &str,
        expected: u64,
        time: u32,
    ) -> Result<[u32; 3], Error> {
        let label = self.label_layer(root, name)?;
        if label.segment_map.is_some() || label.region_graph.is_some() {
            return Err("Surface painting requires a dense label layer; create a surface annotation layer for fragments".into());
        }
        if time >= label.timepoints {
            return Err("timepoint is outside label".into());
        }
        let current = self
            .context
            .labels
            .dense_edits
            .revision(self.context.state_dataset_dir(root), &label)?;
        if current != expected {
            return Err(Error::revision_conflict(expected, current));
        }
        Ok(label.levels[0])
    }
    /// Refuse mismatched physical grids instead of guessing scale/origin from equal dimensions.
    pub(crate) fn validate_surface_grid(
        &self,
        root: &Path,
        name: &str,
        image_root: &Path,
    ) -> Result<(), Error> {
        let label = self.label_layer(root, name)?;
        let image = newvolim_io::read_dataset_metadata(image_root).map_err(|e| e.to_string())?;
        let labels = newvolim_io::read_dataset_metadata(&label.root).map_err(|e| e.to_string())?;
        let a = image
            .multiscales
            .first()
            .ok_or("image has no coordinate system")?;
        let b = labels
            .multiscales
            .first()
            .ok_or("label has no coordinate system")?;
        let ta = newvolim_io::level_transform(a, 0).map_err(|e| e.to_string())?;
        let tb = newvolim_io::level_transform(b, 0).map_err(|e| e.to_string())?;
        let mut aa = [0usize; 3];
        let mut bb = [0usize; 3];
        for (d, name) in ["x", "y", "z"].into_iter().enumerate() {
            aa[d] = a
                .axes
                .iter()
                .position(|x| x.name.eq_ignore_ascii_case(name))
                .ok_or("image lacks spatial axis")?;
            bb[d] = b
                .axes
                .iter()
                .position(|x| x.name.eq_ignore_ascii_case(name))
                .ok_or("label lacks spatial axis")?;
            if a.axes[aa[d]].unit != b.axes[bb[d]].unit {
                return Err(
                    "image and label spatial units differ; create an aligned annotation layer"
                        .into(),
                );
            }
        }
        for axis in 0..4 {
            let mut x = vec![0.; a.axes.len()];
            let mut y = vec![0.; b.axes.len()];
            if axis < 3 {
                x[aa[axis]] = 1.;
                y[bb[axis]] = 1.;
            }
            let ax = ta.apply(&x).map_err(|e| e.to_string())?;
            let by = tb.apply(&y).map_err(|e| e.to_string())?;
            for d in 0..3 {
                if (ax[aa[d]] - by[bb[d]]).abs() > 1e-8 * (1. + ax[aa[d]].abs()) {
                    return Err(
                        "image and label grids are not aligned; create an aligned annotation layer"
                            .into(),
                    );
                }
            }
        }
        Ok(())
    }
    pub(crate) fn paint_surface_voxels(
        &self,
        root: &Path,
        name: &str,
        request: LabelSurfacePaintRequest,
        voxels: Vec<[u32; 3]>,
        sample: [u32; 3],
    ) -> Result<LabelPaintResponse, Error> {
        let label = self.label_layer(root, name)?;
        self.surface_label_shape(root, name, request.expected_revision, request.timepoint)?;
        if voxels.is_empty() || voxels.len() > 500_000 {
            return Err("surface stroke has no writable voxels or exceeds 500000-voxel limit; zoom in or use a smaller brush".into());
        }
        let shape = label.levels[0];
        if sample.iter().enumerate().any(|(d, &q)| q >= shape[d]) {
            return Err("surface sample lies outside label".into());
        }
        let base_sample =
            Self::fragment_at(&label, [sample[2], sample[1], sample[0]], request.timepoint)?;
        let sampled = self.context.labels.dense_edits.value(
            self.context.state_dataset_dir(root),
            &label,
            request.timepoint,
            sample,
            base_sample,
        )?;
        let target = match &request.target {
            LabelSurfacePaintTarget::PickAtStart => sampled,
            LabelSurfacePaintTarget::Background => 0,
            LabelSurfacePaintTarget::Entity { entity } => {
                let metadata = label
                    .identity_graph
                    .as_ref()
                    .ok_or("label has no identity domain")?
                    .metadata();
                self.resolve_paint_entity(
                    root,
                    &label,
                    &entity_to_engine(entity.clone()),
                    &metadata.stored_domain,
                    request.timepoint,
                )?
            }
            LabelSurfacePaintTarget::NewObject => {
                let authored = self
                    .context
                    .state_dataset_dir(root)
                    .is_some_and(|dir| label.root.starts_with(dir.join("authored-labels")));
                let minimum = if authored {
                    1
                } else {
                    let dtype = newvolim_io::read_array_info(&label.root, &label.paths[0])
                        .map_err(|e| e.to_string())?
                        .dtype;
                    match dtype.as_str() {
                        "uint8"|"u8"|"|u1"|"<u1"|">u1"=>256,
                        "uint16"|"u16"|"<u2"|">u2"=>65536,
                        "uint32"|"u32"|"<u4"|">u4"=>u64::from(u32::MAX)+1,
                        _=>return Err("New objects on this source datatype require a new surface annotation layer".into()),
                    }
                };
                self.context.labels.dense_edits.fresh_id(
                    self.context.state_dataset_dir(root),
                    &label,
                    request.expected_revision,
                    minimum,
                )?
            }
        };
        let points = voxels.into_iter().collect::<BTreeSet<_>>();
        let mut groups: BTreeMap<(u32, u32, u32), Vec<[u32; 3]>> = BTreeMap::new();
        for &p in &points {
            if (0..3).any(|d| p[d] >= shape[d]) {
                return Err("surface voxel outside label".into());
            }
            groups
                .entry((p[2], p[1] / 256, p[0] / 256))
                .or_default()
                .push(p);
        }
        let mut edits = Vec::new();
        for ((z, ty, tx), ps) in groups {
            let min = [tx * 256, ty * 256];
            let size = [256.min(shape[0] - min[0]), 256.min(shape[1] - min[1])];
            let (base, width, _) = super::super::super::super::discovery::read_label_region(
                &label,
                0,
                min[0],
                min[1],
                size[0],
                size[1],
                z,
                request.timepoint,
            )?;
            let mut current = base.clone();
            self.context.labels.dense_edits.apply_plane(
                self.context.state_dataset_dir(root),
                &label,
                OrthogonalPlane::Xy,
                0,
                min,
                size,
                z,
                request.timepoint,
                &mut current,
            )?;
            for p in ps {
                let i = (p[1] - min[1]) as usize * width as usize + (p[0] - min[0]) as usize;
                let old = current[i];
                if old == target
                    || (request.conflict_policy == LabelPaintConflictPolicy::PreserveExisting
                        && target != 0
                        && old != 0
                        && old != target)
                {
                    continue;
                }
                edits.push((request.timepoint, p, base[i], target));
            }
        }
        let (revision, changed) = self.context.labels.dense_edits.commit(
            self.context.state_dataset_dir(root),
            &label,
            request.expected_revision,
            &edits,
        )?;
        let min = std::array::from_fn(|d| points.iter().map(|p| p[d]).min().unwrap());
        let max = std::array::from_fn(|d| points.iter().map(|p| p[d] + 1).max().unwrap());
        let dirty_tiles = points
            .iter()
            .map(|p| [p[0] / 256, p[1] / 256])
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        Ok(LabelPaintResponse {
            revision,
            target_id: target,
            changed: changed as u64,
            dirty_min_xyz: min,
            dirty_max_xyz: max,
            dirty_tiles,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::store::FeatureStore;
    fn fixture() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let attrs = r#"{"multiscales":[{"axes":[{"name":"z","type":"space","unit":"micrometer"},{"name":"y","type":"space","unit":"micrometer"},{"name":"x","type":"space","unit":"micrometer"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[1,1,1]}]}]}]}"#;
        for dir in [root.path().to_owned(), root.path().join("labels/dense")] {
            std::fs::create_dir_all(dir.join("0")).unwrap();
            std::fs::write(dir.join(".zgroup"), r#"{"zarr_format":2}"#).unwrap();
            std::fs::write(dir.join(".zattrs"), attrs).unwrap();
            std::fs::write(dir.join("0/.zarray"),r#"{"zarr_format":2,"shape":[3,3,3],"chunks":[3,3,3],"dtype":"|u1","compressor":null,"fill_value":0,"order":"C","filters":null}"#).unwrap();
            std::fs::write(dir.join("0/0.0.0"), [0u8; 27]).unwrap();
        }
        root
    }
    fn request(rev: u64, target: LabelSurfacePaintTarget) -> LabelSurfacePaintRequest {
        LabelSurfacePaintRequest {
            expected_revision: rev,
            timepoint: 0,
            target,
            view: newvolim_protocol::LandmarkSurfacePickRequest {
                request_id: "test".into(),
                width: 4,
                height: 4,
                pixel: [0, 0],
                orientation: [0., 0., 0., 1.],
                zoom: 1.,
                focus_xyz: None,
                targets: vec![newvolim_protocol::LandmarkSurfaceTarget {
                    layer_id: 0,
                    channel: 0,
                    isosurface_value: 0.5,
                }],
            },
            recipe: None,
            depth_scale: 1.,
            diameter_pixels: 2.,
            points: vec![[0.5, 0.5]],
            conflict_policy: LabelPaintConflictPolicy::Overwrite,
        }
    }
    #[test]
    fn surface_drag_is_one_persistent_undo_step_and_new_ids_never_reuse_history() {
        let root = fixture();
        let state = tempfile::tempdir().unwrap();
        let source = std::fs::read(root.path().join("labels/dense/0/0.0.0")).unwrap();
        let features = FeatureStore::with_state_root(Some(state.path().to_owned()));
        let paint = features.segment_maps();
        let r = paint
            .paint_surface_voxels(
                root.path(),
                "dense",
                request(0, LabelSurfacePaintTarget::NewObject),
                vec![[1, 1, 1], [1, 2, 1]],
                [1, 1, 1],
            )
            .unwrap();
        assert_eq!((r.revision, r.changed, r.target_id), (1, 2, 256));
        assert_eq!(
            features
                .labels()
                .inspect_label(root.path(), "dense", 1, 1, 1)
                .unwrap()
                .id,
            256
        );
        let undo = paint
            .undo_segment_map(
                root.path(),
                "dense",
                SegmentUndoRequest {
                    expected_revision: 1,
                },
                None,
            )
            .unwrap();
        assert_eq!(undo.status.revision, 2);
        assert_eq!(
            features
                .labels()
                .inspect_label(root.path(), "dense", 1, 1, 1)
                .unwrap()
                .id,
            0
        );
        let r = paint
            .paint_surface_voxels(
                root.path(),
                "dense",
                request(2, LabelSurfacePaintTarget::NewObject),
                vec![[2, 1, 1]],
                [2, 1, 1],
            )
            .unwrap();
        assert_eq!((r.revision, r.target_id), (3, 257));
        assert!(paint
            .paint_surface_voxels(
                root.path(),
                "dense",
                request(0, LabelSurfacePaintTarget::Background),
                vec![[2, 1, 1]],
                [2, 1, 1]
            )
            .is_err());
        let fresh = FeatureStore::with_state_root(Some(state.path().to_owned()));
        assert_eq!(
            fresh
                .labels()
                .inspect_label(root.path(), "dense", 2, 1, 1)
                .unwrap()
                .id,
            257
        );
        assert_eq!(
            std::fs::read(root.path().join("labels/dense/0/0.0.0")).unwrap(),
            source,
            "source volume remains immutable"
        );
    }
    #[test]
    fn surface_grid_rejects_equal_shape_with_wrong_physical_origin() {
        let root = fixture();
        let state = tempfile::tempdir().unwrap();
        let features = FeatureStore::with_state_root(Some(state.path().to_owned()));
        features
            .segment_maps()
            .validate_surface_grid(root.path(), "dense", root.path())
            .unwrap();
        let p = root.path().join("labels/dense/.zattrs");
        let mut metadata: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
        metadata["multiscales"][0]["datasets"][0]["coordinateTransformations"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({"type":"translation","translation":[0.,0.,1.]}));
        std::fs::write(p, metadata.to_string()).unwrap();
        assert!(features
            .segment_maps()
            .validate_surface_grid(root.path(), "dense", root.path())
            .is_err());
    }
}
