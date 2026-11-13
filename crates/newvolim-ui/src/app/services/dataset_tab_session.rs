//! Live dataset-tab service ownership.
//!
//! A tab owns domain handles and one cancellation scope.  It is intentionally not a snapshot:
//! switching tabs moves an `Rc<DatasetTabOwner>` handle, and dropping the final handle cancels all
//! work for that activation. Global catalog/auth/job state does not belong here.

use crate::app::services::annotation_store::AnnotationDomainStore;
use crate::app::services::dataset_workspace::DatasetWorkspace;
use crate::app::services::feature_store::FeatureDomainStore;
use crate::app::services::http_client::retire_source_stream;
use crate::app::services::measurement_store::MeasurementDomainStore;
use crate::app::services::placement_store::PlacementDomainStore;
use crate::app::services::presentation_store::PresentationDomainStore;
use crate::app::services::render_store::RenderStore;
use crate::app::services::segmentation_store::SegmentationDomainStore;
use crate::catalog::CatalogDatasetKey;
use crate::dataset_workspace::{
    DatasetAuthority, DatasetTabId, DatasetTabKey, DomainCommandIdentity, WorkspaceDomain,
};
use crate::lifecycle::{CancellationSource, CancellationToken, RequestToken, ResourceLifecycle};
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::{CanonicalDatasetId, PinnedDatasetVersion, TimeSelectionPolicy};
use std::{cell::RefCell, collections::HashMap, rc::Rc};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DatasetAuthorityState {
    Current,
    PublicationConflict,
}

#[derive(Default)]
struct AnnotationMutationLanes(RefCell<HashMap<u64, Rc<futures::lock::Mutex<()>>>>);

impl AnnotationMutationLanes {
    fn lane(&self, layer: u64) -> Rc<futures::lock::Mutex<()>> {
        self.0
            .borrow_mut()
            .entry(layer)
            .or_insert_with(|| Rc::new(futures::lock::Mutex::new(())))
            .clone()
    }
}

#[derive(Clone, Copy)]
pub(in crate::app) struct DatasetRuntimeStore {
    tile_generation: RwSignal<u64>,
    layout_ready: RwSignal<bool>,
    navigation_seeded: StoredValue<bool>,
    volume_unrenderable: RwSignal<Option<String>>,
    depth_scale: RwSignal<f32>,
    time_selection_policy: RwSignal<TimeSelectionPolicy>,
}

#[derive(Clone, Debug)]
pub(in crate::app) enum DatasetRuntimeCommand {
    TilesInvalidated,
    LayoutReadinessChanged(bool),
    NavigationSeeded,
    NavigationSeedCleared,
    VolumeAvailabilityChanged(Option<String>),
    DepthScaleChanged(f32),
    TimeSelectionPolicyChanged(TimeSelectionPolicy),
}

impl DatasetRuntimeStore {
    pub(in crate::app) fn tile_generation(self) -> ReadSignal<u64> {
        self.tile_generation.read_only()
    }
    pub(in crate::app) fn layout_ready(self) -> ReadSignal<bool> {
        self.layout_ready.read_only()
    }
    pub(in crate::app) fn navigation_seeded(self) -> bool {
        self.navigation_seeded.get_value()
    }
    pub(in crate::app) fn volume_unrenderable(self) -> ReadSignal<Option<String>> {
        self.volume_unrenderable.read_only()
    }
    pub(in crate::app) fn depth_scale(self) -> ReadSignal<f32> {
        self.depth_scale.read_only()
    }
    pub(in crate::app) fn time_selection_policy(self) -> ReadSignal<TimeSelectionPolicy> {
        self.time_selection_policy.read_only()
    }
    pub(in crate::app) fn apply(self, c: DatasetRuntimeCommand) {
        match c {
            DatasetRuntimeCommand::TilesInvalidated => self.tile_generation.update(|v| {
                *v = crate::plane_loading::issue_source_generation(*v)
                    .expect("source transport generation counter exhausted")
            }),
            DatasetRuntimeCommand::LayoutReadinessChanged(v) => self.layout_ready.set(v),
            DatasetRuntimeCommand::NavigationSeeded => self.navigation_seeded.set_value(true),
            DatasetRuntimeCommand::NavigationSeedCleared => self.navigation_seeded.set_value(false),
            DatasetRuntimeCommand::VolumeAvailabilityChanged(v) => self.volume_unrenderable.set(v),
            DatasetRuntimeCommand::DepthScaleChanged(v) => self.depth_scale.set(v),
            DatasetRuntimeCommand::TimeSelectionPolicyChanged(v) => {
                self.time_selection_policy.set(v)
            }
        }
    }
    fn new() -> Self {
        Self {
            tile_generation: RwSignal::new(js_sys::Date::now() as u64),
            layout_ready: RwSignal::new(false),
            navigation_seeded: StoredValue::new(false),
            volume_unrenderable: RwSignal::new(None),
            depth_scale: RwSignal::new(1.0),
            time_selection_policy: RwSignal::new(TimeSelectionPolicy::Nearest),
        }
    }
}

