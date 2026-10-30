//! Discover sibling images and identify co-registered channels from explicit identity and grids.
//! Only roots already in the host's authorized dataset registry are considered.
use newvolim_io::{level_transform, read_array_info, read_dataset_metadata};
use serde::Serialize;
use std::{
    collections::HashSet,
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupImage {
    pub dataset_id: String,
    pub name: String,
    pub channels: Vec<String>,
    /// Same physical field and compatible time/space grid; present as channels in the UI.
    pub same_field: bool,
    /// Auxiliary and transmitted-light companions start unchecked.
    pub default_enabled: bool,
}

pub fn sibling_images(root: &Path, mut registered: Vec<(String, PathBuf)>) -> Vec<GroupImage> {
    let Some(parent) = root.parent() else {
        return Vec::new();
    };
    let reference_key = channel_group_key(root);
    let reference_grid = image_grid(root);
    let container_members = logical_container_members(root.parent().unwrap_or(root));
    registered.sort_by(|a, b| a.0.cmp(&b.0));
    let mut seen = HashSet::new();
    let mut images = Vec::new();
    for (dataset_id, path) in registered {
        // Exclude the current image, aliases of it, and duplicate aliases of siblings.
        if path == root || path.parent() != Some(parent) || !seen.insert(path.clone()) {
            continue;
        }
        let Ok(metadata) = read_dataset_metadata(&path) else {
            continue;
        };
        let Some(multiscale) = metadata.multiscales.first() else {
            continue;
        };
        let name = multiscale
            .name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(&dataset_id)
            .to_owned();
        let channels: Vec<String> = metadata
            .omero
            .into_iter()
            .flat_map(|o| o.channels)
            .filter_map(|c| c.label)
            .collect();
        let declared_member = container_members
            .as_ref()
            .and_then(|members| members.iter().find(|(member, _)| member == &path))
            .map(|(_, derived)| derived);
        let explicit_channel_group = reference_key.is_some()
            && channel_group_key(&path) == reference_key
            && reference_grid.is_some()
            && image_grid(&path) == reference_grid;
        // A logical recording/container is a closed image boundary. Do not leak arbitrary
        // multiscale siblings into its image chooser. Explicit viewer channel groups remain a
        // supported extension for analysis channels generated after import.
        if container_members.is_some() && declared_member.is_none() && !explicit_channel_group {
            continue;
        }
        let same_field = declared_member.is_some() || explicit_channel_group;
        let default_enabled = !declared_member.is_some_and(|derived| *derived)
            && !channels
                .iter()
                .any(|label| matches!(label.as_str(), "Phase" | "Cell-by-Cell Seed"));
        images.push(GroupImage {
            dataset_id,
            name,
            channels,
            same_field,
            default_enabled,
        });
    }
    images.sort_by(|a, b| a.name.cmp(&b.name).then(a.dataset_id.cmp(&b.dataset_id)));
    images
}

/// Ordered logical-image members below a container and whether each is derived.
///
/// An imported Endrov OST imageset is one image even in older 0.5 conversions, where its native
/// channel arrays have different grids and no 0.6 scene yet. Its explicit inventory therefore
/// takes precedence. Otherwise an OME-Zarr 0.6 scene is authoritative. Paths are restricted to
/// normal relative components so metadata cannot escape the authorized container.
pub(crate) fn logical_container_members(container: &Path) -> Option<Vec<(PathBuf, bool)>> {
    let file = std::fs::File::open(container.join("zarr.json")).ok()?;
    let mut bytes = Vec::new();
    file.take(newvolim_io::MAX_ROOT_METADATA_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > newvolim_io::MAX_ROOT_METADATA_BYTES {
        return None;
    }
    let raw: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let safe_path = |value: &serde_json::Value| {
        let relative = Path::new(value.as_str()?);
        relative
            .components()
            .all(|component| matches!(component, std::path::Component::Normal(_)))
            .then(|| container.join(relative))
    };
    if let Some(images) = raw
        .pointer("/attributes/img2omezarr/ost/images")
        .and_then(serde_json::Value::as_array)
    {
        let members = images
            .iter()
            .filter_map(|image| {
                safe_path(image.get("path")?).map(|path| {
                    let derived = image
                        .get("derived")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false);
                    (path, derived)
                })
            })
            .collect::<Vec<_>>();
        if !members.is_empty() {
            return Some(members);
        }
    }
    let metadata = read_dataset_metadata(container).ok()?;
    let scene = metadata.scene?;
    let members = scene
        .coordinate_transformations
        .into_iter()
        .flat_map(|transform| [transform.input, transform.output])
        .filter_map(|reference| reference.path)
        .filter_map(|path| safe_path(&serde_json::Value::String(path)))
        .map(|path| (path, false))
        .collect::<Vec<_>>();
    (!members.is_empty()).then_some(members)
}

/// A viewer-specific explicit channel-group ID, or the exact Incucyte reader naming schema.
/// Equal sizes alone never establish that two fields belong together.
fn channel_group_key(root: &Path) -> Option<String> {
    use std::io::Read;
    let file = std::fs::File::open(root.join("zarr.json"))
        .or_else(|_| std::fs::File::open(root.join(".zattrs")))
        .ok()?;
    let mut bytes = Vec::new();
    file.take(newvolim_io::MAX_ROOT_METADATA_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > newvolim_io::MAX_ROOT_METADATA_BYTES {
        return None;
    }
    let raw: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let attrs = raw.get("attributes").unwrap_or(&raw);
    if let Some(id) = attrs
        .pointer("/rozt/channelGroup")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(format!("explicit:{id}"));
    }
    let metadata = read_dataset_metadata(root).ok()?;
    let name = metadata.multiscales.first()?.name.as_deref()?;
    let words: Vec<_> = name.split_whitespace().collect();
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if words.len() == 6
        && words[0] == "Vessel"
        && digits(words[1])
        && words[3] == "Site"
        && digits(words[4])
        && matches!(words[5], "Fluorescence" | "Phase" | "Seed")
    {
        return Some(format!("incucyte:{}", words[..5].join(" ")));
    }
    None
}

type ImageGrid = Vec<(String, Option<String>, u64, Vec<f64>)>;
/// Compare non-channel axes, shapes, units and composed physical transforms. Pixel types and
/// channel counts deliberately do not participate; each source retains its own pyramid.
fn image_grid(root: &Path) -> Option<ImageGrid> {
    let metadata = read_dataset_metadata(root).ok()?;
    let scale = metadata.multiscales.first()?;
    let array = read_array_info(root, &scale.datasets.first()?.path).ok()?;
    if array.shape.len() != scale.axes.len() {
        return None;
    }
    let transform = level_transform(scale, 0).ok()?;
    let mut axes: Vec<_> = scale
        .axes
        .iter()
        .enumerate()
        .filter(|(_, a)| a.kind.as_deref() != Some("channel") && a.name != "c")
        .collect();
    axes.sort_by(|a, b| a.1.name.cmp(&b.1.name));
    let matrix = transform.matrix();
    let dimensions = scale.axes.len();
    let mut grid = Vec::new();
    for (index, axis) in &axes {
        // A spatial coordinate depending on the channel index cannot share one field grid.
        if scale.axes.iter().enumerate().any(|(i, a)| {
            (a.kind.as_deref() == Some("channel") || a.name == "c") && matrix[*index][i] != 0.
        }) {
            return None;
        }
        let row = axes
            .iter()
            .map(|(i, _)| matrix[*index][*i])
            .chain(std::iter::once(matrix[*index][dimensions]))
            .collect();
        grid.push((
            axis.name.clone(),
            axis.unit.clone(),
            array.shape[*index],
            row,
        ));
    }
    Some(grid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn image(path: &Path, name: &str) {
        std::fs::create_dir_all(path).unwrap();
        std::fs::write(path.join("zarr.json"), serde_json::to_vec(&json!({
            "zarr_format":3,"node_type":"group","attributes":{"ome":{
                "multiscales":[{"name":name,"axes":[{"name":"y"},{"name":"x"}],"datasets":[{"path":"0"}]}],
                "omero":{"channels":[{"label":"Phase"}]}
            }}
        })).unwrap()).unwrap();
    }
    fn grid(path: &Path, name: &str, dtype: &str, channels: u64, spacing: f64) {
        image(path, name);
        let mut root: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path.join("zarr.json")).unwrap()).unwrap();
        root["attributes"]["ome"]["multiscales"][0] = json!({"name":name,"axes":[{"name":"t","type":"time","unit":"second"},{"name":"c","type":"channel"},{"name":"y","type":"space","unit":"micrometer"},{"name":"x","type":"space","unit":"micrometer"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[7200.,1.,spacing,spacing]}]}]});
        std::fs::write(path.join("zarr.json"), serde_json::to_vec(&root).unwrap()).unwrap();
        std::fs::create_dir_all(path.join("0")).unwrap();
        std::fs::write(path.join("0/zarr.json"), serde_json::to_vec(&json!({"zarr_format":3,"node_type":"array","shape":[27,channels,1040,1408],"data_type":dtype,"chunk_grid":{"name":"regular","configuration":{"chunk_shape":[1,1,1040,1408]}}})).unwrap()).unwrap();
    }
    #[test]
    fn only_same_site_with_matching_time_and_space_is_a_channel_companion() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("0");
        let phase = dir.path().join("1");
        let other_site = dir.path().join("3");
        let bad_grid = dir.path().join("4");
        grid(
            &root,
            "Vessel 3983 B2 Site 1 Fluorescence",
            "uint16",
            2,
            1.244,
        );
        grid(&phase, "Vessel 3983 B2 Site 1 Phase", "uint8", 1, 1.244);
        grid(
            &other_site,
            "Vessel 3983 B2 Site 2 Phase",
            "uint8",
            1,
            1.244,
        );
        grid(&bad_grid, "Vessel 3983 B2 Site 1 Seed", "uint16", 1, 2.488);
        let found = sibling_images(
            &root,
            vec![
                ("phase".into(), phase),
                ("other-site".into(), other_site),
                ("bad-grid".into(), bad_grid),
            ],
        );
        assert!(
            found
                .iter()
                .find(|i| i.dataset_id == "phase")
                .unwrap()
                .same_field
        );
        assert!(
            !found
                .iter()
                .find(|i| i.dataset_id == "phase")
                .unwrap()
                .default_enabled
        );
        assert!(
            !found
                .iter()
                .find(|i| i.dataset_id == "other-site")
                .unwrap()
                .same_field
        );
        assert!(
            !found
                .iter()
                .find(|i| i.dataset_id == "bad-grid")
                .unwrap()
                .same_field
        );
    }
    #[test]
    fn explicit_group_ids_work_without_vendor_names_but_not_equal_shapes_alone() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("0");
        let phase = dir.path().join("1");
        grid(&root, "Fluorescence", "uint16", 2, 1.244);
        grid(&phase, "Transmitted light", "uint8", 1, 1.244);
        assert!(!sibling_images(&root, vec![("phase".into(), phase.clone())])[0].same_field);
        for path in [&root, &phase] {
            let file = path.join("zarr.json");
            let mut value: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
            value["attributes"]["rozt"] = json!({"channelGroup":"field-1"});
            std::fs::write(file, serde_json::to_vec(&value).unwrap()).unwrap();
        }
        assert!(sibling_images(&root, vec![("phase".into(), phase)])[0].same_field);
    }

    #[test]
    fn explicit_06_scene_groups_native_images_with_different_grids() {
        let dir = tempfile::tempdir().unwrap();
        let dic = dir.path().join("DIC");
        let gfp = dir.path().join("GFP");
        grid(&dic, "DIC", "uint8", 1, 0.25);
        grid(&gfp, "GFP", "uint16", 1, 0.5);
        std::fs::write(
            dir.path().join("zarr.json"),
            serde_json::to_vec(&json!({
                "zarr_format":3,
                "node_type":"group",
                "attributes":{"ome":{
                    "version":"0.6",
                    "scene":{
                        "coordinateSystems":[],
                        "coordinateTransformations":[
                            {"type":"identity","input":{"path":"DIC","name":"physical"},"output":{"name":"recording"}},
                            {"type":"identity","input":{"path":"GFP","name":"physical"},"output":{"name":"recording"}}
                        ]
                    }
                }}
            }))
            .unwrap(),
        )
        .unwrap();
        let found = sibling_images(&dic, vec![("gfp".into(), gfp)]);
        assert_eq!(found.len(), 1);
        assert!(found[0].same_field);
    }

    #[test]
    fn ost_inventory_is_one_image_and_derived_channels_start_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let dic = dir.path().join("DIC");
        let gfp = dir.path().join("GFP");
        let projection = dir.path().join("GFPmax");
        let unrelated = dir.path().join("scratch");
        grid(&dic, "DIC", "uint8", 1, 0.25);
        grid(&gfp, "GFP", "uint16", 1, 0.5);
        grid(&projection, "GFPmax", "uint8", 1, 0.5);
        grid(&unrelated, "scratch", "uint8", 1, 0.25);
        for (path, label) in [(&gfp, "GFP"), (&projection, "GFPmax")] {
            let file = path.join("zarr.json");
            let mut value: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
            value["attributes"]["ome"]["omero"]["channels"][0]["label"] = json!(label);
            std::fs::write(file, serde_json::to_vec(&value).unwrap()).unwrap();
        }
        std::fs::write(
            dir.path().join("zarr.json"),
            serde_json::to_vec(&json!({
                "zarr_format":3,
                "node_type":"group",
                "attributes":{
                    "ome":{"version":"0.5"},
                    "img2omezarr":{"ost":{"recording":"embryo", "images":[
                        {"path":"DIC", "channel":"DIC", "derived":false},
                        {"path":"GFP", "channel":"GFP", "derived":false},
                        {"path":"GFPmax", "channel":"GFPmax", "derived":true}
                    ]}}
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let found = sibling_images(
            &dic,
            vec![
                ("gfp".into(), gfp),
                ("projection".into(), projection),
                ("scratch".into(), unrelated),
            ],
        );

        assert_eq!(found.len(), 2, "arbitrary sibling arrays stay internal");
        assert!(found.iter().all(|image| image.same_field));
        assert!(
            found
                .iter()
                .find(|image| image.dataset_id == "gfp")
                .unwrap()
                .default_enabled
        );
        assert!(
            !found
                .iter()
                .find(|image| image.dataset_id == "projection")
                .unwrap()
                .default_enabled
        );
    }

    #[test]
    fn lists_only_registered_siblings_with_readable_names_and_deduplicates_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let primary = dir.path().join("B/2/0");
        let phase = dir.path().join("B/2/1");
        let unregistered = dir.path().join("B/2/2");
        let different_well = dir.path().join("B/3/0");
        image(&primary, "Fluorescence");
        image(&phase, "Site 1 Phase");
        image(&unregistered, "Seed");
        image(&different_well, "Other well");
        let found = sibling_images(
            &primary,
            vec![
                ("primary".into(), primary.clone()),
                ("primary-alias".into(), primary.clone()),
                ("phase".into(), phase.clone()),
                ("phase-alias".into(), phase),
                ("other".into(), different_well),
            ],
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].dataset_id, "phase");
        assert_eq!(found[0].name, "Site 1 Phase");
        assert_eq!(found[0].channels, ["Phase"]);
    }
    #[test]
    fn skips_non_image_groups_and_falls_back_to_dataset_id_for_unnamed_images() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("0");
        let unnamed = dir.path().join("1");
        image(&unnamed, "  ");
        let invalid = dir.path().join("2");
        std::fs::create_dir_all(&invalid).unwrap();
        let found = sibling_images(
            &root,
            vec![("unnamed".into(), unnamed), ("invalid".into(), invalid)],
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "unnamed");
    }
}
