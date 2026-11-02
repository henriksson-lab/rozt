//! Authority-bound metadata editor application controller.
//!
//! Views emit typed commands and render these projections. Route construction, transport,
//! cancellation, stale-response admission, and catalog refresh stay behind this boundary.

use crate::app::application::session::Session;
use crate::app::core::browser_error::js_error;
use crate::app::core::request_authority::RequestAuthority;
use crate::app::services::http_client::{get_route_abortable, patch_route, put_route};
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::{
    BulkImageMetadataPatchRequest, BulkImageMetadataPatchResponse, DatasetImageMetadata,
    ReplaceImageMetadataRequest,
};

#[derive(Clone, Debug, Eq, PartialEq)]
enum MetadataRequestKey {
    Load(String),
    Replace(String),
    BulkPatch,
}

pub(in crate::app) enum MetadataCommand {
    Load {
        dataset: String,
    },
    Replace {
        dataset: String,
        request: ReplaceImageMetadataRequest,
    },
    BulkPatch {
        request: BulkImageMetadataPatchRequest,
    },
    Retire,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct MetadataController {
    session: Session,
    requests: RequestAuthority<MetadataRequestKey>,
    snapshot: RwSignal<Option<DatasetImageMetadata>>,
    error: RwSignal<Option<String>>,
    bulk_busy: RwSignal<bool>,
    bulk_result: RwSignal<Option<Result<BulkImageMetadataPatchResponse, String>>>,
    saved_revision: RwSignal<u64>,
}

impl MetadataController {
    pub(in crate::app) fn new(session: Session) -> Self {
        Self {
            session,
            requests: RequestAuthority::new(),
            snapshot: RwSignal::new(None),
            error: RwSignal::new(None),
            bulk_busy: RwSignal::new(false),
            bulk_result: RwSignal::new(None),
            saved_revision: RwSignal::new(0),
        }
    }

    pub(in crate::app) fn snapshot(self) -> RwSignal<Option<DatasetImageMetadata>> {
        self.snapshot
    }

    pub(in crate::app) fn error(self) -> RwSignal<Option<String>> {
        self.error
    }

    pub(in crate::app) fn bulk_busy(self) -> RwSignal<bool> {
        self.bulk_busy
    }

    pub(in crate::app) fn bulk_result(
        self,
    ) -> RwSignal<Option<Result<BulkImageMetadataPatchResponse, String>>> {
        self.bulk_result
    }

    pub(in crate::app) fn saved_revision(self) -> RwSignal<u64> {
        self.saved_revision
    }

    pub(in crate::app) fn dispatch(self, command: MetadataCommand) {
        match command {
            MetadataCommand::Load { dataset } => self.load(dataset),
            MetadataCommand::Replace { dataset, request } => self.replace(dataset, request),
            MetadataCommand::BulkPatch { request } => self.bulk_patch(request),
            MetadataCommand::Retire => {
                self.requests.retire();
                self.bulk_busy.set(false);
            }
        }
    }

    fn load(self, dataset: String) {
        self.snapshot.set(None);
        self.error.set(None);
        self.saved_revision.set(0);
        let origin = self.session.identity.origin().get_untracked();
        let connection = self.session.request_authority().connection_generation();
        let ticket = match self
            .requests
            .issue(MetadataRequestKey::Load(dataset.clone()))
        {
            Ok(ticket) => ticket,
            Err(error) => {
                self.error.set(Some(js_error(error)));
                return;
            }
        };
        let target = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::DatasetMetadataGet,
        >(
            &origin,
            &newvolim_api_contracts::endpoints::DatasetPath { dataset },
            &newvolim_protocol::NoParameters {},
        );
        spawn_local(async move {
            let result = match target {
                Ok(target) => get_route_abortable(&target, ticket.signal()).await,
                Err(error) => Err(error.into()),
            };
            if !self.accepts(connection, &origin, &ticket) {
                return;
            }
            match result {
                Ok(value) => self.snapshot.set(Some(value)),
                Err(error) => self.error.set(Some(error.to_string())),
            }
            self.requests.finish(&ticket);
        });
    }

    fn replace(self, dataset: String, request: ReplaceImageMetadataRequest) {
        self.error.set(None);
        let origin = self.session.identity.origin().get_untracked();
        let connection = self.session.request_authority().connection_generation();
        let ticket = match self
            .requests
            .issue(MetadataRequestKey::Replace(dataset.clone()))
        {
            Ok(ticket) => ticket,
            Err(error) => {
                self.error.set(Some(js_error(error)));
                return;
            }
        };
        let target = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::DatasetMetadataReplace,
        >(
            &origin,
            &newvolim_api_contracts::endpoints::DatasetPath { dataset },
            &newvolim_protocol::NoParameters {},
        );
        spawn_local(async move {
            let result = match target {
                Ok(target) => put_route(&target, &request).await,
                Err(error) => Err(error.into()),
            };
            if !self.accepts(connection, &origin, &ticket) {
                return;
            }
            match result {
                Ok(value) => {
                    self.snapshot.set(Some(value));
                    self.error.set(None);
                    self.refresh_catalog(&origin, connection, &ticket).await;
                    if !self.accepts(connection, &origin, &ticket) {
                        return;
                    }
                    self.saved_revision
                        .update(|revision| *revision = revision.wrapping_add(1).max(1));
                }
                Err(error) => self.error.set(Some(error.to_string())),
            }
            self.requests.finish(&ticket);
        });
    }

    fn bulk_patch(self, request: BulkImageMetadataPatchRequest) {
        self.bulk_busy.set(true);
        self.bulk_result.set(None);
        let origin = self.session.identity.origin().get_untracked();
        let connection = self.session.request_authority().connection_generation();
        let ticket = match self.requests.issue(MetadataRequestKey::BulkPatch) {
            Ok(ticket) => ticket,
            Err(error) => {
                self.bulk_busy.set(false);
                self.bulk_result.set(Some(Err(js_error(error))));
                return;
            }
        };
        let target = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::DatasetsMetadataPatch,
        >(
            &origin,
            &newvolim_protocol::NoParameters {},
            &newvolim_protocol::NoParameters {},
        );
        spawn_local(async move {
            let result = match target {
                Ok(target) => patch_route(&target, &request).await,
                Err(error) => Err(error.into()),
            };
            if !self.accepts(connection, &origin, &ticket) {
                return;
            }
            match result {
                Ok(response) => {
                    self.bulk_result.set(Some(Ok(response)));
                    self.refresh_catalog(&origin, connection, &ticket).await;
                }
                Err(error) => self.bulk_result.set(Some(Err(error.to_string()))),
            }
            if self.accepts(connection, &origin, &ticket) {
                self.bulk_busy.set(false);
                self.requests.finish(&ticket);
            }
        });
    }

    fn accepts(
        self,
        connection: u64,
        origin: &str,
        ticket: &crate::app::core::request_authority::RequestTicket<MetadataRequestKey>,
    ) -> bool {
        self.session.accepts_connection(connection, origin) && self.requests.accepts(ticket)
    }

    async fn refresh_catalog(
        self,
        origin: &str,
        connection: u64,
        ticket: &crate::app::core::request_authority::RequestTicket<MetadataRequestKey>,
    ) {
        let Ok(target) = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::ListDatasets,
        >(
            origin,
            &newvolim_protocol::NoParameters {},
            &newvolim_protocol::NoParameters {},
        ) else {
            return;
        };
        if let Ok(list) = get_route_abortable(&target, ticket.signal()).await {
            if self.accepts(connection, origin, ticket) {
                self.session.apply_dataset_list(list);
            }
        }
    }
}
