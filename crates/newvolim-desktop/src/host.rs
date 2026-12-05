//! The native window, menu and settings around the embedded server.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tauri::{
    menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu},
    webview::{DownloadEvent, NewWindowResponse},
    AppHandle, Manager, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
};
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
use tauri_plugin_opener::OpenerExt;

use crate::server::{self, ServerLayout};

const MAIN_WINDOW: &str = "main";
const SETTINGS_FILE: &str = "desktop-settings.json";
const STARTUP_TIMEOUT: Duration = Duration::from_secs(300);

/// Folders the user chose to browse. Stored in the app data directory.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DesktopSettings {
    #[serde(default)]
    pub folders: Vec<PathBuf>,
}

impl DesktopSettings {
    fn path(data_dir: &Path) -> PathBuf {
        data_dir.join(SETTINGS_FILE)
    }

    /// `None` on first launch (no settings file yet).
    fn load(data_dir: &Path) -> Option<Self> {
        let bytes = std::fs::read(Self::path(data_dir)).ok()?;
        match serde_json::from_slice(&bytes) {
            Ok(settings) => Some(settings),
            Err(error) => {
                eprintln!("ROZT: ignoring unreadable desktop settings: {error}");
                Some(Self::default())
            }
        }
    }

    fn save(&self, data_dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(data_dir)
            .map_err(|error| format!("create {}: {error}", data_dir.display()))?;
        let path = Self::path(data_dir);
        let temporary = path.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(self).map_err(|error| error.to_string())?;
        std::fs::write(&temporary, bytes)
            .and_then(|()| std::fs::rename(&temporary, &path))
            .map_err(|error| format!("save {}: {error}", path.display()))
    }

    fn add(&mut self, folder: PathBuf) {
        let folder = folder.canonicalize().unwrap_or(folder);
        if !self.folders.contains(&folder) {
            self.folders.push(folder);
        }
    }
}

/// State shared by the window, menu and server threads.
struct Host {
    layout: ServerLayout,
    settings: Mutex<DesktopSettings>,
    /// The page URL once the server is listening.
    url: Mutex<Option<String>>,
}

/// The data directory: `ROZT_DESKTOP_DATA_DIR`, else the platform's per-user local app data
/// (`~/.local/share/org.henrikssonlab.rozt`, `~/Library/Application Support/...`,
/// `%LOCALAPPDATA%\org.henrikssonlab.rozt`).
fn data_dir(app: &AppHandle) -> Result<PathBuf, String> {
    if let Some(directory) = std::env::var_os("ROZT_DESKTOP_DATA_DIR") {
        return Ok(PathBuf::from(directory));
    }
    app.path()
        .app_local_data_dir()
        .map_err(|error| format!("locate the app data directory: {error}"))
}

/// The built browser UI: `ROZT_PAGE_DIR`, else the bundled `ui` resource, else the workspace
/// `crates/newvolim-ui/dist` of a development build.
pub(crate) fn page_dir(resource_dir: Option<PathBuf>) -> Option<PathBuf> {
    let candidates = std::env::var_os("ROZT_PAGE_DIR")
        .map(PathBuf::from)
        .into_iter()
        .chain(resource_dir.map(|directory| directory.join("ui")))
        .chain(std::iter::once(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../newvolim-ui/dist"),
        ));
    for candidate in candidates {
        if candidate.join("index.html").is_file() {
            return Some(candidate.canonicalize().unwrap_or(candidate));
        }
    }
    None
}

pub(crate) fn setup(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let handle = app.handle().clone();
    let data_dir = data_dir(&handle)?;
    let layout = ServerLayout {
        page_dir: page_dir(handle.path().resource_dir().ok()),
        runner: std::env::current_exe()?,
        data_dir: data_dir.clone(),
    };
    if layout.page_dir.is_none() {
        eprintln!("ROZT: the browser UI bundle was not found; set ROZT_PAGE_DIR");
    }
    let first_launch = DesktopSettings::load(&data_dir).is_none();
    let host = Arc::new(Host {
        layout,
        settings: Mutex::new(DesktopSettings::load(&data_dir).unwrap_or_default()),
        url: Mutex::new(None),
    });
    app.manage(host.clone());
    build_window(&handle, &host)?;
    rebuild_menu(&handle, &host)?;
    if first_launch {
        // Ask for a first data folder before the server starts, so it opens with data.
        let dialog_handle = handle.clone();
        let dialog_host = host.clone();
        handle
            .dialog()
            .file()
            .set_title("Choose a folder with OME-Zarr datasets")
            .pick_folder(move |folder| {
                {
                    let mut settings = dialog_host.settings.lock().unwrap();
                    if let Some(path) = folder.and_then(|folder| folder.into_path().ok()) {
                        settings.add(path);
                    }
                    if let Err(error) = settings.save(&dialog_host.layout.data_dir) {
                        eprintln!("ROZT: {error}");
                    }
                }
                let _ = rebuild_menu(&dialog_handle, &dialog_host);
                launch_server(&dialog_handle, &dialog_host);
            });
    } else {
        launch_server(&handle, &host);
    }
    Ok(())
}

