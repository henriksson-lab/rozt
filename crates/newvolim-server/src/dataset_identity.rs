use std::path::{Path, PathBuf};

use newvolim_protocol::CanonicalDatasetId;
use sha2::{Digest, Sha256};

fn digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

fn physical_key(path: &Path) -> Result<String, String> {
    let metadata = std::fs::metadata(path)
        .map_err(|error| format!("read dataset identity {}: {error}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        return Ok(format!("local-unix:{}:{}", metadata.dev(), metadata.ino()));
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        let canonical = std::fs::canonicalize(path)
            .map_err(|error| format!("canonicalize dataset identity: {error}"))?;
        Ok(format!("local-path:{}", canonical.display()))
    }
}

/// Stable local identity. Unix filesystem object identity survives rename and source-root
/// reconfiguration; paths remain presentation locators rather than identity material.
pub fn stable_dataset_id(path: &Path) -> Result<CanonicalDatasetId, String> {
    stable_dataset_identity(path).map(|(id, _)| id)
}

pub fn stable_dataset_identity(path: &Path) -> Result<(CanonicalDatasetId, String), String> {
    let physical_key = physical_key(path)?;
    let id =
        CanonicalDatasetId::new(format!("ds_{}", digest(&physical_key))).map_err(str::to_owned)?;
    Ok((id, physical_key))
}

/// Deterministically disambiguish the theoretical case where two distinct physical keys produce
/// the same base identifier. Sorting makes the result independent of discovery order.
pub fn disambiguate_collisions(
    candidates: impl IntoIterator<Item = (CanonicalDatasetId, String, PathBuf)>,
) -> Vec<(CanonicalDatasetId, PathBuf)> {
    let mut candidates = candidates.into_iter().collect::<Vec<_>>();
    candidates.sort_by(|left, right| left.0.cmp(&right.0).then(left.1.cmp(&right.1)));
    let mut output = Vec::with_capacity(candidates.len());
    let mut previous: Option<(CanonicalDatasetId, String, CanonicalDatasetId)> = None;
    for (base, physical_key, path) in candidates {
        let id = match &previous {
            Some((previous_base, previous_key, assigned))
                if previous_base == &base && previous_key == &physical_key =>
            {
                assigned.clone()
            }
            Some((previous_base, _, _)) if previous_base == &base => CanonicalDatasetId::new(
                format!("{}_{}", base.as_str(), &digest(&physical_key)[..16]),
            )
            .expect("stable collision ID is valid"),
            _ => base.clone(),
        };
        previous = Some((base, physical_key, id.clone()));
        output.push((id, path));
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn identity_survives_move_and_source_root_change() {
        let temporary = tempfile::tempdir().unwrap();
        let first_root = temporary.path().join("source-a");
        let second_root = temporary.path().join("source-b");
        std::fs::create_dir_all(&first_root).unwrap();
        std::fs::create_dir_all(&second_root).unwrap();
        let before = first_root.join("cells.ome.zarr");
        std::fs::create_dir(&before).unwrap();
        let id = stable_dataset_id(&before).unwrap();
        let after = second_root.join("renamed.ome.zarr");
        std::fs::rename(&before, &after).unwrap();
        assert_eq!(stable_dataset_id(&after).unwrap(), id);
    }

    #[test]
    fn collision_resolution_is_discovery_order_independent() {
        let base = CanonicalDatasetId::new("ds_collision".into()).unwrap();
        let forward = disambiguate_collisions([
            (base.clone(), "physical-b".into(), PathBuf::from("b")),
            (base.clone(), "physical-a".into(), PathBuf::from("a")),
        ]);
        let reverse = disambiguate_collisions([
            (base.clone(), "physical-a".into(), PathBuf::from("a")),
            (base, "physical-b".into(), PathBuf::from("b")),
        ]);
        assert_eq!(forward, reverse);
        assert_ne!(forward[0].0, forward[1].0);
    }

    #[test]
    fn aliases_of_one_physical_dataset_share_the_disambiguated_id() {
        let base = CanonicalDatasetId::new("ds_collision".into()).unwrap();
        let resolved = disambiguate_collisions([
            (base.clone(), "physical-a".into(), PathBuf::from("a")),
            (base.clone(), "physical-b".into(), PathBuf::from("b-one")),
            (base, "physical-b".into(), PathBuf::from("b-two")),
        ]);
        assert_ne!(resolved[0].0, resolved[1].0);
        assert_eq!(resolved[1].0, resolved[2].0);
    }
}
