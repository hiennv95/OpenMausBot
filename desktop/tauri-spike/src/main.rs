use base64::Engine;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::http;
use tauri::webview::{PageLoadEvent, WebviewBuilder};
use tauri::window::WindowBuilder;
use tauri::{LogicalPosition, LogicalSize, Manager, RunEvent, WebviewUrl};

const OWNER_HEADER: &str = "x-openmausbot-desktop-owner";
const LISTENING: &str = "openmausbot server on http://127.0.0.1:";
const OWNER_WEBVIEW: &str = "main";
const SCHEME: &str = "omb";

fn epoch_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis()
}

fn mark(event: &str, detail: &str) {
    println!("spike {} {event} {detail}", epoch_ms());
}

fn owner_token() -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("system randomness");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

#[derive(Default)]
struct Readiness {
    port: Mutex<Option<Result<u16, String>>>,
    changed: Condvar,
}

impl Readiness {
    fn set(&self, value: Result<u16, String>) {
        *self.port.lock().unwrap() = Some(value);
        self.changed.notify_all();
    }

    fn wait(&self) -> Result<u16, String> {
        let guard = self.changed.wait_while(self.port.lock().unwrap(), |port| port.is_none()).unwrap();
        guard.clone().unwrap()
    }
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new().redirects(0).timeout(Duration::from_secs(10)).build()
}

fn call(request: ureq::Request, body: &[u8]) -> Result<ureq::Response, String> {
    match request.send_bytes(body) {
        Ok(response) | Err(ureq::Error::Status(_, response)) => Ok(response),
        Err(error) => Err(error.to_string()),
    }
}

fn wait_for_health(port: u16, pid: u32, deadline: Instant) -> Result<(), String> {
    let url = format!("http://127.0.0.1:{port}/api/health");
    loop {
        if Instant::now() > deadline {
            return Err("no /api/health answer before the deadline".into());
        }
        let Ok(response) = call(agent().get(&url), &[]) else {
            std::thread::sleep(Duration::from_millis(25));
            continue;
        };
        let ok = response.status() == 200;
        let text = response.into_string().map_err(|e| e.to_string())?;
        let body: serde_json::Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let ours = ok
            && body["app"] == "openmausbot"
            && body["pid"].as_u64() == Some(u64::from(pid))
            && body["static"].as_bool().unwrap_or(false);
        return if ours { Ok(()) } else { Err(format!("foreign owner on port {port}")) };
    }
}

fn browser_request(agent: &ureq::Agent, method: &str, port: u16, path: &str, token: &str) -> ureq::Request {
    let mut request = agent
        .request(method, &format!("http://127.0.0.1:{port}{path}"))
        .set("sec-fetch-site", "same-origin")
        .set(OWNER_HEADER, token);
    if !matches!(method, "GET" | "HEAD") {
        request = request.set("origin", &format!("http://127.0.0.1:{port}"));
    }
    request
}

