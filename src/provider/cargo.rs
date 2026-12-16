use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, OnceLock};

use serde::Deserialize;

use super::{Confidence, Detection, DetectionContext, Provider};
use crate::util::{self, detect_paths, executable_name};

pub(super) struct Cargo;
pub(super) static PROVIDER: Cargo = Cargo;
static INSTALL_ROOT: LazyLock<Option<InstallRoot>> = LazyLock::new(install_root);

impl Provider for Cargo {
    fn detect(&self, context: &DetectionContext<'_>) -> Option<Detection> {
        let root = INSTALL_ROOT.as_ref()?;
        detect_paths(context, |path| root.detect(path))
    }
}

struct InstallRoot {
    path: PathBuf,
    bin: PathBuf,
    records: OnceLock<Option<Records>>,
}

fn install_root() -> Option<InstallRoot> {
    let path = util::env_path("CARGO_INSTALL_ROOT").or_else(|| {
        let cargo_home = util::env_path("CARGO_HOME")
            .or_else(|| util::home_dir().map(|home| home.join(".cargo")))?;
        cargo_config_root(&cargo_home).or(Some(cargo_home))
    })?;
    Some(InstallRoot::new(path))
}

impl InstallRoot {
    fn new(path: PathBuf) -> Self {
        Self {
            bin: path.join("bin"),
            path,
            records: OnceLock::new(),
        }
    }

    fn detect(&self, path: &Path) -> Option<Detection> {
        if !util::executable_is_in(path, &self.bin) {
            return None;
        }

        if let Some((name, version)) = self.owner(path) {
            let mut detection = Detection::ownership(
                "Cargo",
                name.to_owned(),
                "Cargo lists the executable in .crates2.json",
            );
            detection.provenance.version = Some(version.to_owned());
            return Some(detection);
        }

        Some(Detection::path(
            "Cargo",
            executable_name(path),
            Confidence::Medium,
            format!(
                "executable is in Cargo install root {}",
                self.path.display()
            ),
        ))
    }

    fn owner(&self, path: &Path) -> Option<(&str, &str)> {
        let name = path.file_name()?.to_str()?;
        let records = self.records.get_or_init(|| {
            let bytes = fs::read(self.path.join(".crates2.json")).ok()?;
            serde_json::from_slice(&bytes).ok()
        });
        // Cargo records installed filenames, including the Windows .exe suffix.
        let mut claims = records.as_ref()?.installs.iter().filter(|(_, install)| {
            install.bins.iter().any(|bin| {
                cfg_select! {
                    windows => bin.eq_ignore_ascii_case(name),
                    _ => bin == name,
                }
            })
        });
        let (id, _) = claims.next()?;
        // Conflicting records are not evidence of a unique owner.
        if claims.next().is_some() {
            return None;
        }
        package_id(id)
    }
}

#[derive(Deserialize)]
struct Records {
    installs: HashMap<String, Install>,
}

#[derive(Deserialize)]
struct Install {
    bins: Vec<String>,
}

fn package_id(id: &str) -> Option<(&str, &str)> {
    let (name, rest) = id.split_once(' ')?;
    let (version, source) = rest.split_once(' ')?;
    // The parenthesized source can contain spaces and private URLs.
    let (kind, location) = source
        .strip_prefix('(')?
        .strip_suffix(')')?
        .split_once('+')?;
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
        || semver::Version::parse(version).is_err()
        || !matches!(
            kind,
            "registry" | "sparse" | "git" | "path" | "directory" | "local-registry"
        )
        || location.trim().is_empty()
    {
        return None;
    }
    Some((name, version))
}

fn cargo_config_root(cargo_home: &Path) -> Option<PathBuf> {
    // Cargo prefers the extensionless file and never merges the two.
    let config = match fs::read_to_string(cargo_home.join("config")) {
        Ok(config) => config,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::read_to_string(cargo_home.join("config.toml")).ok()?
        }
        Err(_) => return None,
    };
    let root = parse_install_root(&config)?;
    // Cargo still treats bare names as relative to the working directory.
    if Path::new(root).is_absolute() || !root.contains(std::path::is_separator) {
        return Some(PathBuf::from(root));
    }
    Some(cargo_home.parent()?.join(root))
}

