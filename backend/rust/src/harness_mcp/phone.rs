use super::json::Json;
use crate::engine::probe_process::ProbeProcess;
use axum::{
    body::{Body, to_bytes},
    http::{Request, header},
};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::{os::unix::fs::PermissionsExt, path::PathBuf, time::Duration};
use tokio::{io::AsyncReadExt, net::TcpStream, process::Command};

const REVOKED: &str = "This turn no longer has phone access. Start a new turn to use the phone.";
const BUSY: &str = "Another thread is using the phone. This call was not performed. Pause phone work until that thread finishes, then read the screen again before acting.";
const UNREACHABLE: &str = "OpenMausBot could not be reached to reserve the phone. This call was not performed; try again.";
const UNRESERVED: &str = "OpenMausBot could not reserve the phone for this call. This call was not performed; try again, or start a new turn if it keeps failing.";

fn executable(path: &std::path::Path) -> bool {
    path.metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

fn adb_path(env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = env("OMB_ADB_PATH").into_iter().map(PathBuf::from).collect();
    let platform = if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    if let Some(resources) = env("OMB_RESOURCES_PATH") {
        candidates.push(
            PathBuf::from(resources)
                .join("android-platform-tools")
                .join(platform)
                .join("adb"),
        );
    }
    for path in env("PATH")
        .unwrap_or_default()
        .split(':')
        .filter(|entry| !entry.is_empty())
    {
        candidates.push(PathBuf::from(path).join("adb"));
    }
    if let Some(home) = env("HOME") {
        candidates.push(PathBuf::from(home).join(if cfg!(target_os = "macos") {
            "Library/Android/sdk/platform-tools/adb"
        } else {
            "Android/Sdk/platform-tools/adb"
        }));
    }
    if cfg!(target_os = "macos") {
        candidates.extend([
            PathBuf::from("/opt/homebrew/bin/adb"),
            PathBuf::from("/usr/local/bin/adb"),
        ]);
    }
    candidates.into_iter().find(|path| executable(path))
}

fn devices(text: &str, selected: Option<&str>) -> Vec<Value> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.starts_with("List of devices attached") || line.starts_with("* daemon") {
                return None;
            }
            let mut fields = line.split_whitespace();
            let serial = fields.next()?;
            let state = fields.next()?;
            let connection = if serial.starts_with("emulator-") {
                "emulator"
            } else if serial.contains(':') || serial.starts_with("adb-") {
                "network"
            } else {
                "usb"
            };
            let paired = selected == Some(serial)
                && regex::Regex::new(r"^adb-[A-Za-z0-9_-]+\._adb-tls-connect\._tcp\.?$")
                    .unwrap()
                    .is_match(serial);
            if connection != "usb" && !(connection == "network" && paired) {
                return None;
            }
            let properties: std::collections::HashMap<_, _> = fields
                .filter_map(|field| field.split_once(':').filter(|(key, _)| !key.is_empty()))
                .collect();
            let model = properties
                .get("model")
                .or_else(|| properties.get("product"))
                .copied()
                .unwrap_or("Android device")
                .replace('_', " ");
            Some(json!({"serial": serial,"state": state,"connection": connection,"model": model}))
        })
        .collect()
}

async fn claim(env: &dyn Fn(&str) -> Option<String>) -> Result<(), String> {
    let url = env("OMB_HARNESS_URL").unwrap_or_default();
    let token = env("OMB_PHONE_TOKEN").unwrap_or_default();
    if url.trim().is_empty() || token.trim().is_empty() {
        return Ok(());
    }
    let result = async {
        let url = url::Url::parse(url.trim()).ok()?;
        if url.scheme() != "http"
            || url.host_str() != Some("127.0.0.1")
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return None;
        }
        let port = url.port_or_known_default()?;
        let socket = TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
            .await
            .ok()?;
        let (mut sender, connection) = http1::handshake(TokioIo::new(socket)).await.ok()?;
        tokio::spawn(connection);
        let request = Request::post("/api/internal/phone/claim")
            .header(header::HOST, format!("127.0.0.1:{port}"))
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {}", token.trim()))
            .body(Body::from("{}"))
            .ok()?;
        let response = sender.send_request(request).await.ok()?;
        let status = response.status().as_u16();
        let _ = to_bytes(Body::new(response.into_body()), 4096).await.ok()?;
        Some(status)
    };
    match tokio::time::timeout(Duration::from_secs(4), result).await {
        Ok(Some(200..=299)) => Ok(()),
        Ok(Some(401 | 403)) => Err(REVOKED.into()),
        Ok(Some(409)) => Err(BUSY.into()),
        Ok(Some(_)) => Err(UNRESERVED.into()),
        _ => Err(UNREACHABLE.into()),
    }
}

async fn discover(env: &dyn Fn(&str) -> Option<String>) -> Result<String, String> {
    claim(env).await?;
    let Some(adb) = adb_path(env) else {
        return Ok(serde_json::to_string_pretty(&json!({"available":false,"devices":[]})).unwrap());
    };
    let mut process = ProbeProcess::spawn(
        Command::new(&adb)
            .args(["devices", "-l"])
            .env_clear()
            .envs(
                ["PATH", "HOME", "TMPDIR"]
                    .into_iter()
                    .filter_map(|key| env(key).map(|value| (key, value))),
            )
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped()),
    )
    .map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            format!("spawn {} ENOENT", adb.display())
        } else {
            "Android device command could not start".to_owned()
        }
    })?;
    let mut stdout = process.take_stdout().unwrap().take(16 * 1024 * 1024 + 1);
    let mut stderr = process.take_stderr().unwrap().take(65537);
    let result = tokio::time::timeout(Duration::from_secs(12), async {
        let mut bytes = Vec::new();
        let mut errors = Vec::new();
        let capture = async {
            tokio::try_join!(
                stdout.read_to_end(&mut bytes),
                stderr.read_to_end(&mut errors)
            )?;
            Ok::<_, std::io::Error>(())
        };
        let (_, exit) = tokio::try_join!(capture, process.cleanup_on_exit())?;
        Ok::<_, std::io::Error>((bytes, errors, exit.code))
    })
    .await;
    process
        .finish()
        .await
        .map_err(|_| "Android device cleanup failed".to_owned())?;
    let (bytes, errors, code) = result
        .map_err(|_| "The Android device command timed out".to_owned())?
        .map_err(|_| "Android device command failed".to_owned())?;
    if bytes.len() > 16 * 1024 * 1024 {
        return Err("The Android device returned too much data".into());
    }
    if code != Some(0) {
        return Err(if errors.is_empty() {
            format!(
                "adb exited {}",
                code.map_or("null".into(), |code| code.to_string())
            )
        } else {
            String::from_utf8_lossy(&errors).trim().to_owned()
        });
    }
    Ok(serde_json::to_string_pretty(&json!({"available":true,"devices":devices(&String::from_utf8_lossy(&bytes),env("PH_ANDROID_SERIAL").as_deref())})).unwrap())
}

pub(super) fn status(env: &dyn Fn(&str) -> Option<String>) -> Json {
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| UNREACHABLE.to_owned())
        .and_then(|runtime| runtime.block_on(discover(env)));
    let (text, error) = match result {
        Ok(text) => (text, false),
        Err(text) => (text, true),
    };
    let mut value = json!({"content":[{"type":"text","text":text}]});
    if error {
        value["isError"] = json!(true);
    }
    serde_json::from_value(value).unwrap()
}
