//! Feature-off SAM adapter seam. Components are not mounted; these methods only satisfy shared
//! input/session plumbing which is compiled independently of optional capabilities.

use crate::api::{OrthogonalPlane as Plane, SamWorkAreaChannel, SamWorkAreaImageRecipe};
use crate::app::services::segmentation_store::SamPromptEdit;
use crate::app::services::session::Session;

impl Session {
    pub(in crate::app) fn edit_sam_prompts(self, _: SamPromptEdit) {}
    pub(in crate::app) fn undo_sam_prompt(self) {}
    pub(in crate::app) fn redo_sam_prompt(self) {}
    pub(in crate::app) fn clear_sam_prompts(self) {}
    pub(in crate::app) fn delete_sam_point(self, _: usize) {}
    pub(in crate::app) fn discard_sam_mask_session(self) {}
    pub(in crate::app) fn finish_sam_polygon(self) {}
    pub(in crate::app) fn request_sam_preview(self) {}
    pub(in crate::app) fn start_sam_propagation(self) {}
    pub(in crate::app) fn correct_sam_propagation(self) {}
    pub(in crate::app) fn cancel_sam_propagation(self) {}
    pub(in crate::app) fn commit_sam_propagation(self) {}
    pub(in crate::app) fn accept_sam_preview(self) {}
    pub(in crate::app) fn refresh_sam_work_areas(self) {}
    pub(in crate::app) fn create_sam_training_snapshot(self) {}
    pub(in crate::app) fn select_sam_work_area(self, _: Option<String>) {}
    pub(in crate::app) fn create_sam_work_area(self, _: Plane, _: [[f64; 2]; 2]) {}
    pub(in crate::app) fn delete_sam_work_area_by_id(self, _: String) {}
    pub(in crate::app) fn queue_sam_work_area_save(self) {}
    pub(in crate::app) fn set_sam_annotation_type(self, _: u32) {}
    pub(in crate::app) fn new_sam_annotation_type(self) {}
    pub(in crate::app) fn rename_sam_annotation_type(self) {}
    pub(in crate::app) fn save_sam_work_area(self) {}
    pub(in crate::app) fn sam_image_recipe(self) -> SamWorkAreaImageRecipe {
        SamWorkAreaImageRecipe {
            revision: 0,
            channels: Vec::<SamWorkAreaChannel>::new(),
        }
    }
}