pub(in crate::app) struct DatasetTabRegistry {
    owners: HashMap<DatasetTabKey, Rc<DatasetTabOwner>>,
    catalog_index: HashMap<(String, String, CanonicalDatasetId), DatasetTabKey>,
    /// Monotonic activation generation retained after an owner is closed. A reopened authority
    /// can therefore never accept completion work from its previous owner.
    generations: HashMap<DatasetTabKey, u64>,
    active: Option<DatasetTabKey>,
    staging: Rc<DatasetTabOwner>,
}

/// Immutable authority/request projection. Callers can admit work without retaining the owner.
#[derive(Clone)]
pub(in crate::app) struct DatasetTabProjection {
    pub(in crate::app) id: DatasetTabId,
    pub(in crate::app) render_client: Option<newvolim_protocol::RenderClientId>,
    pub(in crate::app) request_token: CancellationToken,
    pub(in crate::app) authority_current: bool,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct DatasetTabDomains {
    pub(in crate::app) workspace: DatasetWorkspace,
    pub(in crate::app) annotations: AnnotationDomainStore,
    pub(in crate::app) segmentation: SegmentationDomainStore,
    pub(in crate::app) measurements: MeasurementDomainStore,
    pub(in crate::app) features: FeatureDomainStore,
    pub(in crate::app) placement: PlacementDomainStore,
    pub(in crate::app) presentation: PresentationDomainStore,
    pub(in crate::app) render: RenderStore,
    pub(in crate::app) runtime: DatasetRuntimeStore,
}

/// One immutable view of the scientific owners belonging to exactly one tab activation.
///
/// Controllers capture this value before starting work. Switching the active tab can therefore
/// never redirect an in-flight operation to a different tab's stores.
#[derive(Clone)]
pub(in crate::app) struct DatasetTabBinding {
    owner: Rc<DatasetTabOwner>,
    active: bool,
}

impl DatasetTabBinding {
    pub(in crate::app) fn domains(&self) -> DatasetTabDomains {
        DatasetTabDomains {
            workspace: self.owner.workspace,
            annotations: self.owner.annotations,
            segmentation: self.owner.segmentation,
            measurements: self.owner.measurements,
            features: self.owner.features,
            placement: self.owner.placement,
            presentation: self.owner.presentation,
            render: self.owner.render,
            runtime: self.owner.runtime,
        }
    }

    pub(in crate::app) fn begin_request(&self, kind: &'static str) -> Option<RequestToken> {
        self.active.then(|| self.owner.begin_resource_request(kind))
    }

