//! The in-process ROZT server behind the desktop window.
//!
//! The desktop app runs `newvolim-server` on its own Tokio runtime, bound to a random loopback
//! port, and points the webview at it. The page then talks to the same HTTP and WebSocket routes
//! as in a browser, so every server feature is available without a second implementation.

use std::{
    ffi::OsString,
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant},
};

/// Where the embedded server keeps its files and finds its page and job runner.
#[derive(Clone, Debug)]
pub(crate) struct ServerLayout {
    /// Per-user application data (review state, jobs, catalog, job outputs).
    pub data_dir: PathBuf,
    /// The built browser UI (`crates/newvolim-ui/dist`), or `None` to serve the API only.
    pub page_dir: Option<PathBuf>,
    /// The executable the local job backend launches; the desktop binary itself.
    pub runner: PathBuf,
}

impl ServerLayout {
    pub(crate) fn state_dir(&self) -> PathBuf {
        self.data_dir.join("state")
    }

    pub(crate) fn job_dir(&self) -> PathBuf {
        self.data_dir.join("jobs")
    }

    /// Folder where jobs publish new datasets; shown as its own catalog tab.
    pub(crate) fn outputs_dir(&self) -> PathBuf {
        self.data_dir.join("outputs")
    }
}

/// A catalog source ID (`[A-Za-z0-9_-]{1,64}`) for a folder, unique among `taken`.
pub(crate) fn catalog_source_id(folder: &Path, taken: &[String]) -> String {
    let leaf = folder
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut base: String = leaf
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '-' || character == '_' {
                character
            } else {
                '-'
            }
        })
        .collect();
    base = base.trim_matches('-').chars().take(48).collect();
    if base.is_empty() {
        base = "folder".into();
    }
    if base == "outputs" {
        base = "outputs-folder".into();
    }
    let mut candidate = base.clone();
    let mut suffix = 2;
    while taken.contains(&candidate) {
        candidate = format!("{base}-{suffix}");
        suffix += 1;
    }
    candidate
}

/// Command-line arguments for the embedded server. Folders that no longer exist are skipped
/// (returned separately) rather than preventing the app from starting.
pub(crate) fn server_arguments(
    layout: &ServerLayout,
    folders: &[PathBuf],
) -> (Vec<OsString>, Vec<PathBuf>) {
    let mut arguments: Vec<OsString> = Vec::new();
    let mut push = |flag: &str, value: OsString| {
        arguments.push(flag.into());
        arguments.push(value);
    };
    push("--bind", "127.0.0.1:0".into());
    if let Some(page_dir) = &layout.page_dir {
        push("--page-dir", page_dir.clone().into());
    }
    push("--state-dir", layout.state_dir().into());
    push("--job-dir", layout.job_dir().into());
    push("--auth-db", layout.data_dir.join("auth.sqlite3").into());
    push("--job-runner", layout.runner.clone().into());
    let outputs = layout.outputs_dir();
    push("--allow-root", outputs.clone().into());
    let mut output_root = OsString::from("outputs=");
    output_root.push(&outputs);
    push("--job-output-root", output_root);
    let mut taken = Vec::new();
    let mut missing = Vec::new();
    for folder in folders {
        if !folder.is_dir() {
            missing.push(folder.clone());
            continue;
        }
        let id = catalog_source_id(folder, &taken);
        push("--allow-root", folder.clone().into());
        let mut source = OsString::from(format!("{id}="));
        source.push(folder);
        push("--catalog-source", source);
        taken.push(id);
    }
    (arguments, missing)
}

/// The running embedded server. Startup or serving failures arrive on `failure`.
pub(crate) struct RunningServer {
    pub address: SocketAddr,
    pub failure: mpsc::Receiver<String>,
}

impl RunningServer {
    pub(crate) fn url(&self) -> String {
        format!("http://{}/", self.address)
    }
}

/// Bind a loopback port and start the server on its own thread and Tokio runtime.
pub(crate) fn start(layout: &ServerLayout, folders: &[PathBuf]) -> Result<RunningServer, String> {
    for directory in [
        layout.data_dir.clone(),
        layout.state_dir(),
        layout.job_dir(),
        layout.outputs_dir(),
    ] {
        std::fs::create_dir_all(&directory)
            .map_err(|error| format!("create {}: {error}", directory.display()))?;
    }
    let (arguments, missing) = server_arguments(layout, folders);
    for folder in missing {
        eprintln!(
            "ROZT: data folder {} is not available and is skipped",
            folder.display()
        );
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .map_err(|error| format!("bind a loopback port: {error}"))?;
    let address = listener
        .local_addr()
        .map_err(|error| format!("read the loopback address: {error}"))?;
    let (sender, failure) = mpsc::channel();
    std::thread::Builder::new()
        .name("rozt-server".into())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .thread_name("rozt-server-worker")
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    let _ = sender.send(format!("start the server runtime: {error}"));
                    return;
                }
            };
            let message = match runtime.block_on(newvolim_server::run_embedded(arguments, listener))
            {
                Ok(()) => "the ROZT server stopped".to_owned(),
                Err(error) => error.to_string(),
            };
            eprintln!("ROZT server: {message}");
            let _ = sender.send(message);
        })
        .map_err(|error| format!("start the server thread: {error}"))?;
    Ok(RunningServer { address, failure })
}

