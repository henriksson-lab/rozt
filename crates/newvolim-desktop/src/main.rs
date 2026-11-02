//! Native desktop composition root.

mod commands;
mod smoke;

use std::{path::Path, sync::Mutex};

use commands::*;
use newvolim_portable::{routes::PickableDepthCache, session::LocalSession};
use smoke::smoke_local_dataset;

fn main() {
    let mut args = std::env::args_os().skip(1);
    if let Some(flag) = args.next() {
        if flag == "--smoke-local" {
            let Some(root) = args.next() else {
                eprintln!("usage: newvolim-desktop --smoke-local PATH");
                std::process::exit(2);
            };
            if args.next().is_some() {
                eprintln!("usage: newvolim-desktop --smoke-local PATH");
                std::process::exit(2);
            }
            if let Err(error) = smoke_local_dataset(Path::new(&root)) {
                eprintln!("local desktop smoke failed: {error}");
                std::process::exit(1);
            }
            return;
        }
        eprintln!("usage: newvolim-desktop [--smoke-local PATH]");
        std::process::exit(2);
    }
    tauri::Builder::default()
        .manage(Mutex::new(LocalSession::default()))
        .manage(Mutex::new(PickableDepthCache::default()))
        .invoke_handler(tauri::generate_handler![
            open_local_omezarr,
            prepare_default_portable_image_layer,
            layer_channels,
            set_channel_state,
            add_portable_image_layer,
            add_point_annotation,
            add_polygon_annotation,
            add_rectangle_annotation,
            add_ellipse_annotation,
            list_annotations,
            layer_render_plan,
            local_layer_render_requests,
            native_layer_admission,
            bind_layer_to_open_dataset,
            local_layer_chunk_plan,
            read_local_layer_chunks,
            native_portable_page_admission,
            native_portable_scene_page_admission,
            native_portable_scene_camera_draw_admission,
            native_portable_draw_admission,
            native_portable_camera_draw_admission,
            render_native_portable_camera_draw,
            render_native_portable_orthogonal,
            render_native_portable_scene_camera_draw,
            render_native_portable_scene_orthogonal,
            pick_native_portable_annotation,
            pick_native_portable_scene_annotation,
            delete_annotation,
            export_annotations,
            import_annotations,
            merge_annotations,
            render_open_dataset,
            render_open_dataset_camera,
            project_open_dataset_annotations,
            pick_open_dataset_annotation,
            render_open_dataset_orthogonal,
            render_open_dataset_orthogonal_at,
            render_synthetic_orthogonal_preview,
            render_synthetic_orthogonal_at,
            render_synthetic_preview,
            session_summary
        ])
        .run(tauri::generate_context!())
        .expect("error while running newvolim desktop host");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shipped page (`newvolim-ui`, rebuilt on 2026-09-20 in the style of
    /// `omezarr_viewers-rs`) talks to `newvolim-server` only: the frame socket, the channel and
    /// layer routes and the scene packet. It invokes no Tauri command, so this desktop host's
    /// webview needs an HTTP server behind it; until the host runs the server in-process
    /// (HANDOVER "Immediate next action"), the desktop's own scene commands are the Rust API the
    /// page used to call, kept registered for that step. Pinned by reading the sources: a
    /// wiring change is a contract change.
    #[test]
    fn webview_talks_to_the_server_routes_and_invokes_no_desktop_command() {
        let ui = Path::new(env!("CARGO_MANIFEST_DIR")).join("../newvolim-ui");
        let app = std::fs::read_to_string(ui.join("src/app.rs")).unwrap();
        let transport = std::fs::read_to_string(ui.join("src/transport/mod.rs")).unwrap();
        let rendering = std::fs::read_to_string(ui.join("src/app/session_render.rs")).unwrap();
        let shell = std::fs::read_to_string(ui.join("index.html")).unwrap();
        let webgpu = std::fs::read_to_string(ui.join("scene-webgpu.js")).unwrap();
        for (name, source) in [
            ("app.rs", &app),
            ("transport/mod.rs", &transport),
            ("index.html", &shell),
            ("scene-webgpu.js", &webgpu),
        ] {
            assert!(
                !source.contains("__TAURI__") && !source.contains("invoke("),
                "{name} invokes a desktop command"
            );
        }
        assert!(
            transport.contains("/v1/frames")
                && transport.contains("/channels")
                && transport.contains("/layers")
        );
        assert!(
            rendering.contains("PortablePlan") && rendering.contains("post_route(&plan_target"),
            "the page runs client-side residency against the server's routes"
        );
        assert!(
            app.contains("scene_webgpu_dispatch(") && app.contains("ClientResidency::new("),
            "the page dispatches the scene itself"
        );
        assert!(webgpu.contains("async function dispatch("));
        // The desktop still registers the scene render, pick and channel commands.
        let desktop = include_str!("main.rs");
        let handler = &desktop[desktop.find("tauri::generate_handler![").unwrap()..];
        let handler = &handler[..handler.find("])").unwrap()];
        for command in [
            "render_native_portable_scene_camera_draw,",
            "pick_native_portable_scene_annotation,",
            "layer_channels,",
            "set_channel_state,",
            "add_portable_image_layer,",
        ] {
            assert!(
                handler.contains(command),
                "desktop no longer registers {command}"
            );
        }
    }

    #[test]
    fn synthetic_orthogonal_payload_keeps_square_physical_panes() {
        let payload = render_synthetic_orthogonal_at(8, 8, 4, 4, 4).unwrap();
        assert_eq!(payload.aspect_ratios, [1.0; 3]);
        let json = serde_json::to_value(payload).unwrap();
        assert_eq!(json["aspectRatios"], serde_json::json!([1.0, 1.0, 1.0]));
    }
}