    pub(in crate::app) fn annotation_write_lock(
        &self,
        layer: u64,
    ) -> Option<Rc<futures::lock::Mutex<()>>> {
        self.active.then(|| self.owner.annotation_write_lock(layer))
    }
}

/// Catalogue reconciliation projection. Domain handles are copied explicitly; the registry and
/// owner lifetime remain private to the tab service.
#[derive(Clone)]
pub(in crate::app) struct CatalogTabProjection {
    pub(in crate::app) key: CatalogDatasetKey,
    pub(in crate::app) id: DatasetTabId,
    pub(in crate::app) dirty_annotations: bool,
    pub(in crate::app) render: RenderStore,
}

impl Default for DatasetTabRegistry {
    fn default() -> Self {
        let one = std::num::NonZeroU64::new(1).expect("one is nonzero");
        Self {
            owners: HashMap::new(),
            catalog_index: HashMap::new(),
            generations: HashMap::new(),
            active: None,
            staging: Rc::new(DatasetTabOwner::staging(DatasetTabId {
                authority: DatasetAuthority {
                    origin: String::new(),
                    source_id: String::new(),
                    dataset_id: CanonicalDatasetId::new("ds_staging".into())
                        .expect("internal staging identity is valid"),
                    publication: PinnedDatasetVersion::new(one),
                    source_revision: String::new(),
                },
                tab_generation: one,
            })),
        }
    }
}

impl DatasetTabRegistry {
    fn projection(owner: &DatasetTabOwner) -> DatasetTabProjection {
        DatasetTabProjection {
            id: owner.id.clone(),
            render_client: owner.render_client(),
            request_token: owner.request_token(),
            authority_current: owner.authority_current(),
        }
    }

    pub(in crate::app) fn current_projection(&self) -> DatasetTabProjection {
        Self::projection(&self.current())
    }

    pub(in crate::app) fn current_domains(&self) -> DatasetTabDomains {
        let owner = self.current();
        DatasetTabDomains {
            workspace: owner.workspace,
            annotations: owner.annotations,
            segmentation: owner.segmentation,
            measurements: owner.measurements,
            features: owner.features,
            placement: owner.placement,
            presentation: owner.presentation,
            render: owner.render,
            runtime: owner.runtime,
        }
    }

    pub(in crate::app) fn current_binding(&self) -> DatasetTabBinding {
        match self.active() {
            Some(owner) => DatasetTabBinding {
                owner,
                active: true,
            },
            None => DatasetTabBinding {
                owner: self.staging.clone(),
                active: false,
            },
        }
    }

    pub(in crate::app) fn active_binding(&self) -> Option<DatasetTabBinding> {
        self.active().map(|owner| DatasetTabBinding {
            owner,
            active: true,
        })
    }

    pub(in crate::app) fn accepts_resource_request(
        &self,
        kind: &'static str,
        token: RequestToken,
    ) -> bool {
        self.active()
            .is_some_and(|owner| owner.accepts_resource_request(kind, token))
    }

    pub(in crate::app) fn active_projection(&self) -> Option<DatasetTabProjection> {
        self.active().as_deref().map(Self::projection)
    }

    pub(in crate::app) fn catalog_projection(
        &self,
        origin: &str,
        key: &CatalogDatasetKey,
    ) -> Option<CatalogTabProjection> {
        let owner = self.owner_for_catalog(origin, key)?;
        Some(CatalogTabProjection {
            key: key.clone(),
            id: owner.id.clone(),
            dirty_annotations: owner.has_dirty_annotations(),
            render: owner.render,
        })
    }

    pub(in crate::app) fn catalog_projections(&self, origin: &str) -> Vec<CatalogTabProjection> {
        self.catalog_owners(origin)
            .into_iter()
            .map(|(key, owner)| CatalogTabProjection {
                key,
                id: owner.id.clone(),
                dirty_annotations: owner.has_dirty_annotations(),
                render: owner.render,
            })
            .collect()
    }

    pub(in crate::app) fn block_catalog_for_publication_conflict(
        &self,
        origin: &str,
        key: &CatalogDatasetKey,
    ) {
        if let Some(owner) = self.owner_for_catalog(origin, key) {
            owner.block_for_publication_conflict();
        }
    }
    pub fn rotate_connection_epoch(&self) {
        self.staging.rotate_connection_epoch();
        for owner in self.owners.values() {
            owner.rotate_connection_epoch();
        }
    }

