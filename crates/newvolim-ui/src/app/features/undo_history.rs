//! The single Undo/Redo control of the ribbon bar and its keyboard shortcuts. Entries come from
//! [`AppHistory`]; each undo or redo is delegated to the owning feature's own stack.
use crate::app::application::session::Session;
use crate::app::features::deformation::DeformationEditor;
use crate::app::services::app_history::{replaying, AppHistory, HistoryEntry, HistoryFeature};
use crate::app::services::placement_store::PlacementCommand;
use leptos::prelude::*;
use std::cell::Cell;

thread_local! {
    /// Captured at provide time: keyboard listeners run outside the reactive owner, where
    /// `use_context` finds nothing.
    static EDITOR: Cell<Option<DeformationEditor>> = const { Cell::new(None) };
}

/// Create the app history in the app root (after [`DeformationEditor::provide`]); it is cleared
/// when the workspace dataset changes, since feature stacks are per dataset.
pub(in crate::app) fn provide(session: Session) {
    let history = AppHistory::provide();
    EDITOR.with(|cell| cell.set(use_context::<DeformationEditor>()));
    Effect::new(move |previous: Option<Option<String>>| {
        let dataset = session.identity.dataset().get();
        if previous.is_some_and(|previous| previous != dataset) {
            history.clear();
        }
        dataset
    });
}

fn layer_of(session: Session, instance_id: &str) -> Option<u64> {
    session.resources.workspace().layers.with_untracked(|layers| {
        layers
            .iter()
            .find(|layer| layer.instance_id == instance_id)
            .map(|layer| layer.layer_id)
    })
}

fn current_pose(session: Session, layer_id: u64) -> Option<newvolim_protocol::RigidPlacement> {
    session.resources.workspace().layers.with_untracked(|layers| {
        layers
            .iter()
            .find(|layer| layer.layer_id == layer_id)
            .map(crate::app::features::annotations::placement::effective_placement)
    })
}

/// Undo or redo one image instance's placement through its own placement stacks.
fn step_placement(session: Session, key: &str, instance_id: &str, redo: bool) {
    let Some(layer_id) = layer_of(session, instance_id) else {
        return;
    };
    let Some(now) = current_pose(session, layer_id) else {
        return;
    };
    let placement = session.resources.placement();
    let target = if redo {
        placement.pop_redo(key)
    } else {
        placement.pop_undo(key)
    };
    let Some(target) = target else {
        return;
    };
    // The state being left goes onto the opposite stack, so the step can be reversed.
    placement.apply(if redo {
        PlacementCommand::RememberPlacement {
            key: key.to_owned(),
            placement: now,
        }
    } else {
        PlacementCommand::RedoRemembered {
            key: key.to_owned(),
            placement: now,
        }
    });
    session.set_image_placement(layer_id, target, false);
}

fn apply(session: Session, entry: &HistoryEntry, redo: bool) {
    match &entry.feature {
        HistoryFeature::Annotations => {
            if !redo {
                session.undo_annotations();
            }
        }
        HistoryFeature::SamPrompt => {
            if redo {
                session.sam_actions().redo_sam_prompt();
            } else {
                session.sam_actions().undo_sam_prompt();
            }
        }
        HistoryFeature::LabelCorrection => {
            use crate::app::services::segmentation_store::SegmentationCommand;
            session.resources.segmentation().apply(if redo {
                SegmentationCommand::CorrectionRedo
            } else {
                SegmentationCommand::CorrectionUndo
            });
        }
        HistoryFeature::Placement { key, instance_id } => step_placement(session, key, instance_id, redo),
        HistoryFeature::PlacementGroup { members } => {
            for (key, instance_id) in members {
                step_placement(session, key, instance_id, redo);
            }
        }
        HistoryFeature::FittingOverlays { fitting, shown } => {
            if let Some(state) = crate::app::features::fitting::FittingState::get() {
                let target = if redo { *shown } else { !*shown };
                state.update_view(fitting, |view| view.show_overlays = target);
            }
        }
        HistoryFeature::Deformation { instance_id } => {
            let (Some(editor), Some(layer_id)) =
                (EDITOR.with(Cell::get), layer_of(session, instance_id))
            else {
                return;
            };
            if redo {
                crate::app::features::deformation::redo_with(session, editor, layer_id);
            } else {
                crate::app::features::deformation::undo_with(session, editor, layer_id);
            }
        }
    }
}

/// Undo the newest operation of any feature.
pub(in crate::app) fn undo(session: Session) {
    let Some(history) = AppHistory::get() else {
        return;
    };
    if let Some(entry) = history.take_undo() {
        apply(session, &entry, false);
    }
}

/// Redo the newest undone operation.
pub(in crate::app) fn redo(session: Session) {
    let Some(history) = AppHistory::get() else {
        return;
    };
    if let Some(entry) = history.take_redo() {
        replaying(|| apply(session, &entry, true));
    }
}

/// Compact ↶ ↷ group with a history list. Tooltips name the next entry; picking an entry in
/// the list undoes everything after it.
#[component]
pub(in crate::app) fn UndoRedoGroup() -> impl IntoView {
    let session = expect_context::<Session>();
    let Some(history) = AppHistory::get() else {
        return ().into_any();
    };
    let next_undo = move || history.undo_entries().last().map(|e| e.label.clone());
    let next_redo = move || history.redo_entries().last().map(|e| e.label.clone());
    view! {
        <span class="undo-redo-group" role="group" aria-label="Undo and redo">
            <button class="ribbon-undo" aria-label="Undo"
                title=move || next_undo().map(|label| format!("Undo {label} (Ctrl+Z)")).unwrap_or_else(|| "Nothing to undo".into())
                disabled=move || next_undo().is_none() || session.readonly()
                on:click=move |_| undo(session)>"↶"</button>
            <button class="ribbon-undo" aria-label="Redo"
                title=move || next_redo().map(|label| format!("Redo {label} (Ctrl+Shift+Z or Ctrl+Y)")).unwrap_or_else(|| "Nothing to redo".into())
                disabled=move || next_redo().is_none() || session.readonly()
                on:click=move |_| redo(session)>"↷"</button>
            <details class="card-menu undo-history-menu">
                <summary aria-label="Undo history" title="Undo history">"▾"</summary>
                <div class="card-menu-popover undo-history-popover">
                    {move || {
                        let undo_list = history.undo_entries();
                        let redo_list = history.redo_entries();
                        if undo_list.is_empty() && redo_list.is_empty() {
                            return view! { <div class="undo-history-empty">"No undoable operations yet"</div> }.into_any();
                        }
                        let total = undo_list.len();
                        view! {
                            {redo_list.into_iter().map(|entry| view! {
                                <div class="undo-history-redo" title="Undone; Redo brings it back">{entry.label}</div>
                            }).collect_view()}
                            {undo_list.into_iter().enumerate().rev().map(|(index, entry)| {
                                let steps = total - index;
                                view! {
                                    <button class="plain-button" title=format!("Undo back to before this ({steps} step{})", if steps == 1 { "" } else { "s" })
                                        on:click=move |ev| {
                                            if let Some(menu) = event_target::<web_sys::Element>(&ev).closest("details").ok().flatten() {
                                                let _ = menu.remove_attribute("open");
                                            }
                                            for _ in 0..steps { undo(session); }
                                        }>{entry.label}</button>
                                }
                            }).collect_view()}
                        }.into_any()
                    }}
                </div>
            </details>
        </span>
    }
    .into_any()
}
