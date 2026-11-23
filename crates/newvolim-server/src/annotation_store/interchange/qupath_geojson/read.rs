//! Reading QuPath's GeoJSON dialect.
//!
//! Everything the reader understands is **preserved**, including members
//! nothing in this viewer displays — UUID, measurements, metadata. A round trip
//! must not flatten somebody else's work, which is why the tests that pin that
//! live beside the module rather than here: they are a claim about read *and*
//! write together, and this half cannot make it alone.

use anyhow::{bail, Context, Result};
use newvolim_scene::authoring::{Annotation, AnnotationRole, Geometry, Plane};
use serde_json::{Map, Value};

use super::schema::{
    DENSE_REGION, ORTHOGONAL_PLANE, PROPERTIES, ROZT_SCHEMA, SEMANTIC, STROKE_WIDTH, T_EXTENT,
    Z_EXTENT,
};

pub(crate) struct QuPathDocument {
    pub(crate) annotations: Vec<Annotation>,
    pub(crate) foreign_collection: Map<String, Value>,
}

/// Parse a `FeatureCollection` — or a bare feature, or an array of them.
///
/// All three are in the wild: QuPath writes a collection by default but can
/// write an array, and hand-made files are often a single feature. Accepting
/// each costs one match and saves the user finding out by error message.
#[cfg(test)]
pub fn parse(bytes: &[u8]) -> Result<Vec<Annotation>> {
    Ok(parse_document(bytes)?.annotations)
}

