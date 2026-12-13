//! Authority-bound scene context picking. Views share mesh state with the sidebar;
//! transport, cancellation and stale-camera admission belong to this controller.
use super::Session;
use crate::app::core::request_authority::RequestAuthority;
use crate::app::services::http_client::post_route_abortable;
use leptos::{prelude::*, task::spawn_local};
use newvolim_api_contracts::endpoints::{
    self, SceneObjectHit, SceneObjectPickRequest, SceneObjectTarget,
};
use newvolim_protocol::NoParameters;

#[derive(Clone)]
pub(in crate::app) struct PlaneContextPosition {
    pub voxel_xyz: [f64; 3],
    pub physical_xyz: [f64; 3],
    pub coordinate_units: [Option<String>; 3],
    pub timepoint: u32,
}

#[derive(Clone)]
pub(in crate::app) struct SceneContextMenu {
    pub client: [i32; 2],
    pub plane: Option<newvolim_protocol::OrthogonalPlane>,
    pub plane_position: Option<PlaneContextPosition>,
    pub hits: Vec<SceneObjectHit>,
    pub selected: usize,
    pub loading: bool,
    pub error: Option<String>,
    pub dataset_id: String,
    pub dataset_route: String,
    pub server_origin: String,
    pub copy_feedback: Option<String>,
}
impl SceneContextMenu {
    /// Copy an immutable plane location or a real 3D mesh intersection, with source identity.
    pub(in crate::app) fn copy_position_text(&self) -> Option<String> {
        if self.dataset_id.is_empty() || self.dataset_route.is_empty() || self.server_origin.is_empty() {
            return None;
        }
        if let (Some(plane), Some(position)) = (self.plane, &self.plane_position) {
            if !position.physical_xyz.iter().chain(position.voxel_xyz.iter()).all(|value| value.is_finite()) {
                return None;
            }
            return serde_json::to_string(&serde_json::json!({
                "formatVersion": 1, "coordinateSpace": "datasetPhysical", "axes": ["x", "y", "z"],
                "datasetId": self.dataset_id, "datasetRoute": self.dataset_route, "serverOrigin": self.server_origin,
                "plane": plane, "voxelXyz": position.voxel_xyz, "physicalXyz": position.physical_xyz,
                "coordinateUnits": position.coordinate_units, "timepoint": position.timepoint
            })).ok();
        }
        let hit = self.hits.get(self.selected)?;
        let position = hit.surface_position.as_ref()?;
        if !position.physical_xyz.iter().all(|value| value.is_finite())
            || self.dataset_id.is_empty()
            || self.dataset_route.is_empty()
            || self.server_origin.is_empty()
        {
            return None;
        }
        match &hit.target {
            SceneObjectTarget::Mesh { id } => serde_json::to_string(&serde_json::json!({
                "formatVersion":1,"coordinateSpace":"datasetPhysical","axes":["x","y","z"],
                "datasetId":self.dataset_id,"datasetRoute":self.dataset_route,"serverOrigin":self.server_origin,"objectId":id,"objectLabel":hit.label,
                "physicalXyz":position.physical_xyz,"coordinateUnits":position.coordinate_units
            })).ok(),
            // A displayed image isosurface: same physical frame as mesh hits, plus the
            // picked image's level-0 voxel coordinate when the server supplied it.
            SceneObjectTarget::ImageChannel { layer_id, channel } => {
                let mut value = serde_json::json!({
                    "formatVersion":1,"coordinateSpace":"datasetPhysical","axes":["x","y","z"],
                    "datasetId":self.dataset_id,"datasetRoute":self.dataset_route,"serverOrigin":self.server_origin,
                    "imageLayerId":layer_id,"imageChannel":channel,"objectLabel":hit.label,"surface":"isosurface",
                    "physicalXyz":position.physical_xyz,"coordinateUnits":position.coordinate_units
                });
                if let Some(voxel) = position.voxel_xyz.filter(|v| v.iter().all(|x| x.is_finite())) {
                    value["voxelXyz"] = serde_json::json!(voxel);
                }
                serde_json::to_string(&value).ok()
            }
        }
    }
}
#[derive(Clone, Copy)]
pub(in crate::app) struct SceneContextController {
    menu: RwSignal<Option<SceneContextMenu>>,
    requests: RequestAuthority<u64>,
    generation: StoredValue<u64>,
}
impl SceneContextController {
    fn new() -> Self {
        Self {
            menu: RwSignal::new(None),
            requests: RequestAuthority::new(),
            generation: StoredValue::new(0),
        }
    }
    pub(in crate::app) fn menu(self) -> ReadSignal<Option<SceneContextMenu>> {
        self.menu.read_only()
    }
    pub(in crate::app) fn close(self) {
        self.requests.retire();
        self.menu.set(None);
    }
    pub(in crate::app) fn select(self, session: Session, index: usize) {
        self.menu.update(|menu| {
            if let Some(menu) = menu {
                if index < menu.hits.len() {
                    menu.selected = index;
                    menu.copy_feedback = None;
                }
            }
        });
        if let Some(SceneObjectTarget::Mesh { id }) = self
            .menu
            .get_untracked()
            .and_then(|m| m.hits.get(index).map(|h| h.target.clone()))
        {
            session.surface_controller().selection().set(Some(id));
        }
    }
    pub(in crate::app) fn copy_position(self) {
        let Some(menu)=self.menu.get_untracked() else {return;};
        // Freeze the selected intersection and source identity before touching the clipboard.
        // Subsequent object selection or camera movement cannot change the copied coordinates.
        let Some(text)=menu.copy_position_text() else {return;};
        let generation=self.generation.get_value();
        let selected=menu.selected;
        spawn_local(async move {
            use crate::app::services::browser_clipboard::{write_browser_clipboard,write_legacy_browser_clipboard};
            let result=match write_browser_clipboard(&text).await {Ok(())=>Ok(()),Err(_)=>write_legacy_browser_clipboard(&text)};
            if generation!=self.generation.get_value() {return;}
            self.menu.update(|menu| {if let Some(menu)=menu {if menu.selected==selected {
                menu.copy_feedback=Some(match result {Ok(())=>"Position copied".into(),Err(message)=>format!("Could not copy position: {message}")});
            }}});
        });
    }

