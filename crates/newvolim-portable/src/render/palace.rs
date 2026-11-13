use super::model::NativePortableDrawRequest;
use super::rays::portable_world_camera;
use crate::session::LocalSession;

/// Backend adapter from renderer-owned CPU fragments to Palace's GPU packet. Renderer models and
/// compositors remain Palace-independent; only this boundary knows Palace packet identities.
pub(crate) fn prepare_palace_scene_overlay(
    width: u32,
    height: u32,
    camera: &newvolim_render::overlay::ProjectionCamera,
    set: &newvolim_render::overlay::MarkerSet,
) -> Result<palace_core::gpu::scene_overlay::SceneOverlayPacket, String> {
    use newvolim_render::overlay::SceneOverlayPassKind as RenderKind;
    use palace_core::gpu::scene_overlay::{SceneOverlayKind, SceneOverlayPacket, SceneOverlayPass};

    let _profile = super::profile::Span::new("marker_fragments", width, height);
    let fragments =
        newvolim_render::overlay::prepare_scene_overlay_fragments(width, height, camera, set)?;
    let pixels = fragments
        .width
        .checked_mul(fragments.height)
        .ok_or("scene-overlay dimensions overflow")?;
    let passes = fragments
        .passes
        .iter()
        .map(|pass| {
            let kind = match pass.kind {
                RenderKind::MaskSamples => SceneOverlayKind::MaskSamples,
                RenderKind::OrderedLayers => SceneOverlayKind::OrderedLayers,
            };
            SceneOverlayPass::new(kind, pass.words.clone(), pixels)
        })
        .collect::<Result<Vec<_>, _>>()?;
    SceneOverlayPacket::new(fragments.id, fragments.width, fragments.height, passes)
}

pub(super) fn palace_annotated_scene_on_adapter(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    scene: &palace_core::gpu::PortableDvrSceneFrameInput,
    table: Option<&palace_core::gpu::PortablePageTable>,
) -> Result<
    (
        palace_core::gpu::PortableFrameAttachments,
        Vec<u32>,
        Vec<u32>,
    ),
    String,
> {
    #[cfg(not(feature = "gpu-runtime"))]
    {
        let _ = (session, request, scene, table);
        return Err("GPU runtime capability is not compiled".into());
    }
    #[cfg(feature = "gpu-runtime")]
    let recorder = session
        .portable_recorder()
        .ok_or("scene presentation needs an eligible WGPU adapter")?;
    #[cfg(feature = "gpu-runtime")]
    let mesh = session.portable_world_mesh();
    #[cfg(feature = "gpu-runtime")]
    // The Palace overlay recorder carries indexed meshes alongside the world-annotation
    // packet.  A mesh is an independent annotation kind: it must not disappear merely because
    // sparse-vector fusion is disabled for this session.  Supply the recorder's empty packet
    // whenever a mesh is present and no enabled sparse packet exists.
    let enabled_vectors = session
        .portable_world_annotations()
        .filter(|_| session.portable_annotation_fusion_enabled());
    #[cfg(feature = "gpu-runtime")]
    let empty_vectors = (mesh.is_some() && enabled_vectors.is_none()).then(|| {
        palace_core::gpu::world_annotation::WorldAnnotationPacket::new(1, std::sync::Arc::from([]))
            .expect("empty world packet is valid")
    });
    #[cfg(feature = "gpu-runtime")]
    let vectors = enabled_vectors
        .or(empty_vectors.as_ref())
        .map(|p| Ok::<_, String>((p, portable_world_camera(session, request)?, table.is_some())))
        .transpose()?;
    #[cfg(feature = "gpu-runtime")]
    if vectors.is_some() || mesh.is_some() || session.prepared_scene_overlay().is_some() {
        recorder.record_dvr_scene_with_overlays(
            scene,
            table,
            4096,
            16,
            vectors,
            mesh,
            session.prepared_scene_overlay(),
        )
    } else {
        recorder.record_dvr_scene_frame_with_residency(scene, table, 4096, 16)
    }
}

pub fn palace_demand_scene_on_adapter(
    session: &LocalSession,
    scene: &palace_core::gpu::PortableDvrSceneFrameInput,
    page_table: &palace_core::gpu::PortablePageTable,
) -> Option<(
    palace_core::gpu::PortableFrameAttachments,
    Vec<u32>,
    Vec<u32>,
)> {
    #[cfg(feature = "gpu-runtime")]
    {
        return session
            .portable_recorder()?
            .record_dvr_scene_frame_with_residency(scene, Some(page_table), 4_096, 16)
            .ok();
    }
    #[cfg(not(feature = "gpu-runtime"))]
    {
        let _ = (session, scene, page_table);
        None
    }
}

pub fn palace_demand_scene_feedback_on_adapter(
    session: &LocalSession,
    scene: &palace_core::gpu::PortableDvrSceneFrameInput,
    page_table: &palace_core::gpu::PortablePageTable,
) -> Option<Vec<u32>> {
    #[cfg(feature = "gpu-runtime")]
    {
        return session
            .portable_recorder()?
            .record_dvr_scene_feedback_with_residency(scene, Some(page_table), 4_096, 16)
            .ok();
    }
    #[cfg(not(feature = "gpu-runtime"))]
    {
        let _ = (session, scene, page_table);
        None
    }
}

/// Physical world rays for a level-independent layer box, at voxel origin zero.
///
/// Rays are clipped to the layer's physical AABB, and a ray that misses it becomes a degenerate
/// `near == far` interval — the same rule the region-based adapter uses. Without clipping, an
/// unbounded `far` would exceed the admitted sample count for every pixel and the whole packet
pub fn render_palace_portable_scene_camera_draw(
    session: &LocalSession,
    scene: &palace_core::gpu::PortableDvrSceneFrameInput,
) -> Result<palace_core::gpu::PortableFrameAttachments, String> {
    let recorded = palace_portable_scene_camera_draw_on_adapter(session, scene);
    if let Some(frame) = recorded {
        return Ok(frame);
    }
    scene.render_cpu().ok_or_else(|| {
        "portable Palace scene DVR CPU oracle rejected its admitted packet".to_owned()
    })
}

/// Acquire a local adapter and record one ordered scene frame, returning `None` for every
/// host-capability or recording failure so the caller can fall back to the core oracle.
pub fn palace_portable_scene_camera_draw_on_adapter(
    session: &LocalSession,
    scene: &palace_core::gpu::PortableDvrSceneFrameInput,
) -> Option<palace_core::gpu::PortableFrameAttachments> {
    #[cfg(feature = "gpu-runtime")]
    {
        return session
            .portable_recorder()?
            .record_dvr_scene_frame(scene)
            .ok();
    }
    #[cfg(not(feature = "gpu-runtime"))]
    {
        let _ = (session, scene);
        None
    }
}
