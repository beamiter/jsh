//! Offline intent matching over recorded executions. Categories describe static
//! invocation shapes. Outcomes come from recorded exit codes.
use crate::execution::ExecutionRecord;
use crate::parser::ast::{Command, Word, WordPart};
use serde::Serialize;

const MAX_QUERY_BYTES: usize = 512;
const MAX_QUERY_TERMS: usize = 32;
const MAX_SOURCE_BYTES: usize = 4096;
const MAX_ARGV: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CommandCategory {
    Build,
    Test,
    Lint,
    Format,
    VersionControl,
    Dependency,
}
impl CommandCategory {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Build => "build",
            Self::Test => "test",
            Self::Lint => "lint",
            Self::Format => "format",
            Self::VersionControl => "version control",
            Self::Dependency => "dependency",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(super) struct SearchMatch {
    pub category: Option<CommandCategory>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    Failed,
    Succeeded,
    Unconfirmed,
}

#[derive(Clone, Debug)]
pub(super) struct SearchIntent {
    category: Option<CommandCategory>,
    outcome: Option<Outcome>,
    terms: Vec<String>,
}
impl SearchIntent {
    pub(super) fn parse(query: &str) -> Result<Self, &'static str> {
        if query.trim().is_empty()
            || query.len() > MAX_QUERY_BYTES
            || query.chars().any(char::is_control)
        {
            return Err("search query must be nonempty, control-free and at most 512 bytes");
        }
        let mut query = format!(" {} ", query.to_lowercase())
            .replace(" in this project ", " ")
            .replace(" version control ", " git ");
        for (phrase, intent) in [
            ("版本控制", " git "),
            ("静态检查", " lint "),
            ("构建", " build "),
            ("编译", " build "),
            ("测试", " test "),
            ("格式化", " format "),
            ("依赖", " dependency "),
            ("失败", " failed "),
            ("成功", " succeeded "),
            ("最近一次", " latest "),
            ("当前项目", " "),
            ("最近", " latest "),
            ("最新", " latest "),
            ("上次", " last "),
            ("命令", " commands "),
        ] {
            query = query.replace(phrase, intent);
        }
        let mut result = Self {
            category: None,
            outcome: None,
            terms: Vec::new(),
        };
        let tokens: Vec<_> = query.split_whitespace().collect();
        if tokens.len() > MAX_QUERY_TERMS {
            return Err("search query has too many terms");
        }
        for token in tokens {
            let token = token.trim_matches(|c: char| ",.!?:;，。！？：；".contains(c));
            if token.is_empty() {
                continue;
            }
            let category = match token {
                "build" | "builds" | "building" | "compile" | "compiles" | "compilation" => {
                    Some(CommandCategory::Build)
                }
                "test" | "tests" | "testing" => Some(CommandCategory::Test),
                "lint" | "lints" | "linting" => Some(CommandCategory::Lint),
                "format" | "formats" | "formatting" => Some(CommandCategory::Format),
                "git" | "vcs" | "version-control" => Some(CommandCategory::VersionControl),
                "dependency" | "dependencies" | "install" | "installs" => {
                    Some(CommandCategory::Dependency)
                }
                _ => None,
            };
            if let Some(category) = category {
                if result.category.is_some_and(|old| old != category) {
                    return Err("search query has conflicting command categories");
                }
                result.category = Some(category);
                continue;
            }
            let outcome = match token {
                "failed" | "failure" | "failures" | "failing" => Some(Outcome::Failed),
                "success" | "successful" | "succeeded" | "passed" | "passing" => {
                    Some(Outcome::Succeeded)
                }
                "unfinished" | "incomplete" | "unconfirmed" => Some(Outcome::Unconfirmed),
                _ => None,
            };
            if let Some(outcome) = outcome {
                if result.outcome.is_some_and(|old| old != outcome) {
                    return Err("search query has conflicting outcomes");
                }
                result.outcome = Some(outcome);
            } else if !matches!(
                token,
                "latest"
                    | "recent"
                    | "last"
                    | "commands"
                    | "command"
                    | "show"
                    | "find"
                    | "my"
                    | "the"
                    | "a"
                    | "an"
                    | "的"
            ) {
                result.terms.push(token.into());
            }
        }
        if result.category.is_none() && result.outcome.is_none() && result.terms.is_empty() {
            return Err("search query needs an intent or literal term");
        }
        Ok(result)
    }

