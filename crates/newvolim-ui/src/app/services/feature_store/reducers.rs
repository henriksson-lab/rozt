//! State-owner reducers. Each method can mutate only its domain's state vocabulary.

use super::{
    invalidate_vessel_edit, FeatureDomainStore, FeatureEffects, LabelCommand, ProofreadCommand,
    TrackingCommand, VesselCommand,
};
use crate::label_identity::transition_payload;
use crate::tracking_state;
use crate::transport::tracking::PaneTrails;
use leptos::prelude::*;

impl FeatureDomainStore {
    pub(in crate::app) fn dispatch_label(self, command: &LabelCommand) -> FeatureEffects {
        use LabelCommand::*;
        match command {
            Reconcile(value) => self.label_layers.reconcile_discovery(value.clone()),
            PixelsChanged => self
                .label_content_revision
                .update(|revision| *revision = revision.next()),
            PresentationRevisionChanged => self
                .label_presentation_revision
                .update(|revision| revision.0 = revision.0.wrapping_add(1)),
            DiscoverSegmentations(value) => self.segmentations.set(value.clone()),
            LoadSegmentationTrash(value) => self.segmentation_trash.set(value.clone()),
            LoadRegionCounts(value) => self.region_counts.set(value.clone()),
            BeginHover { generation } => self.label_hover_generation.set_value(*generation),
            SetHoverPosition {
                generation,
                plane,
                xyz,
            } => {
                if self.label_hover_generation.get_value() == *generation {
                    self.hovered_label_position.set(Some((*plane, *xyz)));
                }
            }
            PutHovered { layer, value } => self.hovered_labels.update(|labels| {
                labels.retain(|(name, _)| name != layer);
                labels.push((layer.clone(), value.clone()));
            }),
            RemoveHovered(layer) => self
                .hovered_labels
                .update(|labels| labels.retain(|(name, _)| name != layer)),
            ClearHover => {
                self.label_hover_generation
                    .update_value(|value| *value = value.wrapping_add(1));
                self.hovered_labels.set(Vec::new());
                self.hovered_label_position.set(None);
            }
            ClearAllSelections => self.label_layers.update_all_runtime(|_, layer| {
                layer.selected = None;
                layer.additional_selected.clear();
            }),
            ToggleExpanded { layer }
            | SetVisible { layer, .. }
            | SetOpacity { layer, .. }
            | SetOutline { layer, .. }
            | SetHoverOutline { layer, .. }
            | SetShowFragments { layer, .. }
            | SetIsolate { layer, .. }
            | SetToggledOnly { layer, .. }
            | SetColorDomain { layer, .. }
            | SetAll3dMode { layer, .. }
            | SetShadeAll3d { layer, .. }
            | SetSelected3dMode { layer, .. }
            | SetSelected3dColor { layer, .. }
            | SetShadeSelected3d { layer, .. }
            | PresentationChanged { layer, .. } => {
                self.label_layers
                    .update_presentation(layer, |target| match command {
                        ToggleExpanded { .. } => target.expanded = !target.expanded,
                        SetVisible { value, .. } => target.visible = *value,
                        SetOpacity { value, .. } => target.opacity = *value,
                        SetOutline { value, .. } => target.outline = *value,
                        SetHoverOutline { value, .. } => target.hover_outline = *value,
                        SetShowFragments { value, .. } => target.show_fragments = *value,
                        SetIsolate { value, .. } => target.isolate = *value,
                        SetToggledOnly { value, .. } => target.toggled_only = *value,
                        SetColorDomain { value, .. } => target.color_domain = value.clone(),
                        SetAll3dMode { value, .. } => target.all_3d = *value,
                        SetShadeAll3d { value, .. } => {
                            target.all_3d = target.all_3d.with_shading(*value)
                        }
                        SetSelected3dMode { value, .. } => target.selected_3d = *value,
                        SetSelected3dColor { value, .. } => target.selected_3d_color = *value,
                        SetShadeSelected3d { value, .. } => {
                            target.selected_3d = target.selected_3d.with_shading(*value)
                        }
                        PresentationChanged { value, .. } => *target = value.clone(),
                        _ => unreachable!("presentation commands are selected above"),
                    })
            }
        }
        match command {
            ToggleExpanded { .. }
            | Reconcile(_)
            | PixelsChanged
            | PresentationRevisionChanged
            | DiscoverSegmentations(_)
            | LoadSegmentationTrash(_)
            | LoadRegionCounts(_)
            | BeginHover { .. }
            | SetHoverPosition { .. }
            | PutHovered { .. }
            | RemoveHovered(_)
            | ClearHover
            | ClearAllSelections => FeatureEffects::default(),
            SetVisible { .. } | SetColorDomain { .. } | PresentationChanged { .. } => {
                FeatureEffects::BOTH.label_presentation()
            }
            SetOpacity { .. }
            | SetAll3dMode { .. }
            | SetShadeAll3d { .. }
            | SetSelected3dMode { .. }
            | SetSelected3dColor { .. }
            | SetShadeSelected3d { .. } => FeatureEffects::VOLUME.label_presentation(),
            SetOutline { .. }
            | SetShowFragments { .. }
            | SetIsolate { .. }
            | SetToggledOnly { .. } => FeatureEffects::PLANE.label_presentation(),
            SetHoverOutline { .. } => FeatureEffects::default().label_presentation(),
        }
    }

