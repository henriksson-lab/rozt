//! Native desktop host. The UI remains the CSR bundle; this crate never renders Leptos SSR.

use std::path::Path;

use crate::commands::frame_transport::FramePayload;
use newvolim_portable::session::LocalSession;
use palace_frame::{
    render_local_zarr_attachments, render_local_zarr_orthogonal_png,
    render_local_zarr_with_camera_attachments, CameraControls, FrameSize,
};

pub(super) fn smoke_local_dataset(root: &Path) -> Result<(), String> {
    let mut session = LocalSession::default();
    let summary = session
        .open_local_omezarr(root)
        .map_err(|error| error.to_string())?;
    let root = session
        .dataset_root()
        .ok_or_else(|| "local smoke did not retain the opened dataset root".to_owned())?;
    // This is a bounded correctness probe, not a frame-rate benchmark. Keep the target small
    // enough to exercise debug Palace deterministically on software Vulkan too.
    let size = FrameSize::new(32, 24).map_err(|error| error.to_string())?;
    let volume = render_local_zarr_attachments(&root, size)
        .map_err(|error| error.to_string())
        .and_then(FramePayload::palace_attachments)?;
    let camera = render_local_zarr_with_camera_attachments(
        &root,
        size,
        CameraControls {
            focus_xyz: None,
            orientation: None,
            orbit_delta: [24, -12],
            zoom: 1.1,
        },
    )
    .map_err(|error| error.to_string())
    .and_then(FramePayload::palace_attachments)?;
    let slices =
        render_local_zarr_orthogonal_png(&root, size).map_err(|error| error.to_string())?;
    if volume.data_url.is_empty()
        || camera.data_url.is_empty()
        || volume.ray_distance_pfm_base64.is_none()
        || camera.ray_distance_pfm_base64.is_none()
        || slices.iter().any(Vec::is_empty)
    {
        return Err(
            "Palace local smoke produced an empty colour or paired-depth payload".to_owned(),
        );
    }
    println!(
        "local desktop smoke: {} default-volume bytes; {} camera-volume bytes; [{}, {}, {}] orthogonal bytes; shape {:?}",
        volume.data_url.len(),
        camera.data_url.len(),
        slices[0].len(),
        slices[1].len(),
        slices[2].len(),
        summary.voxel_shape_xyz,
    );
    Ok(())
}

