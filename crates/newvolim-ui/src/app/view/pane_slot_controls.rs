//! Per-pane controls shared by a pane's "…" menu (acting on that pane) and the View ribbon
//! (acting on the active pane): content, plane bookmarks, center lock with offset, and slab.

use crate::app::application::session::Session;
use crate::app::services::presentation_store::PresentationCommand;
use leptos::prelude::*;
use newvolim_protocol::{
    OrthogonalPlane as Plane, PaneSlotConfig, PaneSlotContent, PlaneBookmark, PlaneSlab,
    SlabAnchor, SlabReduction, MAX_PLANE_SLAB_SLICES,
};

fn update_slot(session: Session, slot: u8, edit: impl FnOnce(&mut PaneSlotConfig)) {
    let mut config = session.resources.presentation().pane_slot_untracked(slot);
    edit(&mut config);
    session
        .resources
        .presentation()
        .apply(PresentationCommand::PaneSlotChanged(config));
}

fn content_token(content: PaneSlotContent) -> &'static str {
    match content {
        PaneSlotContent::Xy => "xy",
        PaneSlotContent::Xz => "xz",
        PaneSlotContent::Yz => "yz",
        PaneSlotContent::Volume => "volume",
        PaneSlotContent::Spectrum => "spectrum",
    }
}

fn content_from_token(token: &str) -> Option<PaneSlotContent> {
    match token {
        "xy" => Some(PaneSlotContent::Xy),
        "xz" => Some(PaneSlotContent::Xz),
        "yz" => Some(PaneSlotContent::Yz),
        "volume" => Some(PaneSlotContent::Volume),
        "spectrum" => Some(PaneSlotContent::Spectrum),
        _ => None,
    }
}

/// The content a grid slot shows by default (the 2×2 review layout).
pub(in crate::app) fn default_slot_content(slot: u8) -> PaneSlotContent {
    match slot {
        0 => PaneSlotContent::Xy,
        1 => PaneSlotContent::Xz,
        2 => PaneSlotContent::Yz,
        _ => PaneSlotContent::Volume,
    }
}

/// Apply a plane bookmark to one pane: crosshair axes it names, and the pane's plane, slab and
/// center-lock offset when present.
pub(in crate::app) fn apply_plane_bookmark(session: Session, slot: u8, bookmark: &PlaneBookmark) {
    let mut crosshair = session.resources.workspace().crosshair.get_untracked();
    for (axis, value) in bookmark.position_xyz.iter().enumerate() {
        if let Some(value) = value {
            crosshair[axis] = *value;
        }
    }
    update_slot(session, slot, |config| {
        if let Some(plane) = bookmark.plane {
            config.content = Some(PaneSlotContent::from_plane(plane));
        }
        if let Some(slab) = bookmark.slab {
            config.slab = slab;
        }
        if let Some(offset) = bookmark.cut_offset {
            config.lock_center = true;
            config.cut_offset = offset;
        }
    });
    session.move_crosshair(crosshair);
}

/// Step through the view's plane bookmarks on the active pane (`delta` = ±1), wrapping.
pub(in crate::app) fn step_plane_bookmark(session: Session, delta: i32) {
    let bookmarks = session.resources.presentation().plane_bookmarks().get_untracked();
    if bookmarks.is_empty() {
        return;
    }
    let slot = session.resources.presentation().active_pane().get_untracked();
    let crosshair = session.resources.workspace().crosshair.get_untracked();
    // The current bookmark is the first whose named axes all match the crosshair.
    let current = bookmarks.iter().position(|bookmark| {
        bookmark
            .position_xyz
            .iter()
            .enumerate()
            .all(|(axis, value)| value.is_none_or(|value| value == crosshair[axis]))
    });
    let count = bookmarks.len() as i32;
    let next = match current {
        Some(index) => (index as i32 + delta).rem_euclid(count),
        None if delta > 0 => 0,
        None => count - 1,
    } as usize;
    apply_plane_bookmark(session, slot, &bookmarks[next]);
    session.set_ui_status(format!("Bookmark {}/{}: {}", next + 1, count, bookmarks[next].name));
}

