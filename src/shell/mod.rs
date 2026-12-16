mod bash;
mod fish;
mod nushell;
mod powershell;
mod tcsh;
mod zsh;

use std::env;
use std::ffi::{OsStr, OsString};
use std::path::Path;

use crate::command_probe::{self, CommandProbe, CommandSpec};
const COMMAND_ENV: &str = "HOW_ALIAS_COMMAND";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expansion {
    pub name: OsString,
    pub value: String,
}

trait Shell: Send + Sync {
    fn names(&self) -> &'static [&'static str];
    fn query(&self, probe: &dyn CommandProbe, program: &OsStr, command: &OsStr) -> Option<String>;
}

static SHELLS: &[&dyn Shell] = &[
    &zsh::SHELL,
    &bash::SHELL,
    &fish::SHELL,
    &nushell::SHELL,
    &powershell::SHELL,
    &tcsh::SHELL,
];

pub fn expand(command: &OsStr) -> (OsString, Vec<Expansion>) {
    expand_with(command, query)
}

fn expand_with(
    command: &OsStr,
    mut query: impl FnMut(&OsStr) -> Option<String>,
) -> (OsString, Vec<Expansion>) {
    let mut current = command.to_os_string();
    let mut expansions = Vec::<Expansion>::new();

    while let Some(value) = query(&current) {
        let Some(target) = first_word(&value) else {
            break;
        };
        expansions.push(Expansion {
            name: current,
            value,
        });
        current = target;
        let path = Path::new(&current);
        if path.is_absolute()
            || path.components().nth(1).is_some()
            || expansions.iter().any(|alias| alias.name == current)
        {
            break;
        }
    }

    (current, expansions)
}

fn query(command: &OsStr) -> Option<String> {
    let configured = env::var_os("SHELL")?;
    let path = Path::new(&configured);
    let name = path.file_stem()?.to_string_lossy();
    let shell = SHELLS.iter().find(|shell| {
        shell
            .names()
            .iter()
            .any(|candidate| name.eq_ignore_ascii_case(candidate))
    })?;
    let program = path
        .is_file()
        .then(|| configured.clone())
        .or_else(|| path.file_name().map(OsString::from))?;
    shell.query(command_probe::system(), &program, command)
}

fn query_output(
    probe: &dyn CommandProbe,
    program: &OsStr,
    command: &OsStr,
    script: &str,
) -> Option<std::sync::Arc<[u8]>> {
    probe.output(
        CommandSpec::new(program)
            .args(["-ic", script])
            .env(COMMAND_ENV, command),
    )
}

fn framed_value(output: &[u8]) -> Option<String> {
    let end = output.iter().rposition(|byte| *byte == 0)?;
    let start = output[..end].iter().rposition(|byte| *byte == 0)?;
    let value = String::from_utf8_lossy(&output[start + 1..end]).into_owned();
    (!value.is_empty()).then_some(value)
}

fn first_word(value: &str) -> Option<OsString> {
    shell_words(value).into_iter().next()
}

fn shell_words(value: &str) -> Vec<OsString> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut characters = value.chars();
    let mut quote = None;
    let mut started = false;

    while let Some(character) = characters.next() {
        match (quote, character) {
            (None, character) if character.is_whitespace() => {
                if started {
                    words.push(std::mem::take(&mut word).into());
                    started = false;
                }
            }
            (None, '\'' | '"') => {
                quote = Some(character);
                started = true;
            }
            (Some(active), character) if character == active => quote = None,
            (None | Some('"'), '\\') => {
                if let Some(escaped) = characters.next() {
                    // Preserve Windows path separators, including UNC prefixes.
                    if cfg!(windows) && !escaped.is_whitespace() && !matches!(escaped, '\'' | '"') {
                        word.push('\\');
                    }
                    word.push(escaped);
                    started = true;
                }
            }
            _ => {
                word.push(character);
                started = true;
            }
        }
    }

    if started {
        words.push(word.into());
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_alias_chains_without_evaluating_arguments() {
        let (target, expansions) = expand_with(OsStr::new("l"), |command| match command.to_str() {
            Some("l") => Some("ll -a".into()),
            Some("ll") => Some("'/opt/local/bin/eza' --long".into()),
            _ => panic!("an explicit target is not another alias"),
        });

        assert_eq!(target, "/opt/local/bin/eza");
        assert_eq!(expansions.len(), 2);
        assert_eq!(expansions[0].value, "ll -a");
    }

    #[test]
    fn self_alias_resolves_to_the_path_command() {
        let (target, expansions) = expand_with(OsStr::new("rg"), |_| Some("rg --hidden".into()));

        assert_eq!(target, "rg");
        assert_eq!(expansions.len(), 1);
    }

    #[test]
    fn extracts_quoted_command_path() {
        assert_eq!(
            first_word("  '/Applications/My Tool/bin/tool' --flag"),
            Some(OsString::from("/Applications/My Tool/bin/tool"))
        );
    }

    #[cfg(windows)]
    #[test]
    fn retains_windows_separators_in_explicit_targets() {
        assert_eq!(first_word(r".\bin\tool -q"), Some(r".\bin\tool".into()));
        assert_eq!(
            first_word(r#""C:\Program Files\tool" -q"#),
            Some(r"C:\Program Files\tool".into())
        );
    }

    #[test]
    fn splits_shell_quoted_words() {
        assert_eq!(
            shell_words("alias ll 'eza --long'"),
            ["alias", "ll", "eza --long"].map(OsString::from)
        );
    }
}