    pub(in crate::app) fn dispatch_proofread(self, command: &ProofreadCommand) -> FeatureEffects {
        use ProofreadCommand::*;
        let layer = match command {
            SetMergePick { layer, .. }
            | Select { layer, .. }
            | ClearSelection { layer }
            | SetReview { layer, .. }
            | SetSegmentMap { layer, .. }
            | SelectionChanged { layer, .. }
            | SetSegmentMapRevision { layer, .. }
            | ContentChanged { layer } => layer,
        };
        self.label_layers
            .update_runtime(layer, |_manifest, target| match command {
                SetMergePick { value, .. } => target.merge_pick = *value,
                Select {
                    value, additive, ..
                } => transition_payload(
                    &mut target.selected,
                    &mut target.additional_selected,
                    value.clone(),
                    *additive,
                    |inspection| inspection.id,
                ),
                ClearSelection { .. } => {
                    target.selected = None;
                    target.additional_selected.clear();
                }
                SetReview { value, .. } => target.review = value.clone(),
                SetSegmentMap { value, .. } => {
                    if target
                        .segment_map
                        .as_ref()
                        .zip(value.as_ref())
                        .is_some_and(|(old, new)| {
                            old.revision != new.revision && (old.present || new.present)
                        })
                    {
                        target.selected = None;
                        target.additional_selected.clear();
                    }
                    target.segment_map = value.clone();
                }
                SelectionChanged {
                    selected,
                    additional,
                    ..
                } => {
                    target.selected = selected.clone();
                    target.additional_selected = additional.clone();
                }
                SetSegmentMapRevision { revision, .. } => {
                    if let Some(status) = target
                        .segment_map
                        .as_mut()
                        .filter(|status| status.revision <= *revision)
                    {
                        status.revision = *revision;
                    }
                }
                ContentChanged { .. } => {}
            });
        match command {
            SetMergePick { .. } => FeatureEffects::default(),
            Select { .. } | ClearSelection { .. } | SelectionChanged { .. } => {
                FeatureEffects::BOTH.label_presentation()
            }
            SetReview { .. } => FeatureEffects::PLANE.label_presentation(),
            SetSegmentMap { .. } | SetSegmentMapRevision { .. } | ContentChanged { .. } => {
                let mut effects = FeatureEffects::default().label_content();
                effects.render.plane = true;
                effects.render.volume = true;
                effects
            }
        }
    }