    pub(in crate::app) fn admission(self) -> leptos::prelude::Callback<(), bool> {
        let generation = self.generation.get_value();
        Callback::new(move |()| self.generation.get_value() == generation && self.menu.get_untracked().is_some())
    }

    /// Pick channels by their placed image domains on the displayed slice.
    /// Plane tiles use voxel-edge coordinates, with the cut sampled at index + 0.5.
    pub(in crate::app) fn open_plane(
        self,
        session: Session,
        client: [i32; 2],
        plane: newvolim_protocol::OrthogonalPlane,
        voxel: [f64; 3],
    ) {
        self.close();
        let Some(identity) = session.workspace_requests.identity() else { return; };
        let layers = session.resources.workspace().layers.get_untracked();
        let Some(reference) = layers.iter().find(|layer| layer.instance_id == "primary" || layer.layer_id == 0).or_else(|| layers.first()) else { return; };
        let world = reference.transform.voxel_to_world(voxel);
        let axes = crate::app::features::layer_pose::plane_world_axes(session, plane, voxel);
        // Domain picking above uses voxel-edge coordinates. Clipboard coordinates use the
        // calibrated slice sample centre, matching the pane's slice-position readout.
        let mut voxel_xyz = voxel;
        voxel_xyz[plane.axes().2] -= 0.5;
        let plane_position = Some(PlaneContextPosition {
            voxel_xyz,
            physical_xyz: reference.transform.voxel_to_world(voxel_xyz),
            coordinate_units: session.resources.workspace().spatial_units.get_untracked(),
            timepoint: session.resources.workspace().timepoint.get_untracked(),
        });
        // The server lists only instances with displayed tissue at this point; placed
        // canvases of whole-organ instances overlap almost everywhere.
        self.generation.update_value(|g| *g = g.wrapping_add(1));
        let Ok(ticket) = self.requests.issue(self.generation.get_value()) else { return; };
        let request = SceneObjectPickRequest {
            width: 1,
            height: 1,
            pixel: [0, 0],
            scene: session.current_scientific_scene(),
            focus_xyz: None,
            image_volume_visible: false,
            plane_world_xyz: Some(world),
            plane_world_axes: axes,
            excluded_instances: pick_excluded_instances(session),
        };
        self.menu.set(Some(SceneContextMenu {
            client, plane: Some(plane), plane_position, hits: vec![], selected: 0, loading: true, error: None,
            dataset_id: format!("{}::{}", identity.workspace.source_id, identity.workspace.dataset_id.as_str()),
            dataset_route: identity.route_name.clone(), server_origin: identity.origin.clone(), copy_feedback: None,
        }));
        spawn_local(async move {
            let target = crate::transport::core::route_target::<endpoints::SceneObjectsPick>(
                &identity.origin,
                &endpoints::DatasetPath { dataset: identity.route_name.clone() },
                &NoParameters {},
            );
            let result = match target {
                Ok(target) => post_route_abortable(&target, &request, ticket.signal()).await,
                Err(error) => Err(error.into()),
            };
            if !session.workspace_requests.accepts(&identity) || !self.requests.accepts(&ticket) {
                return;
            }
            self.requests.finish(&ticket);
            self.menu.update(|menu| {
                if let Some(menu) = menu {
                    menu.loading = false;
                    match result {
                        Ok(response) => menu.hits = response.hits,
                        Err(error) => menu.error = Some(error.to_string()),
                    }
                }
            });
            self.select(session, 0);
        });
    }

