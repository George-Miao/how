use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use snafu::OptionExt;

use crate::error::{CommandNotFoundSnafu, Error, NotExecutableSnafu, PathNotSetSnafu};
use crate::shell::{self, Expansion};

pub struct Resolution {
    pub executable: PathBuf,
    pub aliases: Vec<Expansion>,
}

pub fn resolve(command: &OsStr, all: bool) -> Result<Vec<Resolution>, Error> {
    let path = Path::new(command);
    if is_explicit(path) {
        return resolve_explicit(path, Vec::new());
    }

    let (command, aliases) = shell::expand(command);
    resolve_in(&command, aliases, all, || std::env::var_os("PATH"))
}

fn is_explicit(path: &Path) -> bool {
    path.is_absolute() || path.components().nth(1).is_some()
}

fn resolve_explicit(path: &Path, aliases: Vec<Expansion>) -> Result<Vec<Resolution>, Error> {
    let executable = explicit_executable(path).with_context(|| NotExecutableSnafu {
        path: path.to_path_buf(),
    })?;
    Ok(vec![Resolution {
        executable,
        aliases,
    }])
}

fn explicit_executable(path: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    if path.extension().is_none()
        && let (Some(parent), Some(name)) = (path.parent(), path.file_name())
    {
        let extensions = std::env::var_os("PATHEXT").unwrap_or_default();
        return executable_names(name, &extensions.to_string_lossy())
            .map(|name| parent.join(name))
            .find(|candidate| is_executable(candidate));
    }
    is_executable(path).then(|| path.to_path_buf())
}

fn resolve_in(
    command: &OsStr,
    aliases: Vec<Expansion>,
    all: bool,
    path: impl FnOnce() -> Option<OsString>,
) -> Result<Vec<Resolution>, Error> {
    // An alias can end at an explicit path even though its name was bare.
    // Never join a relative target to an unrelated PATH directory.
    let target = Path::new(command);
    if is_explicit(target) {
        return resolve_explicit(target, aliases);
    }

    let path_variable = path().context(PathNotSetSnafu)?;
    let directories = std::env::split_paths(&path_variable);
    #[cfg(windows)]
    if target.extension().is_none() {
        let extensions = std::env::var_os("PATHEXT").unwrap_or_default();
        let names: Vec<_> = executable_names(command, &extensions.to_string_lossy()).collect();
        let candidates = directories.flat_map(|dir| names.iter().map(move |name| dir.join(name)));
        return resolve_candidates(command, aliases, all, candidates);
    }

    let candidates = directories.map(|mut directory| {
        directory.push(command);
        directory
    });
    resolve_candidates(command, aliases, all, candidates)
}

fn resolve_candidates(
    command: &OsStr,
    aliases: Vec<Expansion>,
    all: bool,
    candidates: impl Iterator<Item = PathBuf>,
) -> Result<Vec<Resolution>, Error> {
    let mut executables = candidates.filter(|candidate| is_executable(candidate));
    let executable = executables.next().with_context(|| CommandNotFoundSnafu {
        command: command.to_owned(),
    })?;
    let mut matches = vec![Resolution {
        executable,
        aliases,
    }];
    if all {
        let mut seen = HashSet::from([matches[0].executable.clone()]);
        for executable in executables {
            if seen.insert(executable.clone()) {
                matches.push(Resolution {
                    executable,
                    aliases: matches[0].aliases.clone(),
                });
            }
        }
    }
    Ok(matches)
}

