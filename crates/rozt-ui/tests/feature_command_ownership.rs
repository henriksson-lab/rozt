//! Architectural guard for the feature reducers. This is native so CI can run it without a DOM.

#[test]
fn feature_command_is_only_the_six_domain_orchestration_envelope() {
    let commands = include_str!("../src/app/services/feature_store/commands.rs");
    let envelope = commands
        .split("pub(in crate::app) enum FeatureCommand {")
        .nth(1)
        .expect("FeatureCommand envelope")
        .split('}')
        .next()
        .expect("FeatureCommand body");
    for owner in [
        "Label",
        "Proofread",
        "Object",
        "Measurement",
        "Tracking",
        "Vessel",
    ] {
        assert!(envelope.contains(owner), "missing {owner} owner");
    }
    assert_eq!(
        envelope.matches('(').count(),
        6,
        "flat command fanout returned"
    );
    assert!(!commands.contains("FeatureDomainCommand"));
}

#[test]
fn reducers_cannot_name_unrelated_command_domains() {
    let feature_reducers = include_str!("../src/app/services/feature_store/reducers.rs");
    let measurements = include_str!("../src/app/services/measurement_store.rs");
    assert!(!feature_reducers.contains("ObjectCommand"));
    assert!(!feature_reducers.contains("MeasurementPresentationCommand"));
    assert!(!measurements.contains("LabelCommand"));
    assert!(!measurements.contains("ProofreadCommand"));
    assert!(!measurements.contains("TrackingCommand"));
    assert!(!measurements.contains("VesselCommand"));
}

#[test]
fn session_keeps_one_explicit_cross_domain_router() {
    let session = include_str!("../src/app/application/session/mod.rs");
    assert_eq!(session.matches("match &command {").count(), 1);
    assert!(session.contains("FeatureCommand::Label(command)"));
    assert!(session.contains("FeatureCommand::Vessel(command)"));
}