    pub(in crate::app) fn open(
        self,
        session: Session,
        client: [i32; 2],
        pixel: [u32; 2],
        extent: [u32; 2],
    ) {
        let Some(identity) = session.workspace_requests.identity() else {
            return;
        };
        let Some(shape) = session.resources.workspace().voxel_shape.get_untracked() else {
            return;
        };
        self.generation.update_value(|g| *g = g.wrapping_add(1));
        let Ok(ticket) = self.requests.issue(self.generation.get_value()) else {
            return;
        };
        let scene = session.current_scientific_scene();
        let pose = session.render_lifecycle.presentation_key(scene.clone());
        let request = SceneObjectPickRequest {
            width: extent[0],
            height: extent[1],
            pixel,
            scene,
            focus_xyz: Some(super::normalized_focus_xyz(
                session.render_lifecycle.effective_focus(),
                shape,
            )),
            image_volume_visible: session
                .resources
                .presentation()
                .image_volume_visible()
                .get_untracked(),
            plane_world_xyz: None,
            plane_world_axes: None,
            excluded_instances: pick_excluded_instances(session),
        };
        self.menu.set(Some(SceneContextMenu {
            client,
            plane: None,
            plane_position: None,
            hits: vec![],
            selected: 0,
            loading: true,
            error: None,
            dataset_id: format!("{}::{}",identity.workspace.source_id,identity.workspace.dataset_id.as_str()),
            dataset_route: identity.route_name.clone(),
            server_origin: identity.origin.clone(),
            copy_feedback: None,
        }));
        spawn_local(async move {
            let target = crate::transport::core::route_target::<endpoints::SceneObjectsPick>(
                &identity.origin,
                &endpoints::DatasetPath {
                    dataset: identity.route_name.clone(),
                },
                &NoParameters {},
            );
            let result = match target {
                Ok(target) => post_route_abortable(&target, &request, ticket.signal()).await,
                Err(error) => Err(error.into()),
            };
            if !session.workspace_requests.accepts(&identity) || !self.requests.accepts(&ticket) {
                return;
            }
            if session
                .render_lifecycle
                .presentation_key(session.current_scientific_scene())
                != pose
            {
                self.close();
                return;
            }
            self.requests.finish(&ticket);
            self.menu.update(|menu| {
                if let Some(menu) = menu {
                    menu.loading = false;
                    match result {
                        Ok(response) => menu.hits = response.hits,
                        Err(error) => menu.error = Some(error.to_string()),
                    }
                }
            });
            self.select(session, 0);
        });
    }
}
impl Session {
    pub(in crate::app) fn scene_context(self) -> SceneContextController {
        if let Some(controller) = self.scene_context.get_value() {
            return controller;
        }
        let controller = SceneContextController::new();
        self.scene_context.set_value(Some(controller));
        controller
    }
}

/// Image instances of the current view the user excluded from context picking.
pub(in crate::app) fn pick_excluded_instances(session: Session) -> Vec<String> {
    let excluded = session.resources.placement().pick_excluded().get_untracked();
    session
        .resources
        .workspace()
        .layers
        .get_untracked()
        .into_iter()
        .map(|layer| layer.instance_id)
        .filter(|instance| excluded.contains(instance))
        .collect()
}