    pub(super) fn match_record(&self, record: &ExecutionRecord) -> Option<SearchMatch> {
        if let Some(outcome) = self.outcome {
            let matches = match outcome {
                Outcome::Failed => record.exit_code.is_some_and(|code| code != 0),
                Outcome::Succeeded => record.exit_code == Some(0),
                Outcome::Unconfirmed => record.exit_code.is_none(),
            };
            if !matches {
                return None;
            }
        }
        let category = classify(record);
        if self.category.is_some_and(|wanted| category != Some(wanted)) {
            return None;
        }
        if !self.terms.is_empty() {
            let source = record.command.to_lowercase();
            if self.terms.iter().any(|term| !source.contains(term)) {
                return None;
            }
        }
        Some(SearchMatch { category })
    }
}

fn literal_word(word: &Word) -> Option<String> {
    let mut value = String::new();
    for part in word {
        match part {
            WordPart::Literal(text) | WordPart::SingleQuoted(text) => value.push_str(text),
            WordPart::Escaped(c) => value.push(*c),
            WordPart::DoubleQuoted(parts) => {
                for part in parts {
                    match part {
                        WordPart::Literal(text) => value.push_str(text),
                        WordPart::Escaped(c) => value.push(*c),
                        _ => return None,
                    }
                }
            }
            _ => return None,
        }
    }
    Some(value)
}

