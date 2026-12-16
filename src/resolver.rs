use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use snafu::{OptionExt, ensure};

use crate::error::{CommandNotFoundSnafu, Error, NotExecutableSnafu, PathNotSetSnafu};
use crate::shell::{self, Expansion};

pub struct Resolution {
    pub executable: PathBuf,
    pub aliases: Vec<Expansion>,
}

pub fn resolve(command: &OsStr, all: bool) -> Result<Vec<Resolution>, Error> {
    let path = Path::new(command);
    if path.components().count() > 1 || path.is_absolute() {
        let resolved = explicit_candidates(path)
            .into_iter()
            .find(|candidate| is_executable(candidate))
            .with_context(|| NotExecutableSnafu {
                path: path.to_path_buf(),
            })?;
        return Ok(vec![Resolution {
            executable: resolved,
            aliases: Vec::new(),
        }]);
    }

    let (command, aliases) = shell::expand(command);
    resolve_path(&command, all).map(|paths| {
        paths
            .into_iter()
            .map(|executable| Resolution {
                executable,
                aliases: aliases.clone(),
            })
            .collect()
    })
}

fn resolve_path(command: &OsStr, all: bool) -> Result<Vec<PathBuf>, Error> {
    resolve_in(command, all, || std::env::var_os("PATH"))
}

fn resolve_in(
    command: &OsStr,
    all: bool,
    path: impl FnOnce() -> Option<OsString>,
) -> Result<Vec<PathBuf>, Error> {
    // An alias can end at an explicit path even though its name was bare.
    // Never join a relative target to an unrelated PATH directory.
    let target = Path::new(command);
    if target.is_absolute() || target.components().nth(1).is_some() {
        let executable = explicit_candidates(target)
            .into_iter()
            .find(|candidate| is_executable(candidate))
            .with_context(|| NotExecutableSnafu {
                path: target.to_path_buf(),
            })?;
        return Ok(vec![executable]);
    }

    let path_variable = path().context(PathNotSetSnafu)?;
    let mut matches = Vec::new();
    let mut seen = HashSet::new();
    for directory in std::env::split_paths(&path_variable) {
        for candidate in command_candidates(&directory, command) {
            if !is_executable(&candidate) {
                continue;
            }
            if !all {
                return Ok(vec![candidate]);
            }
            if seen.insert(candidate.clone()) {
                matches.push(candidate);
            }
        }
    }

    ensure!(
        !matches.is_empty(),
        CommandNotFoundSnafu {
            command: command.to_owned()
        }
    );
    Ok(matches)
}

fn explicit_candidates(path: &Path) -> Vec<PathBuf> {
    #[cfg(windows)]
    if path.extension().is_none()
        && let (Some(parent), Some(name)) = (path.parent(), path.file_name())
    {
        return command_candidates(parent, name);
    }
    vec![path.to_owned()]
}

cfg_select! {
    windows => {
        fn command_candidates(directory: &Path, command: &OsStr) -> Vec<PathBuf> {
            use std::ffi::OsString;

            let path = Path::new(command);
            if path.extension().is_some() {
                return vec![directory.join(path)];
            }
            executable_extensions()
                .into_iter()
                .map(|extension| {
                    let mut name = OsString::from(command);
                    name.push(extension);
                    directory.join(name)
                })
                .collect()
        }

        fn executable_extensions() -> Vec<std::ffi::OsString> {
            use std::ffi::OsString;

            std::env::var_os("PATHEXT")
                .map(|extensions| {
                    extensions
                        .to_string_lossy()
                        .split(';')
                        .filter(|extension| !extension.is_empty())
                        .map(OsString::from)
                        .collect()
                })
                .filter(|extensions: &Vec<OsString>| !extensions.is_empty())
                .unwrap_or_else(|| {
                    [".COM", ".EXE", ".BAT", ".CMD"]
                        .map(OsString::from)
                        .to_vec()
                })
        }

        pub(crate) fn is_executable(path: &Path) -> bool {
            path.is_file()
        }
    }
    unix => {
        fn command_candidates(directory: &Path, command: &OsStr) -> Vec<PathBuf> {
            vec![directory.join(command)]
        }

        pub(crate) fn is_executable(path: &Path) -> bool {
            use std::os::unix::fs::PermissionsExt;

            std::fs::metadata(path)
                .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
        }
    }
    _ => {
        fn command_candidates(directory: &Path, command: &OsStr) -> Vec<PathBuf> {
            vec![directory.join(command)]
        }

        pub(crate) fn is_executable(path: &Path) -> bool {
            path.is_file()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{env, fs};

    use super::*;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new(name: &str) -> Self {
            let dir = PathBuf::from(format!("./.how-{name}-{}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }

        fn executable(&self, name: impl AsRef<Path>) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink(env::current_exe().unwrap(), &path).unwrap();
            #[cfg(not(unix))]
            fs::write(&path, []).unwrap();
            path
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn relative_alias_ignores_path_shadows() {
        let fixture = Fixture::new("relative");
        let target = fixture.executable("my tools/foo.exe");
        let bin = fixture.0.join("bin");
        fixture.executable(Path::new("bin").join(&target));
        let found = resolve_in(target.as_os_str(), true, || Some(bin.into_os_string())).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].as_os_str(), target.as_os_str());
    }

    #[test]
    fn absolute_alias_needs_no_search_path() {
        let target = env::current_exe().unwrap();
        let found = resolve_in(target.as_os_str(), true, || None).unwrap();
        assert_eq!(found, [target]);
    }

    #[cfg(windows)]
    #[test]
    fn explicit_alias_uses_executable_extensions_without_path() {
        let fixture = Fixture::new("extensions");
        let tool = fixture.executable("my tools/tool.EXE");
        fs::write(&tool, b"local tool").unwrap();
        let found = resolve_in(tool.with_extension("").as_os_str(), true, || None).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(fs::read(&found[0]).unwrap(), b"local tool");
    }

    #[test]
    fn invalid_explicit_alias_reports_the_target_without_searching_path() {
        let missing = env::current_exe().unwrap().join("missing.exe");
        let result = resolve_in(missing.as_os_str(), false, || {
            panic!("unexpected PATH lookup")
        });
        assert!(matches!(result, Err(Error::NotExecutable { path }) if path == missing));
    }

    #[test]
    fn bare_alias_obeys_path_order_and_all_deduplicates_matches() {
        let fixture = Fixture::new("bare");
        let first = fixture.executable("first/foo.exe");
        let second = fixture.executable("second/foo.exe");
        let path = env::join_paths([&first, &first, &second].map(|p| p.parent().unwrap())).unwrap();
        let command = OsStr::new("foo.exe");
        let found = resolve_in(command, false, || Some(path.clone())).unwrap();
        assert_eq!(found, std::slice::from_ref(&first));

        let found = resolve_in(command, true, || Some(path)).unwrap();
        assert_eq!(found, [first, second]);
    }

    #[test]
    fn missing_bare_alias_distinguishes_unset_path_from_no_matches() {
        let missing = OsStr::new("missing.exe");
        let unset = resolve_in(missing, false, || None);
        assert!(matches!(unset, Err(Error::PathNotSet)));

        let fixture = Fixture::new("empty");
        let absent = resolve_in(missing, true, || Some(fixture.0.clone().into()));
        assert!(
            matches!(absent, Err(Error::CommandNotFound { command }) if command == "missing.exe")
        );
    }
}
