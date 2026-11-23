//! Geometry-independent, stable-identity mesh presentation shared by interactive and saved scenes.
use crate::{Annotation, AnnotationGeometry, SceneError};
use newvolim_protocol::{MovieLayerKind, MovieLayerState, MovieMeshStyle};

pub fn mesh_layer_state(a: &Annotation) -> Option<MovieLayerState> {
    let (wireframe, smooth_shading, two_sided) = match &a.geometry {
        AnnotationGeometry::TriangleMesh {wireframe,..} => (*wireframe,true,true),
        _ => {let part=a.geometry.mesh_assets().first()?; (part.wireframe,part.smooth_shading,part.two_sided)}
    };
    Some(MovieLayerState {stable_key:format!("mesh:primary:{}",a.id.0),kind:MovieLayerKind::Mesh,
        source_dataset:None,source_revision:None,visible:a.visible,opacity:a.opacity(),
        style_revision:None,filter_revision:None,
        mesh_style:Some(MovieMeshStyle {color_srgb:a.color_srgb,color_override_srgb:a.color_override_srgb,
            wireframe,smooth_shading,two_sided})})
}

pub fn apply_mesh_layer_state(a: &mut Annotation, state: &MovieLayerState) -> Result<(),SceneError> {
    if state.kind!=MovieLayerKind::Mesh || state.stable_key!=format!("mesh:primary:{}",a.id.0) {return Ok(());}
    // Ignore a removed or non-mesh object rather than transferring a saved style to another ID.
    if mesh_layer_state(a).is_none() {return Ok(());}
    a.set_opacity(state.opacity)?;
    a.visible=state.visible;
    if let Some(style)=&state.mesh_style {
        a.color_srgb=style.color_srgb; a.color_override_srgb=style.color_override_srgb;
        if let AnnotationGeometry::TriangleMesh {wireframe,..}=&mut a.geometry {*wireframe=style.wireframe;}
        for part in a.geometry.mesh_assets_mut() {
            part.wireframe=style.wireframe; part.smooth_shading=style.smooth_shading; part.two_sided=style.two_sided;
        }
    }
    a.validate()
}
