use crate::transport::core::{dataset_route_path, empty_route_path, route_path};
use newvolim_api_contracts::domains::catalog as endpoints;

pub(crate) fn auth_session_url(origin: &str) -> String {
    empty_route_path::<endpoints::AuthSessionRoute>(origin)
}

pub(crate) fn auth_login_url(origin: &str) -> String {
    empty_route_path::<endpoints::AuthLogin>(origin)
}

pub(crate) fn auth_guest_url(origin: &str) -> String {
    empty_route_path::<endpoints::AuthGuest>(origin)
}

pub(crate) fn auth_logout_url(origin: &str) -> String {
    empty_route_path::<endpoints::AuthLogout>(origin)
}

pub(crate) fn datasets_url(origin: &str) -> String {
    empty_route_path::<endpoints::ListDatasets>(origin)
}

pub(crate) fn datasets_rescan_url(origin: &str, full: bool) -> String {
    format!(
        "{}{}",
        empty_route_path::<endpoints::DatasetsScanStatus>(origin),
        if full { "?full=true" } else { "" }
    )
}

pub(crate) fn catalog_directories_url(origin: &str, source: &str) -> String {
    route_path::<endpoints::CatalogDirectories>(
        origin,
        &endpoints::CatalogSourcePath {
            source: source.into(),
        },
    )
}

pub(crate) fn catalog_create_directory_url(origin: &str) -> String {
    empty_route_path::<endpoints::CatalogCreateDirectory>(origin)
}

pub(crate) fn catalog_move_url(origin: &str) -> String {
    empty_route_path::<endpoints::CatalogMove>(origin)
}

pub(crate) fn channels_url(origin: &str, dataset: &str) -> String {
    dataset_route_path::<endpoints::DisplayChannels>(origin, dataset)
}

pub(crate) fn image_group_url(origin: &str, dataset: &str) -> String {
    dataset_route_path::<endpoints::DatasetImageGroup>(origin, dataset)
}

pub(crate) fn dataset_image_url(origin: &str, dataset: &str) -> String {
    dataset_route_path::<endpoints::DatasetImageDescriptor>(origin, dataset)
}

pub(crate) fn dataset_metadata_url(origin: &str, dataset: &str) -> String {
    dataset_route_path::<endpoints::DatasetMetadataGet>(origin, dataset)
}

pub(crate) fn datasets_metadata_url(origin: &str) -> String {
    empty_route_path::<endpoints::DatasetsMetadataPatch>(origin)
}

pub(crate) fn datasets_metadata_refresh_url(origin: &str) -> String {
    empty_route_path::<endpoints::DatasetsMetadataRefresh>(origin)
}