fn wait_for_owner_session(port: u16, token: &str, deadline: Instant) -> Result<(), String> {
    let agent = agent();
    while Instant::now() < deadline {
        let response = call(browser_request(&agent, "GET", port, "/api/auth/session", token), &[])?;
        if response.status() == 200 {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Err("owner capability not accepted before the deadline".into())
}

fn start_backend(binary: &Path, data_dir: &Path, static_dir: &Path, token: &str, child_slot: &Mutex<Option<Child>>) -> Result<u16, String> {
    let mut child = Command::new(binary)
        .env_clear()
        .env("OMB_DESKTOP_PARENT", "1")
        .env("OMB_PORT", "0")
        .env("OMB_DATA_DIR", data_dir)
        .env("OMB_STATIC_DIR", static_dir)
        .current_dir(data_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| format!("spawn {}: {e}", binary.display()))?;
    let pid = child.id();
    mark("backend-spawned", &pid.to_string());
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut stdin = child.stdin.take().unwrap();
    *child_slot.lock().unwrap() = Some(child);

    let port = loop {
        let line = lines
            .next()
            .ok_or("backend exited before announcing its port")?
            .map_err(|e| e.to_string())?;
        if let Some(port) = line.strip_prefix(LISTENING).and_then(|rest| rest.parse::<u16>().ok()) {
            break port;
        }
    };
    std::thread::spawn(move || lines.for_each(drop));
    mark("backend-listening", &port.to_string());

    let deadline = Instant::now() + Duration::from_secs(4);
    wait_for_health(port, pid, deadline)?;
    mark("backend-health-pid-matched", &pid.to_string());

    // The owner capability crosses only this private pipe: never argv, env, a file, or the WebView.
    let frame = serde_json::json!({ "type": "openmausbot:desktop-mutation-token", "token": token });
    stdin
        .write_all(format!("{frame}\n").as_bytes())
        .and_then(|()| stdin.flush())
        .map_err(|e| format!("stdin transfer: {e}"))?;
    drop(stdin);
    wait_for_owner_session(port, token, deadline)?;
    mark("backend-owner-accepted", "");
    Ok(port)
}

fn plain(status: u16, text: &str) -> http::Response<Vec<u8>> {
    http::Response::builder()
        .status(status)
        .header("content-type", "text/plain")
        .body(text.as_bytes().to_vec())
        .unwrap()
}

/// Forwards one request from the owner WebView to the backend, adding the owner capability below JavaScript.
/// Security invariant: only the `main` webview may reach this proxy; any other webview (a browser pane) is refused.
fn proxy(label: &str, request: http::Request<Vec<u8>>, readiness: &Readiness, token: &str) -> http::Response<Vec<u8>> {
    if label != OWNER_WEBVIEW {
        mark("proxy-refused", &format!("{label} {}", request.uri()));
        return plain(403, "not the owner webview");
    }
    let port = match readiness.wait() {
        Ok(port) => port,
        Err(error) => return plain(502, &error),
    };
    let path = request.uri().path_and_query().map_or("/", |p| p.as_str());
    let agent = agent();
    let mut forwarded = browser_request(&agent, request.method().as_str(), port, path, token);
    for name in ["accept", "accept-language", "content-type", "cache-control", "if-none-match", "if-modified-since"] {
        if let Some(value) = request.headers().get(name).and_then(|v| v.to_str().ok()) {
            forwarded = forwarded.set(name, value);
        }
    }
    let response = match call(forwarded, request.body()) {
        Ok(response) => response,
        Err(error) => return plain(502, &error),
    };
    let mut builder = http::Response::builder().status(response.status());
    for name in response.headers_names() {
        if matches!(name.as_str(), "content-type" | "cache-control" | "etag" | "last-modified" | "content-language") {
            for value in response.all(&name) {
                builder = builder.header(name.as_str(), value);
            }
        }
    }
    let mut body = Vec::new();
    if let Err(error) = response.into_reader().read_to_end(&mut body) {
        return plain(502, &error.to_string());
    }
    builder.body(body).unwrap_or_else(|e| plain(502, &e.to_string()))
}

fn owner_url() -> url::Url {
    if cfg!(windows) {
        format!("http://{SCHEME}.localhost/").parse().unwrap()
    } else {
        format!("{SCHEME}://localhost/").parse().unwrap()
    }
}

fn reporting_webview(label: &str, url: WebviewUrl, reports: Arc<Mutex<Vec<String>>>, expected: usize) -> WebviewBuilder<tauri::Wry> {
    let page_label = label.to_owned();
    let report_label = label.to_owned();
    WebviewBuilder::new(label, url)
        .on_page_load(move |_, payload| {
            if payload.event() == PageLoadEvent::Finished {
                mark("page-load-finished", &format!("{page_label} {}", payload.url()));
            }
        })
        .on_navigation(move |url| {
            if url.host_str() != Some("spike.invalid") {
                return true;
            }
            let data = url.query_pairs().find(|(k, _)| k == "d").map(|(_, v)| v.into_owned()).unwrap_or_default();
            mark("report", &format!("{report_label} {data}"));
            let mut all = reports.lock().unwrap();
            all.push(report_label.clone());
            if all.len() == expected {
                mark("all-reports", "");
            }
            false
        })
}

fn main() {
    mark("main-entered", &std::process::id().to_string());
    let binary = PathBuf::from(std::env::var_os("OMB_BACKEND_BIN").expect("OMB_BACKEND_BIN: absolute path to omb-backend"));
    let static_dir = std::env::var_os("SPIKE_STATIC_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("static"));
    let hold = Duration::from_millis(std::env::var("SPIKE_HOLD_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(1500));

    let data_dir = std::env::temp_dir().join(format!("omb-tauri-spike-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&data_dir).expect("data dir");
    std::fs::write(data_dir.join("environment-id"), format!("{}\n", uuid::Uuid::new_v4())).expect("environment id");

    let token = Arc::new(owner_token());
    let readiness = Arc::new(Readiness::default());
    let child: Arc<Mutex<Option<Child>>> = Arc::default();
    let reports: Arc<Mutex<Vec<String>>> = Arc::default();

    let proxy_readiness = Arc::clone(&readiness);
    let proxy_token = Arc::clone(&token);
    let app = tauri::Builder::default()
        .register_asynchronous_uri_scheme_protocol(SCHEME, move |context, request, responder| {
            let label = context.webview_label().to_owned();
            let readiness = Arc::clone(&proxy_readiness);
            let token = Arc::clone(&proxy_token);
            std::thread::spawn(move || responder.respond(proxy(&label, request, &readiness, &token)));
        })
        .setup({
            let readiness = Arc::clone(&readiness);
            let child = Arc::clone(&child);
            let reports = Arc::clone(&reports);
            let data_dir = data_dir.clone();
            move |app| {
                let handle = app.handle().clone();
                let pane_reports = Arc::clone(&reports);
                std::thread::spawn(move || {
                    let reports = pane_reports;
                    let started = start_backend(&binary, &data_dir, &static_dir, &token, &child);
                    readiness.set(started.clone());
                    let port = match started {
                        Ok(port) => port,
                        Err(error) => {
                            mark("backend-failed", &error);
                            handle.exit(1);
                            return;
                        }
                    };
                    while handle.get_webview(OWNER_WEBVIEW).is_none() {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    let direct = format!("http://127.0.0.1:{port}/").parse().unwrap();
                    let pane = reporting_webview("pane", WebviewUrl::External(direct), Arc::clone(&reports), 2);
                    match handle.get_window("spike").map(|w| w.add_child(pane, LogicalPosition::new(0.0, 320.0), LogicalSize::new(900.0, 320.0))) {
                        Some(Ok(_)) => mark("pane-webview-created", ""),
                        other => mark("pane-webview-failed", &format!("{:?}", other.map(|r| r.err().map(|e| e.to_string())))),
                    }
                    let deadline = Instant::now() + Duration::from_secs(15);
                    while reports.lock().unwrap().len() < 2 && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    std::thread::sleep(hold);
                    handle.exit(0);
                });

                let window = WindowBuilder::new(app, "spike")
                    .title("OpenMausBot Tauri spike")
                    .inner_size(900.0, 640.0)
                    .build()?;
                mark("window-created", "");
                window.add_child(
                    reporting_webview(OWNER_WEBVIEW, WebviewUrl::CustomProtocol(owner_url()), reports, 2),
                    LogicalPosition::new(0.0, 0.0),
                    LogicalSize::new(900.0, 320.0),
                )?;
                mark("owner-webview-created", "");
                Ok(())
            }
        })
        .build(tauri::generate_context!())
        .expect("tauri app");

    app.run(move |_, event| {
        if let RunEvent::Exit = event {
            if let Some(mut child) = child.lock().unwrap().take() {
                unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
                let deadline = Instant::now() + Duration::from_secs(2);
                while child.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(20));
                }
                let _ = child.kill();
                let _ = child.wait();
            }
            let _ = std::fs::remove_dir_all(&data_dir);
            mark("exited", "");
        }
    });
}
