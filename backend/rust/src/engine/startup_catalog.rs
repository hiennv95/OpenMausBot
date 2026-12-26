use rustix::fs::{AtFlags, CWD, Mode, OFlags, mkdirat, openat, renameat, unlinkat};
use rustix::io::Errno;
use serde::Serialize;
use serde_json::{Map, Value};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;

const FRESH_MS: f64 = 6.0 * 60.0 * 60_000.0;
const MAX_CACHE_BYTES: u64 = 4 * 1024 * 1024;
const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

#[derive(Debug, PartialEq, Serialize)]
pub struct ModelCatalog {
    pub default: String,
    pub(super) options: Vec<Map<String, Value>>,
}

impl ModelCatalog {
    /// Node marks older models for the picker only; `model-catalogs.json` never carries the mark.
    pub(super) fn without_older(mut self) -> Self {
        for option in &mut self.options {
            option.remove("older");
        }
        self
    }

    pub fn from_value(mut value: Value) -> Option<Self> {
        let Value::String(default) = value.get_mut("default")?.take() else {
            return None;
        };
        let Value::Array(options) = value.get_mut("options")?.take() else {
            return None;
        };
        if options.is_empty() {
            return None;
        }
        let options = options
            .into_iter()
            .map(model_option)
            .collect::<Option<_>>()?;
        Some(Self { default, options })
    }

    pub fn options(&self) -> &[Map<String, Value>] {
        &self.options
    }
}

