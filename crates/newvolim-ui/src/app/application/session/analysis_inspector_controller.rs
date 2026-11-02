//! Request authority and display state for the analysis source-object inspector.

use crate::app::application::session::Session;
use crate::app::core::browser_error::js_error;
use crate::app::core::request_authority::{RequestAuthority, RequestTicket};
use crate::app::features::analysis::model::AnalysisLabelPreference;
use crate::app::services::analysis_display_state::{default_windows, preserve_analysis_display};
use crate::app::services::analysis_store::{AnalysisCommand, AnalysisImageRequestKey};
use crate::app::services::http_client::get_route_abortable;
use crate::catalog::CatalogStore;
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::{
    DatasetImageDescriptor, EmbeddingPoint, LabelSummary, LayerChannelSummary, ObjectRef,
};
use std::collections::HashMap;

pub(in crate::app) enum AnalysisInspectorCommand {
    Synchronize,
    Retry,
    FitSelected,
    AutomaticDisplay(bool),
    Retire,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct AnalysisInspectorController {
    session: Session,
    descriptor: RwSignal<Option<DatasetImageDescriptor>>,
    layers: RwSignal<Vec<LayerChannelSummary>>,
    windows: RwSignal<HashMap<(u64, usize), [f64; 2]>>,
    label_summaries: RwSignal<Vec<LabelSummary>>,
    label_preferences: RwSignal<HashMap<String, AnalysisLabelPreference>>,
    labels_loading: RwSignal<bool>,
    labels_error: RwSignal<Option<String>>,
    automatic_display: RwSignal<bool>,
    display_epoch: RwSignal<u64>,
    focus: RwSignal<[f64; 3]>,
    zoom: RwSignal<f64>,
    cut: RwSignal<u32>,
    timepoint: RwSignal<u32>,
    requested_dataset: StoredValue<Option<AnalysisImageRequestKey>>,
    fitted_object: StoredValue<Option<ObjectRef>>,
    feature_request: RequestAuthority<AnalysisImageRequestKey>,
    descriptor_request: RequestAuthority<AnalysisImageRequestKey>,
    descriptor_error: RwSignal<Option<String>>,
}

impl AnalysisInspectorController {
    pub(in crate::app) fn new(session: Session) -> Self {
        Self {
            session,
            descriptor: RwSignal::new(None),
            layers: RwSignal::new(Vec::new()),
            windows: RwSignal::new(HashMap::new()),
            label_summaries: RwSignal::new(Vec::new()),
            label_preferences: RwSignal::new(HashMap::new()),
            labels_loading: RwSignal::new(false),
            labels_error: RwSignal::new(None),
            automatic_display: RwSignal::new(true),
            display_epoch: RwSignal::new(0),
            focus: RwSignal::new([0.0; 3]),
            zoom: RwSignal::new(1.0),
            cut: RwSignal::new(0),
            timepoint: RwSignal::new(0),
            requested_dataset: StoredValue::new(None),
            fitted_object: StoredValue::new(None),
            feature_request: RequestAuthority::new(),
            descriptor_request: RequestAuthority::new(),
            descriptor_error: RwSignal::new(None),
        }
    }

    pub(in crate::app) fn descriptor(self) -> RwSignal<Option<DatasetImageDescriptor>> {
        self.descriptor
    }
    pub(in crate::app) fn layers(self) -> RwSignal<Vec<LayerChannelSummary>> {
        self.layers
    }
    pub(in crate::app) fn windows(self) -> RwSignal<HashMap<(u64, usize), [f64; 2]>> {
        self.windows
    }
    pub(in crate::app) fn label_summaries(self) -> RwSignal<Vec<LabelSummary>> {
        self.label_summaries
    }
    pub(in crate::app) fn label_preferences(
        self,
    ) -> RwSignal<HashMap<String, AnalysisLabelPreference>> {
        self.label_preferences
    }
    pub(in crate::app) fn labels_loading(self) -> RwSignal<bool> {
        self.labels_loading
    }
    pub(in crate::app) fn labels_error(self) -> RwSignal<Option<String>> {
        self.labels_error
    }
    pub(in crate::app) fn automatic_display(self) -> RwSignal<bool> {
        self.automatic_display
    }
    pub(in crate::app) fn display_epoch(self) -> RwSignal<u64> {
        self.display_epoch
    }
    pub(in crate::app) fn focus(self) -> RwSignal<[f64; 3]> {
        self.focus
    }
    pub(in crate::app) fn zoom(self) -> RwSignal<f64> {
        self.zoom
    }
    pub(in crate::app) fn cut(self) -> RwSignal<u32> {
        self.cut
    }
    pub(in crate::app) fn timepoint(self) -> RwSignal<u32> {
        self.timepoint
    }
    pub(in crate::app) fn descriptor_error(self) -> RwSignal<Option<String>> {
        self.descriptor_error
    }

    pub(in crate::app) fn requested_key(self) -> Option<AnalysisImageRequestKey> {
        self.requested_dataset.get_value()
    }

