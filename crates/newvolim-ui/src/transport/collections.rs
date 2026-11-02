use crate::transport::core::{dataset_route_path, empty_route_path, encode_path};
use newvolim_api_contracts::domains::analysis as endpoints;
use newvolim_protocol::ObjectRef;

pub(crate) fn collections_url(origin: &str) -> String {
    empty_route_path::<endpoints::CollectionsList>(origin)
}

pub(crate) fn collection_url(origin: &str, id: &str) -> String {
    format!("{}/{}", collections_url(origin), encode_path(id))
}

pub(crate) fn collection_refresh_metadata_url(origin: &str, id: &str) -> String {
    format!(
        "{}/{}/refresh-metadata",
        collections_url(origin),
        encode_path(id)
    )
}

pub(crate) fn collection_embedding_url(
    origin: &str,
    id: &str,
    embedding_id: &str,
    limit: u32,
) -> String {
    format!(
        "{}/{}/embeddings/{}?limit={limit}",
        collections_url(origin),
        encode_path(id),
        encode_path(embedding_id)
    )
}

pub(crate) fn collection_embedding_query_url(origin: &str, id: &str) -> String {
    format!(
        "{}/{}/query/embedding",
        collections_url(origin),
        encode_path(id)
    )
}

pub(crate) fn collection_histogram_query_url(origin: &str, id: &str) -> String {
    format!(
        "{}/{}/query/histogram",
        collections_url(origin),
        encode_path(id)
    )
}

pub(crate) fn collection_object_lookup_url(origin: &str, id: &str) -> String {
    format!(
        "{}/{}/query/objects",
        collections_url(origin),
        encode_path(id)
    )
}

pub(crate) fn collection_object_crop_url(
    origin: &str,
    collection_id: &str,
    collection_created_at_ms: u64,
    object: &ObjectRef,
    source_revision: &str,
    side: u32,
    contrast: [f64; 2],
    inverted: bool,
) -> String {
    let mut url = format!(
        "{}/{}/object-crop?collectionCreatedAtMs={collection_created_at_ms}&datasetId={}&tableId={}&identityDomain={}&objectId={}&side={side}&contrastLow={}&contrastHigh={}&invert={inverted}",
        collections_url(origin),
        encode_path(collection_id),
        encode_path(&object.dataset_id.0),
        encode_path(&object.table_id.0),
        encode_path(&object.identity_domain.0),
        object.object_id,
        contrast[0],
        contrast[1],
    );
    if let Some(timepoint) = object.timepoint {
        url.push_str(&format!("&timepoint={timepoint}"));
    }
    url.push_str("&sourceRevision=");
    url.push_str(&encode_path(source_revision));
    url
}

pub(crate) fn plates_url(origin: &str) -> String {
    empty_route_path::<endpoints::ListPlates>(origin)
}

pub(crate) fn plate_url(origin: &str, id: &str) -> String {
    format!(
        "{origin}{}",
        newvolim_api_contracts::render_path::<endpoints::GetPlate>(&endpoints::PlatePath {
            id: id.into()
        })
        .expect("plate path contract")
    )
}

pub(crate) fn dataset_thumbnail_url(origin: &str, dataset: &str, side: u32) -> String {
    format!(
        "{}?side={side}",
        dataset_route_path::<endpoints::DatasetsThumbnail>(origin, dataset)
    )
}
