use super::discovery::{length_unit_meters, physical_column_unit};
use super::{
    measured_features,
    model::{AtlasEntry, ColumnValues, MeasurementTable, ObjectGrid, ObjectTable},
    NativeDType, NativeTableReader,
};
use ngff_label_map::{IdentityGraph, IdentityGraphMetadata};
use std::{
    collections::{BTreeSet, HashMap},
    fs::{self, File, OpenOptions},
    io::{BufReader, BufWriter, Read, Write},
    path::Path,
};

const OBJECT_CACHE_MAGIC: &[u8; 8] = b"ROZTOBJ3";

fn source_flag(
    columns: &[(String, ColumnValues)],
    name: &str,
    rows: usize,
    default: bool,
) -> Vec<bool> {
    columns
        .iter()
        .find(|(column, _)| column.eq_ignore_ascii_case(name))
        .map(|(_, values)| match values {
            ColumnValues::Number(values) => values.iter().map(|value| *value != 0.0).collect(),
            ColumnValues::Text(values) => values
                .iter()
                .map(|value| {
                    matches!(
                        value.trim().to_ascii_lowercase().as_str(),
                        "1" | "true" | "yes"
                    )
                })
                .collect(),
        })
        .filter(|values: &Vec<bool>| values.len() == rows)
        .unwrap_or_else(|| vec![default; rows])
}

fn native_column_numbers(
    reader: &NativeTableReader,
    column: &ngff_object_table::ColumnSpec,
    rows: u64,
) -> Result<Vec<f64>, String> {
    let error = |error| format!("native column {}: {error:?}", column.name);
    match column.dtype {
        NativeDType::U8 => reader
            .read_u8(&column.name, 0..rows)
            .map(|values| values.into_iter().map(f64::from).collect())
            .map_err(error),
        NativeDType::U16 => reader
            .read_u16(&column.name, 0..rows)
            .map(|values| values.into_iter().map(f64::from).collect())
            .map_err(error),
        NativeDType::U32 => reader
            .read_u32(&column.name, 0..rows)
            .map(|values| values.into_iter().map(f64::from).collect())
            .map_err(error),
        NativeDType::U64 => reader
            .read_u64(&column.name, 0..rows)
            .map(|values| values.into_iter().map(|value| value as f64).collect())
            .map_err(error),
        NativeDType::I32 => reader
            .read_i32(&column.name, 0..rows)
            .map(|values| values.into_iter().map(f64::from).collect())
            .map_err(error),
        NativeDType::I64 => reader
            .read_i64(&column.name, 0..rows)
            .map(|values| values.into_iter().map(|value| value as f64).collect())
            .map_err(error),
        NativeDType::F32 => reader
            .read_f32(&column.name, 0..rows)
            .map(|values| values.into_iter().map(f64::from).collect())
            .map_err(error),
        NativeDType::F64 => reader.read_f64(&column.name, 0..rows).map_err(error),
    }
}