    pub fn install_render_client(&self, client: newvolim_protocol::RenderClientId) {
        self.staging.install_render_client(client);
        for owner in self.owners.values() {
            owner.install_render_client(client);
        }
    }
    fn owner_for_catalog(
        &self,
        origin: &str,
        key: &CatalogDatasetKey,
    ) -> Option<Rc<DatasetTabOwner>> {
        self.catalog_index
            .get(&(
                origin.to_owned(),
                key.source_id.clone(),
                key.dataset_id.clone(),
            ))
            .and_then(|tab| self.owners.get(tab))
            .cloned()
    }

    pub fn close_catalog(&mut self, origin: &str, key: &CatalogDatasetKey) {
        let tab_key = self
            .owner_for_catalog(origin, key)
            .map(|owner| owner.id.authority.tab_key());
        if let Some(tab_key) = tab_key {
            self.close(&tab_key);
        }
    }

    fn catalog_owners(&self, origin: &str) -> Vec<(CatalogDatasetKey, Rc<DatasetTabOwner>)> {
        self.catalog_index
            .iter()
            .filter_map(|((owner_origin, source_id, dataset_id), tab)| {
                if owner_origin != origin {
                    return None;
                }
                self.owners.get(tab).cloned().map(|owner| {
                    (
                        CatalogDatasetKey {
                            source_id: source_id.clone(),
                            dataset_id: dataset_id.clone(),
                        },
                        owner,
                    )
                })
            })
            .collect()
    }
    fn next_generation(&mut self, authority: &DatasetAuthority) -> std::num::NonZeroU64 {
        let key = authority.tab_key();
        if let Some(owner) = self
            .owners
            .get(&key)
            .filter(|owner| owner.id.authority == *authority)
        {
            return owner.id.tab_generation;
        }
        // A catalog refresh may republish the same route/publication with a different immutable
        // source revision. That authority must get a new owner and cancellation scope.
        if let Some(stale) = self.owners.remove(&key) {
            stale.cancel();
        }
        let next = self
            .generations
            .entry(key)
            .and_modify(|generation| *generation = generation.saturating_add(1))
            .or_insert(1);
        std::num::NonZeroU64::new((*next).max(1)).expect("tab generations are nonzero")
    }

    fn activate(&mut self, id: DatasetTabId) -> Rc<DatasetTabOwner> {
        let key = id.authority.tab_key();
        let catalog_key = id.authority.catalog_key();
        if let Some(stale) = self.catalog_index.get(&catalog_key).cloned() {
            if stale != key {
                self.close(&stale);
            }
        }
        if self
            .owners
            .get(&key)
            .is_some_and(|owner| owner.id.authority != id.authority)
        {
            if let Some(stale) = self.owners.remove(&key) {
                stale.cancel();
            }
        }
        let source = self.active().unwrap_or_else(|| self.staging.clone());
        let owner = self
            .owners
            .entry(key.clone())
            .or_insert_with(|| {
                let owner = DatasetTabOwner::new(id);
                owner.segmentation.apply(
                    crate::app::services::segmentation_store::SegmentationCommand::ModelsLoaded(
                        source.segmentation.models().get_untracked(),
                    ),
                );
                owner.segmentation.apply(
                    crate::app::services::segmentation_store::SegmentationCommand::ModelSelected(
                        source.segmentation.model_revision_id().get_untracked(),
                    ),
                );
                owner.presentation.apply(
                    crate::app::services::presentation_store::PresentationCommand::SharedViewStaged(
                        source.presentation.pending_shared_view(),
                    ),
                );
                Rc::new(owner)
            })
            .clone();
        owner.authorize_current_publication();
        self.active = Some(key.clone());
        self.catalog_index.insert(catalog_key, key);
        owner
    }