pub(crate) fn parse_document(bytes: &[u8]) -> Result<QuPathDocument> {
    let value: Value = serde_json::from_slice(bytes).context("parsing the annotations as JSON")?;
    let foreign_collection = match &value {
        Value::Object(map)
            if map.get("type").and_then(Value::as_str) == Some("FeatureCollection") =>
        {
            unknown_members(map, &["type", "features", ROZT_SCHEMA])
        }
        _ => Map::new(),
    };
    let features = match &value {
        Value::Object(map) => match map.get("type").and_then(Value::as_str) {
            Some("FeatureCollection") => map
                .get("features")
                .and_then(Value::as_array)
                .cloned()
                .context("a FeatureCollection with no `features` array")?,
            Some("Feature") => vec![value.clone()],
            _ => bail!("not GeoJSON: the root object is neither a Feature nor a FeatureCollection"),
        },
        Value::Array(items) => items.clone(),
        _ => bail!("not GeoJSON: the root is neither an object nor an array"),
    };

    let mut out = Vec::new();
    for feature in &features {
        read_feature(feature, None, &mut out)?;
    }
    Ok(QuPathDocument {
        annotations: out,
        foreign_collection,
    })
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

fn read_feature(feature: &Value, parent: Option<u64>, out: &mut Vec<Annotation>) -> Result<()> {
    let Some(object) = feature.as_object() else {
        bail!("a feature that is not an object");
    };
    // A `root` object is QuPath's hierarchy anchor and has no geometry of its
    // own; its children are what matter, so it is descended into and dropped.
    let geometry_value = object.get("geometry");
    let is_root = object
        .get("properties")
        .and_then(|p| p.get("objectType"))
        .and_then(Value::as_str)
        == Some("root");

    let mut id = None;
    if let Some(geometry_value) = geometry_value.filter(|v| !v.is_null()) {
        if !is_root {
            let mut annotation = read_geometry(geometry_value)?;
            // A cell object's nucleus rides beside its main geometry. Its plane
            // and ellipse flag are the object's, not its own.
            annotation.nucleus = object
                .get("nucleusGeometry")
                .filter(|v| !v.is_null())
                .and_then(|v| serde_json::from_value(v.clone()).ok());
            annotation.parent = parent;
            annotation.uuid = object.get("id").and_then(Value::as_str).map(str::to_string);
            if let Some(properties) = object.get("properties").and_then(Value::as_object) {
                read_properties(properties, &mut annotation)?;
            }
            let feature_foreign = unknown_members(
                object,
                &["type", "id", "geometry", "nucleusGeometry", "properties"],
            );
            let geometry_foreign = geometry_value
                .as_object()
                .map(|map| {
                    unknown_members(
                        map,
                        &["type", "coordinates", "geometries", "plane", "isEllipse"],
                    )
                })
                .unwrap_or_default();
            let nucleus_foreign = object
                .get("nucleusGeometry")
                .and_then(Value::as_object)
                .map(|map| unknown_members(map, &["type", "coordinates", "geometries"]))
                .unwrap_or_default();
            let mut qupath = annotation
                .foreign
                .remove("qupath")
                .and_then(|value| value.as_object().cloned())
                .unwrap_or_default();
            insert_foreign(&mut qupath, "feature", feature_foreign);
            insert_foreign(&mut qupath, "geometry", geometry_foreign);
            insert_foreign(&mut qupath, "nucleusGeometry", nucleus_foreign);
            if !qupath.is_empty() {
                annotation
                    .foreign
                    .insert("qupath".into(), Value::Object(qupath));
            }
            // The index within this batch stands in for an id until the set
            // assigns real ones; `AnnotationSet::from_rows` rewrites both this
            // and the children's `parent` to match.
            annotation.id = out.len() as u64;
            id = Some(annotation.id);
            out.push(annotation);
        }
    }

    if let Some(children) = object
        .get("properties")
        .and_then(|p| p.get("childObjects"))
        .and_then(Value::as_array)
    {
        for child in children {
            read_feature(child, id.or(parent), out)?;
        }
    }
    Ok(())
}

/// One GeoJSON geometry, plus QuPath's two foreign members.
fn read_geometry(value: &Value) -> Result<Annotation> {
    let geometry: Geometry = serde_json::from_value(value.clone()).with_context(|| match value
        .get("type")
        .and_then(Value::as_str)
    {
        Some(kind) => format!("`{kind}` is not a geometry this viewer draws"),
        None => "a geometry with no `type`".to_string(),
    })?;

    let plane = value
        .get("plane")
        .and_then(|p| {
            Some(Plane {
                c: p.get("c").and_then(Value::as_i64).unwrap_or(-1) as i32,
                z: p.get("z").and_then(Value::as_i64)? as i32,
                t: p.get("t").and_then(Value::as_i64).unwrap_or(0) as i32,
            })
        })
        .unwrap_or_default();

    Ok(Annotation {
        is_ellipse: value
            .get("isEllipse")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        geometry,
        plane,
        ..Default::default()
    })
}

fn read_properties(properties: &Map<String, Value>, into: &mut Annotation) -> Result<()> {
    // Explicit typed semantics are authoritative. Falling back to planar GeoJSON
    // after a schema error silently discards a graph's Z coordinates and topology.
    into.semantic = properties.get(SEMANTIC).filter(|value| !value.is_null())
        .map(|value| serde_json::from_value(value.clone()).map_err(|error|
            anyhow::anyhow!("invalid roztSemantic typed annotation: {error}")))
        .transpose()?;
    into.orthogonal_plane = properties
        .get(ORTHOGONAL_PLANE)
        .and_then(Value::as_str)
        .and_then(newvolim_protocol::OrthogonalPlane::from_route_token)
        .unwrap_or_default();
    if let Some(kind) = properties.get("objectType").and_then(Value::as_str) {
        into.object_type = AnnotationRole::parse(kind);
    }
    into.name = properties
        .get("name")
        .and_then(Value::as_str)
        .map(str::to_string);
    into.color = properties.get("color").and_then(read_color);
    into.locked = properties
        .get("isLocked")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    into.missing = properties
        .get("isMissing")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if let Some(classification) = properties.get("classification") {
        // QuPath writes a simple class as `name` and a derived one as `names`;
        // joining with ": " is how QuPath itself renders the derived form, so
        // the round trip through a single text field is exact.
        into.label = classification
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                let names = classification.get("names")?.as_array()?;
                Some(
                    names
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(": "),
                )
            })
            .unwrap_or_default();
        into.class_color = classification.get("color").and_then(read_color);
    }

    if let Some(measurements) = properties.get("measurements") {
        into.measurements = read_measurements(measurements);
    }
    if let Some(metadata) = properties.get("metadata").and_then(Value::as_object) {
        into.metadata = metadata
            .iter()
            .map(|(key, value)| {
                let text = match value {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                (key.clone(), text)
            })
            .collect();
    }
    if let Some(properties) = properties.get(PROPERTIES).cloned() {
        into.properties = serde_json::from_value(properties)
            .context("decoding the typed annotation property bag")?;
    }
    into.z_extent = properties
        .get(Z_EXTENT)
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    into.t_extent = properties
        .get(T_EXTENT)
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    // Only a positive, finite width is a stroke. A zero or a NaN in the file is
    // a line that says nothing about area, which is exactly what `None` means,
    // so it is not carried through as a width nobody can rasterise.
    into.dense_region = properties
        .get(DENSE_REGION)
        .and_then(Value::as_bool)
        .unwrap_or(false);
    into.stroke_width = properties
        .get(STROKE_WIDTH)
        .and_then(Value::as_f64)
        .filter(|w| w.is_finite() && *w > 0.0);

    let mut qupath = into
        .foreign
        .remove("qupath")
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    let mut property_foreign = unknown_members(
        properties,
        &[
            "objectType",
            "name",
            "color",
            "classification",
            "isLocked",
            "isMissing",
            "measurements",
            "metadata",
            "childObjects",
            Z_EXTENT,
            T_EXTENT,
            STROKE_WIDTH,
            DENSE_REGION,
            ORTHOGONAL_PLANE,
            SEMANTIC,
            PROPERTIES,
        ],
    );
    // Presence of an explicitly empty legacy map is observable to old QuPath tooling. Retain it
    // in the foreign projection; non-empty maps remain authoritative typed fields above.
    for key in ["measurements", "metadata"] {
        if properties
            .get(key)
            .and_then(Value::as_object)
            .is_some_and(Map::is_empty)
        {
            property_foreign.insert(key.into(), Value::Object(Map::new()));
        }
    }
    insert_foreign(&mut qupath, "properties", property_foreign);
    if let Some(classification) = properties.get("classification").and_then(Value::as_object) {
        insert_foreign(
            &mut qupath,
            "classification",
            unknown_members(classification, &["name", "names", "color"]),
        );
    }
    if !qupath.is_empty() {
        into.foreign.insert("qupath".into(), Value::Object(qupath));
    }
    Ok(())
}

