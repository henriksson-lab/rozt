//! Leptos workspace composition and reusable visual surfaces.
//!
//! Views are adapters over services and capability metadata, never independent state owners.

pub(in crate::app) mod app_component;
pub(in crate::app) mod catalog_components;
pub(in crate::app) mod channel_components;
pub(in crate::app) mod image_group_controls;
pub(in crate::app) mod input_policy;
pub(in crate::app) mod linked_cursor;
pub(in crate::app) mod metadata_components;
pub(in crate::app) mod ortho_components;
mod ortho_gesture;
mod ortho_projection;
mod ortho_tile_surface;
pub(in crate::app) mod overlay_components;
pub(in crate::app) mod pane_slot_controls;
pub(in crate::app) mod plane_gl_overlay;
mod plane_gl_warp;
pub(in crate::app) mod plane_gl_renderer;
pub(in crate::app) mod plane_overlay_scene;
pub(in crate::app) mod pose_volume_gizmo;
pub(in crate::app) mod raw_plane_annotations;
pub(in crate::app) mod raw_plane_components;
pub(in crate::app) mod raw_plane_surface;
pub(in crate::app) mod ribbon;
mod marker_tools;
mod sidebar_annotations;
pub(in crate::app) mod box_annotations;
pub(in crate::app) mod source_axis_gizmo;
pub(in crate::app) mod sidebar_components;
mod sidebar_feature_cards;
pub(in crate::app) mod sidebar_saved_views;
pub(in crate::app) mod slice_pane;
pub(in crate::app) mod surface_controls;
mod spectrum_panel;
pub(in crate::app) mod workspace_components;

pub(in crate::app) mod scene_context_menu;
