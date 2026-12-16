use super::{Detection, DetectionContext, Provider};
use crate::util;

pub(super) struct Dpkg;
pub(super) static PROVIDER: Dpkg = Dpkg;

impl Provider for Dpkg {
    fn detect(&self, context: &DetectionContext<'_>) -> Option<Detection> {
        util::query_ownership(context, "dpkg-query", &["-S"], "dpkg", parse)
    }
}

fn parse(output: &str) -> Option<String> {
    output
        .lines()
        .next()?
        .split_once(": ")
        .map(|(package, _)| package.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_owner() {
        assert_eq!(parse("ripgrep: /usr/bin/rg").as_deref(), Some("ripgrep"));
    }

    #[test]
    fn preserves_architecture_when_path_contains_a_colon() {
        assert_eq!(
            parse("tools:amd64: /usr/lib/tools/check:cache").as_deref(),
            Some("tools:amd64")
        );
    }
}
