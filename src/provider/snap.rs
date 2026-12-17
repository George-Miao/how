use std::path::{Component, Path};

use super::{Confidence, Detection, DetectionContext, Provider};
use crate::util::detect_paths;

pub(super) struct Snap;
pub(super) static PROVIDER: Snap = Snap;

impl Provider for Snap {
    fn detect(&self, context: &DetectionContext<'_>) -> Option<Detection> {
        detect_paths(context, detect_path)
    }
}

fn detect_path(path: &Path) -> Option<Detection> {
    let relative = path
        .strip_prefix("/snap")
        .or_else(|_| path.strip_prefix("/var/lib/snapd/snap"))
        .ok()?;
    // The invoked path may escape the mount even when its prefix matches.
    if relative
        .components()
        .any(|part| part == Component::ParentDir)
    {
        return None;
    }

    let mut parts = relative.iter();
    let package = parts.next()?.to_str()?;
    if package == "bin" {
        let name = parts.next()?.to_str()?;
        if parts.next().is_some() || !is_launcher(name) {
            return None;
        }
        return Some(Detection::path(
            "Snap",
            Some(name.to_owned()),
            Confidence::High,
            "executable is exposed through a Snap bin directory",
        ));
    }

    if !is_instance(package) {
        return None;
    }
    let mounted = match parts.next()?.to_str()? {
        "current" => true,
        // Components mount at components/mnt/<name>/<revision> and are
        // linked from components/<snap-revision>/<name>.
        "components" => {
            let slot = parts.next()?.to_str()?;
            let component = parts.next()?.to_str()?;
            let revision = if slot == "mnt" {
                parts.next()?.to_str()?
            } else {
                slot
            };
            is_snap_name(component) && is_revision(revision)
        }
        revision => is_revision(revision),
    };
    if !mounted || parts.next().is_none() {
        return None;
    }

    Some(Detection::path(
        "Snap",
        Some(package.to_owned()),
        Confidence::High,
        "target lives in a mounted Snap package",
    ))
}

// snapd permits aliases that are not valid snap or instance names.
fn is_launcher(name: &str) -> bool {
    name.as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn is_instance(package: &str) -> bool {
    let Some((name, key)) = package.split_once('_') else {
        return is_snap_name(package);
    };
    is_snap_name(name) && key.len() <= 10 && is_name_part(key)
}

fn is_snap_name(name: &str) -> bool {
    (2..=40).contains(&name.len())
        && name.bytes().any(|b| b.is_ascii_lowercase())
        && name.split('-').all(is_name_part)
}

fn is_name_part(part: &str) -> bool {
    !part.is_empty()
        && part
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

fn is_revision(revision: &str) -> bool {
    let number = revision.strip_prefix('x').unwrap_or(revision);
    matches!(number.as_bytes(), [b'1'..=b'9', rest @ ..] if rest.iter().all(u8::is_ascii_digit))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_projects_and_snap_data_directories() {
        for path in [
            "/home/me/src/snap/.venv/bin/tool",
            "/home/me/src/snap/bin/tool",
            "/home/me/snap/editor/common/bin/tool",
            "/var/snap/editor/42/bin/tool",
            "/mirror/var/lib/snapd/snap/editor/42/tool",
            "snap/bin/tool",
            "snap/editor/current/tool",
        ] {
            assert!(detect_path(Path::new(path)).is_none(), "{path}");
        }
    }

    #[test]
    fn requires_a_direct_launcher_or_a_file_inside_a_mount() {
        for path in [
            "/snap/bin",
            "/snap/bin/nested/tool",
            "/var/lib/snapd/snap/bin/nested/tool",
            "/snap/editor/common/bin/tool",
            "/snap/editor/42",
            "/snap/editor/x0/tool",
            "/snap/editor/current/../../../usr/bin/tool",
        ] {
            assert!(detect_path(Path::new(path)).is_none(), "{path}");
        }
    }

    #[test]
    fn rejects_invalid_launchers_and_instance_names() {
        for path in [
            "/snap/bin/.helper",
            "/snap/bin/alias+helper",
            "/snap/.venv/current/bin/tool",
            "/snap/123/42/tool",
            "/snap/bad--name/42/tool",
            "/snap/editor_bad_key/42/tool",
        ] {
            assert!(detect_path(Path::new(path)).is_none(), "{path}");
        }
    }

    #[test]
    fn components_require_a_snap_name_and_a_numbered_revision() {
        for path in [
            "/snap/editor/components/mnt/plugin/current/tool",
            "/snap/editor/components/current/plugin/tool",
            "/snap/editor/components/mnt/plugin/x0/tool",
            "/snap/editor/components/42/plugin_beta/tool",
        ] {
            assert!(detect_path(Path::new(path)).is_none(), "{path}");
        }
    }

    #[test]
    fn keeps_launcher_names_when_they_resolve_to_snap() {
        for (path, name) in [
            ("/snap/bin/alias", "alias"),
            ("/snap/bin/Editor_2.view-file", "Editor_2.view-file"),
            ("/var/lib/snapd/snap/bin/editor.view", "editor.view"),
        ] {
            let detection = detect(path, "/usr/bin/snap");
            assert_eq!(detection.provenance.package.as_deref(), Some(name));
        }
    }

    #[test]
    fn prefers_the_mounted_instance_over_the_launcher() {
        for target in [
            "/snap/editor_beta/current/bin/tool",
            "/var/lib/snapd/snap/editor_beta/42/snap/bin/tool",
            "/snap/editor_beta/x1/tool",
            "/snap/editor_beta/components/mnt/plugin/5/tool",
            "/snap/editor_beta/components/42/plugin/tool",
            "/snap/editor_beta/components/mnt/extra-tools/x1/tool",
        ] {
            let detection = detect("/snap/bin/alias", target);
            assert_eq!(
                detection.provenance.package.as_deref(),
                Some("editor_beta"),
                "{target}"
            );
        }
    }

    fn detect(executable: &str, resolved: &str) -> Detection {
        let detection = PROVIDER
            .detect(&DetectionContext {
                executable: Path::new(executable),
                resolved: Path::new(resolved),
                probe: crate::command_probe::system(),
            })
            .expect("Snap detection");
        assert_eq!(detection.manager, "Snap");
        assert_eq!(detection.confidence, Confidence::High);
        detection
    }
}