    pub(in crate::app) fn dispatch(self, command: AnalysisInspectorCommand) {
        match command {
            AnalysisInspectorCommand::Synchronize => self.synchronize(),
            AnalysisInspectorCommand::Retry => {
                self.requested_dataset.set_value(None);
                self.descriptor_error.set(None);
                self.synchronize();
            }
            AnalysisInspectorCommand::FitSelected => self.fit_selected(),
            AnalysisInspectorCommand::AutomaticDisplay(enabled) => {
                self.automatic_display.set(enabled);
                if enabled {
                    if let Some(image) = self.descriptor.get_untracked() {
                        self.set_descriptor_display(&image, true);
                    }
                }
            }
            AnalysisInspectorCommand::Retire => self.retire(),
        }
    }

    fn synchronize(self) {
        let Some(point) = self.session.analysis.selected_object.get_untracked() else {
            self.feature_request.retire();
            self.descriptor_request.retire();
            self.descriptor.set(None);
            self.descriptor_error.set(None);
            self.label_summaries.set(Vec::new());
            self.labels_loading.set(false);
            self.labels_error.set(None);
            self.requested_dataset.set_value(None);
            self.fitted_object.set_value(None);
            return;
        };
        let origin = self.session.identity.origin().get_untracked();
        let request_key = match analysis_image_request_key(
            origin,
            self.session.request_authority().connection_generation(),
            &point.object,
            &self.session.identity.catalog().get_untracked(),
        ) {
            Ok(key) => key,
            Err(message) => {
                self.feature_request.retire();
                self.descriptor_request.retire();
                self.requested_dataset.set_value(None);
                self.descriptor.set(None);
                self.labels_loading.set(false);
                self.descriptor_error.set(Some(message));
                return;
            }
        };
        if self.requested_dataset.get_value().as_ref() != Some(&request_key) {
            self.begin_dataset(request_key);
        }
        if self.descriptor.get_untracked().is_some()
            && self.fitted_object.get_value().as_ref() != Some(&point.object)
        {
            self.fit_point(&point);
        }
    }

    fn begin_dataset(self, request_key: AnalysisImageRequestKey) {
        self.feature_request.retire();
        self.descriptor_request.retire();
        self.requested_dataset.set_value(Some(request_key.clone()));
        self.descriptor.set(None);
        self.descriptor_error.set(None);
        self.label_summaries.set(Vec::new());
        self.labels_loading.set(true);
        self.labels_error.set(None);
        self.load_features(request_key.clone());
        if let Some(cached) = self.session.analysis.cached_image_descriptor(&request_key) {
            self.set_descriptor_display(&cached, self.automatic_display.get_untracked());
            self.descriptor.set(Some(cached));
            self.fit_selected();
        } else {
            self.load_descriptor(request_key);
        }
    }

    fn load_features(self, key: AnalysisImageRequestKey) {
        let target = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::DatasetFeatures,
        >(
            &key.origin,
            &newvolim_api_contracts::endpoints::DatasetPath {
                dataset: key.route_token(),
            },
            &newvolim_protocol::NoParameters {},
        );
        let ticket = match self.feature_request.issue(key.clone()) {
            Ok(ticket) => ticket,
            Err(error) => {
                self.labels_loading.set(false);
                self.labels_error.set(Some(js_error(error)));
                return;
            }
        };
        spawn_local(async move {
            match match target {
                Ok(target) => get_route_abortable(&target, ticket.signal()).await,
                Err(error) => Err(error.into()),
            } {
                Ok(manifest) if self.accepts_feature(&key, &ticket) => {
                    self.feature_request.finish(&ticket);
                    self.label_preferences.update(|preferences| {
                        for summary in &manifest.labels {
                            preferences.entry(summary.name.clone()).or_default();
                        }
                    });
                    self.label_summaries.set(manifest.labels);
                    self.labels_loading.set(false);
                }
                Ok(_) => {}
                Err(message) if self.accepts_feature(&key, &ticket) => {
                    self.feature_request.finish(&ticket);
                    self.labels_loading.set(false);
                    self.labels_error.set(Some(message.to_string()));
                }
                Err(_) => {}
            }
        });
    }

    fn load_descriptor(self, key: AnalysisImageRequestKey) {
        let target = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::DatasetImageDescriptor,
        >(
            &key.origin,
            &newvolim_api_contracts::endpoints::DatasetPath {
                dataset: key.route_token(),
            },
            &newvolim_protocol::NoParameters {},
        );
        let ticket = match self.descriptor_request.issue(key.clone()) {
            Ok(ticket) => ticket,
            Err(error) => {
                self.descriptor_error.set(Some(js_error(error)));
                return;
            }
        };
        spawn_local(async move {
            match match target {
                Ok(target) => get_route_abortable(&target, ticket.signal()).await,
                Err(error) => Err(error.into()),
            } {
                Ok(image) if self.accepts_descriptor(&key, &ticket) => {
                    self.descriptor_request.finish(&ticket);
                    let matches = key
                        .dataset_authority()
                        .is_ok_and(|authority| authority.matches_descriptor(&image));
                    if !matches {
                        self.session
                            .fail("Image descriptor authority did not match its request");
                        return;
                    }
                    self.session
                        .analysis
                        .apply(AnalysisCommand::ImageDescriptorCached {
                            key,
                            descriptor: image.clone(),
                        });
                    self.set_descriptor_display(&image, self.automatic_display.get_untracked());
                    self.descriptor.set(Some(image));
                    self.fit_selected();
                }
                Ok(_) => {}
                Err(message) if self.accepts_descriptor(&key, &ticket) => {
                    self.descriptor_request.finish(&ticket);
                    self.descriptor_error.set(Some(message.to_string()));
                    self.session.fail(message.to_string());
                }
                Err(_) => {}
            }
        });
    }

