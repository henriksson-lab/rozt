use rozt_scene::authoring::Annotation as AuthoredAnnotation;

pub(crate) type AnnotationLayerResponse =
    rozt_protocol::AnnotationLayerWire<Vec<AuthoredAnnotation>>;
