//! Identity and completion ordering for streamed frames. Scene invalidation is strict; camera
//! requests may overlap without discarding every completed frame while the user keeps moving.
use std::collections::VecDeque;

/// The installed socket scene captures server-owned annotation state as well as its wire payload.
/// Explicit content refreshes must replace that capture even when the payload itself is unchanged;
/// camera-only requests can continue to reuse its immutable prepared geometry.
#[derive(Clone, Debug)]
pub(crate) struct InstalledScene<S> {
    pub(crate) revision: u64,
    pub(crate) refresh_revision: u64,
    pub(crate) scene: S,
}
impl<S: PartialEq> InstalledScene<S> {
    pub(crate) fn matches(&self, scene: &S, refresh_revision: u64) -> bool {
        self.scene == *scene && self.refresh_revision == refresh_revision
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct FramePresentationKey<S, C> {
    pub(crate) scene: S,
    pub(crate) camera: C,
}

impl<S: Eq, C> FramePresentationKey<S, C> {
    pub(crate) fn same_scene(&self, other: &Self) -> bool {
        self.scene == other.scene
    }
}

impl<S: Eq, C: Eq> FramePresentationKey<S, C> {
    pub(crate) fn matches_target(
        &self,
        requested: &Self,
        own_size: [u32; 2],
        requested_size: [u32; 2],
    ) -> bool {
        self == requested && own_size == requested_size
    }

    pub(crate) fn reusable_final_for(
        &self,
        requested: &Self,
        cached_size: [u32; 2],
        requested_size: [u32; 2],
        progress: newvolim_protocol::FrameProgress,
        codec: newvolim_protocol::FrameCodec,
    ) -> bool {
        progress == newvolim_protocol::FrameProgress::Final
            && codec != newvolim_protocol::FrameCodec::LossyWebp
            && self.matches_target(requested, cached_size, requested_size)
    }
}

/// Volume display identity, excluding the independently keyed camera and 2D slice navigation.
/// Keep the serialized recipe rather than a digest so correctness does not depend on collisions.
pub(crate) fn display_recipe_key(scene: &newvolim_protocol::SceneSnapshot) -> std::sync::Arc<str> {
    let mut recipe = scene.clone();
    recipe.camera.orientation = [0.0, 0.0, 0.0, 1.0];
    recipe.camera.focus_xyz = [0.0; 3];
    recipe.camera.zoom = 1.0;
    // Slices belong to the orthogonal panes. The 3D renderer receives its camera
    // focus separately, and changing slice positions does not change volume content.
    recipe.slices_xyz = [0.0; 3];
    serde_json::to_string(&recipe)
        .expect("typed scientific scene serializes")
        .into()
}

/// Only metadata is retained, never encoded image payloads. At most 128 requests can supply
/// provenance for a delayed response; socket/source revision admission remains a separate gate.
#[derive(Clone, Debug)]
pub(crate) struct FrameRequestHistory<T>(VecDeque<(u64, T)>);

impl<T> Default for FrameRequestHistory<T> {
    fn default() -> Self {
        Self(VecDeque::new())
    }
}

impl<T> FrameRequestHistory<T> {
    pub(crate) fn insert(&mut self, id: u64, value: T) {
        self.0.push_back((id, value));
        while self.0.len() > 128 {
            self.0.pop_front();
        }
    }
    pub(crate) fn get(&self, id: u64) -> Option<&T> {
        self.0
            .iter()
            .rev()
            .find(|(request, _)| *request == id)
            .map(|(_, value)| value)
    }
    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DecodeTicket {
    epoch: u64,
    sequence: u64,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct FramePresentationOrder {
    epoch: u64,
    next: u64,
    committed: u64,
}

impl FramePresentationOrder {
    pub(crate) fn begin(&mut self) -> DecodeTicket {
        self.next += 1;
        DecodeTicket {
            epoch: self.epoch,
            sequence: self.next,
        }
    }
    pub(crate) fn commit(&mut self, ticket: DecodeTicket) -> bool {
        if ticket.epoch != self.epoch || ticket.sequence <= self.committed {
            return false;
        }
        self.committed = ticket.sequence;
        true
    }
    pub(crate) fn reset(&mut self) {
        self.epoch += 1;
        self.next = 0;
        self.committed = 0;
    }
}

/// A refining image and its final attachment can share a request ID. Advance progress within
/// that request without accepting a duplicate or allowing an older camera to move backward.
#[derive(Clone, Debug, Default)]
pub(crate) struct FrameAdmissionOrder(Option<(u64, newvolim_protocol::FrameProgress)>);

impl FrameAdmissionOrder {
    pub(crate) fn admit(&mut self, id: u64, progress: newvolim_protocol::FrameProgress) -> bool {
        if id == 0
            || self.0.is_some_and(|(last, stage)| {
                id < last || (id == last && progress as u8 <= stage as u8)
            })
        {
            return false;
        }
        self.0 = Some((id, progress));
        true
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn retained_scene_refresh_rebinds_server_owned_annotations_without_camera_churn() {
        let installed = super::InstalledScene {
            revision: 42,
            refresh_revision: 7,
            scene: "same wire payload",
        };
        assert!(
            installed.matches(&"same wire payload", 7),
            "camera-only reuse retains geometry"
        );
        assert!(
            !installed.matches(&"same wire payload", 8),
            "hide/show edits must recapture server annotations"
        );
        assert!(
            !installed.matches(&"new recipe", 7),
            "wire scene changes also rebind"
        );
        assert_eq!(
            installed.revision, 42,
            "old revision stays available for explicit retirement"
        );
    }

    use super::*;

    #[test]
    fn motion_does_not_invalidate_scene_but_content_changes_do() {
        let old = FramePresentationKey {
            scene: ("source-v1", "labels-v1", 4),
            camera: 0,
        };
        let newer = FramePresentationKey {
            camera: 1,
            ..old.clone()
        };
        assert_ne!(old, newer);
        assert!(old.same_scene(&newer));
        for scene in [
            ("source-v2", "labels-v1", 4),
            ("source-v1", "labels-v2", 4),
            ("source-v1", "labels-v1", 5),
        ] {
            assert!(!old.same_scene(&FramePresentationKey { scene, camera: 0 }));
        }
    }

    #[test]
    fn slow_completion_is_useful_until_a_newer_frame_commits() {
        let mut order = FramePresentationOrder::default();
        let first = order.begin();
        let second = order.begin();
        assert!(
            order.commit(first),
            "starting a newer decode must not starve the first completion"
        );
        assert!(order.commit(second));
        assert!(
            !order.commit(first),
            "late old completion must never overwrite a newer image"
        );
        let third = order.begin();
        let fourth = order.begin();
        assert!(order.commit(fourth));
        assert!(!order.commit(third));
        let retired = order.begin();
        order.reset();
        assert!(
            !order.commit(retired),
            "tab/canvas authority reset invalidates pending decodes"
        );
        let next = order.begin();
        assert!(order.commit(next));
    }

    #[test]
    fn final_attachment_advances_the_same_request_without_duplicate_or_camera_regression() {
        use newvolim_protocol::FrameProgress::{Final, Preview, Refining};
        let mut order = FrameAdmissionOrder::default();
        assert!(order.admit(10, Refining));
        assert!(
            order.admit(10, Final),
            "final image must complete the refining request"
        );
        assert!(!order.admit(10, Final));
        assert!(!order.admit(10, Preview));
        assert!(order.admit(11, Preview));
        assert!(!order.admit(10, Final));
        assert!(order.admit(11, Final));
    }

    #[test]
    fn display_recipe_tracks_3d_only_channel_edits_but_not_camera_pose() {
        let mut scene: newvolim_protocol::SceneSnapshot = serde_json::from_value(serde_json::json!({
            "camera":{"orientation":[0,0,0,1],"focusXyz":[1,2,3],"zoom":1},
            "timepoint":0,"layers":[],"labelStyles":[],"objectOverlays":[],
            "channels":[{"datasetId":"d","layerKey":"image:primary","sourceIndexFallback":0,
                "enabled":true,"volumeEnabled":true,"color":[1,1,1],"window":[0,100],"opacity":1}]
        })).unwrap();
        let original = display_recipe_key(&scene);
        scene.camera.focus_xyz = [3.0, 4.0, 5.0];
        scene.camera.zoom = 2.0;
        scene.slices_xyz = [30.0, 40.0, 50.0];
        assert_eq!(original, display_recipe_key(&scene));
        scene.channels[0].volume_enabled = false;
        assert_ne!(original, display_recipe_key(&scene));
        scene.channels[0].volume_enabled = true;
        scene.channels[0].rendering_mode = "isosurface".into();
        assert_ne!(original, display_recipe_key(&scene));
        scene.channels[0].rendering_mode.clear();
        scene.channels[0].window[1] = 200.0;
        assert_ne!(original, display_recipe_key(&scene));
    }

    #[test]
    fn only_exact_final_camera_and_extent_can_skip_another_render() {
        use newvolim_protocol::FrameCodec::{LosslessWebp, LossyWebp};
        use newvolim_protocol::FrameProgress::{Final, Preview, Refining};
        let key = FramePresentationKey {
            scene: "source-and-display-v1",
            camera: 7,
        };
        assert!(key.reusable_final_for(&key, [1600, 1000], [1600, 1000], Final, LosslessWebp));
        assert!(
            !key.reusable_final_for(&key, [1600, 1000], [1600, 1000], Final, LossyWebp),
            "lossy previews cannot replace a lossless final"
        );
        assert!(!key.reusable_final_for(&key, [800, 500], [1600, 1000], Final, LosslessWebp));
        for stage in [Preview, Refining] {
            assert!(!key.reusable_final_for(&key, [1600, 1000], [1600, 1000], stage, LosslessWebp));
        }
        assert!(!key.reusable_final_for(
            &FramePresentationKey {
                camera: 8,
                ..key.clone()
            },
            [1600, 1000],
            [1600, 1000],
            Final,
            LosslessWebp
        ));
        assert!(!key.reusable_final_for(
            &FramePresentationKey {
                scene: "source-and-display-v2",
                ..key.clone()
            },
            [1600, 1000],
            [1600, 1000],
            Final,
            LosslessWebp
        ));
    }

    #[test]
    fn delayed_frames_keep_their_own_bounded_request_provenance() {
        let mut history = FrameRequestHistory::default();
        for id in 1..=130 {
            history.insert(id, format!("camera-{id}"));
        }
        assert!(history.get(2).is_none());
        assert_eq!(history.get(3).unwrap(), "camera-3");
        assert_eq!(history.get(129).unwrap(), "camera-129");
        assert_eq!(history.0.len(), 128);
        history.clear();
        assert!(history.get(130).is_none());
    }
}