pub(super) fn read_native_object_table(path: &Path, name: String) -> Result<ObjectTable, String> {
    let reader = NativeTableReader::open(path).map_err(|error| format!("{error:?}"))?;
    let spec = reader.spec();
    let rows = spec.row_count;
    let column_name = |path: &str| {
        Path::new(path)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(path)
            .to_owned()
    };
    let coordinate = |axis: &str| {
        spec.spatial_index
            .coordinates
            .iter()
            .find(|coordinate| coordinate.axis.eq_ignore_ascii_case(axis))
            .map(|coordinate| column_name(&coordinate.column))
    };
    let x_name = coordinate("x").ok_or("native object table has no X coordinate")?;
    let y_name = coordinate("y").ok_or("native object table has no Y coordinate")?;
    let z_name = coordinate("z");
    let mut columns = Vec::with_capacity(spec.columns.len());
    for column in &spec.columns {
        columns.push((
            column.name.clone(),
            ColumnValues::Number(native_column_numbers(&reader, column, rows)?),
        ));
    }
    let numbers = |name: &str| -> Result<&[f64], String> {
        columns
            .iter()
            .find_map(|(column, values)| (column == name).then(|| values.as_numbers()).flatten())
            .ok_or_else(|| format!("native object table is missing column {name}"))
    };
    let xs = numbers(&x_name)?;
    let ys = numbers(&y_name)?;
    let zs = z_name.as_deref().map(numbers).transpose()?;
    let positions = (0..rows as usize)
        .map(|row| [zs.map_or(0.0, |values| values[row]), ys[row], xs[row]])
        .collect::<Vec<_>>();
    let identity_column = column_name(&spec.identity);
    let identity = spec
        .columns
        .iter()
        .find(|column| column.name == identity_column)
        .ok_or("native object table identity column is not declared")?;
    let ids = match identity.dtype {
        NativeDType::U8 => reader
            .read_u8(&identity.name, 0..rows)
            .map(|values| values.into_iter().map(u64::from).collect()),
        NativeDType::U16 => reader
            .read_u16(&identity.name, 0..rows)
            .map(|values| values.into_iter().map(u64::from).collect()),
        NativeDType::U32 => reader
            .read_u32(&identity.name, 0..rows)
            .map(|values| values.into_iter().map(u64::from).collect()),
        NativeDType::U64 => reader.read_u64(&identity.name, 0..rows),
        NativeDType::I32 => reader.read_i32(&identity.name, 0..rows).and_then(|values| {
            values
                .into_iter()
                .map(|value| {
                    u64::try_from(value)
                        .map_err(|_| ngff_object_table::Error::Invalid("negative identity".into()))
                })
                .collect()
        }),
        NativeDType::I64 => reader.read_i64(&identity.name, 0..rows).and_then(|values| {
            values
                .into_iter()
                .map(|value| {
                    u64::try_from(value)
                        .map_err(|_| ngff_object_table::Error::Invalid("negative identity".into()))
                })
                .collect()
        }),
        NativeDType::F32 | NativeDType::F64 => {
            return Err("native object identity must use an integer type".into());
        }
    }
    .map_err(|error| format!("native identity: {error:?}"))?;
    let rows_by_id = ids
        .iter()
        .copied()
        .enumerate()
        .map(|(row, id)| (id, row))
        .collect::<HashMap<_, _>>();
    if rows_by_id.len() != ids.len() {
        return Err("native object identity values are not unique".into());
    }
    let source_toggled = source_flag(&columns, "toggled", positions.len(), true);
    let source_deleted = source_flag(&columns, "deleted", positions.len(), false);
    let grid = ObjectGrid::build(&positions);
    let position_unit = spec
        .columns
        .iter()
        .find(|column| column.name == x_name)
        .and_then(|column| column.unit.as_deref())
        .filter(|unit| length_unit_meters(unit).is_some())
        .map(str::to_owned);
    let time_column = coordinate("t");
    let extension = spec
        .extensions
        .get("tracking")
        .and_then(|value| {
            serde_json::from_value::<crate::tracking::TrackingExtension>(value.clone()).ok()
        })
        .filter(|extension| extension.version == 1);
    let identity_domain = spec
        .extensions
        .get("identity_graph")
        .and_then(|value| serde_json::from_value::<IdentityGraphMetadata>(value.clone()).ok())
        .and_then(|metadata| {
            IdentityGraph::new(metadata.clone())
                .ok()
                .map(|_| metadata.default_display_domain)
        });
    Ok(ObjectTable {
        time_column,
        times: None,
        extension,
        tracking: None,
        name,
        positions,
        has_z: z_name.is_some(),
        columns,
        identity_column: Some(identity_column),
        identity_domain,
        ids: Some(ids),
        rows_by_id,
        source_toggled,
        source_deleted,
        grid,
        position_unit,
    })
}

/// Division (kind 1) and merge (kind 2) markers, the same in the 2D and 3D views: amber and
/// magenta, apart from any track colour's typical saturation.
pub fn trail_event_color(kind: u8) -> [u8; 3] {
    if kind == 2 {
        [255, 80, 220]
    } else {
        [255, 200, 40]
    }
}