/// Save the pane's current plane, crosshair cut, slab and offset as a new plane bookmark.
pub(in crate::app) fn save_plane_bookmark(session: Session, slot: u8) {
    let config = session.resources.presentation().pane_slot_untracked(slot);
    let content = config.content.unwrap_or_else(|| default_slot_content(slot));
    let Some(plane) = content.plane() else {
        session.set_ui_status("Bookmarks store 2D planes; this pane shows 3D");
        return;
    };
    let default_name = format!(
        "{} {}",
        plane.label(),
        session.resources.workspace().crosshair.get_untracked()[plane.axes().2]
    );
    let Ok(Some(name)) =
        window().prompt_with_message_and_default("Plane bookmark name", &default_name)
    else {
        return;
    };
    let name = name.trim().to_owned();
    if name.is_empty() {
        return;
    }
    let crosshair = session.resources.workspace().crosshair.get_untracked();
    let mut position_xyz = [None; 3];
    position_xyz[plane.axes().2] = Some(crosshair[plane.axes().2]);
    let bookmark = PlaneBookmark {
        name,
        position_xyz,
        plane: Some(plane),
        slab: (!config.slab.is_single()).then_some(config.slab),
        cut_offset: (config.cut_offset != 0).then_some(config.cut_offset),
    };
    let mut bookmarks = session.resources.presentation().plane_bookmarks().get_untracked();
    bookmarks.push(bookmark);
    session
        .resources
        .presentation()
        .apply(PresentationCommand::PlaneBookmarksChanged(bookmarks));
}

fn slab_um(session: Session, plane: Plane, slices: u32) -> Option<String> {
    let spacing = session.resources.workspace().voxel_spacing.get()[plane.axes().2];
    (spacing > 0.0).then(|| format!("{:.0} µm", spacing * f64::from(slices)))
}

