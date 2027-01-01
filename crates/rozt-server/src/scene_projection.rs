//! Pure projection from portable session state to the dataset scene API model.

use rozt_portable::session::LocalSession;
use rozt_protocol::SceneSettings;

pub(crate) fn scene_settings(session: &LocalSession) -> SceneSettings {
    SceneSettings {
        depth_scale: session.depth_scale(),
        timepoint: session.timepoint(),
        timepoint_count: session.timepoint_count(),
        time_selection_policy: session.time_selection_policy(),
    }
}