pub(super) fn read_csv_table_with_identity(
    path: &Path,
    name: String,
    identity: Option<&str>,
) -> Result<ObjectTable, String> {
    let cache = path.with_extension("rozt-object-cache");
    if let Ok(table) = read_object_cache(&cache, path, name.clone()) {
        if identity.is_none_or(|wanted| table.identity_column.as_deref() == Some(wanted)) {
            return Ok(table);
        }
    }
    let table =
        read_csv_bytes_with_identity(&fs::read(path).map_err(|e| e.to_string())?, name, identity)?;
    // A read-only dataset is valid; it merely misses the startup optimization.
    let _ = write_object_cache(&cache, path, &table);
    Ok(table)
}

fn source_stamp(path: &Path) -> Result<(u64, u64, u32), String> {
    let metadata = fs::metadata(path).map_err(|e| e.to_string())?;
    let modified = metadata
        .modified()
        .map_err(|e| e.to_string())?
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?;
    Ok((metadata.len(), modified.as_secs(), modified.subsec_nanos()))
}

fn write_object_cache(path: &Path, source: &Path, table: &ObjectTable) -> Result<(), String> {
    if table.positions.len() > u32::MAX as usize
        || table
            .columns
            .iter()
            .any(|(_, values)| !matches!(values, ColumnValues::Number(_)))
    {
        return Err(
            "binary object cache currently requires numeric columns and at most 2^32 rows".into(),
        );
    }
    let (source_len, source_secs, source_nanos) = source_stamp(source)?;
    let temporary = path.with_extension(format!("rozt-object-cache.{}.tmp", std::process::id()));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|e| e.to_string())?;
    let mut out = BufWriter::new(file);
    out.write_all(OBJECT_CACHE_MAGIC)
        .map_err(|e| e.to_string())?;
    write_u64(&mut out, source_len)?;
    write_u64(&mut out, source_secs)?;
    write_u32(&mut out, source_nanos)?;
    write_u64(&mut out, table.positions.len() as u64)?;
    out.write_all(&[u8::from(table.has_z)])
        .map_err(|e| e.to_string())?;
    let unit = table.position_unit.as_deref().unwrap_or("");
    write_u32(&mut out, unit.len() as u32)?;
    out.write_all(unit.as_bytes()).map_err(|e| e.to_string())?;
    let identity = table.identity_column.as_deref().unwrap_or("");
    write_u32(&mut out, identity.len() as u32)?;
    out.write_all(identity.as_bytes())
        .map_err(|e| e.to_string())?;
    write_u64(&mut out, table.ids.as_ref().map_or(0, Vec::len) as u64)?;
    if let Some(ids) = &table.ids {
        for id in ids {
            write_u64(&mut out, *id)?;
        }
    }
    write_u32(&mut out, table.columns.len() as u32)?;
    for (name, _) in &table.columns {
        write_u32(&mut out, name.len() as u32)?;
        out.write_all(name.as_bytes()).map_err(|e| e.to_string())?;
    }
    for position in &table.positions {
        for value in position {
            write_f64(&mut out, *value)?;
        }
    }
    for (_, values) in &table.columns {
        let ColumnValues::Number(values) = values else {
            unreachable!()
        };
        for value in values {
            write_f64(&mut out, *value)?;
        }
    }
    for value in table.grid.origin.into_iter().chain(table.grid.cell) {
        write_f64(&mut out, value)?;
    }
    write_u32(&mut out, table.grid.shape[0] as u32)?;
    write_u32(&mut out, table.grid.shape[1] as u32)?;
    write_u32(&mut out, table.grid.offsets.len() as u32)?;
    for value in &table.grid.offsets {
        write_u32(&mut out, *value)?;
    }
    for value in &table.grid.rows {
        write_u32(&mut out, *value)?;
    }
    out.flush().map_err(|e| e.to_string())?;
    out.get_ref().sync_all().map_err(|e| e.to_string())?;
    fs::rename(&temporary, path).map_err(|e| e.to_string())
}

