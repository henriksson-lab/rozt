use newvolim_scene::qupath::Annotation as QuPathAnnotation;

pub(crate) type AnnotationLayerResponse =
    newvolim_protocol::AnnotationLayerWire<Vec<QuPathAnnotation>>;
