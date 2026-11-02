//! Render request identity and active-tab presentation state.

use super::resources::SessionResources;
use crate::app::core::render_identity::{
    VolumeChannelProfileKey, VolumePresentationKey, VolumeProfileKey,
};
use crate::workspace_presentation::Renderer;
use leptos::prelude::{GetUntracked, ReadSignal};
use newvolim_protocol::SceneSnapshot;

/// Owns render request IDs and the keys that admit asynchronous presentations.
///
/// Scene construction stays with scene orchestration. Once constructed, its admission identity is
/// derived solely from the active tab's durable render/resource state here.
#[derive(Clone, Copy)]
pub(in crate::app) struct RenderLifecycleController {
    dataset: ReadSignal<Option<String>>,
    resources: SessionResources,
}

impl RenderLifecycleController {
    pub(in crate::app) fn new(
        dataset: ReadSignal<Option<String>>,
        resources: SessionResources,
    ) -> Self {
        Self { dataset, resources }
    }

    pub(in crate::app) fn allocate_request_id(self) -> u64 {
        self.resources.render().transport().allocate_request_id()
    }

    pub(in crate::app) fn send_binary(
        self,
        message: newvolim_protocol::FrameSocketBinaryCommand,
    ) -> Result<(), String> {
        let bytes = crate::transport::core::encode_websocket_binary::<
            newvolim_api_contracts::endpoints::FrameSocket,
        >(&message)?;
        let Some(socket) = self.resources.render().transport().socket() else {
            return Ok(());
        };
        let mut inner = socket.borrow_mut();
        if inner.open {
            inner
                .ws
                .send_with_u8_array(&bytes)
                .map_err(|error| format!("frame socket binary send: {error:?}"))?;
        } else {
            inner.queued_binary.push(bytes);
        }
        Ok(())
    }

    pub(in crate::app) fn effective_focus(self) -> [f64; 3] {
        if self
            .resources
            .presentation()
            .volume_center_locked()
            .get_untracked()
        {
            self.resources.workspace().focus.get_untracked()
        } else {
            self.resources.presentation().volume_focus().get_untracked()
        }
    }

    pub(in crate::app) fn presentation_key(self, scene: SceneSnapshot) -> VolumePresentationKey {
        let identity = self.resources.workspace().identity.get_untracked();
        VolumePresentationKey {
            dataset: self.dataset.get_untracked(),
            source_revision: self.resources.workspace().source_revision.get_untracked(),
            workspace_token: identity.as_ref().map_or(0, |identity| identity.token),
            orientation: scene.camera.orientation.map(f32::to_bits),
            focus: scene.camera.focus_xyz.map(f64::to_bits),
            zoom: scene.camera.zoom.to_bits(),
            projection: match scene.camera.projection {
                newvolim_protocol::MovieProjection::Orthographic => 0,
                newvolim_protocol::MovieProjection::Perspective => 1,
            },
            timepoint: scene.timepoint,
            depth_scale: scene.depth_scale.to_bits(),
            tile_revision: self.resources.runtime().tile_generation().get_untracked(),
            label_content_revision: self
                .resources
                .features()
                .label_content_revision()
                .get_untracked(),
            label_presentation_revision: self
                .resources
                .features()
                .label_presentation_revision()
                .get_untracked(),
            object_presentation_revision: self
                .resources
                .measurements()
                .object_presentation_revision()
                .get_untracked(),
            image_volume_visible: self
                .resources
                .presentation()
                .image_volume_visible()
                .get_untracked(),
            instance_overlay_revision: self
                .resources
                .placement()
                .overlay_revision()
                .get_untracked(),
        }
    }

    pub(in crate::app) fn interaction_profile_key(
        self,
        channels: Vec<VolumeChannelProfileKey>,
        selected_labels: usize,
        object_overlays: usize,
        instance_overlays: usize,
    ) -> VolumeProfileKey {
        VolumeProfileKey {
            dataset: self.dataset.get_untracked(),
            browser: self.resources.presentation().renderer().get_untracked() == Renderer::Browser,
            image_volume_visible: self
                .resources
                .presentation()
                .image_volume_visible()
                .get_untracked(),
            depth_scale: self
                .resources
                .runtime()
                .depth_scale()
                .get_untracked()
                .to_bits(),
            channels,
            selected_labels,
            object_overlays,
            instance_overlays,
        }
    }
}