    pub(in crate::app) fn dispatch_tracking(self, command: &TrackingCommand) -> FeatureEffects {
        use TrackingCommand::*;
        match command {
            Discover(value) => self.tracking.set(value.clone()),
            SelectionChosen(value) => self.selected_track.set(Some(value.clone())),
            SelectionCleared | StateReset => {
                self.selected_track.set(None);
                self.track_lineage.set(None);
                self.series.update(|series| {
                    series.lines.clear();
                    series.band = None;
                });
            }
            DetailLoaded { track_id, detail } => self.selected_track.update(|selection| {
                if let Some(selection) = selection.as_mut().filter(|s| s.track_id == *track_id) {
                    selection.detail = Some(detail.clone());
                }
            }),
            ScopeChanged(scope) => self.selected_track.update(|selection| {
                if let Some(selection) = selection {
                    selection.scope = *scope;
                }
            }),
            LineageLoaded(value) => self.track_lineage.set(Some(value.clone())),
            LoadLineageOverview(value) => self.lineage_overview.set(value.clone()),
            TrailPathsVisibilityChanged(enabled) => self.trail_settings.update(|settings| {
                settings.enabled = *enabled;
                settings.in_3d = *enabled;
                settings.span = tracking_state::TrailSpan::WholeTracks;
            }),
            TrailIsolationChanged(enabled) => {
                self.trail_settings.update(|s| s.selected_only = *enabled)
            }
            TrailDriftCompensationChanged(value) => {
                self.trail_settings.update(|s| s.drift = *value)
            }
            TrailsLoaded(value) => self.trails.set(value.clone()),
            BeginTrailPlane {
                plane,
                generation,
                clear,
            } => {
                self.trail_generation
                    .update_value(|stored| *stored.get_mut(*plane) = *generation);
                if *clear {
                    self.trails
                        .update(|trails| *trails.get_mut(*plane) = PaneTrails::default());
                }
            }
            LoadTrailPlane {
                plane,
                generation,
                trails,
            } => {
                if *self.trail_generation.get_value().get(*plane) == *generation {
                    self.trails
                        .update(|stored| *stored.get_mut(*plane) = trails.clone());
                }
            }
            SeriesCleared => self.series.update(|series| {
                series.lines.clear();
                series.band = None;
            }),
            SeriesModeChanged(value) => self.series.update(|series| series.mode = *value),
            SeriesColumnChanged(value) => self
                .series
                .update(|series| series.column = Some(value.clone())),
            BeginSeries { mode, column } => self.series.update(|series| {
                series.mode = *mode;
                series.loading = true;
                series.error = None;
                series.column = Some(column.clone());
            }),
            CompleteSeries { mode, result } => self.series.update(|series| {
                if series.mode == *mode {
                    series.loading = false;
                    match result {
                        Ok((lines, band)) => {
                            series.lines = lines.clone();
                            series.band = band.clone();
                            series.error = None;
                        }
                        Err(error) => series.error = Some(error.clone()),
                    }
                }
            }),
            LabelStylesChanged(value) => self.tracking_label_styles.set_value(value.clone()),
        }
        let mut effects = FeatureEffects::default();
        match command {
            ScopeChanged(_) => {
                effects.tracking.highlight = true;
                effects.tracking.trails = true;
                effects.render.volume = true;
            }
            TrailPathsVisibilityChanged(enabled) => {
                effects.tracking.objects_reveal = *enabled;
                effects.tracking.trails = true;
                effects.render.volume = true;
            }
            TrailIsolationChanged(_) => {
                effects.tracking.highlight = true;
                effects.tracking.isolation_sync = true;
                effects.tracking.trails = true;
            }
            TrailDriftCompensationChanged(_) => {
                effects.tracking.trails = true;
                effects.render.volume = true;
            }
            SeriesModeChanged(_) | SeriesColumnChanged(_) => effects.tracking.series = true,
            DetailLoaded { .. } => {
                effects.tracking.highlight = true;
                effects.tracking.trails = true;
                effects.tracking.series = true;
            }
            LineageLoaded(_) => {
                effects.tracking.highlight = true;
                effects.tracking.trails = true;
                effects.render.volume = true;
                effects.tracking.lineage_series = true;
            }
            SelectionCleared => effects.tracking.trails = true,
            _ => {}
        }
        effects
    }

