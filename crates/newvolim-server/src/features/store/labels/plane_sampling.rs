//! The 2D raw-label wire contract is IMAGE-base slice + image-aligned tile grid.
//! Stored label indices remain native and are used only behind this boundary.
use newvolim_io::{read_array_info, read_dataset_metadata};
use newvolim_protocol::OrthogonalPlane;
use std::path::Path;

#[derive(Clone, Copy, Debug)]
pub(crate) struct ImageBaseSlice(pub u32);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LabelLevelSlice(pub u32);

#[derive(Clone, Debug)]
pub(super) struct CalibratedGrid {
    pub shape: [u32; 3],
    pub scale: [f64; 3],
    pub origin: [f64; 3],
    /// None means unspecified coordinate units; mixing unspecified and physical
    /// coordinates is rejected rather than guessing an annotation's calibration.
    pub meters_per_unit: [Option<f64>; 3],
}
impl CalibratedGrid {
    pub fn read(root: &Path, level: usize) -> Result<Self, String> {
        let metadata = read_dataset_metadata(root).map_err(|e| e.to_string())?;
        let multiscale = metadata
            .multiscales
            .first()
            .ok_or("missing multiscale calibration")?;
        let dataset = multiscale
            .datasets
            .get(level)
            .ok_or("missing label/image pyramid level")?;
        let info = read_array_info(root, &dataset.path).map_err(|e| e.to_string())?;
        let transform =
            newvolim_io::level_transform(multiscale, level).map_err(|e| e.to_string())?;
        let matrix = transform.matrix();
        let rank = multiscale.axes.len();
        let mut grid = Self {
            shape: [1; 3],
            scale: [1.; 3],
            origin: [0.; 3],
            meters_per_unit: [None; 3],
        };
        for (d, name) in ["x", "y", "z"].iter().enumerate() {
            if let Some(axis) = multiscale
                .axes
                .iter()
                .position(|a| a.name.eq_ignore_ascii_case(name))
            {
                if (0..rank).any(|other| other != axis && matrix[axis][other].abs() > 1e-12) {
                    return Err("axis-aligned label tiles cannot represent rotated/sheared NGFF calibration".into());
                }
                grid.shape[d] =
                    u32::try_from(*info.shape.get(axis).ok_or("axis outside array shape")?)
                        .map_err(|e| e.to_string())?;
                grid.scale[d] = matrix[axis][axis];
                grid.origin[d] = matrix[axis][rank];
                grid.meters_per_unit[d] = multiscale.axes[axis]
                    .unit
                    .as_deref()
                    .map(|unit| {
                        crate::features::table_metadata::length_unit_meters(unit)
                            .ok_or_else(|| format!("unsupported label/image spatial unit {unit}"))
                    })
                    .transpose()?;
            }
        }
        grid.validate()?;
        Ok(grid)
    }
    fn validate(&self) -> Result<(), String> {
        if self.shape.contains(&0)
            || (0..3).any(|d| {
                !self.scale[d].is_finite() || self.scale[d] == 0. || !self.origin[d].is_finite()
            })
        {
            return Err("degenerate label/image calibration".into());
        }
        Ok(())
    }
    fn map_index(&self, label: &Self, axis: usize, index: f64) -> Result<f64, String> {
        let (image_unit, label_unit) =
            match (self.meters_per_unit[axis], label.meters_per_unit[axis]) {
                (Some(a), Some(b)) => (a, b),
                (None, None) => (1., 1.),
                _ => return Err("label/image axes must declare compatible coordinate units".into()),
            };
        Ok(((self.origin[axis] + index * self.scale[axis]) * image_unit
            - label.origin[axis] * label_unit)
            / (label.scale[axis] * label_unit))
    }
}
fn nearest(index: f64, n: u32) -> Option<u32> {
    if !index.is_finite() || index < -0.5 || index >= n as f64 - 0.5 {
        None
    } else {
        Some((index + 0.5).floor().clamp(0., n as f64 - 1.) as u32)
    }
}

