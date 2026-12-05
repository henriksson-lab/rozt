//! ROZT desktop app: the browser UI in a native window over an in-process ROZT server.
//!
//! The same executable is also the local job runner: the embedded server launches it with
//! `ROZT_JOB_MANIFEST` set (see `--job-runner`), which dispatches to the server's runner.

// No console window behind the app on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod host;
mod server;
mod smoke;

use std::{path::Path, sync::Mutex};

use commands::{render::*, session::*};
use newvolim_portable::{render::picking::PickableDepthCache, session::LocalSession};
use smoke::{smoke_local_dataset, smoke_server};

const USAGE: &str = "usage: rozt [--smoke-local PATH | --smoke-server WORK_DIR]";

fn main() {
    if std::env::var_os("ROZT_JOB_MANIFEST").is_some() {
        newvolim_server::jobs::runner::main();
        return;
    }
    let mut args = std::env::args_os().skip(1);
    if let Some(flag) = args.next() {
        let (Some(path), None) = (args.next(), args.next()) else {
            eprintln!("{USAGE}");
            std::process::exit(2);
        };
        let result = if flag == "--smoke-local" {
            smoke_local_dataset(Path::new(&path))
                .map_err(|error| format!("local desktop smoke failed: {error}"))
        } else if flag == "--smoke-server" {
            smoke_server(Path::new(&path))
                .map_err(|error| format!("desktop server smoke failed: {error}"))
        } else {
            Err(USAGE.to_owned())
        };
        if let Err(error) = result {
            eprintln!("{error}");
            std::process::exit(1);
        }
        // The embedded server thread does not stop on its own.
        std::process::exit(0);
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            host::focus_main_window(app)
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(Mutex::new(LocalSession::default()))
        .manage(Mutex::new(PickableDepthCache::default()))
        .manage(DesktopRenderExtensions::default())
        .setup(host::setup)
        .on_menu_event(host::on_menu_event)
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
        .expect("error while running the ROZT desktop app");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shipped page (`newvolim-ui`) talks to `newvolim-server` only: the frame socket, the
    /// channel and layer routes and the scene packet. It invokes no Tauri command; the desktop
    /// host runs the server in-process (`server.rs`) and navigates the webview to it. The
    /// desktop's own scene commands remain registered as a Rust API. Pinned by reading the
    /// sources: a wiring change is a contract change.
    #[test]
    fn webview_talks_to_the_server_routes_and_invokes_no_desktop_command() {
        let ui = Path::new(env!("CARGO_MANIFEST_DIR")).join("../newvolim-ui");
        let read = |relative: &str| {
            std::fs::read_to_string(ui.join(relative)).unwrap_or_else(|error| {
                panic!("desktop/UI contract source {relative} is unavailable: {error}")
            })
        };
        let app = read("src/app.rs");
        let transport = read("src/transport/mod.rs");
        let render_transport = read("src/transport/render.rs");
        let catalog_transport = read("src/transport/auth_catalog.rs");
        let browser_execution = read("src/app/application/session/render/browser_execution.rs");
        let browser_gpu = read("src/app/services/browser_gpu.rs");
        let shell = read("index.html");
        let webgpu = read("scene-webgpu.js");
        for (name, source) in [
            ("app.rs", &app),
            ("transport/mod.rs", &transport),
            ("transport/render.rs", &render_transport),
            ("transport/auth_catalog.rs", &catalog_transport),
            ("browser_execution.rs", &browser_execution),
            ("browser_gpu.rs", &browser_gpu),
            ("index.html", &shell),
            ("scene-webgpu.js", &webgpu),
        ] {
            assert!(
                !source.contains("__TAURI__") && !source.contains("invoke("),
                "{name} invokes a desktop command"
            );
        }
        assert!(
            render_transport.contains("websocket_target::<endpoints::FrameSocket>")
                && render_transport.contains("dataset_route_path::<endpoints::DisplayLayerAdd>")
                && catalog_transport.contains("dataset_route_path::<endpoints::DisplayChannels>")
        );
        assert!(
            browser_execution.contains("SceneRequestBuilder::plan(")
                && browser_execution.contains("post_route(&plan_target")
                && browser_execution.contains("ClientResidency::new("),
            "the page runs client-side residency against the server's routes"
        );
        assert!(
            browser_execution.contains("dispatch_on_gpu(")
                && browser_gpu.contains("scene_webgpu_dispatch("),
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
