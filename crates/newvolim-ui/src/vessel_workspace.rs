//! Leptos-free state owned by the optional vessel-tracing adapter.

use newvolim_protocol::TraceGraphData;

#[derive(Clone, Default)]
pub struct TraceWorkspace {
    pub dataset: String,
    pub revision: String,
    pub instance: String,
    pub sources: Vec<[f64; 3]>,
    pub targets: Vec<Vec<[f64; 3]>>,
    pub required: Vec<[f64; 3]>,
    pub preview: Option<TraceGraphData>,
    pub busy: bool,
    pub generation: u64,
    pub edit: Option<(u64, u64, String, TraceGraphData)>,
}

impl TraceWorkspace {
    pub fn invalidate_edit(&mut self) {
        self.preview = None;
        self.busy = false;
        self.edit = None;
        self.generation = self.generation.wrapping_add(1);
    }
}
