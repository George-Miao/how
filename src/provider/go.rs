use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use super::{Confidence, Detection, DetectionContext, Provider};
use crate::util::{self, detect_paths, executable_name};

pub(super) struct Go;
pub(super) static PROVIDER: Go = Go;

impl Provider for Go {
    fn detect(&self, context: &DetectionContext<'_>) -> Option<Detection> {
        let bin_dirs = configured_bin_dirs();
        detect_paths(context, |path| detect_path(path, &bin_dirs))
    }

    fn discover(&self, context: &DetectionContext<'_>) -> Option<Detection> {
        let bin_dirs = discover_bin_dirs(context.probe);
        detect_paths(context, |path| detect_path(path, &bin_dirs))
    }
}

fn detect_path(path: &Path, bin_dirs: &[PathBuf]) -> Option<Detection> {
    let directory = bin_dirs
        .iter()
        .find(|directory| util::executable_is_in(path, directory))?;
    Some(Detection::path(
        "Go",
        executable_name(path),
        Confidence::Medium,
        format!(
            "executable is in Go install directory {}",
            directory.display()
        ),
    ))
}

fn configured_bin_dirs() -> Vec<PathBuf> {
    if let Some(gobin) = util::env_path("GOBIN") {
        return vec![gobin];
    }
    if let Some(gopath) = std::env::var_os("GOPATH").filter(|value| !value.is_empty()) {
        return gopath_bin_dirs(&gopath);
    }
    util::home_dir()
        .map(|home| vec![home.join("go/bin")])
        .unwrap_or_default()
}

fn discover_bin_dirs(probe: &dyn crate::command_probe::CommandProbe) -> Vec<PathBuf> {
    if let Some(gobin) = util::command_path(probe, "go", &["env", "GOBIN"])
        && !gobin.as_os_str().is_empty()
    {
        return vec![gobin];
    }
    util::command_output(probe, "go", &["env", "GOPATH"])
        .map(|gopath| gopath_bin_dirs(gopath.as_ref()))
        .unwrap_or_default()
}

fn gopath_bin_dirs(gopath: &OsStr) -> Vec<PathBuf> {
    util::path_list(gopath)
        .into_iter()
        .filter(|path| !path.as_os_str().is_empty())
        .map(|mut path| {
            path.push("bin");
            path
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_workspace_entries_do_not_claim_local_executables() {
        let gopath = std::env::join_paths(["", "first", "", "second", ""]).unwrap();
        let dirs = gopath_bin_dirs(&gopath);
        assert!(detect_path(Path::new("bin/tool"), &dirs).is_none());
        for root in ["first", "second"] {
            let tool = Path::new(root).join("bin").join("tool");
            assert!(detect_path(&tool, &dirs).is_some());
        }
    }
}
