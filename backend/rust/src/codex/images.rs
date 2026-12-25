//! Pictures in a turn's input, as data URLs: Codex runs where the attachments folder is not readable, so the server reads the
//! file and sends it inline (codex-cli 0.160.1 and 0.164.0 accept it on turn/start). Pinned Node: `codex-images.ts`.
//! Security invariant: never bind the attachments folder into the box to make a path readable; it holds every conversation's files.
use base64::Engine;
use serde_json::{Value, json};
use std::io::ErrorKind;

/// One image already admitted to the private attachment store.
#[derive(Debug, PartialEq, Clone)]
pub struct Image {
    pub path: String,
    pub mime: String,
}

const MIMES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

impl Image {
    pub fn parse(value: &Value) -> Result<Self, String> {
        let (Some(path), Some(mime)) = (value["path"].as_str(), value["mime"].as_str()) else {
            return Err("A turn image needs a path and a mime type.".into());
        };
        if !MIMES.contains(&mime) {
            return Err(format!("The image type {mime:?} is not supported."));
        }
        Ok(Self {
            path: path.to_owned(),
            mime: mime.to_owned(),
        })
    }
}

/// Node's words for the errors `readFile` throws, which the turn reports as its failure.
fn failure(error: &std::io::Error, path: &str) -> String {
    match error.kind() {
        ErrorKind::NotFound => format!("ENOENT: no such file or directory, open '{path}'"),
        ErrorKind::PermissionDenied => format!("EACCES: permission denied, open '{path}'"),
        _ if error.raw_os_error() == Some(21) => {
            format!("EISDIR: illegal operation on a directory, read '{path}'")
        }
        _ => format!("{error}"),
    }
}

/// The file's bytes in base64, or the words the turn fails with.
pub(crate) async fn read(image: &Image) -> Result<String, String> {
    let bytes = tokio::fs::read(&image.path)
        .await
        .map_err(|error| failure(&error, &image.path))?;
    Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
}

pub(super) async fn inputs(images: &[Image]) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    for image in images {
        let data = read(image).await?;
        out.push(json!({"type": "image", "url": format!("data:{};base64,{data}", image.mime)}));
    }
    Ok(out)
}
