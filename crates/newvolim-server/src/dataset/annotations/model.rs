use newvolim_scene::authoring::Annotation as AuthoredAnnotation;

pub(crate) type AnnotationLayerResponse =
    newvolim_protocol::AnnotationLayerWire<Vec<AuthoredAnnotation>>;
