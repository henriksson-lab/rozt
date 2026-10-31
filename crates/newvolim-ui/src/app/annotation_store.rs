//! Workspace-scoped annotation tool state.

use super::*;

#[derive(Clone, Debug)]
pub(super) enum AnnotationCommand {
    SelectTool(AnnotationTool),
    SelectObject(Option<u64>),
    ClearDraft,
    ReplaceDraft(Vec<[f64; 2]>),
    BeginDraft { plane: Plane, point: [f64; 2] },
    AppendDraft([f64; 2]),
}

#[derive(Clone, Copy)]
pub(super) struct AnnotationDomainStore {
    pub tool: RwSignal<AnnotationTool>,
    pub temporary_pan: RwSignal<bool>,
    pub class: RwSignal<String>,
    pub class_color: RwSignal<[u8; 3]>,
    pub object_type: RwSignal<ObjectType>,
    pub stroke_width: RwSignal<Option<f64>>,
    pub dense_region: RwSignal<bool>,
    pub filter: RwSignal<Option<String>>,
    pub world_radius: RwSignal<bool>,
    pub radius: RwSignal<f64>,
    pub class_radii: RwSignal<HashMap<String, f64>>,
    pub selected: RwSignal<Option<u64>>,
    pub filled: RwSignal<bool>,
    pub color_by_class: RwSignal<bool>,
    pub opacity: RwSignal<f64>,
    pub point_size: RwSignal<f64>,
    pub slab: RwSignal<f64>,
    pub draft: RwSignal<Vec<[f64; 2]>>,
    pub draft_plane: RwSignal<Plane>,
    pub layers: RwSignal<Vec<AnnotationLayer>>,
    pub instance: RwSignal<String>,
    pub editor_active: RwSignal<usize>,
    pub editor_targets: RwSignal<[annotation_editors::EditorTarget; 2]>,
    pub editor_memories: StoredValue<[annotation_editors::EditorMemory; 2]>,
    pub visibility: RwSignal<HashMap<String, bool>>,
    pub peers: RwSignal<Vec<instance_annotations::AnnotationDatasetSource>>,
    pub loading: RwSignal<bool>,
    pub loading_count: RwSignal<Option<usize>>,
    pub roi_tables: RwSignal<Vec<RoiTableSummary>>,
    pub layer: RwSignal<Option<u64>>,
    pub landmark_next_name: RwSignal<String>,
    pub landmark_type: RwSignal<String>,
    pub landmark_pick_inflight: RwSignal<bool>,
    pub landmark_pick_generation: StoredValue<u64>,
    pub create_inflight: StoredValue<bool>,
    pub queued: StoredValue<Vec<Annotation>>,
    pub undo: StoredValue<Vec<(u64, Vec<Annotation>)>>,
    pub styles: StoredValue<HashMap<u64, AnnotationViewStyle>>,
}

impl AnnotationDomainStore {
    pub fn new() -> Self {
        Self {
            tool: RwSignal::new(AnnotationTool::Pan),
            temporary_pan: RwSignal::new(false),
            class: RwSignal::new(String::new()),
            class_color: RwSignal::new([51, 230, 255]),
            object_type: RwSignal::new(ObjectType::Annotation),
            stroke_width: RwSignal::new(None),
            dense_region: RwSignal::new(false),
            filter: RwSignal::new(None),
            world_radius: RwSignal::new(false),
            radius: RwSignal::new(20.0),
            class_radii: RwSignal::new(HashMap::new()),
            selected: RwSignal::new(None),
            filled: RwSignal::new(false),
            color_by_class: RwSignal::new(false),
            opacity: RwSignal::new(0.95),
            point_size: RwSignal::new(11.0),
            slab: RwSignal::new(8.0),
            draft: RwSignal::new(Vec::new()),
            draft_plane: RwSignal::new(Plane::Xy),
            layers: RwSignal::new(Vec::new()),
            instance: RwSignal::new("primary".into()),
            editor_active: RwSignal::new(1),
            editor_targets: RwSignal::new(std::array::from_fn(|_| Default::default())),
            editor_memories: StoredValue::new(std::array::from_fn(|_| Default::default())),
            visibility: RwSignal::new(HashMap::new()),
            peers: RwSignal::new(Vec::new()),
            loading: RwSignal::new(false),
            loading_count: RwSignal::new(None),
            roi_tables: RwSignal::new(Vec::new()),
            layer: RwSignal::new(None),
            landmark_next_name: RwSignal::new(String::new()),
            landmark_type: RwSignal::new(String::new()),
            landmark_pick_inflight: RwSignal::new(false),
            landmark_pick_generation: StoredValue::new(0),
            create_inflight: StoredValue::new(false),
            queued: StoredValue::new(Vec::new()),
            undo: StoredValue::new(Vec::new()),
            styles: StoredValue::new(HashMap::new()),
        }
    }

    pub fn dispatch(self, command: AnnotationCommand) {
        match command {
            AnnotationCommand::SelectTool(tool) => self.tool.set(tool),
            AnnotationCommand::SelectObject(id) => self.selected.set(id),
            AnnotationCommand::ClearDraft => self.draft.set(Vec::new()),
            AnnotationCommand::ReplaceDraft(points) => self.draft.set(points),
            AnnotationCommand::BeginDraft { plane, point } => {
                self.draft_plane.set(plane);
                self.draft.set(vec![point]);
            }
            AnnotationCommand::AppendDraft(point) => self.draft.update(|draft| draft.push(point)),
        }
    }
}
