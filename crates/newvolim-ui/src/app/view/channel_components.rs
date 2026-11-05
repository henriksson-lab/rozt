//! Channel controls view.
use crate::app::application::session::Session;
use crate::app::services::dataset_workspace::VolumeChannelMode;
use crate::overlay_colors::{color_hex, parse_color_hex};
use leptos::prelude::*;
use newvolim_protocol::{ChannelStateInput, ChannelSummary};
use wasm_bindgen::prelude::*;

fn contrast_pointer_value(ev: &web_sys::PointerEvent, bound: f64) -> Option<f64> {
    let target = ev.current_target()?.dyn_into::<web_sys::Element>().ok()?;
    let rect = target.get_bounding_client_rect();
    // Native range thumbs travel between their half-widths rather than the element's outer edges.
    let thumb_radius = 7.0_f64.min(rect.width() * 0.5);
    let travel = (rect.width() - 2.0 * thumb_radius).max(1.0);
    let fraction = ((ev.client_x() as f64 - rect.left() - thumb_radius) / travel).clamp(0.0, 1.0);
    Some((fraction * bound).round())
}

fn set_contrast_endpoint(window: RwSignal<[f64; 2]>, value: f64, endpoint: usize) {
    window.update(|current| {
        if endpoint == 0 {
            current[0] = value.min(current[1] - 1.0).max(0.0);
        } else {
            current[1] = value.max(current[0] + 1.0);
        }
    });
}

fn rgb_to_hsv(rgb: [u8; 3]) -> [f64; 3] {
    let [red, green, blue] = rgb.map(|value| f64::from(value) / 255.0);
    let maximum = red.max(green).max(blue);
    let minimum = red.min(green).min(blue);
    let delta = maximum - minimum;
    let hue = if delta == 0.0 {
        0.0
    } else if maximum == red {
        60.0 * ((green - blue) / delta).rem_euclid(6.0)
    } else if maximum == green {
        60.0 * ((blue - red) / delta + 2.0)
    } else {
        60.0 * ((red - green) / delta + 4.0)
    };
    [
        hue,
        if maximum == 0.0 { 0.0 } else { delta / maximum },
        maximum,
    ]
}

fn hsv_to_rgb([hue, saturation, value]: [f64; 3]) -> [u8; 3] {
    let chroma = value * saturation;
    let sector = hue.rem_euclid(360.0) / 60.0;
    let secondary = chroma * (1.0 - (sector.rem_euclid(2.0) - 1.0).abs());
    let [red, green, blue] = match sector.floor() as u8 {
        0 => [chroma, secondary, 0.0],
        1 => [secondary, chroma, 0.0],
        2 => [0.0, chroma, secondary],
        3 => [0.0, secondary, chroma],
        4 => [secondary, 0.0, chroma],
        _ => [chroma, 0.0, secondary],
    };
    let offset = value - chroma;
    [red, green, blue].map(|component| ((component + offset) * 255.0).round() as u8)
}

