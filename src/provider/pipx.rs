use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

use super::{Confidence, Detection, DetectionContext, Provider};
use crate::util::{self, detect_paths, executable_name};

pub(super) struct Pipx;
pub(super) static PROVIDER: Pipx = Pipx;

struct Locations {
    homes: Vec<PathBuf>,
    explicit_bins: Vec<PathBuf>,
}

impl Provider for Pipx {
    fn detect(&self, context: &DetectionContext<'_>) -> Option<Detection> {
        let locations = configured_locations();
        detect_paths(context, |path| detect_path(path, &locations))
    }

    fn discover(&self, context: &DetectionContext<'_>) -> Option<Detection> {
        if let Some(home) = pipx_value(context.probe, "PIPX_HOME") {
            let locations = Locations {
                homes: vec![home],
                explicit_bins: Vec::new(),
            };
            if let Some(detection) = detect_paths(context, |path| detect_path(path, &locations)) {
                return Some(detection);
            }
        }
        let home = pipx_global_value(context.probe, "PIPX_GLOBAL_HOME")?;
        let locations = Locations {
            homes: vec![home],
            explicit_bins: Vec::new(),
        };
        detect_paths(context, |path| detect_path(path, &locations))
    }
}

fn detect_path(path: &Path, locations: &Locations) -> Option<Detection> {
    for home in &locations.homes {
        let venvs = home.join("venvs");
        let Some(relative) = util::relative_to(path, &venvs) else {
            continue;
        };
        let mut parts = relative.components();
        let Some(Component::Normal(env)) = parts.next() else {
            continue;
        };
        if let Some(owner) = recorded_app(path, parts.as_path()) {
            return Some(owner);
        }
        return Some(Detection::path(
            "pipx",
            Some(env.to_string_lossy().into_owned()),
            Confidence::High,
            format!("target lives in pipx home {}", home.display()),
        ));
    }
    let bin = locations
        .explicit_bins
        .iter()
        .find(|bin| util::executable_is_in(path, bin))?;
    Some(Detection::path(
        "pipx",
        executable_name(path),
        Confidence::Medium,
        format!(
            "executable is in configured pipx bin directory {}",
            bin.display()
        ),
    ))
}

#[derive(Deserialize)]
struct Metadata {
    main_package: Package,

    #[serde(default)]
    injected_packages: HashMap<String, Package>,
}

#[derive(Deserialize)]
struct Package {
    package: String,
    package_version: String,
    apps: Vec<String>,
}

impl Package {
    fn lists(&self, script: &str) -> bool {
        self.apps.iter().any(|app| {
            cfg_select! {
                windows => app.eq_ignore_ascii_case(script),
                _ => app == script,
            }
        })
    }

    fn detection(self) -> Option<Detection> {
        // Only report a distribution name and version, never a path or
        // installer URL.
        let name = self.package.as_bytes();
        if !name.first()?.is_ascii_alphanumeric()
            || !name.last()?.is_ascii_alphanumeric()
            || !name
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(b))
        {
            return None;
        }
        let version = self.package_version.as_bytes();
        if !version.first()?.is_ascii_digit()
            || !version
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || b"._-+!".contains(b))
        {
            return None;
        }
        let mut detection = Detection::ownership(
            "pipx",
            self.package,
            "pipx lists the executable in pipx_metadata.json",
        );
        detection.provenance.version = Some(self.package_version);
        Some(detection)
    }
}

fn recorded_app(path: &Path, relative: &Path) -> Option<Detection> {
    // pipx records the original script name, not the suffixed link in
    // PIPX_BIN_DIR.
    let dir = relative.parent()?;
    let script = relative.file_name()?.to_str()?;
    let in_bin = cfg_select! {
        windows => dir.to_str()?.eq_ignore_ascii_case("Scripts"),
        _ => dir == Path::new("bin"),
    };
    if !in_bin {
        return None;
    }

    let record = path.parent()?.parent()?.join("pipx_metadata.json");
    if !record.is_file() {
        return None;
    }
    let metadata: Metadata = serde_json::from_slice(&fs::read(record).ok()?).ok()?;
    let mut owners = std::iter::once(metadata.main_package)
        .chain(metadata.injected_packages.into_values())
        .filter(|pkg| pkg.lists(script));
    let owner = owners.next()?;
    if owners.next().is_some() {
        return None;
    }
    owner.detection()
}

