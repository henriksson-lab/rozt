//! Annotation selection, style, and local undo ownership.
//! Part of the annotation feature boundary.

use super::resources::AnnotationContextAuthority;
use crate::app::services::annotation_store::{
    AnnotationCommand, AnnotationDomainStore, AnnotationViewStyle,
};
use leptos::prelude::{Get, GetUntracked};
use newvolim_scene::authoring::Annotation;

#[derive(Clone, Copy)]
pub(in crate::app) struct AnnotationController {
    contexts: AnnotationContextAuthority,
}

impl AnnotationController {
    pub(in crate::app) fn new(contexts: AnnotationContextAuthority) -> Self {
        Self { contexts }
    }

    pub(in crate::app) fn active(self) -> Vec<Annotation> {
        let store = self.contexts.capture().annotations();
        let id = store.layer.get_untracked();
        store
            .layers
            .get_untracked()
            .into_iter()
            .find(|layer| Some(layer.id) == id)
            .map(|layer| layer.annotations)
            .unwrap_or_default()
    }

    pub(in crate::app) fn current_style(self) -> AnnotationViewStyle {
        Self::style_for(self.contexts.capture().annotations())
    }

    pub(in crate::app) fn select_layer(self, next: Option<u64>) {
        self.select_store(self.contexts.capture().annotations(), next);
    }

    pub(in crate::app) fn select_store(self, store: AnnotationDomainStore, next: Option<u64>) {
        let previous = store.layer.get_untracked();
        if previous == next {
            return;
        }
        if let Some(id) = previous {
            store.change_style(id, Self::style_for(store));
        }
        let style = next
            .and_then(|id| store.styles().get(&id).cloned())
            .unwrap_or_default();
        store.select_class(style.class);
        store.change_class_color(style.class_color);
        store.select_object_type(style.object_type);
        store.change_stroke_width(style.stroke_width);
        store.change_dense_region(style.dense_region);
        store.change_filter(style.filter);
        store.change_world_radius_mode(style.world_radius);
        store.change_radius(style.radius);
        store.restore_class_radii(style.class_radii);
        store.change_fill(style.filled);
        store.change_color_by_class(style.color_by_class);
        store.change_opacity(style.opacity);
        store.change_point_size(style.point_size);
        store.change_slab(style.slab);
        store.select_layer(next);
        store.dispatch(AnnotationCommand::SelectObject(None));
    }

    pub(in crate::app) fn remember(self) {
        let store = self.contexts.capture().annotations();
        let Some(layer) = store.layer.get_untracked() else {
            return;
        };
        store.remember_undo(layer, self.active());
        crate::app::services::app_history::record(
            crate::app::services::app_history::HistoryFeature::Annotations,
            "Edit annotations",
        );
    }

    fn style_for(store: AnnotationDomainStore) -> AnnotationViewStyle {
        AnnotationViewStyle {
            class: store.class.get(),
            class_color: store.class_color.get(),
            object_type: store.object_type.get(),
            stroke_width: store.stroke_width.get(),
            dense_region: store.dense_region.get(),
            filter: store.filter.get(),
            world_radius: store.world_radius.get(),
            radius: store.radius.get(),
            class_radii: store.class_radii.get(),
            filled: store.filled.get(),
            color_by_class: store.color_by_class.get(),
            opacity: store.opacity.get(),
            point_size: store.point_size.get(),
            slab: store.slab.get(),
        }
    }
}