/// Wait until `/health` answers, the server reports a failure, or `timeout` passes.
pub(crate) fn wait_until_ready(server: &RunningServer, timeout: Duration) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(message) = server.failure.try_recv() {
            return Err(message);
        }
        if let Ok((200, _)) = http_request(server.address, "GET", "/health", None) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "the ROZT server did not answer within {} s",
                timeout.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Minimal HTTP/1.1 client for loopback health checks and the smoke test.
pub(crate) fn http_request(
    address: SocketAddr,
    method: &str,
    path: &str,
    json_body: Option<&str>,
) -> Result<(u16, String), String> {
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(2))
        .map_err(|error| format!("connect {address}: {error}"))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .map_err(|error| error.to_string())?;
    let body = json_body.unwrap_or("");
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nAccept: */*\r\n"
    );
    if json_body.is_some() {
        request.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    request.push_str("\r\n");
    request.push_str(body);
    stream
        .write_all(request.as_bytes())
        .map_err(|error| format!("send {method} {path}: {error}"))?;
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .map_err(|error| format!("read {method} {path}: {error}"))?;
    let split = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| format!("{method} {path}: malformed HTTP response"))?;
    let head = String::from_utf8_lossy(&response[..split]).into_owned();
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| format!("{method} {path}: missing HTTP status"))?;
    let mut payload = response[split + 4..].to_vec();
    if head
        .lines()
        .any(|line| line.eq_ignore_ascii_case("transfer-encoding: chunked"))
    {
        payload = dechunk(&payload);
    }
    Ok((status, String::from_utf8_lossy(&payload).into_owned()))
}

fn dechunk(mut input: &[u8]) -> Vec<u8> {
    let mut output = Vec::new();
    while let Some(end) = input.windows(2).position(|window| window == b"\r\n") {
        let size_text = String::from_utf8_lossy(&input[..end]);
        let Ok(size) = usize::from_str_radix(size_text.split(';').next().unwrap_or("").trim(), 16)
        else {
            break;
        };
        input = &input[end + 2..];
        if size == 0 || input.len() < size {
            break;
        }
        output.extend_from_slice(&input[..size]);
        input = &input[(size + 2).min(input.len())..];
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_source_ids_are_valid_and_unique() {
        let mut taken = Vec::new();
        for folder in [
            "/data/My Images",
            "/other/My Images",
            "/x/outputs",
            "/",
            "/a/é",
        ] {
            let id = catalog_source_id(Path::new(folder), &taken);
            assert!(!id.is_empty() && id.len() <= 64);
            assert!(id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'));
            assert!(!taken.contains(&id));
            taken.push(id);
        }
        assert_eq!(taken[0], "My-Images");
        assert_eq!(taken[1], "My-Images-2");
        assert_eq!(taken[2], "outputs-folder");
    }

    #[test]
    fn arguments_skip_missing_folders_and_keep_the_outputs_root() {
        let data = tempfile::tempdir().unwrap();
        let present = tempfile::tempdir().unwrap();
        let layout = ServerLayout {
            data_dir: data.path().to_owned(),
            page_dir: None,
            runner: PathBuf::from("rozt"),
        };
        let missing = data.path().join("gone");
        let (arguments, skipped) =
            server_arguments(&layout, &[present.path().to_owned(), missing.clone()]);
        assert_eq!(skipped, vec![missing]);
        let text: Vec<String> = arguments
            .iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        assert!(text
            .windows(2)
            .any(|pair| pair[0] == "--job-output-root" && pair[1].starts_with("outputs=")));
        assert_eq!(
            text.iter()
                .filter(|argument| *argument == "--catalog-source")
                .count(),
            1
        );
        assert!(text.contains(&"--job-runner".to_owned()));
    }

    #[test]
    fn chunked_bodies_are_reassembled() {
        assert_eq!(dechunk(b"3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n"), b"abcde");
    }
}
