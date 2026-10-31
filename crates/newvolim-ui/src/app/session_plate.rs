// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

impl Session {
    pub(super) fn show_plates(self) {
        self.route.page.set(WorkspacePage::Plates);
        self.plate.error.set(None);
        update_workspace_url(WorkspacePage::Plates, None, None);
        let origin = self.origin.get_untracked();
        let (request_token, request_key) = self
            .plate
            .requests
            .try_update_value(|store| store.request_list(origin.clone()))
            .expect("plate request store is live");
        spawn_local(async move {
            match get_json::<Vec<PlateListEntry>>(&plates_url(&origin)).await {
                Ok(plates)
                    if self
                        .plate
                        .requests
                        .try_update_value(|store| store.finish_list(request_token, &request_key))
                        .unwrap_or(false) =>
                {
                    self.catalog.update(|catalog| catalog.plates = plates)
                }
                Ok(_) => {}
                Err(message)
                    if self
                        .plate
                        .requests
                        .try_update_value(|store| {
                            store.fail_list(request_token, &request_key, message.clone())
                        })
                        .unwrap_or(false) =>
                {
                    self.plate.error.set(Some(message))
                }
                Err(_) => {}
            }
        });
    }

    pub(super) fn open_plate(self, id: String) {
        self.route.page.set(WorkspacePage::Plates);
        self.plate.loading.set(true);
        self.plate.error.set(None);
        self.plate.selected_well.set(None);
        update_workspace_url(WorkspacePage::Plates, Some(&id), None);
        let origin = self.origin.get_untracked();
        let display = PlateDisplayKey::from(self.plate.display.get_untracked());
        let (request_token, request_key) = self
            .plate
            .requests
            .try_update_value(|store| {
                store.request_detail(origin.clone(), id.clone(), None, display)
            })
            .expect("plate request store is live");
        spawn_local(async move {
            match get_json::<PlateDetail>(&plate_url(&origin, &id)).await {
                Ok(plate)
                    if self
                        .plate
                        .requests
                        .try_update_value(|store| store.finish_detail(request_token, &request_key))
                        .unwrap_or(false) =>
                {
                    self.plate.selected_well.set(
                        plate
                            .wells
                            .first()
                            .map(|well| (well.row.clone(), well.column.clone())),
                    );
                    self.plate.selected.set(Some(plate));
                }
                Ok(_) => return,
                Err(message) => {
                    let accepted = self
                        .plate
                        .requests
                        .try_update_value(|store| {
                            store.fail_detail(request_token, &request_key, message.clone())
                        })
                        .unwrap_or(false);
                    if accepted {
                        self.plate.error.set(Some(message));
                    } else {
                        return;
                    }
                }
            }
            self.plate.loading.set(false);
        });
    }

    /// Move between populated wells along the plate grid. Empty coordinates are skipped so the
    /// inspector always continues to describe a real well.
    pub(super) fn move_plate_well(self, row_delta: i32, column_delta: i32) {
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
            self.plate.selected_well.set(Some((row, column)));
            request_animation_frame(|| {
                if let Ok(Some(cell)) = document().query_selector(".plate-well.selected") {
                    cell.scroll_into_view();
                }
            });
        }
    }
}
