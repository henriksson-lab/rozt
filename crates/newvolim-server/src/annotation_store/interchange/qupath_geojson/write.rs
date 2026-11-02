//! Writing QuPath's GeoJSON dialect.
//!
//! The output is what QuPath itself reads: plain RFC 7946 geometry, its two
//! foreign members, and its `properties`. A member is written only when it says
//! something — an absent `isLocked` and a `false` one mean the same thing, and
//! the smaller file is the one a human can read.

use anyhow::{Context, Result};
use newvolim_scene::authoring::Annotation;
use serde_json::{Map, Value, json};

use super::schema::{
    DENSE_REGION, ORTHOGONAL_PLANE, PROPERTIES, ROZT_SCHEMA, SEMANTIC, STROKE_WIDTH, T_EXTENT,
    Z_EXTENT,
};

/// Serialise as a `FeatureCollection`, nesting children under their parents.
pub fn write(annotations: &[Annotation]) -> Result<Vec<u8>> {
    write_document(annotations, &Map::new())
}

pub(crate) fn write_document(
    annotations: &[Annotation],
    foreign_collection: &Map<String, Value>,
) -> Result<Vec<u8>> {
    // Roots first, then each child under the parent it names. A parent that is
    // not in the set at all leaves its children at the top level rather than
    // dropping them: losing an annotation because its parent was deleted would
    // be the worst possible reading of a dangling id.
    let known: Vec<u64> = annotations.iter().map(|a| a.id).collect();
    let features: Vec<Value> = annotations
        .iter()
        .filter(|a| !a.parent.is_some_and(|p| known.contains(&p)))
        .map(|a| write_feature(a, annotations))
        .collect::<Result<_>>()?;

    let mut collection = foreign_collection.clone();
    collection.insert("type".into(), json!("FeatureCollection"));
    collection.insert(ROZT_SCHEMA.into(), json!(2));
    collection.insert("features".into(), Value::Array(features));
    serde_json::to_vec_pretty(&Value::Object(collection)).context("serialising the annotations")
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

fn write_feature(annotation: &Annotation, all: &[Annotation]) -> Result<Value> {
    let qupath = annotation.foreign.get("qupath").and_then(Value::as_object);
    let mut geometry =
        serde_json::to_value(&annotation.geometry).context("serialising a geometry")?;
    if let Some(object) = geometry.as_object_mut() {
        merge_foreign(object, foreign_section(qupath, "geometry"));
        // Foreign members, in QuPath's spelling. `plane` is omitted when it is
        // the default, exactly as QuPath omits it.
        if !annotation.plane.is_default() {
            object.insert(
                "plane".into(),
                json!({
                    "c": annotation.plane.c,
                    "z": annotation.plane.z,
                    "t": annotation.plane.t,
                }),
            );
        }
        if annotation.is_ellipse {
            object.insert("isEllipse".into(), json!(true));
        }
    }

    let mut properties = foreign_section(qupath, "properties")
        .cloned()
        .unwrap_or_default();
    properties.insert("objectType".into(), json!(annotation.object_type.as_str()));
    if let Some(name) = &annotation.name {
        properties.insert("name".into(), json!(name));
    }
    if let Some([r, g, b]) = annotation.color {
        properties.insert("color".into(), json!([r, g, b]));
    }
    if let Some(width) = annotation.stroke_width {
        properties.insert(STROKE_WIDTH.into(), json!(width));
    }
    if annotation.dense_region {
        properties.insert(DENSE_REGION.into(), json!(true));
    }
    if !annotation.label.is_empty() {
        let mut classification = foreign_section(qupath, "classification")
            .cloned()
            .unwrap_or_default();
        // A derived class round-trips as QuPath writes it: `names` when the
        // label has parts, `name` when it is one.
        let parts: Vec<&str> = annotation.label.split(": ").collect();
        if parts.len() > 1 {
            classification.insert("names".into(), json!(parts));
        } else {
            classification.insert("name".into(), json!(annotation.label));
        }
        if let Some([r, g, b]) = annotation.class_color {
            classification.insert("color".into(), json!([r, g, b]));
        }
        properties.insert("classification".into(), Value::Object(classification));
    }
    if annotation.locked {
        // Written only when true, as QuPath does.
        properties.insert("isLocked".into(), json!(true));
    }
    if annotation.missing {
        properties.insert("isMissing".into(), json!(true));
    }
    if !annotation.measurements.is_empty() {
        properties.insert(
            "measurements".into(),
            Value::Object(
                annotation
                    .measurements
                    .iter()
                    .map(|(k, v)| (k.clone(), json!(v)))
                    .collect(),
            ),
        );
    }
    if !annotation.metadata.is_empty() {
        properties.insert(
            "metadata".into(),
            Value::Object(
                annotation
                    .metadata
                    .iter()
                    .map(|(k, v)| (k.clone(), json!(v)))
                    .collect(),
            ),
        );
    }
    if !annotation.properties.is_empty() {
        properties.insert(
            PROPERTIES.into(),
            serde_json::to_value(&annotation.properties)
                .context("serialising typed annotation properties")?,
        );
    }
    // Ours. Written only when set, so a file of ordinary one-plane shapes is
    // byte-for-byte what QuPath would have written.
    if annotation.z_extent > 0 {
        properties.insert(Z_EXTENT.into(), json!(annotation.z_extent));
    }
    if annotation.t_extent > 0 {
        properties.insert(T_EXTENT.into(), json!(annotation.t_extent));
    }
    if annotation.orthogonal_plane != newvolim_protocol::OrthogonalPlane::Xy {
        properties.insert(
            ORTHOGONAL_PLANE.into(),
            json!(annotation.orthogonal_plane.route_token()),
        );
    }
    if let Some(semantic) = &annotation.semantic {
        properties.insert(SEMANTIC.into(), json!(semantic));
    }

    let children: Vec<Value> = all
        .iter()
        .filter(|child| child.parent == Some(annotation.id))
        .map(|child| write_feature(child, all))
        .collect::<Result<_>>()?;
    if !children.is_empty() {
        properties.insert("childObjects".into(), Value::Array(children));
    }

    let mut feature = foreign_section(qupath, "feature")
        .cloned()
        .unwrap_or_default();
    feature.insert("type".into(), json!("Feature"));
    // QuPath's own UUID when the annotation came from there, so a round trip
    // does not renumber somebody else's objects.
    if let Some(uuid) = &annotation.uuid {
        feature.insert("id".into(), json!(uuid));
    }
    feature.insert("geometry".into(), geometry);
    if let Some(nucleus) = &annotation.nucleus {
        let mut nucleus = serde_json::to_value(nucleus).context("serialising a nucleus")?;
        if let Some(object) = nucleus.as_object_mut() {
            merge_foreign(object, foreign_section(qupath, "nucleusGeometry"));
        }
        feature.insert("nucleusGeometry".into(), nucleus);
    }
    feature.insert("properties".into(), Value::Object(properties));
    Ok(Value::Object(feature))
}

fn foreign_section<'a>(
    qupath: Option<&'a Map<String, Value>>,
    name: &str,
) -> Option<&'a Map<String, Value>> {
    qupath?.get(name)?.as_object()
}

fn merge_foreign(target: &mut Map<String, Value>, foreign: Option<&Map<String, Value>>) {
    if let Some(foreign) = foreign {
        for (key, value) in foreign {
            target.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }
}