    pub(in crate::app) fn dispatch_vessel(self, command: &VesselCommand) -> FeatureEffects {
        use VesselCommand::*;
        match command {
            BindWorkspace(value) => self.vessel_trace.set(value.clone()),
            Invalidate => self.vessel_trace.update(|v| {
                v.preview = None;
                v.busy = false;
                v.generation = v.generation.wrapping_add(1);
            }),
            BeginPreview(generation) => self.vessel_trace.update(|v| {
                v.preview = None;
                v.busy = true;
                v.generation = *generation;
            }),
            CompletePreview {
                generation,
                preview,
            } => self.vessel_trace.update(|v| {
                if v.generation == *generation {
                    v.busy = false;
                    v.preview = preview.clone();
                }
            }),
            ClearPreview => self.vessel_trace.update(|v| v.preview = None),
            LoadEdit {
                sources,
                targets,
                edit,
            } => self.vessel_trace.update(|v| {
                v.sources = sources.clone();
                v.targets = targets.clone();
                v.preview = None;
                v.busy = false;
                v.edit = Some(edit.clone());
                v.generation = v.generation.wrapping_add(1);
            }),
            AddSource(value) => self.vessel_trace.update(|v| {
                v.sources.push(*value);
                invalidate_vessel_edit(v);
            }),
            AddTarget(value) => self.vessel_trace.update(|v| {
                v.targets.push(vec![*value]);
                invalidate_vessel_edit(v);
            }),
            AddRequired(value) => self.vessel_trace.update(|v| {
                v.required.push(*value);
                v.preview = None;
                v.busy = false;
                v.generation = v.generation.wrapping_add(1);
            }),
            AddTargetAlternative(value) => self.vessel_trace.update(|v| {
                if let Some(group) = v.targets.last_mut() {
                    group.push(*value);
                }
                invalidate_vessel_edit(v);
            }),
            UndoRequired => self.vessel_trace.update(|v| {
                v.required.pop();
                v.preview = None;
                v.busy = false;
                v.generation = v.generation.wrapping_add(1);
            }),
            Clear => self.vessel_trace.update(|v| {
                let generation = v.generation.wrapping_add(1);
                *v = crate::vessel_workspace::TraceWorkspace {
                    generation,
                    ..Default::default()
                };
            }),
        }
        FeatureEffects::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::services::feature_store::{LabelCommand, LayerId, TrackingCommand};
    use crate::tracking_state::TrackScope;
    use leptos::prelude::Owner;

    #[test]
    fn headless_domain_reducers_publish_only_typed_invalidations() {
        Owner::new().with(|| {
            let store = FeatureDomainStore::new();
            let label = store.dispatch_label(&LabelCommand::SetVisible {
                layer: LayerId::new("cells"),
                value: true,
            });
            assert!(label.label.presentation);
            assert!(label.render.plane && label.render.volume && label.render.markers);
            assert_eq!(label.tracking, Default::default());
            assert_eq!(label.object, Default::default());

            let tracking =
                store.dispatch_tracking(&TrackingCommand::ScopeChanged(TrackScope::Lineage));
            assert!(tracking.tracking.highlight && tracking.tracking.trails);
            assert!(tracking.render.volume);
            assert_eq!(tracking.label, Default::default());
            assert_eq!(tracking.object, Default::default());
        });
    }

    #[test]
    fn content_changes_do_not_accidentally_persist_presentation() {
        Owner::new().with(|| {
            let effects =
                FeatureDomainStore::new().dispatch_proofread(&ProofreadCommand::ContentChanged {
                    layer: LayerId::new("cells"),
                });
            assert!(effects.label.content);
            assert!(effects.render.plane && effects.render.volume);
            assert!(!effects.label.presentation);
            assert!(!effects.persistence);
        });
    }

    #[test]
    fn invalidations_merge_by_typed_domain_without_erasing_other_domains() {
        let label = FeatureEffects::PLANE.label_presentation();
        let mut tracking = FeatureEffects::default();
        tracking.tracking.trails = true;
        tracking.render.volume = true;
        let joined = label.merge(tracking);
        assert!(joined.label.presentation);
        assert!(joined.tracking.trails);
        assert!(joined.render.plane && joined.render.volume);
        assert!(!joined.object.presentation);
    }
}