pub(super) struct SamplingPlan {
    pub cut: Option<LabelLevelSlice>,
    pub source_u: Vec<Option<u32>>,
    pub source_v: Vec<Option<u32>>,
    pub source_roi: Option<[u32; 4]>,
}
impl SamplingPlan {
    /// Output centers follow the existing UI's image-aligned grid with the
    /// selected level's dimensions. Only source sampling uses label calibration.
    pub fn new(
        image: &CalibratedGrid,
        label: &CalibratedGrid,
        plane: OrthogonalPlane,
        cut: ImageBaseSlice,
        start: [u32; 2],
        shape: [u32; 2],
    ) -> Result<Self, String> {
        image.validate()?;
        label.validate()?;
        let (u, v, c) = plane.axes();
        if shape.contains(&0) || shape[0] as u64 * shape[1] as u64 > 1024 * 1024 {
            return Err("bounded output label tile".into());
        }
        let selected_cut = if cut.0 < image.shape[c] {
            nearest(image.map_index(label, c, cut.0 as f64)?, label.shape[c]).map(LabelLevelSlice)
        } else {
            None
        };
        let axis = |a: usize, begin: u32, n: u32| -> Result<Vec<Option<u32>>, String> {
            (begin..begin.checked_add(n).ok_or("output label extent overflow")?)
                .map(|i| {
                    if i >= label.shape[a] {
                        return Err("output label tile exceeds image-aligned grid".into());
                    }
                    let image_index =
                        (i as f64 + 0.5) * image.shape[a] as f64 / label.shape[a] as f64 - 0.5;
                    Ok(nearest(
                        image.map_index(label, a, image_index)?,
                        label.shape[a],
                    ))
                })
                .collect()
        };
        let source_u = axis(u, start[0], shape[0])?;
        let source_v = axis(v, start[1], shape[1])?;
        let bounds = |values: &[Option<u32>]| -> Option<(u32, u32)> {
            Some((
                values.iter().flatten().copied().min()?,
                values.iter().flatten().copied().max()?,
            ))
        };
        let source_roi = match (selected_cut, bounds(&source_u), bounds(&source_v)) {
            (Some(_), Some((u0, u1)), Some((v0, v1))) => Some([u0, v0, u1 - u0 + 1, v1 - v0 + 1]),
            _ => None,
        };
        if source_roi.is_some_and(|r| r[2] as u64 * r[3] as u64 > 4 * 1024 * 1024) {
            return Err("physical label tile source ROI exceeds bounded read budget".into());
        }
        Ok(Self {
            cut: selected_cut,
            source_u,
            source_v,
            source_roi,
        })
    }
    pub fn sample(&self, source: &[u64]) -> Result<Vec<u64>, String> {
        let mut output = vec![0; self.source_u.len() * self.source_v.len()];
        let Some([x0, y0, width, height]) = self.source_roi else {
            return Ok(output);
        };
        if source.len() != width as usize * height as usize {
            return Err("label ROI read size does not match sampling plan".into());
        }
        for (v, y) in self.source_v.iter().enumerate() {
            for (u, x) in self.source_u.iter().enumerate() {
                if let (Some(x), Some(y)) = (x, y) {
                    output[v * self.source_u.len() + u] =
                        source[((y - y0) * width + (x - x0)) as usize];
                }
            }
        }
        Ok(output)
    }
}

