use std::{fs, path::Path};

use newvolim_portable::session::LocalSession;
use newvolim_scene::authoring::Annotation;

use super::roi_model::RoiRow;

pub(super) fn table_attributes(path: &Path) -> Result<serde_json::Value, String> {
    let v3 = path.join("zarr.json");
    if v3.is_file() {
        let metadata: serde_json::Value =
            serde_json::from_slice(&fs::read(v3).map_err(|error| error.to_string())?)
                .map_err(|error: serde_json::Error| error.to_string())?;
        Ok(metadata.get("attributes").cloned().unwrap_or_default())
    } else {
        let v2 = path.join(".zattrs");
        if v2.is_file() {
            serde_json::from_slice(&fs::read(v2).map_err(|error| error.to_string())?)
                .map_err(|error: serde_json::Error| error.to_string())
        } else {
            Ok(serde_json::Value::Null)
        }
    }
}

pub(super) fn roi_backend(attrs: &serde_json::Value) -> &str {
    match attrs
        .get("backend")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("csv")
    {
        "experimental_csv_v1" => "csv",
        "experimental_json_v1" => "json",
        "experimental_parquet_v1" => "parquet",
        "anndata_v1" => "anndata",
        other => other,
    }
}

/// The source viewer records how its level-zero pixels became table file units. When present,
/// that declared mapping takes precedence over the currently opened image's NGFF transform.
#[derive(Clone, Copy)]
pub(super) struct RoiScale {
    voxel_xyz: [f64; 3],
    seconds: f64,
}

impl RoiScale {
    pub(super) fn from_attributes(attrs: &serde_json::Value) -> Result<Option<Self>, String> {
        let Some(ours) = attrs.get("omezarr_viewer") else {
            return Ok(None);
        };
        let Some(zyx) = ours.get("world_pixel_size_zyx") else {
            return Ok(None);
        };
        let zyx: [f64; 3] = serde_json::from_value(zyx.clone())
            .map_err(|_| "ROI table has invalid world_pixel_size_zyx")?;
        if zyx.iter().any(|value| !value.is_finite() || *value <= 0.0) {
            return Err("ROI table pixel scale must be positive and finite".into());
        }
        let seconds = ours
            .get("world_seconds_per_frame")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(1.0);
        if !seconds.is_finite() || seconds <= 0.0 {
            return Err("ROI table time scale must be positive and finite".into());
        }
        Ok(Some(Self {
            voxel_xyz: [zyx[2], zyx[1], zyx[0]],
            seconds,
        }))
    }
}

pub(super) fn roi_rows_from_csv(bytes: &[u8]) -> Result<Vec<RoiRow>, String> {
    let mut reader = csv::Reader::from_reader(bytes);
    let headers = reader
        .headers()
        .map_err(|error| error.to_string())?
        .iter()
        .map(str::to_string)
        .collect::<Vec<_>>();
    reader
        .records()
        .map(|record| {
            let record = record.map_err(|error| error.to_string())?;
            Ok(headers
                .iter()
                .cloned()
                .zip(record.iter().map(str::to_string))
                .collect())
        })
        .collect()
}

pub(super) fn roi_rows_from_json(bytes: &[u8]) -> Result<Vec<RoiRow>, String> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
    let stringify = |value: &serde_json::Value| {
        value
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| value.to_string())
    };
    match value {
        serde_json::Value::Array(rows) => rows
            .into_iter()
            .map(|row| {
                let object = row.as_object().ok_or("JSON ROI rows must be objects")?;
                Ok(object
                    .iter()
                    .map(|(key, value)| (key.clone(), stringify(value)))
                    .collect())
            })
            .collect(),
        serde_json::Value::Object(columns) => {
            let count = columns
                .values()
                .filter_map(serde_json::Value::as_array)
                .map(Vec::len)
                .max()
                .unwrap_or(0);
            Ok((0..count)
                .map(|index| {
                    columns
                        .iter()
                        .filter_map(|(key, values)| {
                            values
                                .as_array()
                                .and_then(|values| values.get(index))
                                .map(|value| (key.clone(), stringify(value)))
                        })
                        .collect()
                })
                .collect())
        }
        _ => Err("JSON ROI table must be rows or columns".into()),
    }
}

