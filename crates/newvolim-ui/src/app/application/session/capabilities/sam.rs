//! SAM commands exposed as an explicit optional UI capability.
//!
//! The composition root always returns this port. Feature-enabled builds carry the real session
//! authority; reduced builds carry `Unavailable`. This keeps feature absence out of `Session`
//! itself and prevents unsupported commands from masquerading as ordinary session operations.

use super::super::Session;
use crate::segmentation_state::PromptEdit;
use newvolim_protocol::{OrthogonalPlane as Plane, SamWorkAreaChannel, SamWorkAreaImageRecipe};

#[derive(Clone, Copy)]
pub(in crate::app) enum SamActions {
    #[cfg(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam"))]
    Enabled(Session),
    Unavailable,
}

impl Session {
    pub(in crate::app) fn sam_actions(self) -> SamActions {
        #[cfg(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam"))]
        {
            SamActions::Enabled(self)
        }
        #[cfg(not(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam")))]
        {
            SamActions::Unavailable
        }
    }
}

macro_rules! sam_command {
    ($name:ident($($argument:ident: $argument_type:ty),* $(,)?)) => {
        pub(in crate::app) fn $name(self, $($argument: $argument_type),*) {
            match self {
                #[cfg(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam"))]
                Self::Enabled(session) => session.$name($($argument),*),
                Self::Unavailable => {
                    let _ = ($($argument,)*);
                }
            }
        }
    };
}

impl SamActions {
    pub(in crate::app) const fn is_available(self) -> bool {
        match self {
            #[cfg(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam"))]
            Self::Enabled(_) => true,
            Self::Unavailable => false,
        }
    }

    sam_command!(edit_sam_prompts(edit: PromptEdit));
    sam_command!(undo_sam_prompt());
    sam_command!(redo_sam_prompt());
    sam_command!(clear_sam_prompts());
    sam_command!(delete_sam_point(index: usize));
    sam_command!(discard_sam_mask_session());
    sam_command!(finish_sam_polygon());
    sam_command!(request_sam_preview());
    sam_command!(start_sam_propagation());
    sam_command!(correct_sam_propagation());
    sam_command!(cancel_sam_propagation());
    sam_command!(commit_sam_propagation());
    sam_command!(accept_sam_preview());
    sam_command!(refresh_sam_work_areas());
    sam_command!(create_sam_training_snapshot());
    sam_command!(select_sam_work_area(id: Option<String>));
    sam_command!(create_sam_work_area(plane: Plane, bounds: [[f64; 2]; 2]));
    sam_command!(delete_sam_work_area_by_id(id: String));
    sam_command!(queue_sam_work_area_save());
    sam_command!(set_sam_annotation_type(class_id: u32));
    sam_command!(new_sam_annotation_type());
    sam_command!(rename_sam_annotation_type());
    sam_command!(save_sam_work_area());

    pub(in crate::app) fn image_recipe(self) -> SamWorkAreaImageRecipe {
        match self {
            #[cfg(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam"))]
            Self::Enabled(session) => session.sam_image_recipe(),
            Self::Unavailable => SamWorkAreaImageRecipe {
                revision: 0,
                channels: Vec::<SamWorkAreaChannel>::new(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::SamActions;

    #[test]
    fn unavailable_capability_is_explicit() {
        assert!(!SamActions::Unavailable.is_available());
        assert_eq!(SamActions::Unavailable.image_recipe().revision, 0);
    }
}