    /// The sole owner-installation boundary. It allocates a generation and updates the catalogue
    /// index atomically, so callers cannot create two owners for one catalogue dataset.
    pub(in crate::app) fn activate_authority(&mut self, authority: DatasetAuthority) {
        let tab_generation = self.next_generation(&authority);
        self.activate(DatasetTabId {
            authority,
            tab_generation,
        });
    }

    /// Restore an owner only when the catalogue proves the complete authority it was created for.
    /// Recovery always allocates a fresh request scope; cancelled tokens are never made live again.
    pub fn recover_exact_authority(&mut self, authority: &DatasetAuthority) -> bool {
        let Some(owner) = self.owners.get(&authority.tab_key()) else {
            return false;
        };
        if owner.id.authority != *authority || owner.authority_current() {
            return false;
        }
        owner.authorize_current_publication();
        true
    }

    pub fn any_dirty_annotations(&self) -> bool {
        self.owners
            .values()
            .any(|owner| owner.has_dirty_annotations())
    }

    fn active(&self) -> Option<Rc<DatasetTabOwner>> {
        self.active
            .as_ref()
            .and_then(|key| self.owners.get(key))
            .cloned()
    }

    fn current(&self) -> Rc<DatasetTabOwner> {
        self.active().unwrap_or_else(|| self.staging.clone())
    }

    pub fn close(&mut self, key: &DatasetTabKey) {
        if self.active.as_ref() == Some(key) {
            self.active = None;
        }
        if let Some(owner) = self.owners.remove(key) {
            self.catalog_index.remove(&owner.id.authority.catalog_key());
            owner.cancel();
        }
    }

    pub fn deactivate(&mut self) {
        if let Some(owner) = self.active() {
            owner.suspend();
        }
        self.active = None;
    }

    pub fn clear(&mut self) {
        self.active = None;
        self.catalog_index.clear();
        for (_, owner) in self.owners.drain() {
            owner.cancel();
        }
    }
}

struct DatasetTabOwner {
    pub id: DatasetTabId,
    render_client: StoredValue<Option<newvolim_protocol::RenderClientId>>,
    pub workspace: DatasetWorkspace,
    pub annotations: AnnotationDomainStore,
    pub segmentation: SegmentationDomainStore,
    pub measurements: MeasurementDomainStore,
    pub features: FeatureDomainStore,
    pub placement: PlacementDomainStore,
    pub presentation: PresentationDomainStore,
    pub render: RenderStore,
    pub runtime: DatasetRuntimeStore,
    request_scope: RefCell<CancellationSource>,
    authority_state: StoredValue<DatasetAuthorityState>,
    resource_requests: RefCell<HashMap<&'static str, ResourceLifecycle<()>>>,
    annotation_writes: AnnotationMutationLanes,
}

impl DatasetTabOwner {
    pub fn render_client(&self) -> Option<newvolim_protocol::RenderClientId> {
        self.render_client.get_value()
    }

    pub fn has_dirty_annotations(&self) -> bool {
        self.annotations
            .layers
            .get_untracked()
            .iter()
            .any(|layer| layer.dirty)
    }
    fn staging(id: DatasetTabId) -> Self {
        let workspace = DatasetWorkspace::new();
        let workspace_identity = workspace.activate(
            id.authority.origin.clone(),
            id.authority.source_id.clone(),
            id.authority.dataset_id.clone(),
            id.authority.publication,
            id.authority.source_revision.clone(),
        );
        Self {
            id,
            render_client: StoredValue::new(crate::transport::render::render_client()),
            workspace,
            annotations: AnnotationDomainStore::new(DomainCommandIdentity {
                workspace: workspace_identity,
                domain: WorkspaceDomain::Annotation,
            }),
            segmentation: SegmentationDomainStore::new(),
            measurements: MeasurementDomainStore::new(),
            features: FeatureDomainStore::new(),
            placement: PlacementDomainStore::new(),
            presentation: PresentationDomainStore::new(),
            render: RenderStore::new(),
            runtime: DatasetRuntimeStore::new(),
            request_scope: RefCell::new(CancellationSource::new()),
            authority_state: StoredValue::new(DatasetAuthorityState::Current),
            resource_requests: RefCell::new(HashMap::new()),
            annotation_writes: AnnotationMutationLanes::default(),
        }
    }