fn build_window(app: &AppHandle, host: &Arc<Host>) -> Result<WebviewWindow, tauri::Error> {
    let downloads = app
        .path()
        .download_dir()
        .ok()
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    let navigation_host = host.clone();
    let navigation_app = app.clone();
    let popup_app = app.clone();
    WebviewWindowBuilder::new(app, MAIN_WINDOW, WebviewUrl::App("index.html".into()))
        .title("ROZT")
        .inner_size(1440.0, 1000.0)
        .min_inner_size(960.0, 640.0)
        .on_navigation(move |url| {
            if is_app_url(url, navigation_host.url.lock().unwrap().as_deref()) {
                return true;
            }
            // Links to other sites open in the system browser, not inside the app window.
            let _ = navigation_app.opener().open_url(url.as_str(), None::<&str>);
            false
        })
        .on_new_window(move |url, _features| {
            // `window.open` and `target=_blank`: the server is reachable from the system
            // browser too, so shared views and job outputs open there in a full browser tab.
            let _ = popup_app.opener().open_url(url.as_str(), None::<&str>);
            NewWindowResponse::Deny
        })
        .on_download(move |_webview, event| {
            if let DownloadEvent::Requested { url, destination } = event {
                let name = destination
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .filter(|name| !name.is_empty())
                    .or_else(|| {
                        url.path_segments()
                            .and_then(|mut segments| segments.next_back().map(str::to_owned))
                            .filter(|name| !name.is_empty())
                    })
                    .unwrap_or_else(|| "rozt-download".into());
                *destination = unique_path(&downloads, &name);
            }
            true
        })
        .build()
}

fn is_app_url(url: &Url, server: Option<&str>) -> bool {
    match url.scheme() {
        "tauri" | "about" | "data" | "blob" => true,
        "http" | "https" => {
            let host = url.host_str().unwrap_or("");
            (host == "tauri.localhost")
                || server.is_some_and(|server| url.as_str().starts_with(server))
        }
        _ => false,
    }
}

fn unique_path(directory: &Path, name: &str) -> PathBuf {
    let name = Path::new(name)
        .file_name()
        .map(|name| name.to_owned())
        .unwrap_or_else(|| "rozt-download".into());
    let candidate = directory.join(&name);
    if !candidate.exists() {
        return candidate;
    }
    let stem = Path::new(&name)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let extension = Path::new(&name)
        .extension()
        .map(|extension| format!(".{}", extension.to_string_lossy()))
        .unwrap_or_default();
    (2..)
        .map(|index| directory.join(format!("{stem} ({index}){extension}")))
        .find(|candidate| !candidate.exists())
        .expect("an unused download name exists")
}

fn launch_server(app: &AppHandle, host: &Arc<Host>) {
    let folders = host.settings.lock().unwrap().folders.clone();
    let running = match server::start(&host.layout, &folders) {
        Ok(running) => running,
        Err(error) => return show_startup_error(app, &error),
    };
    let url = running.url();
    *host.url.lock().unwrap() = Some(url.clone());
    let app = app.clone();
    std::thread::spawn(move || {
        match server::wait_until_ready(&running, STARTUP_TIMEOUT) {
            Ok(()) => {
                if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
                    if let Ok(url) = Url::parse(&url) {
                        let _ = window.navigate(url);
                    }
                }
            }
            Err(error) => return show_startup_error(&app, &error),
        }
        // A server that stops later leaves the page without a backend: say so.
        if let Ok(message) = running.failure.recv() {
            show_startup_error(&app, &format!("The ROZT server stopped: {message}"));
        }
    });
}

fn show_startup_error(app: &AppHandle, error: &str) {
    eprintln!("ROZT: {error}");
    app.dialog()
        .message(format!(
            "ROZT could not start its local server.\n\n{error}\n\nApp data: {}",
            data_dir(app)
                .map(|directory| directory.display().to_string())
                .unwrap_or_default()
        ))
        .title("ROZT")
        .kind(MessageDialogKind::Error)
        .show(|_| {});
}

