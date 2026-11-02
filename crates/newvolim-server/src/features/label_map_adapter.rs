//! Explicit boundary between stable protocol DTOs and the label-map algorithm model.
//!
//! Keep these conversions here: protocol types must never become aliases for implementation
//! types, because doing so makes a Cargo feature change public Rust type identity.

use newvolim_protocol::label_map as wire;
use ngff_label_map as engine;

pub(crate) fn domain_to_engine(value: &wire::DomainId) -> engine::DomainId {
    engine::DomainId::new(value.as_str()).expect("wire DomainId is already validated")
}

pub(crate) fn domain_to_wire(value: &engine::DomainId) -> wire::DomainId {
    wire::DomainId::new(value.as_str()).expect("engine DomainId is already validated")
}

pub(crate) fn scoped_to_engine(value: wire::ScopedId) -> engine::ScopedId {
    engine::ScopedId {
        local_id: value.local_id,
        timepoint: value.timepoint,
    }
}

pub(crate) fn scoped_to_wire(value: engine::ScopedId) -> wire::ScopedId {
    wire::ScopedId {
        local_id: value.local_id,
        timepoint: value.timepoint,
    }
}

pub(crate) fn entity_to_engine(value: wire::EntityKey) -> engine::EntityKey {
    engine::EntityKey {
        domain: domain_to_engine(&value.domain),
        id: scoped_to_engine(value.id),
    }
}

pub(crate) fn entity_to_wire(value: engine::EntityKey) -> wire::EntityKey {
    wire::EntityKey {
        domain: domain_to_wire(&value.domain),
        id: scoped_to_wire(value.id),
    }
}

pub(crate) fn generation_to_wire(value: engine::Generation) -> wire::Generation {
    wire::Generation(
        value
            .0
            .into_iter()
            .map(|part| wire::RelationGeneration {
                relation: part.relation,
                revision: part.revision,
            })
            .collect(),
    )
}

pub(crate) fn generation_to_engine(value: &wire::Generation) -> engine::Generation {
    engine::Generation(
        value
            .0
            .iter()
            .map(|part| engine::RelationGeneration {
                relation: part.relation.clone(),
                revision: part.revision,
            })
            .collect(),
    )
}

pub(crate) fn metadata_to_wire(
    value: &engine::IdentityGraphMetadata,
) -> wire::IdentityGraphMetadata {
    wire::IdentityGraphMetadata {
        version: value.version,
        stored_domain: domain_to_wire(&value.stored_domain),
        default_display_domain: domain_to_wire(&value.default_display_domain),
        domains: value
            .domains
            .iter()
            .map(|(id, domain)| {
                (
                    domain_to_wire(id),
                    wire::IdentityDomain {
                        role: domain.role.clone(),
                        scope: match domain.scope {
                            engine::IdScope::Dataset => wire::IdScope::Dataset,
                            engine::IdScope::Timepoint => wire::IdScope::Timepoint,
                        },
                    },
                )
            })
            .collect(),
        relations: value
            .relations
            .iter()
            .map(|relation| wire::RelationDescriptor {
                name: relation.name.clone(),
                kind: match relation.kind {
                    engine::RelationKind::Partition => wire::RelationKind::Partition,
                    engine::RelationKind::Column => wire::RelationKind::Column,
                    engine::RelationKind::GraphComponent => wire::RelationKind::GraphComponent,
                    engine::RelationKind::Lookup => wire::RelationKind::Lookup,
                    engine::RelationKind::Identity => wire::RelationKind::Identity,
                },
                from: domain_to_wire(&relation.from),
                to: domain_to_wire(&relation.to),
                editable: relation.editable,
                unmapped: match relation.unmapped {
                    engine::UnmappedBehavior::Identity => wire::UnmappedBehavior::Identity,
                    engine::UnmappedBehavior::Zero => wire::UnmappedBehavior::Zero,
                    engine::UnmappedBehavior::Missing => wire::UnmappedBehavior::Missing,
                },
                parameters: relation.parameters.clone(),
            })
            .collect(),
    }
}