/// Controls for one grid slot. `compact` lays them out in one row for the ribbon.
#[component]
pub(in crate::app) fn PaneSlotControls(
    #[prop(into)] pane: Signal<u8>,
    #[prop(optional)] compact: bool,
) -> impl IntoView {
    // `slot` is reserved by the view macro (component slots), hence `pane`.
    let slot = pane;
    let session = expect_context::<Session>();
    let config = move || session.resources.presentation().pane_slot(slot.get());
    let content = move || config().content.unwrap_or_else(|| default_slot_content(slot.get()));
    let plane = move || content().plane();
    let slab = move || config().slab;
    let set_slab = move |edit: &dyn Fn(&mut PlaneSlab)| {
        update_slot(session, slot.get_untracked(), |config| edit(&mut config.slab))
    };
    view! {
        <div class="pane-slot-controls" class:compact=compact>
            <label title="What this pane shows">
                <span>"Show"</span>
                <select
                    prop:value=move || content_token(content())
                    on:change=move |ev| {
                        let choice = content_from_token(&event_target_value(&ev));
                        update_slot(session, slot.get_untracked(), |config| config.content = choice);
                    }
                >
                    <option value="xy">"XY"</option>
                    <option value="xz">"XZ"</option>
                    <option value="yz">"YZ"</option>
                    <option value="volume">"3D"</option>
                    <option value="spectrum">"Spectrum"</option>
                </select>
            </label>
            <Show when=move || plane().is_some()>
                <label title="Go to a plane bookmark stored with this view ([ and ] step through them)">
                    <span class="full-only">"Bookmark"</span>
                    <select
                        prop:value=""
                        on:change=move |ev| {
                            let value = event_target_value(&ev);
                            if let Ok(index) = value.parse::<usize>() {
                                if let Some(bookmark) = session
                                    .resources
                                    .presentation()
                                    .plane_bookmarks()
                                    .get_untracked()
                                    .get(index)
                                {
                                    apply_plane_bookmark(session, slot.get_untracked(), bookmark);
                                }
                            }
                        }
                    >
                        <option value="">{move || {
                            let count = session.resources.presentation().plane_bookmarks().get().len();
                            if count == 0 { "None saved".to_owned() } else { format!("Choose ({count})") }
                        }}</option>
                        {move || session.resources.presentation().plane_bookmarks().get().into_iter().enumerate().map(|(index, bookmark)| {
                            view! { <option value=index.to_string()>{bookmark.name}</option> }
                        }).collect_view()}
                    </select>
                </label>
                <Show when=move || !compact>
                    <button type="button" title="Save this pane's plane, slab and offset as a bookmark in the view"
                        on:click=move |_| save_plane_bookmark(session, slot.get_untracked())>"Save bookmark"</button>
                </Show>
                <label title="Follow the shared crosshair. With an offset, this pane shows the crosshair's plane shifted by that many slices along its normal.">
                    <input type="checkbox" prop:checked=move || config().lock_center
                        on:change=move |ev| {
                            let locked = event_target_checked(&ev);
                            let current = session.resources.workspace().crosshair.get_untracked();
                            update_slot(session, slot.get_untracked(), |config| {
                                if !locked {
                                    let axis = config.content.and_then(PaneSlotContent::plane)
                                        .unwrap_or(default_slot_content(config.slot).plane().unwrap_or(Plane::Xy)).axes().2;
                                    config.cut = Some((i64::from(current[axis]) + i64::from(config.cut_offset)).max(0) as u32);
                                }
                                config.lock_center = locked;
                            });
                        }/>
                    <span>{if compact { "Lock" } else { "Lock center" }}</span>
                </label>
                <Show when=move || config().lock_center fallback=move || view! {
                    <label title="The slice this unlocked pane shows">
                        <span>"Slice"</span>
                        <input type="number" min="0" class="compact-number"
                            prop:value=move || config().cut.unwrap_or(0).to_string()
                            on:change=move |ev| {
                                if let Ok(cut) = event_target_value(&ev).parse::<u32>() {
                                    update_slot(session, slot.get_untracked(), |config| config.cut = Some(cut));
                                }
                            }/>
                    </label>
                }>
                    <label title="Offset from the shared crosshair, in slices along this pane's normal">
                        <span>{if compact { "Δ" } else { "Offset" }}</span>
                        <input type="number" class="compact-number"
                            prop:value=move || config().cut_offset.to_string()
                            on:change=move |ev| {
                                if let Ok(offset) = event_target_value(&ev).parse::<i32>() {
                                    update_slot(session, slot.get_untracked(), |config| config.cut_offset = offset);
                                }
                            }/>
                    </label>
                </Show>
                <label title=move || format!("Thick-slab projection: number of slices reduced into this pane's image{}",
                    plane().and_then(|plane| slab_um(session, plane, slab().slices)).map(|um| format!(" ({um})")).unwrap_or_default())>
                    <span>"Slab"</span>
                    <input type="number" min="1" max=MAX_PLANE_SLAB_SLICES.to_string() class="compact-number"
                        prop:value=move || slab().slices.max(1).to_string()
                        on:change=move |ev| {
                            if let Ok(slices) = event_target_value(&ev).parse::<u32>() {
                                set_slab(&|slab: &mut PlaneSlab| slab.slices = slices.clamp(1, MAX_PLANE_SLAB_SLICES));
                            }
                        }/>
                </label>
                <Show when=move || !slab().is_single()>
                    <select title="How the slab's slices are combined"
                        prop:value=move || slab().reduction.token()
                        on:change=move |ev| {
                            if let Some(reduction) = SlabReduction::from_token(&event_target_value(&ev)) {
                                set_slab(&|slab: &mut PlaneSlab| slab.reduction = reduction);
                            }
                        }>
                        <option value="max">"Max"</option>
                        <option value="mean">"Mean"</option>
                        <option value="min">"Min"</option>
                    </select>
                    <select title="Where the slab lies relative to the pane's plane" class:full-only=compact
                        prop:value=move || match slab().anchor { SlabAnchor::Centered => "centered", SlabAnchor::Before => "before", SlabAnchor::After => "after" }
                        on:change=move |ev| {
                            let anchor = match event_target_value(&ev).as_str() {
                                "before" => SlabAnchor::Before,
                                "after" => SlabAnchor::After,
                                _ => SlabAnchor::Centered,
                            };
                            set_slab(&|slab: &mut PlaneSlab| slab.anchor = anchor);
                        }>
                        <option value="centered">"Centred"</option>
                        <option value="before">"Below"</option>
                        <option value="after">"Above"</option>
                    </select>
                </Show>
            </Show>
        </div>
    }
}

/// Developer-only controls (renderer diagnostics) appear with `?debug` in the page URL or with
/// `localStorage["rozt.debug"]` set (the workspace route rewrites the URL and drops `?debug`).
/// Either also installs `window.__roztRendererDiagnostics()`, which returns the same JSON as the
/// pane menu's "Copy renderer diagnostics" (for browser tests).
pub(in crate::app) fn debug_tools_enabled() -> bool {
    let in_url = window()
        .location()
        .search()
        .is_ok_and(|search| search.split(['?', '&']).any(|part| part == "debug" || part.starts_with("debug=")));
    let stored = window()
        .local_storage()
        .ok()
        .flatten()
        .and_then(|storage| storage.get_item("rozt.debug").ok().flatten())
        .is_some_and(|value| !value.is_empty() && value != "0" && value != "off");
    let enabled = in_url || stored;
    if enabled {
        super::raw_plane_components::install_diagnostics_hook();
    }
    enabled
}