fn rebuild_menu(app: &AppHandle, host: &Arc<Host>) -> tauri::Result<()> {
    let folders = host.settings.lock().unwrap().folders.clone();
    let add = MenuItem::with_id(
        app,
        "add-folder",
        "Add Data Folder…",
        true,
        Some("CmdOrCtrl+O"),
    )?;
    let remove_items = folders
        .iter()
        .enumerate()
        .map(|(index, folder)| {
            MenuItem::with_id(
                app,
                format!("remove-folder:{index}"),
                folder.display().to_string(),
                true,
                None::<&str>,
            )
        })
        .collect::<tauri::Result<Vec<_>>>()?;
    let remove_refs = remove_items
        .iter()
        .map(|item| item as &dyn tauri::menu::IsMenuItem<tauri::Wry>)
        .collect::<Vec<_>>();
    let remove = Submenu::with_items(app, "Remove Data Folder", !folders.is_empty(), &remove_refs)?;
    let reload = MenuItem::with_id(app, "reload", "Reload", true, Some("CmdOrCtrl+R"))?;
    let browser = MenuItem::with_id(
        app,
        "open-browser",
        "Open in Web Browser",
        true,
        None::<&str>,
    )?;
    let data_folder = MenuItem::with_id(
        app,
        "open-app-data",
        "Show App Data Folder",
        true,
        None::<&str>,
    )?;
    let separator = PredefinedMenuItem::separator(app)?;
    let data = Submenu::with_items(
        app,
        "Data",
        true,
        &[&add, &remove, &separator, &reload, &browser, &data_folder],
    )?;
    let menu = Menu::default(app)?;
    menu.append(&data)?;
    app.set_menu(menu)?;
    Ok(())
}

pub(crate) fn on_menu_event(app: &AppHandle, event: MenuEvent) {
    let Some(host) = app
        .try_state::<Arc<Host>>()
        .map(|state| state.inner().clone())
    else {
        return;
    };
    let id = event.id().as_ref().to_owned();
    match id.as_str() {
        "add-folder" => {
            let app = app.clone();
            app.dialog()
                .file()
                .set_title("Add a folder with OME-Zarr datasets")
                .pick_folder(move |folder| {
                    let Some(path) = folder.and_then(|folder| folder.into_path().ok()) else {
                        return;
                    };
                    change_folders(&app, &host, |settings| settings.add(path));
                });
        }
        "reload" => {
            if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
                let _ = window.eval("window.location.reload()");
            }
        }
        "open-browser" => {
            if let Some(url) = host.url.lock().unwrap().clone() {
                let _ = app.opener().open_url(url, None::<&str>);
            }
        }
        "open-app-data" => {
            let _ = app
                .opener()
                .open_path(host.layout.data_dir.display().to_string(), None::<&str>);
        }
        other => {
            if let Some(index) = other
                .strip_prefix("remove-folder:")
                .and_then(|index| index.parse::<usize>().ok())
            {
                change_folders(app, &host, |settings| {
                    if index < settings.folders.len() {
                        settings.folders.remove(index);
                    }
                });
            }
        }
    }
}

/// The server reads its folders at startup, so a change saves the settings and restarts the
/// app. Running jobs are separate processes and are reattached after the restart.
fn change_folders(app: &AppHandle, host: &Arc<Host>, change: impl FnOnce(&mut DesktopSettings)) {
    let result = {
        let mut settings = host.settings.lock().unwrap();
        change(&mut settings);
        settings.save(&host.layout.data_dir)
    };
    match result {
        Ok(()) => app.restart(),
        Err(error) => {
            app.dialog()
                .message(error)
                .title("ROZT")
                .kind(MessageDialogKind::Error)
                .show(|_| {});
        }
    }
}

pub(crate) fn focus_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_splash_and_the_embedded_server_stay_in_the_window() {
        let server = Some("http://127.0.0.1:4321/");
        for allowed in [
            "tauri://localhost/index.html",
            "http://tauri.localhost/index.html",
            "http://127.0.0.1:4321/?dataset=a",
            "about:blank",
        ] {
            assert!(
                is_app_url(&Url::parse(allowed).unwrap(), server),
                "{allowed}"
            );
        }
        for external in [
            "https://example.org/",
            "http://127.0.0.1:9876/",
            "file:///etc/passwd",
        ] {
            assert!(
                !is_app_url(&Url::parse(external).unwrap(), server),
                "{external}"
            );
        }
    }

    #[test]
    fn downloads_never_overwrite() {
        let directory = tempfile::tempdir().unwrap();
        let first = unique_path(directory.path(), "table.csv");
        std::fs::write(&first, b"x").unwrap();
        let second = unique_path(directory.path(), "table.csv");
        assert_eq!(second.file_name().unwrap(), "table (2).csv");
        assert_eq!(
            unique_path(directory.path(), "../escape.txt")
                .parent()
                .unwrap(),
            directory.path()
        );
    }

    #[test]
    fn settings_round_trip_and_deduplicate_folders() {
        let directory = tempfile::tempdir().unwrap();
        assert!(DesktopSettings::load(directory.path()).is_none());
        let mut settings = DesktopSettings::default();
        settings.add(directory.path().to_owned());
        settings.add(directory.path().to_owned());
        settings.save(directory.path()).unwrap();
        let loaded = DesktopSettings::load(directory.path()).unwrap();
        assert_eq!(loaded.folders.len(), 1);
    }
}