pub(crate) fn metadata_to_engine(
    value: &wire::IdentityGraphMetadata,
) -> engine::IdentityGraphMetadata {
    engine::IdentityGraphMetadata {
        version: value.version,
        stored_domain: domain_to_engine(&value.stored_domain),
        default_display_domain: domain_to_engine(&value.default_display_domain),
        domains: value
            .domains
            .iter()
            .map(|(id, domain)| {
                (
                    domain_to_engine(id),
                    engine::IdentityDomain {
                        role: domain.role.clone(),
                        scope: match domain.scope {
                            wire::IdScope::Dataset => engine::IdScope::Dataset,
                            wire::IdScope::Timepoint => engine::IdScope::Timepoint,
                        },
                    },
                )
            })
            .collect(),
        relations: value
            .relations
            .iter()
            .map(|relation| engine::RelationDescriptor {
                name: relation.name.clone(),
                kind: match relation.kind {
                    wire::RelationKind::Partition => engine::RelationKind::Partition,
                    wire::RelationKind::Column => engine::RelationKind::Column,
                    wire::RelationKind::GraphComponent => engine::RelationKind::GraphComponent,
                    wire::RelationKind::Lookup => engine::RelationKind::Lookup,
                    wire::RelationKind::Identity => engine::RelationKind::Identity,
                },
                from: domain_to_engine(&relation.from),
                to: domain_to_engine(&relation.to),
                editable: relation.editable,
                unmapped: match relation.unmapped {
                    wire::UnmappedBehavior::Identity => engine::UnmappedBehavior::Identity,
                    wire::UnmappedBehavior::Zero => engine::UnmappedBehavior::Zero,
                    wire::UnmappedBehavior::Missing => engine::UnmappedBehavior::Missing,
                },
                parameters: relation.parameters.clone(),
            })
            .collect(),
    }
}

pub(crate) fn edit_op_to_wire(value: engine::EditOp) -> wire::EditOp {
    match value {
        engine::EditOp::Merge => wire::EditOp::Merge,
        engine::EditOp::Assign => wire::EditOp::Assign,
        engine::EditOp::Undo => wire::EditOp::Undo,
        engine::EditOp::Redo => wire::EditOp::Redo,
    }
}

pub(crate) fn tracking_operation_to_engine(
    value: wire::TrackingEditOperation,
) -> engine::TrackingEditOperation {
    match value {
        wire::TrackingEditOperation::Link { from, to, kind } => {
            engine::TrackingEditOperation::Link {
                from: scoped_to_engine(from),
                to: scoped_to_engine(to),
                kind,
            }
        }
        wire::TrackingEditOperation::Unlink { from, to } => engine::TrackingEditOperation::Unlink {
            from: scoped_to_engine(from),
            to: scoped_to_engine(to),
        },
        wire::TrackingEditOperation::AssignTrack {
            detection,
            track_id,
        } => engine::TrackingEditOperation::AssignTrack {
            detection: scoped_to_engine(detection),
            track_id,
        },
        wire::TrackingEditOperation::AssignLineage {
            track_id,
            lineage_id,
        } => engine::TrackingEditOperation::AssignLineage {
            track_id,
            lineage_id,
        },
    }
}

pub(crate) fn tracking_edit_to_wire(value: engine::TrackingEdit) -> wire::TrackingEdit {
    wire::TrackingEdit {
        revision: value.revision,
        transaction_id: value.transaction_id,
        operation: match value.operation {
            engine::TrackingEditOperation::Link { from, to, kind } => {
                wire::TrackingEditOperation::Link {
                    from: scoped_to_wire(from),
                    to: scoped_to_wire(to),
                    kind,
                }
            }
            engine::TrackingEditOperation::Unlink { from, to } => {
                wire::TrackingEditOperation::Unlink {
                    from: scoped_to_wire(from),
                    to: scoped_to_wire(to),
                }
            }
            engine::TrackingEditOperation::AssignTrack {
                detection,
                track_id,
            } => wire::TrackingEditOperation::AssignTrack {
                detection: scoped_to_wire(detection),
                track_id,
            },
            engine::TrackingEditOperation::AssignLineage {
                track_id,
                lineage_id,
            } => wire::TrackingEditOperation::AssignLineage {
                track_id,
                lineage_id,
            },
        },
    }
}
