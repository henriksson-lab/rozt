//! Semantic request owners for workspaces whose HTTP replies may complete out of order.
//!
//! Keys are domain values, not serialized URLs/JSON. Changing an axis, predicate, color,
//! selected object, plate field, or display mode therefore creates a distinct request identity.

use crate::lifecycle::{RequestToken, ResourceLifecycle};
use newvolim_protocol::{
    CollectionEmbeddingQuery, CollectionHistogramRequest, CollectionId, CollectionRangePredicate,
    ObjectRef, ObservationLookupRequest,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AnalysisConnectionAuthority {
    pub origin: String,
    pub generation: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RangePredicateKey {
    pub column: String,
    pub minimum_bits: u64,
    pub maximum_bits: u64,
}

impl From<&CollectionRangePredicate> for RangePredicateKey {
    fn from(value: &CollectionRangePredicate) -> Self {
        Self {
            column: value.column.clone(),
            minimum_bits: value.minimum.to_bits(),
            maximum_bits: value.maximum.to_bits(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AnalysisQueryKey {
    Collection {
        connection: AnalysisConnectionAuthority,
        collection: CollectionId,
    },
    Embedding {
        connection: AnalysisConnectionAuthority,
        collection: CollectionId,
        embedding: newvolim_protocol::EmbeddingId,
        axes: Vec<String>,
        predicates: Vec<RangePredicateKey>,
        color_column: Option<String>,
        limit: u32,
    },
    Histogram {
        connection: AnalysisConnectionAuthority,
        collection: CollectionId,
        column: String,
        bins: u16,
        predicates: Vec<RangePredicateKey>,
        group_by: Option<String>,
    },
    Metadata {
        connection: AnalysisConnectionAuthority,
        collection: CollectionId,
    },
    ObjectLookup {
        connection: AnalysisConnectionAuthority,
        collection: CollectionId,
        objects: Vec<ObjectRef>,
    },
}

impl AnalysisQueryKey {
    pub fn collection(connection: AnalysisConnectionAuthority, collection: CollectionId) -> Self {
        Self::Collection {
            connection,
            collection,
        }
    }

    pub fn embedding(
        connection: AnalysisConnectionAuthority,
        collection: CollectionId,
        request: &CollectionEmbeddingQuery,
    ) -> Self {
        Self::Embedding {
            connection,
            collection,
            embedding: request.embedding_id.clone(),
            axes: request.axes.clone(),
            predicates: request.predicates.iter().map(Into::into).collect(),
            color_column: request.color_column.clone(),
            limit: request.limit,
        }
    }

    pub fn histogram(
        connection: AnalysisConnectionAuthority,
        collection: CollectionId,
        request: &CollectionHistogramRequest,
    ) -> Self {
        Self::Histogram {
            connection,
            collection,
            column: request.column.clone(),
            bins: request.bins,
            predicates: request.predicates.iter().map(Into::into).collect(),
            group_by: request.group_by.clone(),
        }
    }

    pub fn metadata(connection: AnalysisConnectionAuthority, collection: CollectionId) -> Self {
        Self::Metadata {
            connection,
            collection,
        }
    }

    pub fn object_lookup(
        connection: AnalysisConnectionAuthority,
        collection: CollectionId,
        request: &ObservationLookupRequest,
    ) -> Self {
        Self::ObjectLookup {
            connection,
            collection,
            objects: request.objects.clone(),
        }
    }

    fn slot(&self) -> usize {
        match self {
            Self::Collection { .. } => 0,
            Self::Embedding { .. } => 1,
            Self::Histogram { group_by: None, .. } => 2,
            Self::Histogram {
                group_by: Some(_), ..
            } => 3,
            Self::Metadata { .. } => 4,
            Self::ObjectLookup { .. } => 5,
        }
    }
}

pub struct AnalysisStore {
    resources: [ResourceLifecycle<AnalysisQueryKey>; 6],
}

impl Default for AnalysisStore {
    fn default() -> Self {
        Self {
            resources: std::array::from_fn(|_| ResourceLifecycle::default()),
        }
    }
}

impl AnalysisStore {
    pub fn request(&mut self, key: AnalysisQueryKey) -> RequestToken {
        let slot = key.slot();
        self.resources[slot].request(key, "http")
    }

    pub fn accepts(&self, token: RequestToken, key: &AnalysisQueryKey) -> bool {
        self.resources[key.slot()].accepts(token, key)
    }

    pub fn finish(&mut self, token: RequestToken, key: &AnalysisQueryKey) -> bool {
        self.resources[key.slot()].presenting(token, key)
    }

    pub fn fail(&mut self, token: RequestToken, key: &AnalysisQueryKey, error: String) -> bool {
        self.resources[key.slot()].fail(token, key, error)
    }

    pub fn retire_all(&mut self) {
        for resource in &mut self.resources {
            resource.reset();
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlateDisplayKey {
    None,
    Layout,
    Miniatures,
    Detections,
    Tracks,
    Statistics,
    Qc,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlateQueryKey {
    pub origin: String,
    pub plate_id: Option<String>,
    pub field: Option<u32>,
    pub display: PlateDisplayKey,
    pub generation: u64,
}

#[derive(Default)]
pub struct PlateStore {
    next_generation: u64,
    list: ResourceLifecycle<PlateQueryKey>,
    detail: ResourceLifecycle<PlateQueryKey>,
}

impl PlateStore {
    fn key(
        &mut self,
        origin: String,
        plate_id: Option<String>,
        field: Option<u32>,
        display: PlateDisplayKey,
    ) -> PlateQueryKey {
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        PlateQueryKey {
            origin,
            plate_id,
            field,
            display,
            generation: self.next_generation,
        }
    }

    pub fn request_list(&mut self, origin: String) -> (RequestToken, PlateQueryKey) {
        let key = self.key(origin, None, None, PlateDisplayKey::None);
        (self.list.request(key.clone(), "http"), key)
    }

    pub fn request_detail(
        &mut self,
        origin: String,
        plate_id: String,
        field: Option<u32>,
        display: PlateDisplayKey,
    ) -> (RequestToken, PlateQueryKey) {
        let key = self.key(origin, Some(plate_id), field, display);
        (self.detail.request(key.clone(), "http"), key)
    }

    pub fn finish_list(&mut self, token: RequestToken, key: &PlateQueryKey) -> bool {
        self.list.presenting(token, key)
    }

    pub fn fail_list(&mut self, token: RequestToken, key: &PlateQueryKey, error: String) -> bool {
        self.list.fail(token, key, error)
    }

    pub fn finish_detail(&mut self, token: RequestToken, key: &PlateQueryKey) -> bool {
        self.detail.presenting(token, key)
    }

    pub fn fail_detail(&mut self, token: RequestToken, key: &PlateQueryKey, error: String) -> bool {
        self.detail.fail(token, key, error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn embedding(axis: &str) -> AnalysisQueryKey {
        AnalysisQueryKey::embedding(
            AnalysisConnectionAuthority {
                origin: "server".into(),
                generation: 1,
            },
            CollectionId("cells".into()),
            &CollectionEmbeddingQuery {
                embedding_id: newvolim_protocol::EmbeddingId("umap".into()),
                limit: 100,
                predicates: Vec::new(),
                color_column: None,
                axes: vec![axis.into(), "y".into()],
            },
        )
    }

    #[test]
    fn analysis_result_requires_latest_typed_semantic_key() {
        let mut store = AnalysisStore::default();
        let old_key = embedding("x");
        let current_key = embedding("z");
        let old = store.request(old_key.clone());
        let current = store.request(current_key.clone());
        assert!(!store.accepts(old, &old_key));
        assert!(!store.accepts(current, &old_key));
        assert!(store.finish(current, &current_key));
    }

    #[test]
    fn plate_result_cannot_replace_a_new_field_or_display_mode() {
        let mut store = PlateStore::default();
        let (old, old_key) = store.request_detail(
            "server".into(),
            "plate-a".into(),
            Some(1),
            PlateDisplayKey::Miniatures,
        );
        let (current, current_key) = store.request_detail(
            "server".into(),
            "plate-a".into(),
            Some(2),
            PlateDisplayKey::Statistics,
        );
        assert!(!store.finish_detail(old, &old_key));
        assert!(store.finish_detail(current, &current_key));
    }
}
