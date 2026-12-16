use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use super::{Confidence, Detection, DetectionContext, Provider};
use crate::util::{self, detect_paths, executable_name};

pub(super) struct Cargo;
pub(super) static PROVIDER: Cargo = Cargo;
static INSTALL_ROOT: OnceLock<Option<PathBuf>> = OnceLock::new();

impl Provider for Cargo {
    fn detect(&self, context: &DetectionContext<'_>) -> Option<Detection> {
        detect_paths(context, detect_path)
    }
}

fn detect_path(path: &Path) -> Option<Detection> {
    let root = install_root()?;
    util::executable_is_in(path, &root.join("bin")).then(|| {
        Detection::path(
            "Cargo",
            executable_name(path),
            Confidence::Medium,
            format!("executable is in Cargo install root {}", root.display()),
        )
    })
}

fn install_root() -> Option<&'static PathBuf> {
    INSTALL_ROOT
        .get_or_init(|| {
            util::env_path("CARGO_INSTALL_ROOT").or_else(|| {
                let cargo_home = util::env_path("CARGO_HOME")
                    .or_else(|| util::home_dir().map(|home| home.join(".cargo")))?;
                cargo_config_root(&cargo_home).or(Some(cargo_home))
            })
        })
        .as_ref()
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

    #[test]
    fn resolves_the_selected_config_relative_to_the_parent_of_cargo_home() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let home = std::env::temp_dir().join(format!("how-cargo-{}-{nonce}", std::process::id()));
        fs::create_dir(&home).unwrap();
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
