use super::core::{dataset_route_path, empty_route_path, route_path};
use newvolim_api_contracts::endpoints;

pub fn auth_session_url(origin: &str) -> String {
    empty_route_path::<endpoints::AuthSessionRoute>(origin)
}

pub fn auth_login_url(origin: &str) -> String {
    empty_route_path::<endpoints::AuthLogin>(origin)
}

pub fn auth_guest_url(origin: &str) -> String {
    empty_route_path::<endpoints::AuthGuest>(origin)
}

pub fn auth_logout_url(origin: &str) -> String {
    empty_route_path::<endpoints::AuthLogout>(origin)
}

pub fn datasets_url(origin: &str) -> String {
    empty_route_path::<endpoints::ListDatasets>(origin)
}

pub fn datasets_rescan_url(origin: &str, full: bool) -> String {
    format!(
        "{}{}",
        empty_route_path::<endpoints::DatasetsScanStatus>(origin),
        if full { "?full=true" } else { "" }
    )
}

pub fn catalog_directories_url(origin: &str, source: &str) -> String {
    route_path::<endpoints::CatalogDirectories>(
        origin,
        &endpoints::CatalogSourcePath {
            source: source.into(),
        },
    )
}

pub fn catalog_create_directory_url(origin: &str) -> String {
    empty_route_path::<endpoints::CatalogCreateDirectory>(origin)
}

pub fn catalog_move_url(origin: &str) -> String {
    empty_route_path::<endpoints::CatalogMove>(origin)
}

pub fn channels_url(origin: &str, dataset: &str) -> String {
    dataset_route_path::<endpoints::DisplayChannels>(origin, dataset)
}

pub fn image_group_url(origin: &str, dataset: &str) -> String {
    dataset_route_path::<endpoints::DatasetImageGroup>(origin, dataset)
}

pub fn dataset_image_url(origin: &str, dataset: &str) -> String {
    dataset_route_path::<endpoints::DatasetImageDescriptor>(origin, dataset)
}

pub fn dataset_metadata_url(origin: &str, dataset: &str) -> String {
    dataset_route_path::<endpoints::DatasetMetadataGet>(origin, dataset)
}

pub fn datasets_metadata_url(origin: &str) -> String {
    empty_route_path::<endpoints::DatasetsMetadataPatch>(origin)
}

pub fn datasets_metadata_refresh_url(origin: &str) -> String {
    empty_route_path::<endpoints::DatasetsMetadataRefresh>(origin)
}