fn parse_install_root(config: &str) -> Option<&str> {
    let mut in_install = false;
    for raw_line in config.lines() {
        let line = raw_line.split('#').next()?.trim();
        if line.starts_with('[') {
            in_install = line == "[install]";
            continue;
        }
        let value = if in_install {
            let Some(value) = line.strip_prefix("root") else {
                continue;
            };
            let Some(value) = value.trim_start().strip_prefix('=') else {
                continue;
            };
            value
        } else if let Some(value) = line.strip_prefix("install.root") {
            value.trim_start().strip_prefix('=')?
        } else {
            continue;
        };
        let value = value.trim().trim_matches(['\"', '\'']);
        if !value.is_empty() {
            return Some(value);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;
    use crate::provider::Mechanism;

    fn temp_root(label: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let pid = std::process::id();
        let root = std::env::temp_dir().join(format!("how-cargo-{label}-{pid}-{nonce}"));
        fs::create_dir(&root).unwrap();
        root
    }

    #[test]
    fn looks_up_only_direct_bin_children_and_reuses_the_install_records() {
        let root = InstallRoot::new(temp_root("tracked"));
        assert!(root.detect(&root.path.join("other/rg")).is_none());
        fs::write(
            root.path.join(".crates2.json"),
            r#"{"installs":{
                "ripgrep 14.1.1 (registry+https://private.example/index)": {"bins":["rg.exe"]},
                "tools 0.3.0-rc.1+local (path+file:///private path)": {"bins":["a","b"]}
            }}"#,
        )
        .unwrap();

        let rg = root.detect(&root.bin.join("rg.exe")).unwrap();
        assert_eq!(rg.provenance.package.as_deref(), Some("ripgrep"));
        assert_eq!(rg.provenance.version.as_deref(), Some("14.1.1"));
        assert_eq!(rg.confidence, Confidence::High);
        assert_eq!(rg.mechanism, Mechanism::PackageDatabase);
        assert!(!rg.detail.contains("private"));

        fs::remove_file(root.path.join(".crates2.json")).unwrap();
        for bin in ["a", "b"] {
            let tool = root.detect(&root.bin.join(bin)).unwrap();
            assert_eq!(tool.provenance.package.as_deref(), Some("tools"));
            assert_eq!(tool.provenance.version.as_deref(), Some("0.3.0-rc.1+local"));
            assert!(!tool.detail.contains("private"));
        }

        let upper = root.detect(&root.bin.join("RG.EXE")).unwrap();
        if cfg!(windows) {
            assert_eq!(upper, rg);
        } else {
            assert_eq!(upper.mechanism, Mechanism::PathConvention);
        }
        fs::remove_dir_all(root.path).unwrap();
    }

    #[test]
    fn preserves_path_evidence_without_a_unique_valid_claim() {
        let path = temp_root("untracked");
        for records in [
            None,
            Some("{"),
            Some(r#"{"installs":{}}"#),
            Some(r#"{"installs":{"tools 1.0.0 (registry+url)":{"bins":"rg"}}}"#),
            Some(r#"{"installs":{"tools 1.0.0 (registry+url)":{"bins":["rga","dir/rg"]}}}"#),
            Some(r#"{"installs":{"tools 1.0.0":{"bins":["rg"]}}}"#),
            Some(r#"{"installs":{"tools latest (path+file:///private)":{"bins":["rg"]}}}"#),
            Some(r#"{"installs":{"private/path 1.0.0 (registry+url)":{"bins":["rg"]}}}"#),
            Some(
                r#"{"installs":{
                    "one 1.0.0 (registry+url)":{"bins":["rg"]},
                    "two 2.0.0 (registry+url)":{"bins":["rg"]}
                }}"#,
            ),
            Some(
                r#"{"installs":{
                    "one 1.0.0 (registry+url)":{"bins":["rg"]},
                    "invalid":{"bins":["rg"]}
                }}"#,
            ),
        ] {
            if let Some(records) = records {
                fs::write(path.join(".crates2.json"), records).unwrap();
            }
            let root = InstallRoot::new(path.clone());
            let detection = root.detect(&root.bin.join("rg")).unwrap();
            assert_eq!(
                detection.mechanism,
                Mechanism::PathConvention,
                "{records:?}"
            );
            assert_eq!(detection.confidence, Confidence::Medium);
            assert_eq!(detection.provenance.package.as_deref(), Some("rg"));
            assert_eq!(detection.provenance.version, None);
        }
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn resolves_the_selected_config_relative_to_the_parent_of_cargo_home() {
        let home = temp_root("config");
        fs::write(
            home.join("config.toml"),
            "[install]\nroot = 'tools/binroot'",
        )
        .unwrap();
        assert_eq!(
            cargo_config_root(&home),
            Some(home.parent().unwrap().join("tools/binroot"))
        );

        let legacy = home.join("config");
        fs::write(&legacy, "install.root = 'local'").unwrap();
        assert_eq!(cargo_config_root(&home), Some(PathBuf::from("local")));

        fs::write(&legacy, "[build]\njobs = 2").unwrap();
        assert_eq!(cargo_config_root(&home), None);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn reads_install_root_from_cargo_config() {
        assert_eq!(
            parse_install_root("[install]\nroot = '/opt/cargo-tools'\n"),
            Some("/opt/cargo-tools")
        );
    }
}