fn configured_locations() -> Locations {
    let mut homes = Vec::new();
    push_unique(
        &mut homes,
        util::env_path("PIPX_HOME").or_else(default_home),
    );
    push_unique(&mut homes, util::env_path("PIPX_GLOBAL_HOME"));
    if let Some(home) = util::home_dir() {
        push_unique(&mut homes, Some(home.join(".local/pipx")));
    }

    let mut explicit_bins = Vec::new();
    push_unique(&mut explicit_bins, util::env_path("PIPX_BIN_DIR"));
    push_unique(&mut explicit_bins, util::env_path("PIPX_GLOBAL_BIN_DIR"));
    Locations {
        homes,
        explicit_bins,
    }
}

fn pipx_value(probe: &dyn crate::command_probe::CommandProbe, name: &str) -> Option<PathBuf> {
    util::command_path(probe, "pipx", &["environment", "--value", name])
}

fn pipx_global_value(
    probe: &dyn crate::command_probe::CommandProbe,
    name: &str,
) -> Option<PathBuf> {
    util::command_path(probe, "pipx", &["environment", "--global", "--value", name])
}

fn default_home() -> Option<PathBuf> {
    cfg_select! {
        target_os = "macos" => {
            util::home_dir().map(|home| home.join("Library/Application Support/pipx"))
        }
        windows => util::env_path("LOCALAPPDATA").map(|home| home.join("pipx")),
        _ => util::env_path("XDG_DATA_HOME")
            .map(|path| path.join("pipx"))
            .or_else(|| util::home_dir().map(|home| home.join(".local/share/pipx"))),
    }
}

fn push_unique(paths: &mut Vec<PathBuf>, path: Option<PathBuf>) {
    if let Some(path) = path
        && !paths.contains(&path)
    {
        paths.push(path);
    }
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;
    use crate::provider::Mechanism;

    #[test]
    fn identifies_main_and_injected_apps_in_a_suffixed_environment() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let home = std::env::temp_dir().join(format!("how-pipx-{}-{nonce}", std::process::id()));
        let venv = home.join("venvs/toolkit-dev");
        fs::create_dir_all(&venv).unwrap();
        let locations = Locations {
            homes: vec![home.clone()],
            explicit_bins: Vec::new(),
        };
        let bin = if cfg!(windows) { "Scripts" } else { "bin" };
        let detect = |name: &str| detect_path(&venv.join(bin).join(name), &locations).unwrap();
        let record = venv.join("pipx_metadata.json");
        fs::write(
            &record,
            r#"{
                "main_package":{"package":"toolkit","package_version":"1.3rc2","apps":["tool","tk"]},
                "injected_packages":{
                    "extra":{"package":"extra","package_version":"2!4.0+local","apps":["fmt.exe"]}
                }
            }"#,
        )
        .unwrap();

        for (app, name, version) in [
            ("tk", "toolkit", "1.3rc2"),
            ("fmt.exe", "extra", "2!4.0+local"),
        ] {
            let result = detect(app);
            assert_eq!(result.mechanism, Mechanism::PackageDatabase);
            assert_eq!(result.provenance.package.as_deref(), Some(name));
            assert_eq!(result.provenance.version.as_deref(), Some(version));
        }
        assert_eq!(
            detect("FMT.EXE").provenance.version.is_some(),
            cfg!(windows)
        );
        for app in ["tool-dev", "subdir/tool", "python", "fmt"] {
            assert_eq!(detect(app).mechanism, Mechanism::PathConvention);
        }

        for data in [
            r#"{"main_package":{"package":"one","package_version":"1","apps":["tool"]},
                "injected_packages":{"two":{"package":"two","package_version":"2","apps":["tool"]}}}"#,
            r#"{"main_package":{"package":"toolkit","package_version":"","apps":["tool"]}}"#,
            "{",
        ] {
            fs::write(&record, data).unwrap();
            let fallback = detect("tool");
            assert_eq!(fallback.mechanism, Mechanism::PathConvention);
            assert_eq!(fallback.provenance.package.as_deref(), Some("toolkit-dev"));
            assert_eq!(fallback.provenance.version, None);
        }
        fs::remove_dir_all(home).unwrap();
    }
}
