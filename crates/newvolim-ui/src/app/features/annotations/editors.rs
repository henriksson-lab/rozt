//! Parallel annotation editor workspaces. A canvas has one active tool, but each semantic panel
//! retains its own source, layer, selection, styles and undo history.
use super::instance_annotations;
use crate::app::application::session::Session;
use crate::app::services::annotation_store::{AnnotationCommand, AnnotationViewStyle};
use crate::transport::annotations::AnnotationLayer;
use crate::ui_capabilities::ToolCapability as AnnotationTool;
use leptos::prelude::*;
use newvolim_protocol::AnnotationLayerKind;
use newvolim_scene::authoring::Annotation;
use std::collections::HashMap;
#[derive(Clone, Debug)]
pub(in crate::app) struct EditorTarget {
    pub instance: String,
    pub layer: Option<u64>,
    pub selected: Option<u64>,
}
impl Default for EditorTarget {
    fn default() -> Self {
        Self {
            instance: "primary".into(),
            layer: None,
            selected: None,
        }
    }
}
#[derive(Clone, Debug, Default)]
pub(in crate::app) struct EditorMemory {
    pub(in crate::app) styles: HashMap<u64, AnnotationViewStyle>,
    pub(in crate::app) undo: Vec<(u64, Vec<Annotation>)>,
}