cfg_select! {
    windows => {
        fn executable_names(command: &OsStr, extensions: &str) -> impl Iterator<Item = OsString> {
            let extensions = if extensions.trim_matches(';').is_empty() {
                ".COM;.EXE;.BAT;.CMD"
            } else {
                extensions
            };
            extensions
                .split(';')
                .filter(|ext| !ext.is_empty())
                .map(move |ext| {
                    let mut name = OsString::with_capacity(command.len() + ext.len());
                    name.push(command);
                    name.push(ext);
                    name
                })
        }

        pub(crate) fn is_executable(path: &Path) -> bool {
            path.is_file()
        }
    }
    unix => {
        pub(crate) fn is_executable(path: &Path) -> bool {
            use std::os::unix::fs::PermissionsExt;

            std::fs::metadata(path)
                .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
        }
    }
    _ => {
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

    fn resolve_alias(
        target: &OsStr,
        all: bool,
        path: impl FnOnce() -> Option<OsString>,
    ) -> Result<Vec<PathBuf>, Error> {
        let alias = Expansion {
            name: "alias".into(),
            value: target.to_string_lossy().into_owned(),
        };
        let found = resolve_in(target, vec![alias.clone()], all, path)?;
        Ok(found
            .into_iter()
            .map(|resolution| {
                assert_eq!(resolution.aliases, std::slice::from_ref(&alias));
                resolution.executable
            })
            .collect())
    }

    #[test]
    fn relative_alias_ignores_path_shadows() {
        let fixture = Fixture::new("relative");
        let target = fixture.executable("my tools/foo.exe");
        let bin = fixture.0.join("bin");
        fixture.executable(Path::new("bin").join(&target));
        let found = resolve_alias(target.as_os_str(), true, || Some(bin.into_os_string())).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].as_os_str(), target.as_os_str());
    }

    #[test]
    fn absolute_alias_needs_no_search_path() {
        let target = env::current_exe().unwrap();
        let found = resolve_alias(target.as_os_str(), true, || None).unwrap();
        assert_eq!(found, [target]);
    }

    #[cfg(windows)]
    #[test]
    fn explicit_alias_uses_executable_extensions_without_path() {
        let fixture = Fixture::new("extensions");
        let tool = fixture.executable("my tools/tool.EXE");
        fs::write(&tool, b"local tool").unwrap();
        let found = resolve_alias(tool.with_extension("").as_os_str(), true, || None).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(fs::read(&found[0]).unwrap(), b"local tool");
    }

    #[cfg(windows)]
    #[test]
    fn executable_extensions_preserve_order_and_only_default_for_empty_lists() {
        let command = OsStr::new("tool");
        let names = executable_names(command, ";.cmd;;.EXE;suffix;").collect::<Vec<_>>();
        assert_eq!(names, ["tool.cmd", "tool.EXE", "toolsuffix"]);
        let names = executable_names(command, ";;").collect::<Vec<_>>();
        assert_eq!(names, ["tool.COM", "tool.EXE", "tool.BAT", "tool.CMD"]);
    }

    #[cfg(unix)]
    #[test]
    fn search_preserves_non_utf8_directory_and_command() {
        use std::os::unix::ffi::OsStrExt;

        let fixture = Fixture::new("non-utf8");
        let directory = Path::new(OsStr::from_bytes(b"bin-\xfe"));
        let command = OsStr::from_bytes(b"tool-\xff");
        let target = fixture.executable(directory.join(command));
        let path = target.parent().unwrap().as_os_str().to_owned();
        let found = resolve_in(command, Vec::new(), false, || Some(path)).unwrap();
        assert_eq!(found[0].executable.as_os_str(), target.as_os_str());
    }

    #[test]
    fn invalid_explicit_alias_reports_the_target_without_searching_path() {
        let missing = env::current_exe().unwrap().join("missing.exe");
        let result = resolve_alias(missing.as_os_str(), false, || {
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
        let found = resolve_alias(command, false, || Some(path.clone())).unwrap();
        assert_eq!(found, std::slice::from_ref(&first));

        let found = resolve_alias(command, true, || Some(path)).unwrap();
        assert_eq!(found, [first, second]);
    }

    #[test]
    fn missing_bare_alias_distinguishes_unset_path_from_no_matches() {
        let missing = OsStr::new("missing.exe");
        let unset = resolve_alias(missing, false, || None);
        assert!(matches!(unset, Err(Error::PathNotSet)));

        let fixture = Fixture::new("empty");
        let absent = resolve_alias(missing, true, || Some(fixture.0.clone().into()));
        assert!(
            matches!(absent, Err(Error::CommandNotFound { command }) if command == "missing.exe")
        );
    }
}