fn color_pointer_fraction(ev: &web_sys::PointerEvent) -> Option<[f64; 2]> {
    let target = ev.current_target()?.dyn_into::<web_sys::Element>().ok()?;
    let rect = target.get_bounding_client_rect();
    Some([
        ((f64::from(ev.client_x()) - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0),
        ((f64::from(ev.client_y()) - rect.top()) / rect.height().max(1.0)).clamp(0.0, 1.0),
    ])
}

#[component]
pub(in crate::app) fn ChannelColorPicker(
    label: String,
    state: RwSignal<ChannelStateInput>,
    commit: Callback<()>,
) -> impl IntoView {
    let initial = rgb_to_hsv(state.get_untracked().color_srgb);
    let hue = RwSignal::new(initial[0]);
    let saturation = RwSignal::new(initial[1]);
    let value = RwSignal::new(initial[2]);
    let sv_drag = StoredValue::new(false);
    let hue_drag = StoredValue::new(false);
    let sync_color = move || {
        state.update(|current| {
            current.color_srgb = hsv_to_rgb([
                hue.get_untracked(),
                saturation.get_untracked(),
                value.get_untracked(),
            ]);
        });
    };
    let update_sv = move |ev: &web_sys::PointerEvent| {
        if let Some([x, y]) = color_pointer_fraction(ev) {
            saturation.set(x);
            value.set(1.0 - y);
            sync_color();
        }
    };
    let update_hue = move |ev: &web_sys::PointerEvent| {
        if let Some([x, _]) = color_pointer_fraction(ev) {
            hue.set(x * 360.0);
            sync_color();
        }
    };
    view! {
        <details class="channel-color-control">
            <summary aria-label=format!("Choose color for {label}") title="Channel color">
                <span class="channel-color-swatch"
                    style:background-color=move || color_hex(state.get().color_srgb)></span>
            </summary>
            <div class="channel-color-popup">
                <div class="channel-color-sv"
                    style:background-color=move || format!("hsl({} 100% 50%)", hue.get())
                    on:pointerdown=move |ev: web_sys::PointerEvent| {
                        if ev.button() == 0 {
                            sv_drag.set_value(true);
                            update_sv(&ev);
                            if let Some(target) = ev.current_target().and_then(|target| target.dyn_into::<web_sys::Element>().ok()) {
                                let _ = target.set_pointer_capture(ev.pointer_id());
                            }
                            ev.prevent_default();
                        }
                    }
                    on:pointermove=move |ev: web_sys::PointerEvent| {
                        if sv_drag.get_value() && ev.buttons() & 1 != 0 { update_sv(&ev); }
                    }
                    on:pointerup=move |ev: web_sys::PointerEvent| {
                        if sv_drag.get_value() { update_sv(&ev); commit.run(()); }
                        sv_drag.set_value(false);
                    }
                    on:pointercancel=move |_| sv_drag.set_value(false)>
                    <span class="channel-color-sv-cursor"
                        style:left=move || format!("{}%", saturation.get() * 100.0)
                        style:top=move || format!("{}%", (1.0 - value.get()) * 100.0)></span>
                </div>
                <div class="channel-color-hue"
                    on:pointerdown=move |ev: web_sys::PointerEvent| {
                        if ev.button() == 0 {
                            hue_drag.set_value(true);
                            update_hue(&ev);
                            if let Some(target) = ev.current_target().and_then(|target| target.dyn_into::<web_sys::Element>().ok()) {
                                let _ = target.set_pointer_capture(ev.pointer_id());
                            }
                            ev.prevent_default();
                        }
                    }
                    on:pointermove=move |ev: web_sys::PointerEvent| {
                        if hue_drag.get_value() && ev.buttons() & 1 != 0 { update_hue(&ev); }
                    }
                    on:pointerup=move |ev: web_sys::PointerEvent| {
                        if hue_drag.get_value() { update_hue(&ev); commit.run(()); }
                        hue_drag.set_value(false);
                    }
                    on:pointercancel=move |_| hue_drag.set_value(false)>
                    <span class="channel-color-hue-cursor"
                        style:left=move || format!("{}%", hue.get() / 3.6)></span>
                </div>
                <div class="channel-color-fields">
                    <span class="channel-color-preview"
                        style:background-color=move || color_hex(state.get().color_srgb)></span>
                    <input aria-label="Hex channel color" maxlength="7"
                        prop:value=move || color_hex(state.get().color_srgb)
                        on:change=move |ev| {
                            if let Some(rgb) = parse_color_hex(&event_target_value(&ev)) {
                                let hsv = rgb_to_hsv(rgb);
                                hue.set(hsv[0]); saturation.set(hsv[1]); value.set(hsv[2]);
                                state.update(|current| current.color_srgb = rgb);
                                commit.run(());
                            }
                        }/>
                    <button title="Reverse the channel intensity transfer"
                        class:active=move || state.get().inverted
                        on:click=move |_| {
                            state.update(|current| current.inverted = !current.inverted);
                            commit.run(());
                        }>
                        {move || if state.get().inverted { "Inverted" } else { "Invert" }}
                    </button>
                </div>
            </div>
        </details>
    }
}

#[component]
pub(in crate::app) fn ContrastRange(
    label: &'static str,
    window: RwSignal<[f64; 2]>,
    bound: f64,
    commit: Callback<[f64; 2]>,
) -> impl IntoView {
    let drag = StoredValue::new(None::<usize>);
    let on_down = move |ev: web_sys::PointerEvent| {
        if ev.button() != 0 {
            return;
        }
        let Some(value) = contrast_pointer_value(&ev, bound) else {
            return;
        };
        let current = window.get_untracked();
        let endpoint = usize::from((value - current[0]).abs() > (value - current[1]).abs());
        drag.set_value(Some(endpoint));
        set_contrast_endpoint(window, value, endpoint);
        if let Some(target) = ev
            .current_target()
            .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
        {
            let _ = target.set_pointer_capture(ev.pointer_id());
        }
        ev.prevent_default();
    };
    let on_move = move |ev: web_sys::PointerEvent| {
        let Some(endpoint) = drag.get_value() else {
            return;
        };
        if ev.buttons() & 1 == 0 {
            drag.set_value(None);
            return;
        }
        if let Some(value) = contrast_pointer_value(&ev, bound) {
            set_contrast_endpoint(window, value, endpoint);
        }
    };
    let finish = move |_: web_sys::PointerEvent| {
        if drag.get_value().is_some() {
            commit.run(window.get_untracked());
        }
        drag.set_value(None);
    };
    let input = move |ev: web_sys::Event, endpoint: usize| {
        if let Ok(value) = event_target_value(&ev).parse::<f64>() {
            set_contrast_endpoint(window, value, endpoint);
            commit.run(window.get_untracked());
        }
    };
    view! {
        <div class="slider-row contrast-row compact">
            <span>{label}</span>
            <div class="dual-range" on:pointerdown=on_down on:pointermove=on_move
                on:pointerup=finish on:pointercancel=finish>
                <input type="range" class="min" aria-label=format!("{label} black point")
                    min="0" max=bound.to_string() step="1"
                    prop:value=move || window.get()[0].to_string()
                    on:input=move |ev| input(ev, 0)/>
                <input type="range" class="max" aria-label=format!("{label} white point")
                    min="0" max=bound.to_string() step="1"
                    prop:value=move || window.get()[1].to_string()
                    on:input=move |ev| input(ev, 1)/>
            </div>
            <span class="slider-value contrast-value">{move || {
                let [start, end] = window.get();
                format!("{start:.0}–{end:.0}")
            }}</span>
        </div>
    }
}

#[component]
pub(in crate::app) fn ChannelRow(layer_id: u64, channel: ChannelSummary) -> impl IntoView {
    let session = expect_context::<Session>();
    let index = channel.source_index;
    let channel_name = channel
        .label
        .as_deref()
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Channel {}", index + 1));
    let state = RwSignal::new(channel.to_input());
    let slice_window = RwSignal::new(
        session
            .resources
            .workspace()
            .slice_windows
            .get_untracked()
            .get(&(layer_id, index))
            .copied()
            .unwrap_or([channel.window_start, channel.window_end]),
    );
    // A keyed channel row survives saved-view restoration. Keep its editable controls
    // synchronized with the authoritative workspace rather than the initial prop snapshot.
    Effect::new(move |_| {
        let current = session.resources.workspace().layers.with(|layers| {
            layers
                .iter()
                .find(|layer| layer.layer_id == layer_id)
                .and_then(|layer| {
                    layer
                        .channels
                        .iter()
                        .find(|channel| channel.source_index == index)
                })
                .cloned()
        });
        if let Some(current) = current {
            state.set(current.to_input());
            let window = session
                .resources
                .workspace()
                .slice_windows
                .with(|windows| windows.get(&(layer_id, index)).copied())
                .unwrap_or([current.window_start, current.window_end]);
            slice_window.set(window);
        }
    });
    // Use the conventional integer range enclosing the current window. Keeping 255 and 65535
    // exact matters: doubling a padded endpoint put a dtype-wide window halfway along its track.
    let bound = {
        let top = state.get_untracked().window_end.max(1.0);
        if top <= 255.0 {
            255.0
        } else if top <= 4_095.0 {
            4_095.0
        } else if top <= 65_535.0 {
            65_535.0
        } else {
            top
        }
    };
    let send = move || session.set_channel(layer_id, index, state.get_untracked());
    let commit_slice =
        Callback::new(move |window: [f64; 2]| session.set_slice_window(layer_id, index, window));
    view! {
        <div class="image-channel-control">
            <div class="channel-header">
                <input
                    type="checkbox"
                    prop:checked=move || state.get().enabled
                    on:change=move |ev| { state.update(|s| s.enabled = event_target_checked(&ev)); send(); }
                />
                <span class="channel-name" title=channel_name.clone()>{channel_name.clone()}</span>
                <ChannelColorPicker label=channel_name.clone() state=state commit=Callback::new(move |_| send())/>
            </div>
            <Show when=move || state.get().enabled>
                <ContrastRange label="Contrast" window=slice_window bound=bound commit=commit_slice/>
                <div class="slider-row channel-opacity-row">
                    <span>"Opacity"</span>
                    <input
                        type="range"
                        min="0"
                        max="100"
                        step="1"
                        prop:value=move || ((state.get().opacity * 100.0).round() as i32).to_string()
                        on:input=move |ev| {
                            if let Ok(value) = event_target_value(&ev).parse::<f32>() {
                                state.update(|s| s.opacity = (value / 100.0).clamp(0.0, 1.0));
                                send();
                            }
                        }
                    />
                    <Show when=move || session.resources.workspace().voxel_shape.get().is_some_and(|shape| shape[2] > 1)>
                        <label class="channel-volume-toggle" title="Choose how this channel is rendered in 3D">
                            <span>"3D"</span>
                            <select
                                prop:value=move || {
                                    if session.resources.workspace().volume_channel_exclusions.get().contains(&(layer_id, index)) {
                                        "hidden"
                                    } else if session.resources.workspace().volume_channel_isosurfaces.get().contains_key(&(layer_id, index)) {
                                        "isosurface"
                                    } else {
                                        "volume"
                                    }
                                }
                                on:change=move |ev| {
                                    let default = slice_window.get_untracked();
                                    let mode = match VolumeChannelMode::try_from(event_target_value(&ev).as_str()) {
                                        Ok(mode) => mode,
                                        Err(message) => {
                                            session.fail(message);
                                            return;
                                        }
                                    };
                                    session.set_volume_channel_mode(
                                        layer_id,
                                        index,
                                        mode,
                                        ((default[0] + default[1]) * 0.5) as f32,
                                    );
                                }>
                                <option value="volume">"Volume"</option>
                                <option value="isosurface">"Isosurface"</option>
                                <option value="hidden">"Nothing"</option>
                            </select>
                        </label>
                    </Show>
                </div>
                <Show when=move || session.resources.workspace().volume_channel_isosurfaces.get().contains_key(&(layer_id, index))>
                    <div class="slider-row channel-isovalue-row">
                        <span>"Isovalue"</span>
                        <input type="range" min="0" max=bound.to_string()
                            step=(bound / 1024.0).max(0.001).to_string()
                            prop:value=move || session.resources.workspace().volume_channel_isosurfaces.get()
                                .get(&(layer_id, index)).copied().unwrap_or(0.0).to_string()
                            on:input=move |ev| {
                                if let Ok(value) = event_target_value(&ev).parse::<f32>() {
                                    session.set_volume_channel_isovalue(layer_id, index, value);
                                }
                            }/>
                    </div>
                </Show>
            </Show>
        </div>
    }
}