fn unknown_members(map: &Map<String, Value>, known: &[&str]) -> Map<String, Value> {
    map.iter()
        .filter(|(key, _)| !known.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

fn insert_foreign(target: &mut Map<String, Value>, name: &str, value: Map<String, Value>) {
    if !value.is_empty() {
        target.insert(name.into(), Value::Object(value));
    }
}

/// `[r, g, b]` or `[r, g, b, a]`; the alpha is dropped, since nothing here
/// draws a per-object alpha.
fn read_color(value: &Value) -> Option<[u8; 3]> {
    let array = value.as_array()?;
    let channel = |i: usize| -> u8 {
        array
            .get(i)
            .and_then(Value::as_i64)
            .unwrap_or(0)
            .clamp(0, 255) as u8
    };
    (array.len() >= 3).then(|| [channel(0), channel(1), channel(2)])
}

/// An object of name → number (QuPath ≥ 0.4), or the older array of
/// `{"name":…, "value":…}`. Both are accepted, as QuPath accepts both.
///
/// Non-finite values arrive as the *strings* `"NaN"`, `"Infinity"`,
/// `"-Infinity"`, which is what QuPath writes; they are dropped rather than
/// turned into a number that would be wrong in a different way.
fn read_measurements(value: &Value) -> std::collections::BTreeMap<String, f64> {
    let mut out = std::collections::BTreeMap::new();
    match value {
        Value::Object(map) => {
            for (name, value) in map {
                if let Some(number) = value.as_f64().filter(|n| n.is_finite()) {
                    out.insert(name.clone(), number);
                }
            }
        }
        Value::Array(rows) => {
            for row in rows {
                let (Some(name), Some(number)) = (
                    row.get("name").and_then(Value::as_str),
                    row.get("value").and_then(Value::as_f64),
                ) else {
                    continue;
                };
                if number.is_finite() {
                    out.insert(name.to_string(), number);
                }
            }
        }
        _ => {}
    }
    out
}
