use super::core::dataset_route_path;
use super::{encode_path, route_path};
use newvolim_api_contracts::endpoints;

pub fn movies_url(origin: &str, dataset: &str) -> String {
    dataset_route_path::<endpoints::MoviesList>(origin, dataset)
}

pub fn bookmarks_url(origin: &str, dataset: &str) -> String {
    dataset_route_path::<endpoints::BookmarksList>(origin, dataset)
}

pub fn bookmark_url(origin: &str, dataset: &str, id: &str) -> String {
    format!("{}/{}", bookmarks_url(origin, dataset), encode_path(id))
}

pub fn bookmark_share_url(origin: &str, dataset: &str, id: &str) -> String {
    format!(
        "{}/{}/shares",
        bookmarks_url(origin, dataset),
        encode_path(id)
    )
}

pub fn shared_views_url(origin: &str, dataset: &str) -> String {
    dataset_route_path::<endpoints::SharedViewsList>(origin, dataset)
}

pub fn shared_view_url(origin: &str, token: &str) -> String {
    route_path::<endpoints::SharedViewsGet>(
        origin,
        &endpoints::TokenPath {
            token: token.into(),
        },
    )
}

pub fn movie_url(origin: &str, dataset: &str, id: &str) -> String {
    format!("{}/{}", movies_url(origin, dataset), encode_path(id))
}

pub fn movie_keyframe_thumbnail_url(
    origin: &str,
    dataset: &str,
    movie_id: &str,
    keyframe_id: &str,
    revision: u64,
) -> String {
    format!(
        "{}/{}/keyframes/{}/thumbnail?v={revision}",
        movies_url(origin, dataset),
        encode_path(movie_id),
        encode_path(keyframe_id),
    )
}
