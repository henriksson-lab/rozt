use crate::dataset_identity;
use newvolim_protocol::CanonicalDatasetId;
use std::{collections::HashMap, path::PathBuf};

#[derive(Clone, Debug, Default)]
pub(crate) struct CatalogIdentityIndex {
    pub(crate) by_id: HashMap<CanonicalDatasetId, (String, PathBuf, PathBuf)>,
    pub(crate) legacy_routes: HashMap<String, CanonicalDatasetId>,
}

impl CatalogIdentityIndex {
    pub(crate) fn build(
        datasets: &HashMap<String, PathBuf>,
        overlays: &HashMap<String, PathBuf>,
    ) -> Result<Self, String> {
        let candidates = datasets
            .iter()
            .map(|(legacy_name, image_root)| {
                let feature_root = overlays
                    .get(legacy_name)
                    .cloned()
                    .unwrap_or_else(|| image_root.clone());
                // Catalog discovery can encounter the same physical store through two symlinked
                // source paths. Identity intentionally follows the filesystem object, so its
                // locators must be canonical too; otherwise harmless aliases look like an ID
                // collision and prevent the server from starting.
                let image_root = std::fs::canonicalize(image_root).map_err(|error| {
                    format!("resolve dataset locator {}: {error}", image_root.display())
                })?;
                let feature_root = std::fs::canonicalize(&feature_root).map_err(|error| {
                    format!(
                        "resolve feature locator {}: {error}",
                        feature_root.display()
                    )
                })?;
                // Features may be redirected to a writable overlay, but adding/removing that
                // locator must never change the identity of the image it annotates.
                let (base_id, physical_key) =
                    dataset_identity::stable_dataset_identity(&image_root)?;
                Ok::<_, String>((
                    base_id,
                    physical_key,
                    image_root.clone(),
                    legacy_name.clone(),
                    image_root,
                    feature_root,
                ))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let resolved_ids = dataset_identity::disambiguate_collisions(candidates.iter().map(
            |(base_id, physical_key, identity_root, _, _, _)| {
                (base_id.clone(), physical_key.clone(), identity_root.clone())
            },
        ))
        .into_iter()
        .map(|(id, path)| (path, id))
        .collect::<HashMap<_, _>>();
        let mut candidates = candidates
            .into_iter()
            .map(
                |(_, _, identity_root, legacy_name, image_root, feature_root)| {
                    (
                        resolved_ids[&identity_root].clone(),
                        legacy_name,
                        image_root,
                        feature_root,
                    )
                },
            )
            .collect::<Vec<_>>();
        candidates.sort_by(|left, right| left.1.cmp(&right.1));
        let mut index = Self::default();
        for (id, legacy_name, image_root, feature_root) in candidates {
            // Equal resolved IDs mean equal physical keys: genuine hash collisions were already
            // disambiguated above. Some filesystems expose one object through multiple canonical
            // mount paths, so locator text is not a valid reason to reject the alias. Keep the
            // lexicographically first route as the opaque-ID locator and map every presentation
            // route to that same stable record.
            if !index.by_id.contains_key(&id) {
                index
                    .by_id
                    .insert(id.clone(), (legacy_name.clone(), image_root, feature_root));
            }
            index.legacy_routes.insert(legacy_name, id);
        }
        Ok(index)
    }
}