/// Headless check of the embedded server and job runner, used by CI on every platform: write a
/// tiny OME-Zarr dataset, start the server exactly as the app does, wait for the catalog to list
/// the dataset, create a catalog directory (a writable-capability path) and run the
/// out-of-process inspection job, which launches this executable as the job runner.
pub(super) fn smoke_server(work: &Path) -> Result<(), String> {
    use crate::server::{self, http_request, ServerLayout};
    use std::time::{Duration, Instant};

    let data = work.join("data");
    write_sample_dataset(&data.join("sample.ome.zarr"))?;
    let layout = ServerLayout {
        data_dir: work.join("app-data"),
        page_dir: crate::host::page_dir(None),
        runner: std::env::current_exe().map_err(|error| error.to_string())?,
    };
    let running = server::start(&layout, std::slice::from_ref(&data))?;
    server::wait_until_ready(&running, Duration::from_secs(300))?;
    println!("server smoke: listening on {}", running.url());
    let address = running.address;
    let wait_for = |what: &str, check: &mut dyn FnMut() -> Result<Option<String>, String>| {
        let deadline = Instant::now() + Duration::from_secs(300);
        loop {
            if let Ok(message) = running.failure.try_recv() {
                return Err(format!(
                    "server stopped while waiting for {what}: {message}"
                ));
            }
            if let Some(value) = check()? {
                return Ok(value);
            }
            if Instant::now() >= deadline {
                return Err(format!("timed out waiting for {what}"));
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    };

    if layout.page_dir.is_some() {
        let (status, page) = http_request(address, "GET", "/", None)?;
        if status != 200 || !page.to_ascii_lowercase().contains("html") {
            return Err(format!("the UI page was not served (HTTP {status})"));
        }
    }
    let dataset_id = wait_for("the catalog to list the sample dataset", &mut || {
        let (status, body) = http_request(address, "GET", "/v1/datasets", None)?;
        if status != 200 {
            return Ok(None);
        }
        let list: serde_json::Value = serde_json::from_str(&body)
            .map_err(|error| format!("decode the dataset list: {error}"))?;
        Ok(list["records"].as_array().and_then(|records| {
            records.iter().find_map(|record| {
                let path = record["logicalPath"].as_array()?;
                path.iter()
                    .any(|part| part.as_str().is_some_and(|part| part.contains("sample")))
                    .then(|| record["id"].as_str().map(str::to_owned))?
            })
        }))
    })?;
    println!("server smoke: catalog lists {dataset_id}");

    let source = crate::server::catalog_source_id(&data, &[]);
    let request =
        serde_json::json!({ "sourceId": source, "parent": [], "name": "smoke-directory" });
    let (status, body) = http_request(
        address,
        "POST",
        "/v1/catalog/directories",
        Some(&request.to_string()),
    )?;
    if !(200..300).contains(&status) || !data.join("smoke-directory").is_dir() {
        return Err(format!(
            "creating a catalog directory failed (HTTP {status}): {body}"
        ));
    }
    println!("server smoke: created a catalog directory");

    let submission = serde_json::json!({
        "definitionId": "dataset.inspect-process",
        "inputDataset": dataset_id,
        "payload": {},
    });
    let (status, body) = http_request(address, "POST", "/v1/jobs", Some(&submission.to_string()))?;
    if !(200..300).contains(&status) {
        return Err(format!(
            "submitting the inspection job failed (HTTP {status}): {body}"
        ));
    }
    let job: serde_json::Value =
        serde_json::from_str(&body).map_err(|error| format!("decode the job: {error}"))?;
    let job_id = job["id"]
        .as_str()
        .ok_or("the submitted job has no id")?
        .to_owned();
    let state = wait_for("the inspection job to finish", &mut || {
        let (status, body) = http_request(address, "GET", &format!("/v1/jobs/{job_id}"), None)?;
        if status != 200 {
            return Ok(None);
        }
        let detail: serde_json::Value =
            serde_json::from_str(&body).map_err(|error| format!("decode the job: {error}"))?;
        let state = detail["summary"]["state"].as_str().unwrap_or("").to_owned();
        Ok(matches!(
            state.as_str(),
            "succeeded" | "failed" | "lost" | "cancelled"
        )
        .then_some(state))
    })?;
    if state != "succeeded" {
        let (_, stderr) = http_request(address, "GET", &format!("/v1/jobs/{job_id}/stderr"), None)
            .unwrap_or_default();
        return Err(format!("the inspection job ended {state}: {stderr}"));
    }
    println!("server smoke: inspection job {job_id} succeeded in the job runner");
    Ok(())
}

/// A 4x16x16 uint8 OME-Zarr 0.4 image with one uncompressed chunk.
fn write_sample_dataset(root: &Path) -> Result<(), String> {
    let write = |relative: &str, bytes: &[u8]| -> Result<(), String> {
        let path = root.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        std::fs::write(&path, bytes).map_err(|error| format!("write {}: {error}", path.display()))
    };
    write(".zgroup", br#"{"zarr_format":2}"#)?;
    write(
        ".zattrs",
        br#"{"multiscales":[{"version":"0.4","name":"sample","axes":[{"name":"z","type":"space","unit":"micrometer"},{"name":"y","type":"space","unit":"micrometer"},{"name":"x","type":"space","unit":"micrometer"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[1.0,1.0,1.0]}]}]}]}"#,
    )?;
    write(
        "0/.zarray",
        br#"{"zarr_format":2,"shape":[4,16,16],"chunks":[4,16,16],"dtype":"|u1","compressor":null,"fill_value":0,"order":"C","filters":null,"dimension_separator":"/"}"#,
    )?;
    let voxels: Vec<u8> = (0..4 * 16 * 16).map(|index| (index % 251) as u8).collect();
    write("0/0/0/0", &voxels)
}
