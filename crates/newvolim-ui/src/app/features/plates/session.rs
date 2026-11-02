//! Plate feature operations.
use crate::api;
use crate::app::http_client::get_route;
use crate::app::services::session::Session;
use crate::request_store::PlateDisplayKey;
use crate::workspace_route::{update_workspace_url, WorkspacePage};
use leptos::prelude::*;
use leptos::task::spawn_local;

impl Session {
    pub(in crate::app) fn show_plates(self) {
        self.route
            .apply(crate::app::RouteCommand::PageOpened(WorkspacePage::Plates));
        self.plate.apply(crate::app::PlateCommand::ErrorCleared);
        update_workspace_url(WorkspacePage::Plates, None, None);
        let origin = self.origin.get_untracked();
        let connection_generation = self.connection_generation.get_value();
        let (request_token, request_key) = self.plate.request_list(origin.clone());
        spawn_local(async move {
            let target = api::route_target::<newvolim_api_contracts::endpoints::ListPlates>(
                &origin,
                &newvolim_protocol::NoParameters {},
                &newvolim_protocol::NoParameters {},
            );
            match match target {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            } {
                Ok(plates)
                    if self.accepts_connection(connection_generation, &origin)
                        && self.plate.finish_list(request_token, &request_key) =>
                {
                    self.catalog.update(|catalog| catalog.plates = plates)
                }
                Ok(_) => {}
                Err(message)
                    if self.accepts_connection(connection_generation, &origin)
                        && self.plate.fail_list(
                            request_token,
                            &request_key,
                            message.to_string(),
                        ) =>
                {
                    self.plate
                        .apply(crate::app::PlateCommand::OpenFailed(message.to_string()))
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn open_plate(self, id: String) {
        self.route
            .apply(crate::app::RouteCommand::PageOpened(WorkspacePage::Plates));
        self.plate.apply(crate::app::PlateCommand::OpenStarted);
        update_workspace_url(WorkspacePage::Plates, Some(&id), None);
        let origin = self.origin.get_untracked();
        let connection_generation = self.connection_generation.get_value();
        let display = PlateDisplayKey::from(self.plate.display.get_untracked());
        let (request_token, request_key) =
            self.plate
                .request_detail(origin.clone(), id.clone(), None, display);
        spawn_local(async move {
            let target = api::route_target::<newvolim_api_contracts::endpoints::GetPlate>(
                &origin,
                &newvolim_api_contracts::endpoints::PlatePath { id: id.clone() },
                &newvolim_protocol::NoParameters {},
            );
            match match target {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            } {
                Ok(plate)
                    if self.accepts_connection(connection_generation, &origin)
                        && self.plate.finish_detail(request_token, &request_key) =>
                {
                    self.plate
                        .apply(crate::app::PlateCommand::PlateLoaded(plate));
                }
                Ok(_) => return,
                Err(message) if self.accepts_connection(connection_generation, &origin) => {
                    let accepted =
                        self.plate
                            .fail_detail(request_token, &request_key, message.to_string());
                    if accepted {
                        self.plate
                            .apply(crate::app::PlateCommand::OpenFailed(message.to_string()));
                    } else {
                        return;
                    }
                }
                Err(_) => return,
            }
            self.plate.apply(crate::app::PlateCommand::LoadingFinished);
        });
    }

    /// Move between populated wells along the plate grid. Empty coordinates are skipped so the
    /// inspector always continues to describe a real well.
    pub(in crate::app) fn move_plate_well(self, row_delta: i32, column_delta: i32) {
        let Some(plate) = self.plate.selected.get_untracked() else {
            return;
        };
        let current = self.plate.selected_well.get_untracked().or_else(|| {
            plate
                .wells
                .first()
                .map(|well| (well.row.clone(), well.column.clone()))
        });
        let Some((current_row, current_column)) = current else {
            return;
        };
        let Some(row_index) = plate.rows.iter().position(|row| row == &current_row) else {
            return;
        };
        let Some(column_index) = plate
            .columns
            .iter()
            .position(|column| column == &current_column)
        else {
            return;
        };
        let next = plate
            .wells
            .iter()
            .filter_map(|well| {
                let row = plate.rows.iter().position(|value| value == &well.row)?;
                let column = plate
                    .columns
                    .iter()
                    .position(|value| value == &well.column)?;
                let distance = if row_delta != 0
                    && column == column_index
                    && row != row_index
                    && (row_delta > 0) == (row > row_index)
                {
                    row.abs_diff(row_index)
                } else if column_delta != 0
                    && row == row_index
                    && column != column_index
                    && (column_delta > 0) == (column > column_index)
                {
                    column.abs_diff(column_index)
                } else {
                    return None;
                };
                Some((distance, well.row.clone(), well.column.clone()))
            })
            .min_by_key(|(distance, _, _)| *distance);
        if let Some((_, row, column)) = next {
            self.plate
                .apply(crate::app::PlateCommand::WellSelected(Some((row, column))));
            request_animation_frame(|| {
                if let Ok(Some(cell)) = document().query_selector(".plate-well.selected") {
                    cell.scroll_into_view();
                }
            });
        }
    }
}