pub(super) fn read_object_cache(
    path: &Path,
    source: &Path,
    name: String,
) -> Result<ObjectTable, String> {
    let mut input = BufReader::new(File::open(path).map_err(|e| e.to_string())?);
    let mut magic = [0u8; 8];
    input.read_exact(&mut magic).map_err(|e| e.to_string())?;
    if &magic != OBJECT_CACHE_MAGIC {
        return Err("unrecognized object cache".into());
    }
    let expected = source_stamp(source)?;
    let actual = (
        read_u64(&mut input)?,
        read_u64(&mut input)?,
        read_u32(&mut input)?,
    );
    if actual != expected {
        return Err("stale object cache".into());
    }
    let rows = usize::try_from(read_u64(&mut input)?).map_err(|_| "object count is too large")?;
    if rows > u32::MAX as usize {
        return Err("object cache has too many rows".into());
    }
    let mut flag = [0u8; 1];
    input.read_exact(&mut flag).map_err(|e| e.to_string())?;
    let has_z = flag[0] != 0;
    let unit_len = read_u32(&mut input)? as usize;
    if unit_len > 256 {
        return Err("object cache position unit is too long".into());
    }
    let mut unit_bytes = vec![0; unit_len];
    input
        .read_exact(&mut unit_bytes)
        .map_err(|e| e.to_string())?;
    let position_unit = (unit_len > 0)
        .then(|| String::from_utf8(unit_bytes).map_err(|e| e.to_string()))
        .transpose()?;
    let identity_len = read_u32(&mut input)? as usize;
    if identity_len > 1_048_576 {
        return Err("object cache identity name is too long".into());
    }
    let mut identity_bytes = vec![0; identity_len];
    input
        .read_exact(&mut identity_bytes)
        .map_err(|e| e.to_string())?;
    let identity_column = (identity_len > 0)
        .then(|| String::from_utf8(identity_bytes).map_err(|e| e.to_string()))
        .transpose()?;
    let id_count = usize::try_from(read_u64(&mut input)?).map_err(|_| "ID count is too large")?;
    if id_count != 0 && id_count != rows {
        return Err("object cache ID count does not match its rows".into());
    }
    let ids = (id_count > 0)
        .then(|| {
            (0..id_count)
                .map(|_| read_u64(&mut input))
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?;
    let column_count = read_u32(&mut input)? as usize;
    if column_count > 4096 {
        return Err("object cache has too many columns".into());
    }
    let mut names = Vec::with_capacity(column_count);
    for _ in 0..column_count {
        let len = read_u32(&mut input)? as usize;
        if len > 1_048_576 {
            return Err("object cache column name is too long".into());
        }
        let mut bytes = vec![0; len];
        input.read_exact(&mut bytes).map_err(|e| e.to_string())?;
        names.push(String::from_utf8(bytes).map_err(|e| e.to_string())?);
    }
    let mut positions = Vec::with_capacity(rows);
    for _ in 0..rows {
        positions.push([
            read_f64(&mut input)?,
            read_f64(&mut input)?,
            read_f64(&mut input)?,
        ]);
    }
    let mut columns = Vec::with_capacity(column_count);
    for column_name in names {
        let mut values = Vec::with_capacity(rows);
        for _ in 0..rows {
            values.push(read_f64(&mut input)?);
        }
        columns.push((column_name, ColumnValues::Number(values)));
    }
    let origin = [read_f64(&mut input)?, read_f64(&mut input)?];
    let cell = [read_f64(&mut input)?, read_f64(&mut input)?];
    let shape = [
        read_u32(&mut input)? as usize,
        read_u32(&mut input)? as usize,
    ];
    let expected_offsets = shape[0]
        .checked_mul(shape[1])
        .and_then(|v| v.checked_add(1))
        .ok_or("object cache grid is too large")?;
    let offset_count = read_u32(&mut input)? as usize;
    if offset_count != expected_offsets || shape.contains(&0) {
        return Err("object cache grid shape is invalid".into());
    }
    let mut offsets = Vec::with_capacity(offset_count);
    for _ in 0..offset_count {
        offsets.push(read_u32(&mut input)?);
    }
    let mut indexed_rows = Vec::with_capacity(rows);
    for _ in 0..rows {
        indexed_rows.push(read_u32(&mut input)?);
    }
    if offsets.last().copied() != Some(rows as u32)
        || indexed_rows.iter().any(|row| *row as usize >= rows)
    {
        return Err("object cache index is invalid".into());
    }
    let rows_by_id = ids
        .as_ref()
        .map(|ids| {
            ids.iter()
                .copied()
                .enumerate()
                .map(|(row, id)| (id, row))
                .collect()
        })
        .unwrap_or_default();
    let source_toggled = source_flag(&columns, "toggled", rows, true);
    let source_deleted = source_flag(&columns, "deleted", rows, false);
    Ok(ObjectTable {
        time_column: None,
        times: None,
        extension: None,
        tracking: None,
        name,
        positions,
        has_z,
        columns,
        identity_column,
        identity_domain: None,
        ids,
        rows_by_id,
        source_toggled,
        source_deleted,
        grid: ObjectGrid {
            origin,
            cell,
            shape,
            offsets,
            rows: indexed_rows,
        },
        position_unit,
    })
}

fn write_u32(out: &mut impl Write, value: u32) -> Result<(), String> {
    out.write_all(&value.to_le_bytes())
        .map_err(|e| e.to_string())
}

pub(super) fn write_u64(out: &mut impl Write, value: u64) -> Result<(), String> {
    out.write_all(&value.to_le_bytes())
        .map_err(|e| e.to_string())
}

pub(super) fn write_f64(out: &mut impl Write, value: f64) -> Result<(), String> {
    out.write_all(&value.to_le_bytes())
        .map_err(|e| e.to_string())
}

pub(super) fn read_u32(input: &mut impl Read) -> Result<u32, String> {
    let mut bytes = [0; 4];
    input.read_exact(&mut bytes).map_err(|e| e.to_string())?;
    Ok(u32::from_le_bytes(bytes))
}

pub(super) fn read_u64(input: &mut impl Read) -> Result<u64, String> {
    let mut bytes = [0; 8];
    input.read_exact(&mut bytes).map_err(|e| e.to_string())?;
    Ok(u64::from_le_bytes(bytes))
}

pub(super) fn read_f64(input: &mut impl Read) -> Result<f64, String> {
    Ok(f64::from_bits(read_u64(input)?))
}

pub(super) fn read_measurement_csv(
    path: &Path,
    name: String,
    group: &Path,
) -> Result<MeasurementTable, String> {
    read_measurement_bytes(&fs::read(path).map_err(|e| e.to_string())?, name, group)
}

pub(super) fn read_measurement_parquet(
    path: &Path,
    name: String,
    group: &Path,
) -> Result<MeasurementTable, String> {
    read_measurement_bytes(&parquet_csv_bytes(path)?, name, group)
}

fn read_measurement_bytes(
    bytes: &[u8],
    name: String,
    group: &Path,
) -> Result<MeasurementTable, String> {
    let mut reader = csv::Reader::from_reader(bytes);
    let headers = reader
        .headers()
        .map_err(|e| e.to_string())?
        .iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let key = headers
        .iter()
        .position(|h| {
            [
                "label",
                "label_id",
                "instance_id",
                "id",
                "detection_id",
                "phase_detection_id",
            ]
            .iter()
            .any(|n| h.eq_ignore_ascii_case(n))
        })
        .ok_or("measurement table has no label ID column")?;
    let mut ids = Vec::new();
    let mut seen = BTreeSet::new();
    let bound = measured_features::binding(group)?.is_some();
    let mut raw = vec![Vec::<Option<f64>>::new(); headers.len()];
    for record in reader.records() {
        let record = record.map_err(|e| e.to_string())?;
        let Some(id) = record.get(key).and_then(|v| v.trim().parse::<u64>().ok()) else {
            return Err(format!("invalid measurement identity in {name}"));
        };
        if !seen.insert(id) {
            return Err(format!("duplicate measurement identity {id} in {name}"));
        }
        ids.push(id);
        for (i, column) in raw.iter_mut().enumerate() {
            column.push(record.get(i).and_then(|v| v.trim().parse().ok()))
        }
    }
    let columns = headers
        .into_iter()
        .enumerate()
        .filter(|(i, _)| *i != key && (bound || raw[*i].iter().any(Option::is_some)))
        .map(|(i, name)| (name, raw[i].clone()))
        .collect();
    let region = table_region(group);
    let rows_by_id = ids
        .iter()
        .copied()
        .enumerate()
        .map(|(row, id)| (id, row))
        .collect();
    Ok(MeasurementTable {
        name,
        region,
        ids,
        rows_by_id,
        columns,
    })
}

pub(super) fn table_region(group: &Path) -> Option<String> {
    let path = if group.join("zarr.json").is_file() {
        group.join("zarr.json")
    } else {
        group.join(".zattrs")
    };
    let bytes = fs::read(path).ok()?;
    let json: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let attrs = json.get("attributes").unwrap_or(&json);
    let path = attrs
        .pointer("/region/path")
        .or_else(|| attrs.get("region"))
        .and_then(|v| v.as_str())?;
    Path::new(path)
        .file_name()
        .map(|v| v.to_string_lossy().into_owned())
}

pub(super) fn read_parquet_table_with_identity(
    path: &Path,
    name: String,
    identity: Option<&str>,
) -> Result<ObjectTable, String> {
    read_csv_bytes_with_identity(&parquet_csv_bytes(path)?, name, identity)
}

fn parquet_csv_bytes(path: &Path) -> Result<Vec<u8>, String> {
    use parquet::{
        file::reader::{FileReader, SerializedFileReader},
        record::Field,
    };
    let bytes = bytes::Bytes::from(fs::read(path).map_err(|e| e.to_string())?);
    let reader = SerializedFileReader::new(bytes).map_err(|e| e.to_string())?;
    let mut rows = reader.get_row_iter(None).map_err(|e| e.to_string())?;
    let Some(first) = rows.next() else {
        return Err("empty Parquet table".into());
    };
    let first = first.map_err(|e| e.to_string())?;
    let headers = first
        .get_column_iter()
        .map(|(name, _)| name.clone())
        .collect::<Vec<_>>();
    let mut writer = csv::Writer::from_writer(Vec::new());
    writer.write_record(&headers).map_err(|e| e.to_string())?;
    let text = |field: &Field| match field {
        Field::Null => String::new(),
        Field::Str(v) => v.clone(),
        other => other.to_string(),
    };
    writer
        .write_record(first.get_column_iter().map(|(_, v)| text(v)))
        .map_err(|e| e.to_string())?;
    for row in rows {
        let row = row.map_err(|e| e.to_string())?;
        writer
            .write_record(row.get_column_iter().map(|(_, v)| text(v)))
            .map_err(|e| e.to_string())?
    }
    writer.into_inner().map_err(|e| e.to_string())
}

fn read_csv_bytes_with_identity(
    bytes: &[u8],
    name: String,
    identity: Option<&str>,
) -> Result<ObjectTable, String> {
    let mut reader = csv::Reader::from_reader(bytes);
    let headers = reader
        .headers()
        .map_err(|e| e.to_string())?
        .iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let find = |names: &[&str]| {
        headers
            .iter()
            .position(|h| names.iter().any(|n| h.eq_ignore_ascii_case(n)))
    };
    let xi = find(&["x", "centroid_x", "pos_x", "x_um", "x_micrometer", "col"]);
    let yi = find(&["y", "centroid_y", "pos_y", "y_um", "y_micrometer", "row"]);
    let zi = find(&[
        "z",
        "centroid_z",
        "pos_z",
        "z_um",
        "z_micrometer",
        "slice",
        "plane",
    ]);
    let xmin = find(&["x_min", "x0"]);
    let xmax = find(&["x_max", "x1"]);
    let ymin = find(&["y_min", "y0"]);
    let ymax = find(&["y_max", "y1"]);
    let position_unit = xi
        .and_then(|index| physical_column_unit(&headers[index]))
        .map(str::to_owned);
    let identity_index = identity
        .and_then(|wanted| headers.iter().position(|header| header == wanted))
        .or_else(|| find(&["label_id", "instance_id", "object_id", "detection_id", "id"]));
    if let (Some(identity), None) = (identity, identity_index) {
        return Err(format!("declared identity column {} is missing", identity));
    }
    if (xi.is_none() || yi.is_none())
        && (xmin.is_none() || xmax.is_none() || ymin.is_none() || ymax.is_none())
    {
        return Err("table has no x/y positions".into());
    }
    enum Builder {
        Number(Vec<f64>),
        Text(Vec<String>),
    }
    let mut builders = (0..headers.len())
        .map(|_| Builder::Number(Vec::new()))
        .collect::<Vec<_>>();
    let mut positions = Vec::new();
    let mut exact_ids = identity_index.map(|_| Vec::new());
    let mut exact_ids_valid = true;
    for record in reader.records() {
        let r = record.map_err(|e| e.to_string())?;
        let num = |i: usize| r.get(i)?.trim().parse::<f64>().ok();
        let x = xi
            .and_then(num)
            .or_else(|| Some((num(xmin?)? + num(xmax?)?) * 0.5));
        let y = yi
            .and_then(num)
            .or_else(|| Some((num(ymin?)? + num(ymax?)?) * 0.5));
        if let (Some(x), Some(y)) = (x, y) {
            positions.push([zi.and_then(num).unwrap_or(0.), y, x]);
            if let (Some(index), Some(ids)) = (identity_index, exact_ids.as_mut()) {
                match r.get(index).unwrap_or("").trim().parse::<u64>() {
                    Ok(id) => ids.push(id),
                    Err(_) => exact_ids_valid = false,
                }
            }
            for (index, builder) in builders.iter_mut().enumerate() {
                let text = r.get(index).unwrap_or("").trim();
                match builder {
                    Builder::Number(values) => match text.parse::<f64>() {
                        Ok(value) => values.push(value),
                        Err(_) if text.is_empty() => values.push(f64::NAN),
                        Err(_) => {
                            let mut strings = values
                                .iter()
                                .map(|v| {
                                    if v.is_finite() {
                                        v.to_string()
                                    } else {
                                        String::new()
                                    }
                                })
                                .collect::<Vec<_>>();
                            strings.push(text.to_owned());
                            *builder = Builder::Text(strings)
                        }
                    },
                    Builder::Text(values) => values.push(text.to_owned()),
                }
            }
        }
    }
    let skip = [xi, yi, zi, xmin, xmax, ymin, ymax];
    let columns: Vec<(String, ColumnValues)> = headers
        .iter()
        .enumerate()
        .filter(|(i, _)| !skip.contains(&Some(*i)))
        .map(|(i, h)| {
            let values = match std::mem::replace(&mut builders[i], Builder::Number(Vec::new())) {
                Builder::Number(values) => ColumnValues::Number(values),
                Builder::Text(values) => ColumnValues::Text(values),
            };
            (h.clone(), values)
        })
        .collect();
    let ids = exact_ids.filter(|ids| {
        if !exact_ids_valid || ids.len() != positions.len() {
            return false;
        }
        let mut unique = std::collections::HashSet::with_capacity(ids.len());
        ids.iter().all(|id| unique.insert(*id))
    });
    let identity_column = ids
        .as_ref()
        .and_then(|_| identity_index.map(|index| headers[index].clone()));
    let rows_by_id = ids
        .as_ref()
        .map(|ids| {
            ids.iter()
                .copied()
                .enumerate()
                .map(|(row, id)| (id, row))
                .collect()
        })
        .unwrap_or_default();
    let grid = ObjectGrid::build(&positions);
    let source_toggled = source_flag(&columns, "toggled", positions.len(), true);
    let source_deleted = source_flag(&columns, "deleted", positions.len(), false);
    Ok(ObjectTable {
        time_column: None,
        times: None,
        extension: None,
        tracking: None,
        name,
        positions,
        has_z: zi.is_some(),
        columns,
        identity_column,
        identity_domain: None,
        ids,
        rows_by_id,
        source_toggled,
        source_deleted,
        grid,
        position_unit,
    })
}

pub(super) fn read_atlas(path: &Path, out: &mut HashMap<u64, AtlasEntry>) -> Result<(), String> {
    let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let Some(id) = v
            .get("id")
            .or_else(|| v.get("structure_id"))
            .and_then(|n| n.as_u64().or_else(|| n.as_f64().map(|x| x as u64)))
        else {
            continue;
        };
        out.insert(
            id,
            AtlasEntry {
                name: v
                    .get("name")
                    .or_else(|| v.get("safe_name"))
                    .and_then(|v| v.as_str())
                    .map(str::to_owned),
                acronym: v.get("acronym").and_then(|v| v.as_str()).map(str::to_owned),
            },
        );
    }
    Ok(())
}