fn classify(record: &ExecutionRecord) -> Option<CommandCategory> {
    let source = record.command.trim();
    if record.command_truncated
        || source.len() > MAX_SOURCE_BYTES
        || source
            .chars()
            .any(|c| c.is_control() || ";|&(){}[]<>$`#".contains(c))
    {
        return None;
    }
    // Reject structural forms before parsing so adversarial nesting cannot
    // consume recursive parser stack. The AST remains the source of argv truth.
    let parsed = crate::parser::parse(source).ok()?;
    let [command] = parsed.as_slice() else {
        return None;
    };
    if command.background || command.disown || !command.list.rest.is_empty() {
        return None;
    }
    let pipeline = &command.list.first;
    if pipeline.negated || pipeline.timed.is_some() {
        return None;
    }
    let [Command::Simple(simple)] = pipeline.commands.as_slice() else {
        return None;
    };
    if !simple.assignments.is_empty()
        || !simple.redirects.is_empty()
        || simple.words.is_empty()
        || simple.words.len() > MAX_ARGV
    {
        return None;
    }
    let words: Vec<String> = simple
        .words
        .iter()
        .map(literal_word)
        .collect::<Option<_>>()?;
    let head = std::path::Path::new(&words[0]).file_name()?.to_str()?;
    let args: Vec<&str> = words[1..].iter().map(String::as_str).collect();
    if args
        .iter()
        .any(|arg| matches!(*arg, "--help" | "--version" | "-h"))
    {
        return None;
    }
    use CommandCategory::*;
    let action = *args.first().unwrap_or(&"");
    match head {
        "cargo" => match action {
            "build" | "check" | "rustc" => Some(Build),
            "test" => Some(Test),
            "clippy" => Some(Lint),
            "fmt" => Some(Format),
            "add" | "remove" | "update" | "fetch" | "install" | "uninstall" => Some(Dependency),
            _ => None,
        },
        "go" => match action {
            "build" => Some(Build),
            "test" => Some(Test),
            "vet" => Some(Lint),
            "fmt" => Some(Format),
            "get" => Some(Dependency),
            "mod" if matches!(args.get(1), Some(&"download" | &"tidy" | &"vendor")) => {
                Some(Dependency)
            }
            _ => None,
        },
        "npm" | "pnpm" | "yarn" => {
            let action = if action == "run" {
                *args.get(1)?
            } else {
                action
            };
            match action {
                "build" => Some(Build),
                "test" => Some(Test),
                "lint" => Some(Lint),
                "format" | "fmt" => Some(Format),
                "install" | "ci" | "add" | "remove" | "uninstall" | "update" | "upgrade" => {
                    Some(Dependency)
                }
                _ => None,
            }
        }
        "make" | "gmake" | "ninja" => match args.as_slice() {
            [] | ["all" | "build"] => Some(Build),
            ["test" | "check"] => Some(Test),
            ["lint"] => Some(Lint),
            ["format" | "fmt"] => Some(Format),
            _ => None,
        },
        "cmake" if action == "--build" => Some(Build),
        "meson" => match action {
            "compile" | "setup" => Some(Build),
            "test" => Some(Test),
            "install" => Some(Dependency),
            _ => None,
        },
        "dotnet" => match action {
            "build" => Some(Build),
            "test" => Some(Test),
            "format" => Some(Format),
            "restore" => Some(Dependency),
            _ => None,
        },
        "cc" | "gcc" | "g++" | "c++" | "clang" | "clang++" | "rustc" => Some(Build),
        "pytest" | "py.test" | "ctest" => Some(Test),
        "python" | "python3" if action == "-m" => match args.get(1) {
            Some(&"pytest" | &"unittest") => Some(Test),
            Some(&"pip")
                if matches!(args.get(2), Some(&"install" | &"uninstall" | &"download")) =>
            {
                Some(Dependency)
            }
            _ => None,
        },
        "pip" | "pip3" if matches!(action, "install" | "uninstall" | "download") => {
            Some(Dependency)
        }
        "ruff" => match action {
            "check" => Some(Lint),
            "format" => Some(Format),
            _ => None,
        },
        "eslint" | "pylint" | "flake8" | "mypy" => Some(Lint),
        "rustfmt" | "gofmt" | "prettier" | "black" => Some(Format),
        "git"
            if matches!(
                action,
                "status"
                    | "diff"
                    | "log"
                    | "show"
                    | "add"
                    | "commit"
                    | "fetch"
                    | "pull"
                    | "push"
                    | "checkout"
                    | "switch"
                    | "branch"
                    | "merge"
                    | "rebase"
                    | "reset"
                    | "restore"
                    | "clone"
                    | "stash"
            ) =>
        {
            Some(VersionControl)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn record(command: &str, exit_code: Option<i32>) -> ExecutionRecord {
        ExecutionRecord {
            id: "execution".into(),
            session_id: Some("session".into()),
            seq: 1,
            command: command.into(),
            command_truncated: false,
            cwd: "/project".into(),
            started_at_ms: 1,
            exit_code,
            duration_ms: exit_code.map(|_| 1),
            cwd_after: exit_code.map(|_| "/project".into()),
            ended_at_ms: exit_code.map(|_| 2),
            output: None,
        }
    }
    #[test]
    fn category_intent_finds_failed_builds_without_lexical_overlap() {
        let intent = SearchIntent::parse("latest failed builds").unwrap();
        for command in [
            "cargo check",
            "/usr/bin/gcc fixture.c -o fixture",
            "cmake --build target",
        ] {
            assert_eq!(
                intent
                    .match_record(&record(command, Some(1)))
                    .unwrap()
                    .category,
                Some(CommandCategory::Build)
            );
        }
        assert!(intent
            .match_record(&record("cargo check", Some(0)))
            .is_none());
        assert!(intent.match_record(&record("cargo check", None)).is_none());
    }
    #[test]
    fn chinese_intents_and_unknown_terms_are_conjunctive() {
        let intent = SearchIntent::parse("最近测试失败 fixture").unwrap();
        assert!(intent
            .match_record(&record("python3 -m pytest fixture.py", Some(2)))
            .is_some());
        assert!(intent
            .match_record(&record("cargo test other", Some(2)))
            .is_none());
        assert!(SearchIntent::parse("构建失败")
            .unwrap()
            .match_record(&record("cargo check", Some(1)))
            .is_some());
        let lexical = SearchIntent::parse("deploy staging").unwrap();
        assert!(lexical
            .match_record(&record("deploy production", Some(0)))
            .is_none());
        assert_eq!(
            lexical
                .match_record(&record("deploy staging", None))
                .unwrap()
                .category,
            None
        );
    }
    #[test]
    fn user_style_project_phrases_and_unconfirmed_outcomes_are_exact() {
        for query in [
            "最近一次构建失败",
            "当前项目的最近一次构建失败",
            "latest failed builds in this project",
        ] {
            assert!(
                SearchIntent::parse(query)
                    .unwrap()
                    .match_record(&record("cargo check", Some(1)))
                    .is_some(),
                "{query}"
            );
        }
        for query in ["最近一次测试失败", "当前项目的最近一次测试失败"] {
            assert!(
                SearchIntent::parse(query)
                    .unwrap()
                    .match_record(&record("cargo test", Some(1)))
                    .is_some(),
                "{query}"
            );
        }
        for query in [
            "unfinished builds",
            "incomplete builds in this project",
            "unconfirmed builds",
        ] {
            let intent = SearchIntent::parse(query).unwrap();
            assert!(intent.match_record(&record("cargo check", None)).is_some());
            assert!(intent
                .match_record(&record("cargo check", Some(0)))
                .is_none());
            assert!(intent
                .match_record(&record("cargo check", Some(1)))
                .is_none());
        }
        assert!(SearchIntent::parse("unfinished failed builds").is_err());
        for command in ["make clean", "make deploy", "ninja -t targets"] {
            assert!(
                SearchIntent::parse("builds")
                    .unwrap()
                    .match_record(&record(command, Some(1)))
                    .is_none(),
                "{command}"
            );
        }
        for command in ["make", "make build", "ninja all"] {
            assert!(
                SearchIntent::parse("builds")
                    .unwrap()
                    .match_record(&record(command, Some(1)))
                    .is_some(),
                "{command}"
            );
        }
    }

    #[test]
    fn categories_use_only_direct_known_static_invocations() {
        for (query, command, category) in [
            ("tests", "npm run test", CommandCategory::Test),
            ("lint", "cargo clippy", CommandCategory::Lint),
            ("format", "ruff format src", CommandCategory::Format),
            ("git", "git status", CommandCategory::VersionControl),
            ("dependencies", "npm ci", CommandCategory::Dependency),
            ("dependencies", "go mod tidy", CommandCategory::Dependency),
        ] {
            assert_eq!(
                SearchIntent::parse(query)
                    .unwrap()
                    .match_record(&record(command, Some(0)))
                    .unwrap()
                    .category,
                Some(category)
            );
        }
        assert!(SearchIntent::parse("build")
            .unwrap()
            .match_record(&record("cargo --help", Some(0)))
            .is_none());
    }
    #[test]
    fn compound_dynamic_and_truncated_source_never_claims_inner_failure() {
        let intent = SearchIntent::parse("failed builds").unwrap();
        for command in [
            "cargo check && false",
            "false || cargo check",
            "cargo check | cat",
            "! cargo check",
            "(cargo check)",
            "time cargo check",
            "cargo $ACTION",
            "cargo check > build.log",
            "MODE=x cargo check",
            "sh -c 'cargo check'",
            "cargo check; false",
            "cargo $(printf check)",
        ] {
            assert!(
                intent.match_record(&record(command, Some(1))).is_none(),
                "{command}"
            );
        }
        let mut truncated = record("cargo check", Some(1));
        truncated.command_truncated = true;
        assert!(intent.match_record(&truncated).is_none());
        // Outcome-only search reports the whole recorded event's actual status.
        assert_eq!(
            SearchIntent::parse("failed")
                .unwrap()
                .match_record(&record("cargo check && false", Some(1)))
                .unwrap()
                .category,
            None
        );
    }
    #[test]
    fn bounded_queries_and_conflicting_intents_fail_closed() {
        for query in [
            "",
            "latest commands",
            "failed passed builds",
            "builds tests",
            "failed\ncommands",
        ] {
            assert!(SearchIntent::parse(query).is_err(), "{query}");
        }
        assert!(SearchIntent::parse(&"x".repeat(MAX_QUERY_BYTES + 1)).is_err());
        assert!(SearchIntent::parse(&vec!["x"; MAX_QUERY_TERMS + 1].join(" ")).is_err());
        let source = "(".repeat(MAX_SOURCE_BYTES);
        assert!(SearchIntent::parse("build")
            .unwrap()
            .match_record(&record(&source, Some(1)))
            .is_none());
        assert_eq!(
            serde_json::to_string(&CommandCategory::VersionControl).unwrap(),
            "\"version_control\""
        );
        assert_eq!(CommandCategory::Build.label(), "build");
    }
}