    pub fn new(id: DatasetTabId) -> Self {
        Self::staging(id)
    }

    pub fn request_token(&self) -> CancellationToken {
        self.request_scope.borrow().token()
    }
    pub fn begin_resource_request(&self, kind: &'static str) -> RequestToken {
        let mut requests = self.resource_requests.borrow_mut();
        requests
            .entry(kind)
            .or_default()
            .request((), "dataset-metadata")
    }
    pub fn accepts_resource_request(&self, kind: &'static str, token: RequestToken) -> bool {
        self.authority_current()
            && self
                .resource_requests
                .borrow()
                .get(kind)
                .is_some_and(|lifecycle| lifecycle.accepts(token, &()))
    }
    pub fn annotation_write_lock(&self, layer: u64) -> Rc<futures::lock::Mutex<()>> {
        self.annotation_writes.lane(layer)
    }

    fn rotate_connection_epoch(&self) {
        self.request_scope.borrow().cancel();
        self.render.cancel_async_presentations();
        self.retire_workspace_streams(None);
        *self.request_scope.borrow_mut() = CancellationSource::new();
        self.render_client.set_value(None);
    }

    fn install_render_client(&self, client: newvolim_protocol::RenderClientId) {
        self.render_client.set_value(Some(client));
    }

    pub fn authority_current(&self) -> bool {
        self.authority_state.get_value() == DatasetAuthorityState::Current
    }

    /// Keep cached/dirty state inspectable after a publication conflict, but revoke every path
    /// which could address the replacement publication through the old route token.
    pub fn block_for_publication_conflict(&self) {
        self.authority_state
            .set_value(DatasetAuthorityState::PublicationConflict);
        self.request_scope.borrow().cancel();
        self.render.cancel_async_presentations();
        self.retire_workspace_streams(None);
    }

    fn authorize_current_publication(&self) {
        if !self.authority_current() {
            *self.request_scope.borrow_mut() = CancellationSource::new();
            self.authority_state
                .set_value(DatasetAuthorityState::Current);
        }
    }

    fn retire_workspace_streams(&self, through_generation: Option<u64>) {
        if let (Some(workspace), Some(render_client)) = (
            self.workspace.identity.get_untracked(),
            self.render_client.get_value(),
        ) {
            let origin = self.id.authority.origin.clone();
            let dataset = self.id.authority.dataset_id.as_str().to_owned();
            let stream = newvolim_protocol::RenderStreamId::workspace_volume(workspace.token);
            spawn_local(async move {
                let _ = retire_source_stream(
                    &origin,
                    &dataset,
                    render_client,
                    stream,
                    through_generation,
                )
                .await;
            });
        }
    }

    pub fn cancel(&self) {
        self.request_scope.borrow().cancel();
        self.retire_workspace_streams(None);
        self.workspace.deactivate();
    }

    pub fn suspend(&self) {
        self.request_scope.borrow().cancel();
        let generation = self
            .runtime
            .tile_generation()
            .get_untracked()
            .max(crate::plane_loading::source_generation_high_water_mark());
        self.retire_workspace_streams(Some(generation));
        self.runtime.apply(DatasetRuntimeCommand::TilesInvalidated);
        *self.request_scope.borrow_mut() = CancellationSource::new();
    }
}

#[cfg(test)]
mod mutation_lane_tests {
    use super::AnnotationMutationLanes;
    use std::rc::Rc;
    #[test]
    fn writes_to_one_layer_share_exactly_one_ordering_lane() {
        let lanes = AnnotationMutationLanes::default();
        assert!(Rc::ptr_eq(&lanes.lane(7), &lanes.lane(7)));
        assert!(!Rc::ptr_eq(&lanes.lane(7), &lanes.lane(8)));
    }
}

impl Drop for DatasetTabOwner {
    fn drop(&mut self) {
        self.cancel();
    }
}
