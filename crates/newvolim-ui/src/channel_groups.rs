//! Presentation groups retain each channel's original (layer ID, source index) binding.
use newvolim_protocol::LayerChannelSummary;
use std::collections::HashSet;

pub fn display_groups(
    layers: Vec<LayerChannelSummary>,
    companions: &HashSet<String>,
) -> Vec<Vec<LayerChannelSummary>> {
    let Some(primary) = layers.iter().find(|l| l.layer_id == 0) else {
        return layers.into_iter().map(|l| vec![l]).collect();
    };
    let mut grouped = Vec::new();
    let mut independent = Vec::new();
    for layer in &layers {
        if layer.layer_id == 0
            || (companions.contains(&layer.dataset_id)
                && layer.transform == primary.transform
                && layer.visible == primary.visible
                // A displaced layer is geometrically independent and owns its own controls.
                && !layer
                    .deformation
                    .as_ref()
                    .is_some_and(newvolim_protocol::LayerDeformation::displaces))
        {
            grouped.push(layer.clone());
        } else {
            independent.push(vec![layer.clone()]);
        }
    }
    // The reference remains first even if an older view reordered its backing layers.
    grouped.sort_by_key(|l| if l.layer_id == 0 { 0 } else { l.layer_id });
    let mut result = vec![grouped];
    result.extend(independent);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    fn layer(id: u64, name: &str) -> LayerChannelSummary {
        LayerChannelSummary {
            layer_id: id,
            instance_id: format!("instance-{id}"),
            dataset_id: name.into(),
            publication: newvolim_protocol::PinnedDatasetVersion::try_from(
                newvolim_protocol::DatasetVersion(1),
            )
            .unwrap(),
            source_revision: String::new(),
            source_path: String::new(),
            name: name.into(),
            visible: true,
            transform: newvolim_protocol::LayerTransformValue::IDENTITY,
            source_transform: newvolim_protocol::LayerTransformValue::IDENTITY,
            channels: vec![newvolim_protocol::ChannelSummary {
                source_index: 0,
                label: Some(name.into()),
                enabled: true,
                color_srgb: [255; 3],
                window_start: 0.,
                window_end: 255.,
                opacity: 1.,
                inverted: false,
            }],
            storage: None,
            deformation: None,
        }
    }
    #[test]
    fn unified_channels_keep_source_bindings_and_other_sites_separate() {
        let groups = display_groups(
            vec![
                layer(0, "fluorescence"),
                layer(5, "phase"),
                layer(7, "other-site"),
            ],
            &HashSet::from(["phase".into()]),
        );
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].len(), 2);
        assert_eq!(groups[0][1].layer_id, 5);
        assert_eq!(groups[0][1].channels[0].source_index, 0);
        assert_eq!(groups[1][0].dataset_id, "other-site");
    }
    #[test]
    fn independently_placed_or_hidden_images_do_not_masquerade_as_channels() {
        let mut phase = layer(1, "phase");
        phase.transform.translation[0] = 1.;
        assert_eq!(
            display_groups(
                vec![layer(0, "main"), phase.clone()],
                &HashSet::from(["phase".into()])
            )
            .len(),
            2
        );
        phase.transform = newvolim_protocol::LayerTransformValue::IDENTITY;
        phase.visible = false;
        assert_eq!(
            display_groups(
                vec![layer(0, "main"), phase],
                &HashSet::from(["phase".into()])
            )
            .len(),
            2
        );
    }
}