    fn accepts_feature(
        self,
        key: &AnalysisImageRequestKey,
        ticket: &RequestTicket<AnalysisImageRequestKey>,
    ) -> bool {
        self.session
            .accepts_connection(key.connection_generation, &key.origin)
            && self.feature_request.accepts(ticket)
    }

    fn accepts_descriptor(
        self,
        key: &AnalysisImageRequestKey,
        ticket: &RequestTicket<AnalysisImageRequestKey>,
    ) -> bool {
        self.session
            .accepts_connection(key.connection_generation, &key.origin)
            && self.descriptor_request.accepts(ticket)
    }

    fn fit_selected(self) {
        if let Some(point) = self.session.analysis.selected_object.get_untracked() {
            self.fit_point(&point);
        }
    }

    fn fit_point(self, point: &EmbeddingPoint) {
        let Some(image) = self.descriptor.get_untracked() else {
            return;
        };
        let locator = &point.locator;
        self.focus.set(locator.centroid_xyz);
        self.cut.set(
            locator.centroid_xyz[2]
                .round()
                .clamp(0.0, f64::from(image.voxel_shape_xyz[2].saturating_sub(1)))
                as u32,
        );
        self.timepoint.set(
            point
                .object
                .timepoint
                .unwrap_or(0)
                .min(image.timepoint_count.saturating_sub(1)),
        );
        let width = (locator.bounds_max_xyz[0] - locator.bounds_min_xyz[0]).max(1.0) * 1.5;
        let height = (locator.bounds_max_xyz[1] - locator.bounds_min_xyz[1]).max(1.0) * 1.5;
        self.zoom.set(
            (f64::from(image.voxel_shape_xyz[0]) / width)
                .min(f64::from(image.voxel_shape_xyz[1]) / height)
                .max(0.05),
        );
        self.fitted_object.set_value(Some(point.object.clone()));
    }

    fn set_descriptor_display(self, image: &DatasetImageDescriptor, automatic: bool) {
        let defaults = image.layers.clone();
        let (layers, windows) = if automatic || self.layers.get_untracked().is_empty() {
            let windows = default_windows(&defaults);
            (defaults, windows)
        } else {
            preserve_analysis_display(
                &self.layers.get_untracked(),
                &self.windows.get_untracked(),
                defaults,
            )
        };
        self.layers.set(layers);
        self.windows.set(windows);
        self.display_epoch
            .update(|epoch| *epoch = epoch.wrapping_add(1));
    }

    fn retire(self) {
        self.feature_request.retire();
        self.descriptor_request.retire();
        self.labels_loading.set(false);
    }
}

fn analysis_image_request_key(
    origin: String,
    connection_generation: u64,
    object: &ObjectRef,
    catalog: &CatalogStore,
) -> Result<AnalysisImageRequestKey, String> {
    let record = if let Some(authority) = &object.authority {
        catalog.records.iter().find(|record| {
            record.id == authority.dataset_id
                && record.source_id == authority.source_id
                && record.publication_version == authority.publication
                && record.source_revision() == authority.source_revision
        })
    } else {
        let mut candidates = catalog.records.iter().filter(|record| {
            record.id.as_str() == object.dataset_id.0
                || record.legacy_names.iter().any(|name| name == &object.dataset_id.0)
        });
        let candidate = candidates.next();
        if candidates.next().is_some() {
            return Err(format!(
                "Legacy collection dataset {:?} is ambiguous; rebuild the collection to pin its source",
                object.dataset_id.0
            ));
        }
        candidate
    }
    .ok_or_else(|| {
        if object.authority.is_some() {
            "The collection's pinned image publication is no longer available".to_owned()
        } else {
            format!(
                "Legacy collection dataset {:?} does not resolve uniquely in this catalog",
                object.dataset_id.0
            )
        }
    })?;
    Ok(AnalysisImageRequestKey {
        origin,
        connection_generation,
        source_id: record.source_id.clone(),
        dataset_id: record.id.as_str().to_owned(),
        publication: record.publication_version.get(),
        source_revision: object
            .authority
            .as_ref()
            .map(|authority| authority.source_revision.clone())
            .unwrap_or_else(|| record.source_revision()),
    })
}