fn model_option(value: Value) -> Option<Map<String, Value>> {
    let Value::Object(mut option) = value else {
        return None;
    };
    option.get("id")?.as_str()?;
    option.get("label")?.as_str()?;
    option.retain(|key, value| match key.as_str() {
        "id" | "label" | "provider" | "needsCliUpdate" => value.is_string(),
        "custom" | "loaded" | "older" | "orgBlocked" => value == true,
        "contextWindow" => value.is_number(),
        "effortLevels" => {
            let Some(levels) = value.as_array_mut() else {
                return false;
            };
            levels.retain(|level| {
                matches!(
                    level.as_str(),
                    Some("none" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra")
                )
            });
            !levels.is_empty()
        }
        "variants" => {
            let Some(variants) = value.as_array_mut() else {
                return false;
            };
            variants.retain_mut(|variant| {
                let Some(variant) = variant.as_object_mut() else {
                    return false;
                };
                variant.retain(|key, value| {
                    matches!(key.as_str(), "id" | "label") && value.is_string()
                });
                variant.len() == 2
            });
            !variants.is_empty()
        }
        _ => false,
    });
    Some(option)
}

#[derive(Debug, PartialEq)]
pub struct CacheEntry {
    pub catalog: ModelCatalog,
    pub checked_at: Option<f64>,
    pub build: Option<String>,
}

impl CacheEntry {
    pub fn from_value(mut value: Value) -> Option<Self> {
        let checked_at = value["checkedAt"].as_f64();
        let build = match value.get_mut("build").map(Value::take) {
            Some(Value::String(build)) => Some(build),
            _ => None,
        };
        let catalog = ModelCatalog::from_value(value)?.without_older();
        Some(Self {
            catalog,
            checked_at,
            build,
        })
    }

    pub fn fresh(
        &self,
        now: f64,
        build: &str,
        reopened: bool,
        model_config_mtime: Option<f64>,
    ) -> bool {
        !reopened
            && self.build.as_deref() == Some(build)
            && self.checked_at.is_some_and(|checked| {
                (0.0..FRESH_MS).contains(&(now - checked))
                    && model_config_mtime.is_none_or(|mtime| mtime <= checked)
            })
    }
}

fn filename(instance: &str) -> io::Result<String> {
    if instance.is_empty()
        || !instance
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(format!("{instance}.json"))
}

fn subdirectory(parent: &File, name: &str, create: bool) -> io::Result<File> {
    if create {
        match mkdirat(parent, name, Mode::RUSR | Mode::WUSR | Mode::XUSR) {
            Ok(()) | Err(Errno::EXIST) => (),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(File::from(openat(parent, name, DIRECTORY, Mode::empty())?))
}

fn directory(data: &File, source: &str, create: bool) -> io::Result<File> {
    let providers = subdirectory(data, "providers", create)?;
    subdirectory(&providers, source, create)
}

pub fn read(data: &Path, instance: &str) -> io::Result<Option<CacheEntry>> {
    let name = filename(instance)?;
    let root = match openat(CWD, data, DIRECTORY, Mode::empty()) {
        Ok(root) => File::from(root),
        Err(Errno::NOENT) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    read_from(&root, "engine-models", &name)
}

pub fn read_instance(root: &File, instance: &str) -> io::Result<Option<CacheEntry>> {
    read_from(root, "engine-models", &filename(instance)?)
}

pub fn read_official_codex(data: &File) -> io::Result<Option<CacheEntry>> {
    read_from(data, "codex-official", "models.json")
}

fn read_from(data: &File, source: &str, name: &str) -> io::Result<Option<CacheEntry>> {
    Ok(read_json(directory(data, source, false), name)?.and_then(CacheEntry::from_value))
}

pub fn read_provider_json(data: &File, name: &str) -> io::Result<Option<Value>> {
    read_json(subdirectory(data, "providers", false), name)
}

fn read_json(directory: io::Result<File>, name: &str) -> io::Result<Option<Value>> {
    let file = match directory.and_then(|dir| {
        openat(
            dir,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map(File::from)
        .map_err(io::Error::from)
    }) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if metadata.len() > MAX_CACHE_BYTES {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_CACHE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_CACHE_BYTES {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    Ok(serde_json::from_slice(&bytes).ok())
}

pub fn write(
    data: &Path,
    instance: &str,
    catalog: &ModelCatalog,
    observed_at: f64,
    build: &str,
    confirmed: bool,
) -> io::Result<()> {
    let checked_at = if confirmed { observed_at } else { 0.0 };
    let root = File::from(openat(CWD, data, DIRECTORY, Mode::empty())?);
    write_instance(&root, instance, catalog, checked_at, build)
}

pub fn write_instance(
    data: &File,
    instance: &str,
    catalog: &ModelCatalog,
    observed_at: f64,
    build: &str,
) -> io::Result<()> {
    write_to(
        data,
        "engine-models",
        instance,
        catalog,
        observed_at,
        build,
        || true,
    )
    .map(|_| ())
}

pub fn write_official_codex(
    data: &File,
    catalog: &ModelCatalog,
    observed_at: f64,
    build: &str,
    can_publish: impl FnOnce() -> bool,
) -> io::Result<bool> {
    write_to(
        data,
        "codex-official",
        "models",
        catalog,
        observed_at,
        build,
        can_publish,
    )
}

fn write_to(
    data: &File,
    source: &str,
    instance: &str,
    catalog: &ModelCatalog,
    checked_at: f64,
    build: &str,
    can_publish: impl FnOnce() -> bool,
) -> io::Result<bool> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct StoredCatalog<'a> {
        #[serde(flatten)]
        catalog: &'a ModelCatalog,
        checked_at: f64,
        build: &'a str,
    }

    let name = filename(instance)?;
    if !checked_at.is_finite() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let bytes = serde_json::to_vec(&StoredCatalog {
        catalog,
        checked_at,
        build,
    })?;
    if bytes.len() as u64 > MAX_CACHE_BYTES {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    let dir = directory(data, source, true)?;
    let staged = format!(".{}.tmp", uuid::Uuid::new_v4());
    let file = openat(
        &dir,
        staged.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )?;
    let result = File::from(file).write_all(&bytes).and_then(|()| {
        if !can_publish() {
            return Ok(false);
        }
        renameat(&dir, staged.as_str(), &dir, name.as_str())?;
        Ok(true)
    });
    if !matches!(result, Ok(true)) {
        let _ = unlinkat(&dir, staged.as_str(), AtFlags::empty());
    }
    result
}