pub(super) fn roi_rows_from_parquet(bytes: &[u8]) -> Result<Vec<RoiRow>, String> {
    use parquet::file::reader::{FileReader, SerializedFileReader};
    use parquet::record::Field;
    let reader = SerializedFileReader::new(bytes::Bytes::copy_from_slice(bytes))
        .map_err(|error| error.to_string())?;
    reader
        .get_row_iter(None)
        .map_err(|error| error.to_string())?
        .map(|row| {
            let row = row.map_err(|error| error.to_string())?;
            Ok(row
                .get_column_iter()
                .map(|(name, field)| {
                    let value = match field {
                        Field::Null => String::new(),
                        Field::Str(text) => text.clone(),
                        other => other.to_string(),
                    };
                    (name.clone(), value)
                })
                .collect())
        })
        .collect()
}

pub(super) fn roi_row_to_annotation(
    row: &RoiRow,
    session: &LocalSession,
    scale: Option<RoiScale>,
) -> Result<Annotation, String> {
    let number = |name: &str| -> Result<f64, String> {
        row.get(name)
            .ok_or_else(|| format!("ROI table lacks {name}"))?
            .parse::<f64>()
            .map_err(|_| format!("ROI table has invalid {name}"))
    };
    if row.contains_key("__voxel_x") {
        let (x, y, z) = (
            number("__voxel_x")?,
            number("__voxel_y")?,
            number("__voxel_z")?,
        );
        if [x, y, z].iter().any(|value| !value.is_finite()) {
            return Err("AnnData spatial position must be finite".into());
        }
        return Ok(Annotation {
            geometry: newvolim_scene::authoring::Geometry::Point([x, y]),
            plane: newvolim_scene::authoring::Plane::at(z.round() as i32, 0),
            label: row
                .get("class")
                .or_else(|| row.get("label"))
                .cloned()
                .unwrap_or_default(),
            ..Annotation::default()
        });
    }
    let (x, y, z) = (
        number("x_micrometer")?,
        number("y_micrometer")?,
        number("z_micrometer")?,
    );
    let (lx, ly, lz) = (
        number("len_x_micrometer")?,
        number("len_y_micrometer")?,
        number("len_z_micrometer")?,
    );
    if [x, y, z, lx, ly, lz].iter().any(|value| !value.is_finite())
        || [lx, ly, lz].iter().any(|value| *value < 0.0)
    {
        return Err("ROI table has non-finite or negative bounds".into());
    }
    let (a, b) = if let Some(scale) = scale {
        let [sx, sy, sz] = scale.voxel_xyz;
        (
            [x / sx, y / sy, z / sz],
            [(x + lx) / sx, (y + ly) / sy, (z + lz) / sz],
        )
    } else {
        (
            session
                .physical_point_voxel_xyz_f64([x, y, z])
                .map_err(|error| error.to_string())?,
            session
                .physical_point_voxel_xyz_f64([x + lx, y + ly, z + lz])
                .map_err(|error| error.to_string())?,
        )
    };
    let geometry = if (a[0] - b[0]).abs() < 1e-9 && (a[1] - b[1]).abs() < 1e-9 {
        newvolim_scene::authoring::Geometry::Point([a[0], a[1]])
    } else {
        newvolim_scene::authoring::Geometry::rect(a[0], a[1], b[0], b[1])
    };
    let z_start = a[2].round().max(0.0) as i32;
    let z_extent = (b[2] - a[2]).abs().round().max(0.0) as u32;
    Ok(Annotation {
        geometry,
        plane: newvolim_scene::authoring::Plane::at(
            z_start,
            (number("t_second").unwrap_or(0.0) / scale.map_or(1.0, |scale| scale.seconds)).round()
                as i32,
        ),
        z_extent,
        t_extent: (number("len_t_second").unwrap_or(0.0) / scale.map_or(1.0, |scale| scale.seconds))
            .round()
            .max(0.0) as u32,
        label: row
            .get("class")
            .or_else(|| row.get("label"))
            .cloned()
            .unwrap_or_default(),
        ..Annotation::default()
    })
}

pub(super) fn is_axis_aligned_roi(item: &Annotation) -> bool {
    use newvolim_scene::authoring::Geometry;
    match &item.geometry {
        Geometry::Point(_) => true,
        Geometry::Polygon(rings) if !item.is_ellipse && rings.len() == 1 && rings[0].len() == 5 => {
            let p = &rings[0];
            p[0] == p[4]
                && p[0][1] == p[1][1]
                && p[1][0] == p[2][0]
                && p[2][1] == p[3][1]
                && p[3][0] == p[0][0]
        }
        _ => false,
    }
}
