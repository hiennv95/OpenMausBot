use super::*;
use rustix::fs::OFlags;
use std::{collections::BTreeMap, fs::OpenOptions, io::Read, os::unix::fs::OpenOptionsExt};

const FILE: &str = "section-contexts.json";
const LIMIT: u64 = 512 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Catalog {
    version: u8,
    #[serde(default)]
    sections: Vec<String>,
    contexts: BTreeMap<String, Value>,
    #[serde(default)]
    memory_keys: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ordered: Option<bool>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Department {
    pub(super) name: String,
    key: String,
}

impl Department {
    pub(super) fn new(name: String) -> Self {
        Self {
            name,
            key: format!("team:{}", Uuid::new_v4()),
        }
    }

    pub(super) fn ensure_registered(&self, directory: &Path) -> io::Result<()> {
        if let Some(file) = self.stage(directory)? {
            Self::publish(file, directory)?;
        }
        Ok(())
    }

    pub(super) fn stage(&self, directory: &Path) -> io::Result<Option<NamedTempFile>> {
        if !valid_name(&self.name)
            || self
                .key
                .strip_prefix("team:")
                .and_then(|key| Uuid::parse_str(key).ok())
                .is_none()
        {
            return Err(invalid("invalid department in bot append journal"));
        }
        let mut catalog = load(directory)?;
        if catalog.sections.contains(&self.name) {
            if catalog.memory_keys.get(&self.name) == Some(&self.key) {
                return Ok(None);
            }
            return Err(invalid(
                "department identity already belongs to another import",
            ));
        }
        catalog.sections.push(self.name.clone());
        catalog
            .memory_keys
            .insert(self.name.clone(), self.key.clone());
        let bytes = serde_json::to_vec(&catalog)?;
        if bytes.len() as u64 > LIMIT {
            return Err(invalid("department catalog exceeds the fixture limit"));
        }
        let mut file = NamedTempFile::new_in(directory)?;
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        Ok(Some(file))
    }

    pub(super) fn publish(file: NamedTempFile, directory: &Path) -> io::Result<()> {
        file.persist(directory.join(FILE))
            .map_err(|error| error.error)?;
        File::open(directory)?.sync_all()
    }
}

fn load(directory: &Path) -> io::Result<Catalog> {
    let opened = OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(directory.join(FILE));
    let file = match opened {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(Catalog {
                version: 1,
                sections: Vec::new(),
                contexts: BTreeMap::new(),
                memory_keys: BTreeMap::new(),
                ordered: None,
            });
        }
        Err(error) => return Err(error),
    };
    if !file.metadata()?.is_file() {
        return Err(invalid("department catalog must be a regular file"));
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(invalid("department catalog exceeds the fixture limit"));
    }
    let catalog: Catalog = serde_json::from_slice(&bytes)?;
    let names: HashSet<_> = catalog.sections.iter().collect();
    if catalog.version != 1
        || !catalog.contexts.is_empty()
        || catalog.ordered == Some(false)
        || names.len() != catalog.sections.len()
        || names.iter().any(|name| !valid_name(name))
        || catalog
            .memory_keys
            .iter()
            .any(|(name, key)| !names.contains(name) || key.is_empty())
    {
        return Err(invalid("department catalog falls outside the task fixture"));
    }
    Ok(catalog)
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name == name.trim() && name.encode_utf16().count() <= 60
}

pub fn department_names(lease: &WorkspaceLease) -> io::Result<Vec<String>> {
    Ok(load(lease.directory())?.sections)
}

/// Adds a department to the registered ones, as Node's `ensureSections` does; false when it is registered already.
pub fn register_department(lease: &WorkspaceLease, name: &str) -> io::Result<bool> {
    lease.ensure_current()?;
    let directory = lease.directory();
    if load(directory)?.sections.iter().any(|known| known == name) {
        return Ok(false);
    }
    Department::new(name.to_owned()).ensure_registered(directory)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write_catalog(dir: &Path, catalog: Value) {
        fs::write(dir.join(FILE), serde_json::to_vec(&catalog).unwrap()).unwrap();
    }

    #[test]
    fn registration_roundtrip_and_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let department = Department::new("Research".to_owned());
        department.ensure_registered(dir.path()).unwrap();
        assert_eq!(load(dir.path()).unwrap().sections, ["Research"]);
        department.ensure_registered(dir.path()).unwrap();

        let conflict = Department::new("Research".to_owned());
        assert!(conflict.stage(dir.path()).is_err());

        let other = Department::new("Ops".to_owned());
        other.ensure_registered(dir.path()).unwrap();
        assert_eq!(load(dir.path()).unwrap().sections, ["Research", "Ops"]);
    }

    #[test]
    fn invalid_departments_and_names_fail() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["", " padded ", &"x".repeat(61)] {
            let department = Department::new(name.to_owned());
            assert!(department.stage(dir.path()).is_err(), "{name:?}");
        }
        assert!(valid_name("Research"));
        assert!(valid_name(&"x".repeat(60)));
        assert!(!valid_name(&"x".repeat(61)));

        let broken = Department {
            name: "Research".to_owned(),
            key: "not-a-team-key".to_owned(),
        };
        assert!(broken.stage(dir.path()).is_err());
    }

    #[test]
    fn catalog_guards_reject_bad_files() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load(dir.path()).unwrap().sections.is_empty());

        for catalog in [
            serde_json::json!({ "version": 2, "sections": [], "contexts": {} }),
            serde_json::json!({ "version": 1, "sections": [], "contexts": { "x": 1 } }),
            serde_json::json!({ "version": 1, "sections": [], "contexts": {}, "ordered": false }),
            serde_json::json!({ "version": 1, "sections": ["A", "A"], "contexts": {} }),
            serde_json::json!({ "version": 1, "sections": ["A"], "contexts": {}, "memoryKeys": { "B": "k" } }),
            serde_json::json!({ "version": 1, "sections": ["A"], "contexts": {}, "memoryKeys": { "A": "" } }),
            serde_json::json!({ "version": 1, "sections": [" "], "contexts": {} }),
        ] {
            write_catalog(dir.path(), catalog.clone());
            assert!(load(dir.path()).is_err(), "{catalog}");
        }

        fs::remove_file(dir.path().join(FILE)).unwrap();
        fs::create_dir(dir.path().join(FILE)).unwrap();
        assert!(load(dir.path()).is_err());
        fs::remove_dir(dir.path().join(FILE)).unwrap();

        fs::write(dir.path().join(FILE), vec![b'x'; (LIMIT + 1) as usize]).unwrap();
        assert!(load(dir.path()).is_err());
    }

    #[test]
    fn non_regular_catalog_and_stage_limit_fail() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join(FILE);
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .output()
            .unwrap();
        assert!(load(dir.path()).is_err());
        fs::remove_file(&fifo).unwrap();

        let mut sections = Vec::new();
        loop {
            let name = format!("s{:05}-{}", sections.len(), "x".repeat(50));
            sections.push(name);
            write_catalog(
                dir.path(),
                serde_json::json!({ "version": 1, "sections": sections, "contexts": {} }),
            );
            if fs::metadata(dir.path().join(FILE)).unwrap().len() > LIMIT - 60 {
                break;
            }
        }
        let department = Department::new("Overflow".to_owned());
        assert!(department.stage(dir.path()).is_err());
    }
}