/// Readers flatten source array order; normalize a bounded 2D ROI to V-row/U-column
/// before dense edits or display sampling. This also supports non-ZYX NGFF labels.
pub(super) fn plane_row_major(
    ids: Vec<u64>,
    axes: &[String],
    plane: OrthogonalPlane,
    width: u32,
    height: u32,
) -> Result<Vec<u64>, String> {
    let (u, v, _) = plane.axes();
    let names = ["x", "y", "z"];
    let u_index = axes.iter().position(|a| a == names[u]);
    let v_index = axes.iter().position(|a| a == names[v]);
    if u_index.zip(v_index).is_some_and(|(u, v)| u < v) {
        if ids.len() != width as usize * height as usize {
            return Err("label ROI axis layout size".into());
        }
        let mut output = vec![0; ids.len()];
        for y in 0..height as usize {
            for x in 0..width as usize {
                output[y * width as usize + x] = ids[x * height as usize + y];
            }
        }
        Ok(output)
    } else {
        Ok(ids)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn image() -> CalibratedGrid {
        CalibratedGrid {
            shape: [12, 10, 8],
            scale: [10., 20., 30.],
            origin: [105., -190., 315.],
            meters_per_unit: [Some(1e-6); 3],
        }
    }
    fn coarse() -> CalibratedGrid {
        CalibratedGrid {
            shape: [6, 5, 4],
            scale: [0.020, 0.040, 0.060],
            origin: [0.110, -0.180, 0.330],
            meters_per_unit: [Some(1e-3); 3],
        }
    }
    #[test]
    fn finer_image_cut_maps_physically_in_xy_xz_yz_with_units_and_origins() {
        for (plane, cut, want) in [
            (OrthogonalPlane::Xy, 3, 1),
            (OrthogonalPlane::Xz, 5, 2),
            (OrthogonalPlane::Yz, 7, 3),
        ] {
            let p = SamplingPlan::new(
                &image(),
                &coarse(),
                plane,
                ImageBaseSlice(cut),
                [0, 0],
                [2, 2],
            )
            .unwrap();
            assert_eq!(p.cut, Some(LabelLevelSlice(want)));
            assert_eq!(p.source_u, vec![Some(0), Some(1)]);
            assert_eq!(p.source_v, vec![Some(0), Some(1)]);
        }
    }
    #[test]
    fn selected_lod_origin_and_odd_extent_are_not_native_shape_ratios() {
        let image = CalibratedGrid {
            shape: [8, 8, 342],
            scale: [10.; 3],
            origin: [5.; 3],
            meters_per_unit: [Some(1e-6); 3],
        };
        let label = CalibratedGrid {
            shape: [2, 2, 86],
            scale: [40.; 3],
            origin: [20.; 3],
            meters_per_unit: [Some(1e-6); 3],
        };
        let xy = SamplingPlan::new(
            &image,
            &label,
            OrthogonalPlane::Xy,
            ImageBaseSlice(170),
            [0, 0],
            [2, 2],
        )
        .unwrap();
        assert_eq!(xy.cut, Some(LabelLevelSlice(42)));
        let xz = SamplingPlan::new(
            &image,
            &label,
            OrthogonalPlane::Xz,
            ImageBaseSlice(4),
            [0, 80],
            [2, 6],
        )
        .unwrap();
        assert_eq!(
            xz.source_v,
            vec![Some(80), Some(81), Some(82), Some(83), Some(84), Some(85)]
        );
        // Extra advertised coarse extent is not stretched to match physical image.
        assert!((image.map_index(&label, 2, 341.).unwrap() - 84.875).abs() < 1e-10);
    }
    #[test]
    fn translated_cropped_label_reads_bounded_roi_and_zero_fills_outside() {
        let image = CalibratedGrid {
            shape: [8; 3],
            scale: [1.; 3],
            origin: [10.; 3],
            meters_per_unit: [None; 3],
        };
        let label = CalibratedGrid {
            shape: [8; 3],
            scale: [1.; 3],
            origin: [12.; 3],
            meters_per_unit: [None; 3],
        };
        let p = SamplingPlan::new(
            &image,
            &label,
            OrthogonalPlane::Xy,
            ImageBaseSlice(4),
            [0, 0],
            [4, 4],
        )
        .unwrap();
        assert_eq!(p.cut, Some(LabelLevelSlice(2)));
        assert_eq!(p.source_roi, Some([0, 0, 2, 2]));
        assert_eq!(
            p.sample(&[11, 12, 21, 22]).unwrap(),
            vec![0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 11, 12, 0, 0, 21, 22]
        );
        let absent = SamplingPlan::new(
            &image,
            &label,
            OrthogonalPlane::Xy,
            ImageBaseSlice(0),
            [0, 0],
            [4, 4],
        )
        .unwrap();
        assert!(absent.source_roi.is_none());
        assert_eq!(absent.sample(&[]).unwrap(), vec![0; 16]);
    }
    #[test]
    fn reversed_label_axes_are_sampled_without_reflecting_the_image_grid() {
        let image = CalibratedGrid {
            shape: [4; 3],
            scale: [1.; 3],
            origin: [0.; 3],
            meters_per_unit: [None; 3],
        };
        let label = CalibratedGrid {
            shape: [4; 3],
            scale: [-1., 1., 1.],
            origin: [3., 0., 0.],
            meters_per_unit: [None; 3],
        };
        let p = SamplingPlan::new(
            &image,
            &label,
            OrthogonalPlane::Xy,
            ImageBaseSlice(0),
            [0, 0],
            [4, 1],
        )
        .unwrap();
        assert_eq!(p.sample(&[1, 2, 3, 4]).unwrap(), vec![4, 3, 2, 1]);
    }
    #[test]
    fn raw_image_aligned_tiles_respect_real_ngff_frames_in_every_plane() {
        use crate::features::store::FeatureStore;
        use serde_json::json;
        use std::fs;
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("0")).unwrap();
        fs::write(root.path().join(".zattrs"),json!({"multiscales":[{"axes":[
            {"name":"z","type":"space","unit":"micrometer"},{"name":"y","type":"space","unit":"micrometer"},{"name":"x","type":"space","unit":"micrometer"}],
            "datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[30.,20.,10.]},{"type":"translation","translation":[315.,-190.,105.]}]}]}]}).to_string()).unwrap();
        fs::write(root.path().join("0/.zarray"),json!({"zarr_format":2,"shape":[8,10,12],"chunks":[8,10,12],"dtype":"<u2","compressor":null,"fill_value":0,"order":"C","filters":null}).to_string()).unwrap();
        for axes in [["z", "y", "x"], ["x", "y", "z"]] {
            let name = axes.join("");
            let label = root.path().join("labels").join(&name);
            fs::create_dir_all(label.join("0")).unwrap();
            let indices = axes.map(|a| ["x", "y", "z"].iter().position(|&v| v == a).unwrap());
            let shape = indices.map(|d| [6, 5, 4][d]);
            fs::write(label.join(".zattrs"),json!({"multiscales":[{"axes":axes.map(|a|json!({"name":a,"type":"space","unit":"millimeter"})),
                "datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":indices.map(|d|[0.02,0.04,0.06][d])},{"type":"translation","translation":indices.map(|d|[0.110,-0.180,0.330][d])}]}]}]}).to_string()).unwrap();
            fs::write(label.join("0/.zarray"),json!({"zarr_format":2,"shape":shape,"chunks":shape,"dtype":"<u8","compressor":null,"fill_value":0,"order":"C","filters":null}).to_string()).unwrap();
            let mut bytes = vec![];
            for a in 0..shape[0] {
                for b in 0..shape[1] {
                    for c in 0..shape[2] {
                        let mut xyz = [0u64; 3];
                        for (i, v) in [a, b, c].into_iter().enumerate() {
                            xyz[indices[i]] = v;
                        }
                        bytes.extend_from_slice(
                            &(xyz[0] + 10 * xyz[1] + 100 * xyz[2]).to_le_bytes(),
                        );
                    }
                }
            }
            fs::write(label.join("0/0.0.0"), bytes).unwrap();
            let store = FeatureStore::default();
            for (plane, cut, w, h) in [
                (OrthogonalPlane::Xy, 3, 6, 5),
                (OrthogonalPlane::Xz, 5, 6, 4),
                (OrthogonalPlane::Yz, 7, 5, 4),
            ] {
                let tile = store
                    .labels()
                    .image_aligned_label_plane_id_tile_at(
                        root.path(),
                        root.path(),
                        &name,
                        plane,
                        0,
                        ImageBaseSlice(cut),
                        0,
                        0,
                        512,
                        0,
                        None,
                    )
                    .unwrap();
                assert_eq!((tile.texture_width, tile.texture_height), (w, h));
                let mut expected = vec![];
                for v in 0..h {
                    for u in 0..w {
                        expected.push(match plane {
                            OrthogonalPlane::Xy => 100 + 10 * v as u64 + u as u64,
                            OrthogonalPlane::Xz => 100 * v as u64 + 20 + u as u64,
                            OrthogonalPlane::Yz => 100 * v as u64 + 10 * u as u64 + 3,
                        });
                    }
                }
                assert_eq!(tile.ids, expected, "{name} {plane:?}");
            }
        }
    }
}
