use crate::ids::ServiceName;
use crate::shell::split_segments;
use std::path::{Component, Path, PathBuf};

/// One token position in a launch command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TokenPattern {
    Exact(String),
    AnyOf(Vec<String>),
}

/// The kind of command that a guard signature matches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuardShape {
    /// A runtime's own launch command, such as `npm run dev` or `dotnet watch`.
    Direct,
    /// A script that a `guard = [...]` entry names.
    Script,
    /// A wrapper around a launch command.
    Wrapper,
    /// A built assembly run through `dotnet <name>.dll`.
    Dll,
    /// A built binary of the project.
    Binary,
}

impl GuardShape {
    /// Every shape, in the order of the enum.
    pub const ALL: [Self; 5] = [
        Self::Direct,
        Self::Script,
        Self::Wrapper,
        Self::Dll,
        Self::Binary,
    ];

    /// The name of the shape in the telemetry counters.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Script => "script",
            Self::Wrapper => "wrapper",
            Self::Dll => "dll",
            Self::Binary => "binary",
        }
    }
}

/// How a managed service is launched outside timeshare.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchSignature {
    /// Tokens that must appear in order.
    pub prefix: Vec<TokenPattern>,
    /// The effective directory must equal this (absolute, normalised). `None` matches any.
    pub workdir: Option<PathBuf>,
    /// Flags whose value sets the effective directory or target.
    pub dir_flags: Vec<String>,
    /// Alternative targets that count as `workdir`, such as a project file.
    pub target_files: Vec<PathBuf>,
    /// File extensions (without the dot) of files directly inside `workdir` that
    /// also count as targets, such as `csproj`.
    pub target_extensions: Vec<String>,
    /// Words and flags that, after the prefix, show the command is not a launch
    /// (for example `test` or `--list` after `dotnet watch`).
    pub excluded_words: Vec<String>,
    pub shape: GuardShape,
}

/// A launch signature tied to the service it launches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceSignature {
    pub service: ServiceName,
    pub sig: LaunchSignature,
}

/// The first command segment that launches a managed service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuardHit {
    pub service: ServiceName,
    pub segment: String,
    pub shape: GuardShape,
}

/// Finds the first segment of `command` (run from `cwd`) that matches a signature.
pub fn guard_check(command: &str, cwd: &Path, sigs: &[ServiceSignature]) -> Option<GuardHit> {
    scan(command, cwd, sigs, true)
}

/// Whether any segment of `command` is a `timeshare up` call: the program is `timeshare`
/// (behind the same wrappers that the guard removes) and the first argument that is not a
/// flag is `up`.
pub fn is_timeshare_up(command: &str) -> bool {
    calls_up(command, true)
}

/// `may_recurse` is false inside a `bash -c` string, as in `scan`.
fn calls_up(command: &str, may_recurse: bool) -> bool {
    split_segments(command)
        .iter()
        .any(|segment| match unwrap_segment(segment).command {
            Unwrapped::Inline(script) => may_recurse && calls_up(&script, false),
            Unwrapped::Run(tokens) => is_up_call(&tokens),
        })
}

/// The global flags of `timeshare` that take their value as the next argument
/// (`Global` in the cli crate's `args.rs`).
const TIMESHARE_VALUE_FLAGS: [&str; 2] = ["--session", "--as"];

fn is_up_call(tokens: &[String]) -> bool {
    let Some((program, args)) = tokens.split_first() else {
        return false;
    };
    if basename(program) != "timeshare" {
        return false;
    }
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if TIMESHARE_VALUE_FLAGS.contains(&arg.as_str()) {
            args.next();
        } else if !arg.starts_with('-') {
            return arg == "up";
        }
    }
    false
}

/// `may_recurse` is false inside a `bash -c` string, so nesting is followed once.
fn scan(
    command: &str,
    cwd: &Path,
    sigs: &[ServiceSignature],
    may_recurse: bool,
) -> Option<GuardHit> {
    let mut cwd = normalize(cwd);
    let mut dir_stack: Vec<PathBuf> = Vec::new();
    for segment in split_segments(command) {
        let unwrapped = unwrap_segment(&segment);
        let here = unwrapped
            .dir
            .map_or_else(|| cwd.clone(), |dir| normalize(&cwd.join(dir)));
        match unwrapped.command {
            Unwrapped::Inline(script) => {
                if may_recurse && let Some(hit) = scan(&script, &here, sigs, false) {
                    return Some(hit);
                }
            }
            Unwrapped::Run(tokens) => {
                if change_directory(&tokens, &mut cwd, &mut dir_stack) {
                    continue;
                }
                if let Some(found) = sigs.iter().find(|s| matches(&tokens, &here, &s.sig)) {
                    return Some(GuardHit {
                        service: found.service.clone(),
                        segment: segment.join(" "),
                        shape: found.sig.shape,
                    });
                }
            }
        }
    }
    None
}

/// One segment with its launch wrappers removed.
struct Segment {
    /// The directory that `env -C` sets for this segment only.
    dir: Option<PathBuf>,
    command: Unwrapped,
}

enum Unwrapped {
    /// The program and its arguments.
    Run(Vec<String>),
    /// The script string of `bash -c '<script>'`.
    Inline(String),
}

fn unwrap_segment(segment: &[String]) -> Segment {
    let mut tokens = segment.to_vec();
    let mut dir = None;
    let command = loop {
        let assignments = tokens.iter().take_while(|t| is_assignment(t)).count();
        let Some((first, rest)) = tokens.get(assignments..).and_then(<[String]>::split_first)
        else {
            break Unwrapped::Run(Vec::new());
        };
        tokens = match basename(first) {
            "env" => env_command(rest, &mut dir),
            "nohup" | "exec" | "command" => rest.to_vec(),
            "setsid" | "time" => skip_while_flag(rest).to_vec(),
            "timeout" => skip_timeout_arguments(rest).to_vec(),
            "bash" | "sh" | "zsh" | "dash" => break shell_invocation(rest),
            _ => break Unwrapped::Run(tokens.split_off(assignments)),
        };
    };
    Segment { dir, command }
}

/// Long shell options that take the next argument as their value.
const SHELL_LONG_VALUE_OPTIONS: [&str; 2] = ["--rcfile", "--init-file"];

/// How many of the next arguments are values of the shell option `arg`:
/// each `o` or `O` in a short cluster (`-o pipefail`, `-eo pipefail`, `+O extglob`) takes one.
fn shell_option_values(arg: &str) -> usize {
    if arg.starts_with("--") {
        return usize::from(SHELL_LONG_VALUE_OPTIONS.contains(&arg));
    }
    arg.chars().filter(|c| matches!(c, 'o' | 'O')).count()
}

fn is_shell_option(arg: &str) -> bool {
    arg.starts_with('-') || (arg.starts_with('+') && arg.len() > 1)
}

/// `bash -n` and `bash -o noexec` read the script and run nothing.
fn is_noexec(arg: &str, value: Option<&String>) -> bool {
    let short_cluster = arg.starts_with('-') && !arg.starts_with("--");
    (short_cluster && arg.contains('n')) || (arg == "-o" && value.is_some_and(|v| v == "noexec"))
}

fn shell_invocation(args: &[String]) -> Unwrapped {
    let mut rest = args;
    while let Some((arg, after)) = rest.split_first() {
        if !is_shell_option(arg) {
            // The script is the program. A bare name is a file in the cwd, not a PATH lookup.
            let program = if arg.contains('/') {
                arg.clone()
            } else {
                format!("./{arg}")
            };
            let mut tokens = vec![program];
            tokens.extend_from_slice(after);
            return Unwrapped::Run(tokens);
        }
        if is_noexec(arg, after.first()) {
            return Unwrapped::Run(Vec::new());
        }
        let after = after.get(shell_option_values(arg)..).unwrap_or_default();
        let combined_c = arg.starts_with('-') && !arg.starts_with("--") && arg.contains('c');
        if combined_c {
            return after
                .first()
                .map_or(Unwrapped::Run(Vec::new()), |s| Unwrapped::Inline(s.clone()));
        }
        rest = after;
    }
    Unwrapped::Run(Vec::new())
}

fn skip_while_flag(tokens: &[String]) -> &[String] {
    let flags = tokens.iter().take_while(|t| t.starts_with('-')).count();
    tokens.get(flags..).unwrap_or_default()
}

/// What `env` does with the value of an option.
#[derive(Clone, Copy)]
enum EnvValue {
    Ignored,
    Chdir,
    SplitString,
}

/// The `env` options that take a value: short form, long form, meaning.
const ENV_VALUE_OPTIONS: [(char, &str, EnvValue); 4] = [
    ('u', "unset", EnvValue::Ignored),
    ('a', "argv0", EnvValue::Ignored),
    ('C', "chdir", EnvValue::Chdir),
    ('S', "split-string", EnvValue::SplitString),
];

/// Reads `token` as an `env` option that takes a value, with the value when it is
/// attached (`-Cdir`, `--chdir=dir`). In a short cluster (`-iC dir`) the first letter
/// that takes a value ends the options.
fn env_value_option(token: &str) -> Option<(EnvValue, Option<&str>)> {
    if let Some(long) = token.strip_prefix("--") {
        let (name, value) = long
            .split_once('=')
            .map_or((long, None), |(name, value)| (name, Some(value)));
        return ENV_VALUE_OPTIONS
            .iter()
            .find(|(_, long_name, _)| *long_name == name)
            .map(|&(_, _, kind)| (kind, value));
    }
    let cluster = token.strip_prefix('-')?;
    cluster.char_indices().find_map(|(at, letter)| {
        let &(_, _, kind) = ENV_VALUE_OPTIONS
            .iter()
            .find(|(short, _, _)| *short == letter)?;
        let attached = cluster.get(at + letter.len_utf8()..);
        Some((kind, attached.filter(|value| !value.is_empty())))
    })
}

/// The command that `env` runs. `-C` goes into `dir`; the words of `-S` come back
/// behind a new `env`, so that the caller reads them as `env` arguments.
fn env_command(args: &[String], dir: &mut Option<PathBuf>) -> Vec<String> {
    let mut rest = args;
    while let Some((token, after)) = rest.split_first() {
        let Some((kind, attached)) = env_value_option(token) else {
            if token.starts_with('-') || is_assignment(token) {
                rest = after;
                continue;
            }
            break;
        };
        let (value, after) = match attached {
            Some(value) => (Some(value), after),
            None => (
                after.first().map(String::as_str),
                after.get(1..).unwrap_or_default(),
            ),
        };
        match (kind, value) {
            (EnvValue::Chdir, Some(value)) => {
                *dir = Some(dir.take().map_or_else(|| value.into(), |d| d.join(value)));
            }
            (EnvValue::SplitString, Some(value)) => {
                let mut tokens = vec!["env".to_owned()];
                tokens.extend(shell_words::split(value).unwrap_or_default());
                tokens.extend_from_slice(after);
                return tokens;
            }
            (EnvValue::Ignored | EnvValue::Chdir | EnvValue::SplitString, _) => {}
        }
        rest = after;
    }
    rest.to_vec()
}

fn skip_timeout_arguments(mut tokens: &[String]) -> &[String] {
    while let Some(t) = tokens.first() {
        tokens = match t.as_str() {
            "-s" | "-k" => tokens.get(2..).unwrap_or_default(),
            _ if t.starts_with('-') => &tokens[1..],
            _ => break,
        };
    }
    tokens.get(1..).unwrap_or_default()
}

/// Applies `cd`, `pushd` and `popd` to the effective cwd. Returns false for any other command.
fn change_directory(tokens: &[String], cwd: &mut PathBuf, stack: &mut Vec<PathBuf>) -> bool {
    match tokens {
        [cmd, dir, ..] if cmd == "cd" || cmd == "pushd" => {
            if dir != "-" {
                if cmd == "pushd" {
                    stack.push(cwd.clone());
                }
                *cwd = normalize(&cwd.join(dir));
            }
            true
        }
        [cmd, ..] if cmd == "popd" => {
            if let Some(previous) = stack.pop() {
                *cwd = previous;
            }
            true
        }
        _ => false,
    }
}

fn is_assignment(token: &str) -> bool {
    let Some((name, _)) = token.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn basename(program: &str) -> &str {
    program.rsplit('/').next().unwrap_or(program)
}

fn matches(tokens: &[String], cwd: &Path, sig: &LaunchSignature) -> bool {
    if sig.prefix.is_empty() {
        return false;
    }
    let is_dir_flag = |flag: &str| sig.dir_flags.iter().any(|f| f == flag);
    let mut matched = 0;
    let mut dir: Option<&str> = None;
    let mut i = 0;
    while i < tokens.len() {
        let token = tokens[i].as_str();
        let complete = matched == sig.prefix.len();
        if complete && token == "--" {
            break;
        }
        if !complete && pattern_matches(&sig.prefix[matched], token, matched == 0, cwd) {
            matched += 1;
            i += 1;
        } else if complete && sig.excluded_words.iter().any(|w| w == token) {
            return false;
        } else if token.starts_with('-') {
            match token.split_once('=') {
                Some((flag, value)) if is_dir_flag(flag) => {
                    dir = Some(value);
                    i += 1;
                }
                _ if is_dir_flag(token) => {
                    dir = tokens.get(i + 1).map(String::as_str).or(dir);
                    i += 2;
                }
                _ => i += 1,
            }
        } else if complete {
            i += 1;
        } else {
            return false;
        }
    }
    if matched < sig.prefix.len() {
        return false;
    }
    let Some(workdir) = &sig.workdir else {
        return true;
    };
    let target = dir.map_or_else(|| cwd.to_path_buf(), |d| normalize(&cwd.join(d)));
    let workdir = normalize(workdir);
    target == workdir
        || sig.target_files.iter().any(|f| normalize(f) == target)
        || (target.parent() == Some(workdir.as_path())
            && target
                .extension()
                .is_some_and(|e| sig.target_extensions.iter().any(|x| e == x.as_str())))
}

fn pattern_matches(pattern: &TokenPattern, token: &str, program: bool, cwd: &Path) -> bool {
    let candidates = match pattern {
        TokenPattern::Exact(s) => std::slice::from_ref(s),
        TokenPattern::AnyOf(items) => items.as_slice(),
    };
    candidates.iter().any(|p| {
        token == p
            || (program
                && (basename(token) == p
                    || (token.contains('/')
                        && Path::new(p).is_absolute()
                        && normalize(&cwd.join(token)) == normalize(Path::new(p)))))
    })
}

/// Resolves `.` and `..` lexically. Never touches the filesystem.
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                Some(Component::CurDir | Component::ParentDir) | None => out.push(".."),
            },
            other @ (Component::Prefix(_) | Component::RootDir | Component::Normal(_)) => {
                out.push(other);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestResult;

    fn exact(s: &str) -> TokenPattern {
        TokenPattern::Exact(s.into())
    }

    #[test]
    fn all_lists_every_shape_in_the_order_of_the_enum() {
        // An exhaustive match: a new variant does not compile until it gets an index here.
        let index = |shape: GuardShape| match shape {
            GuardShape::Direct => 0,
            GuardShape::Script => 1,
            GuardShape::Wrapper => 2,
            GuardShape::Dll => 3,
            GuardShape::Binary => 4,
        };
        for (i, shape) in GuardShape::ALL.into_iter().enumerate() {
            assert_eq!(index(shape), i);
        }
    }

    fn any(items: &[&str]) -> TokenPattern {
        TokenPattern::AnyOf(items.iter().map(|s| (*s).to_owned()).collect())
    }

    fn sig(service: &str, prefix: Vec<TokenPattern>, workdir: Option<&str>) -> ServiceSignature {
        ServiceSignature {
            service: ServiceName(service.into()),
            sig: LaunchSignature {
                prefix,
                workdir: workdir.map(PathBuf::from),
                dir_flags: Vec::new(),
                target_files: Vec::new(),
                target_extensions: Vec::new(),
                excluded_words: Vec::new(),
                shape: GuardShape::Direct,
            },
        }
    }

    fn sigs() -> Vec<ServiceSignature> {
        let dotnet = |verb: &str| {
            let mut s = sig(
                "api",
                vec![exact("dotnet"), exact(verb)],
                Some("/repo/src/Api"),
            );
            s.sig.dir_flags = vec!["--project".into()];
            s.sig.target_files = vec![PathBuf::from("/repo/src/Api/Api.csproj")];
            s.sig.excluded_words = [
                "test", "build", "publish", "pack", "clean", "restore", "format", "msbuild",
                "tool", "--list",
            ]
            .map(String::from)
            .to_vec();
            s
        };
        let mut npm = sig(
            "web",
            vec![
                any(&["npm", "pnpm", "yarn"]),
                any(&["run", "run-script"]),
                exact("dev"),
            ],
            Some("/repo/web"),
        );
        npm.sig.dir_flags = ["--prefix", "-C", "--cwd", "--dir"]
            .map(String::from)
            .to_vec();
        let guard = sig("guard", vec![exact("/repo/scripts/launch-dev.sh")], None);
        let python = sig(
            "docs",
            vec![exact("python3"), exact("-m"), exact("http.server")],
            None,
        );
        vec![dotnet("watch"), dotnet("run"), npm, guard, python]
    }

    fn check(command: &str, cwd: &str) -> Option<(String, String)> {
        guard_check(command, Path::new(cwd), &sigs()).map(|h| (h.service.0, h.segment))
    }

    fn service_of(command: &str, cwd: &str) -> Option<String> {
        check(command, cwd).map(|(service, _)| service)
    }

    #[test]
    fn denies_dotnet_launches_of_managed_services() {
        let cases = [
            (
                "dotnet watch --project dir",
                "dotnet watch --project src/Api",
                "/repo",
                "api",
            ),
            (
                "dotnet run --project csproj",
                "dotnet run --project src/Api/Api.csproj",
                "/repo",
                "api",
            ),
            (
                "cd then dotnet watch",
                "cd src/Api && dotnet watch",
                "/repo",
                "api",
            ),
            (
                "dotnet watch run in api dir",
                "dotnet watch run",
                "/repo/src/Api",
                "api",
            ),
        ];
        for (label, command, cwd, service) in cases {
            assert_eq!(
                service_of(command, cwd).as_deref(),
                Some(service),
                "{label}: {command}"
            );
        }
    }

    #[test]
    fn denies_npm_launches_of_managed_services() {
        let cases = [
            (
                "env, nohup, background",
                "FOO=1 nohup npm run dev &",
                "/repo/web",
                "web",
            ),
            (
                "cd then npm run dev",
                "cd web && npm run dev",
                "/repo",
                "web",
            ),
            (
                "npm --prefix before run",
                "npm --prefix web run dev",
                "/repo",
                "web",
            ),
            (
                "npm --prefix after dev",
                "npm run dev --prefix web",
                "/repo",
                "web",
            ),
            (
                "bash -c with cd",
                "bash -c 'cd web && npm run dev'",
                "/repo",
                "web",
            ),
        ];
        for (label, command, cwd, service) in cases {
            assert_eq!(
                service_of(command, cwd).as_deref(),
                Some(service),
                "{label}: {command}"
            );
        }
    }

    #[test]
    fn denies_guard_script_and_command_launches() {
        let cases = [
            (
                "guard script by relative path",
                "./scripts/launch-dev.sh",
                "/repo",
                "guard",
            ),
            (
                "guard script through bash",
                "bash scripts/launch-dev.sh",
                "/repo",
                "guard",
            ),
            (
                "python http.server",
                "python3 -m http.server 8000",
                "/repo",
                "docs",
            ),
        ];
        for (label, command, cwd, service) in cases {
            assert_eq!(
                service_of(command, cwd).as_deref(),
                Some(service),
                "{label}: {command}"
            );
        }
    }

    #[test]
    fn allows_commands_that_launch_nothing_managed() {
        // (label, command, cwd)
        let cases = [
            ("dotnet build", "dotnet build src/Api", "/repo"),
            ("dotnet test", "dotnet test", "/repo"),
            ("dotnet tool restore", "dotnet tool restore", "/repo"),
            ("dotnet nuget push", "dotnet nuget push x.nupkg", "/repo"),
            ("npm install", "npm install", "/repo"),
            ("npm ci", "npm ci", "/repo"),
            ("npm run build", "npm run build", "/repo/web"),
            ("npm run dev elsewhere", "npm run dev", "/repo/other"),
            ("timeshare up", "timeshare up api", "/repo"),
            (
                "grep for the command",
                r#"grep "npm run dev" README.md"#,
                "/repo",
            ),
            ("echo of the command", "echo 'dotnet watch'", "/repo"),
            ("dotnet watch test", "dotnet watch test", "/repo/src/Api"),
            ("dotnet watch build", "dotnet watch build", "/repo/src/Api"),
            (
                "dotnet watch --list",
                "dotnet watch --list",
                "/repo/src/Api",
            ),
            (
                "dotnet watch --project then test",
                "dotnet watch --project src/Api test",
                "/repo",
            ),
            ("npm run dev:docs", "npm run dev:docs", "/repo/web"),
            ("npm run devx", "npm run devx", "/repo/web"),
            (
                "cd then dotnet build",
                "cd src/Api && dotnet build",
                "/repo",
            ),
            (
                "commit message",
                r#"git commit -m "npm run dev""#,
                "/repo/web",
            ),
            (
                "pushd, build, popd, dev elsewhere",
                "pushd web && npm run build && popd && npm run dev",
                "/repo",
            ),
            (
                "heredoc body is text",
                "cat > README.md <<'EOF'\nnpm run dev\nEOF",
                "/repo/web",
            ),
        ];
        for (label, command, cwd) in cases {
            assert_eq!(check(command, cwd), None, "{label}: {command}");
        }
    }

    #[test]
    fn dotnet_project_dir_matches_csproj_inside() {
        let mut sig = sig(
            "api",
            vec![exact("dotnet"), exact("watch")],
            Some("/repo/src/Api"),
        );
        sig.sig.dir_flags = vec!["--project".into()];
        sig.sig.target_extensions = vec!["csproj".into()];
        let sigs = [sig];
        let hit = |command: &str| guard_check(command, Path::new("/repo"), &sigs).is_some();
        assert!(hit("dotnet watch --project src/Api/Api.csproj"));
        assert!(hit("dotnet watch --project src/Api"));
        assert!(!hit("dotnet watch --project src/Other/Other.csproj"));
        assert!(!hit("dotnet watch --project src/Api/sub/Api.csproj"));
        assert!(!hit("dotnet watch --project src/Api/readme.md"));
    }

    #[test]
    fn dotnet_commands_in_the_api_dir_that_do_not_launch_are_allowed() {
        for command in [
            "dotnet build",
            "dotnet test",
            "dotnet tool restore",
            "dotnet nuget push x.nupkg",
        ] {
            assert_eq!(check(command, "/repo/src/Api"), None, "{command}");
        }
    }

    #[test]
    fn dotnet_targets_resolve_against_the_effective_directory() {
        let cases = [
            ("no dir flag, repo root", "dotnet watch", "/repo", None),
            (
                "other project",
                "dotnet run --project src/Other",
                "/repo",
                None,
            ),
            (
                "relative flag value",
                "dotnet watch --project ..",
                "/repo/src/Api/sub",
                Some("api"),
            ),
            (
                "dotnet watch --project before run",
                "dotnet watch --project src/Api run",
                "/repo",
                Some("api"),
            ),
            (
                "--project=value form",
                "dotnet run --project=src/Api/Api.csproj",
                "/repo",
                Some("api"),
            ),
        ];
        for (label, command, cwd, expected) in cases {
            assert_eq!(
                service_of(command, cwd).as_deref(),
                expected,
                "{label}: {command}"
            );
        }
    }

    #[test]
    fn npm_dir_flags_resolve_against_the_effective_directory() {
        let cases = [
            (
                "pnpm run-script dev",
                "pnpm run-script dev",
                "/repo/web",
                Some("web"),
            ),
            (
                "yarn run dev with -C",
                "yarn run dev -C web",
                "/repo",
                Some("web"),
            ),
            (
                "--cwd=value form",
                "npm --cwd=web run dev",
                "/repo",
                Some("web"),
            ),
            (
                "flag value is relative to cwd",
                "npm run dev --prefix ../web",
                "/repo/other",
                Some("web"),
            ),
            (
                "absolute dir flag",
                "npm run dev --prefix /repo/web",
                "/tmp",
                Some("web"),
            ),
            (
                "other prefix",
                "npm run dev --prefix other",
                "/repo/web",
                None,
            ),
            (
                "dir flag after --",
                "npm run dev -- --prefix other",
                "/repo/web",
                Some("web"),
            ),
            (
                "unknown word breaks the prefix",
                "npm run lint dev",
                "/repo/web",
                None,
            ),
            (
                "unknown flag is skipped",
                "npm --silent run dev",
                "/repo/web",
                Some("web"),
            ),
        ];
        for (label, command, cwd, expected) in cases {
            assert_eq!(
                service_of(command, cwd).as_deref(),
                expected,
                "{label}: {command}"
            );
        }
    }

    #[test]
    fn npm_after_cd_resolves_against_the_effective_directory() {
        let cases = [
            ("cd away", "cd /tmp && npm run dev", "/repo/web", None),
            (
                "cd and back",
                "cd .. && cd web && npm run dev",
                "/repo/web",
                Some("web"),
            ),
            (
                "cd - is ignored",
                "cd - && npm run dev",
                "/repo/web",
                Some("web"),
            ),
            (
                "bare cd is ignored",
                "cd && npm run dev",
                "/repo/web",
                Some("web"),
            ),
            ("pushd", "pushd web && npm run dev", "/repo", Some("web")),
        ];
        for (label, command, cwd, expected) in cases {
            assert_eq!(
                service_of(command, cwd).as_deref(),
                expected,
                "{label}: {command}"
            );
        }
    }

    #[test]
    fn wrappers_are_stripped() {
        let cases = [
            ("env with assignment", "env FOO=1 npm run dev"),
            ("env -i and -u", "env -i -u HOME npm run dev"),
            ("setsid", "setsid npm run dev"),
            ("setsid -f", "setsid -f npm run dev"),
            ("exec", "exec npm run dev"),
            ("time", "time npm run dev"),
            ("command", "command npm run dev"),
            ("timeout", "timeout 60 npm run dev"),
            ("timeout -s", "timeout -s KILL 60 npm run dev"),
            ("timeout --signal=", "timeout --signal=KILL 60 npm run dev"),
            ("stacked", "FOO=1 env BAR=2 nohup setsid npm run dev"),
            ("path to program", "/usr/bin/npm run dev"),
            ("sh -c", "sh -c 'npm run dev'"),
            ("bash -lc", "bash -lc 'npm run dev'"),
            ("wrapped bash -c", "nohup bash -c 'npm run dev' &"),
        ];
        for (label, command) in cases {
            assert_eq!(
                service_of(command, "/repo/web").as_deref(),
                Some("web"),
                "{label}: {command}"
            );
        }
    }

    #[test]
    fn shell_options_that_take_a_value_do_not_hide_the_script() {
        // (command, cwd, service)
        let cases = [
            ("bash -o pipefail -c 'npm run dev'", "/repo/web", "web"),
            ("bash -O extglob -c 'npm run dev'", "/repo/web", "web"),
            ("bash --rcfile f -c 'npm run dev'", "/repo/web", "web"),
            ("bash --init-file f -c 'npm run dev'", "/repo/web", "web"),
            ("sh -o errexit -c 'npm run dev'", "/repo/web", "web"),
            ("zsh -o errexit -c 'npm run dev'", "/repo/web", "web"),
            ("bash +o posix -c 'npm run dev'", "/repo/web", "web"),
            ("bash +O extglob -c 'npm run dev'", "/repo/web", "web"),
            ("bash -eo pipefail -c 'npm run dev'", "/repo/web", "web"),
            ("bash -euo pipefail -c 'npm run dev'", "/repo/web", "web"),
            (
                "bash -o errexit -o pipefail -c 'npm run dev'",
                "/repo/web",
                "web",
            ),
            (
                "bash -o pipefail -c 'cd web && npm run dev'",
                "/repo",
                "web",
            ),
            (
                "nohup bash -o pipefail -c 'npm run dev' &",
                "/repo/web",
                "web",
            ),
            ("bash -co pipefail 'npm run dev'", "/repo/web", "web"),
            ("bash -o pipefail scripts/launch-dev.sh", "/repo", "guard"),
            ("bash --rcfile f scripts/launch-dev.sh", "/repo", "guard"),
        ];
        for (command, cwd, service) in cases {
            assert_eq!(
                service_of(command, cwd).as_deref(),
                Some(service),
                "{command}"
            );
        }
    }

    #[test]
    fn shell_options_with_a_value_still_allow_other_commands() {
        // (command, cwd)
        let cases = [
            ("bash -o pipefail -c 'npm run build'", "/repo/web"),
            ("bash -o pipefail -c 'npm run dev'", "/repo/other"),
            ("bash -O extglob -c 'ls *.rs'", "/repo/web"),
            ("bash --rcfile f -c 'dotnet build'", "/repo/src/Api"),
            ("sh -o errexit -c 'echo npm run dev'", "/repo/web"),
            ("bash -euo pipefail -c 'npm ci && npm test'", "/repo/web"),
            ("bash -co pipefail 'npm run build'", "/repo/web"),
            ("bash -o pipefail scripts/build.sh", "/repo"),
            ("bash -o pipefail", "/repo/web"),
            ("bash -o", "/repo/web"),
        ];
        for (command, cwd) in cases {
            assert_eq!(check(command, cwd), None, "{command}");
        }
    }

    #[test]
    fn env_options_that_take_a_value_do_not_hide_the_command() {
        // (command, cwd, service)
        let cases = [
            ("env -C web npm run dev", "/repo", "web"),
            ("env -Cweb npm run dev", "/repo", "web"),
            ("env --chdir=web npm run dev", "/repo", "web"),
            ("env --chdir web npm run dev", "/repo", "web"),
            ("env -C /repo/web npm run dev", "/tmp", "web"),
            ("env -C /tmp -C /repo/web npm run dev", "/tmp", "web"),
            ("env -C src -C Api dotnet watch", "/repo", "api"),
            ("env -i -u HOME -C web npm run dev", "/repo", "web"),
            ("env -iC web npm run dev", "/repo", "web"),
            ("env -iCweb npm run dev", "/repo", "web"),
            ("env -iu HOME npm run dev", "/repo/web", "web"),
            ("env -C web FOO=1 npm run dev", "/repo", "web"),
            ("env -C web bash -c 'npm run dev'", "/repo", "web"),
            (
                "env -C .. bash -c 'cd web && npm run dev'",
                "/repo/x",
                "web",
            ),
            ("env --unset HOME npm run dev", "/repo/web", "web"),
            ("env --unset=HOME npm run dev", "/repo/web", "web"),
            ("env -uHOME npm run dev", "/repo/web", "web"),
            ("env -S 'npm run dev'", "/repo/web", "web"),
            ("env -S 'FOO=1 npm run dev'", "/repo/web", "web"),
            ("env -S'npm run dev'", "/repo/web", "web"),
            ("env --split-string='npm run dev'", "/repo/web", "web"),
            ("env --split-string 'npm run' dev", "/repo/web", "web"),
            ("env -S '-C web npm run dev'", "/repo", "web"),
            ("env -S \"bash -c 'npm run dev'\"", "/repo/web", "web"),
        ];
        for (command, cwd, service) in cases {
            assert_eq!(
                service_of(command, cwd).as_deref(),
                Some(service),
                "{command}"
            );
        }
    }

    #[test]
    fn env_options_with_a_value_still_allow_other_commands() {
        // (command, cwd)
        let cases = [
            ("env -C web npm run build", "/repo"),
            ("env -C other npm run dev", "/repo/web"),
            ("env --chdir=/tmp npm run dev", "/repo/web"),
            ("env -C web true && npm run dev", "/repo"),
            ("env -C web bash -c 'npm ci'", "/repo"),
            ("env -u HOME npm install", "/repo/web"),
            ("env -iC other npm run dev", "/repo/web"),
            ("env -S 'npm run build'", "/repo/web"),
            ("env -S 'npm run dev'", "/repo/other"),
            ("env -S", "/repo/web"),
            ("env -C", "/repo/web"),
            ("env -C web", "/repo"),
        ];
        for (command, cwd) in cases {
            assert_eq!(check(command, cwd), None, "{command}");
        }
    }

    #[test]
    fn launches_still_denied_with_excluded_words_configured() {
        assert_eq!(
            service_of("dotnet watch run", "/repo/src/Api").as_deref(),
            Some("api")
        );
        assert_eq!(
            service_of("dotnet watch --project src/Api", "/repo").as_deref(),
            Some("api")
        );
    }

    #[test]
    fn popd_restores_the_directory_pushd_left() {
        assert_eq!(
            service_of("pushd web && popd && npm run dev", "/repo/web").as_deref(),
            Some("web")
        );
        assert_eq!(
            service_of("popd && npm run dev", "/repo/web").as_deref(),
            Some("web")
        );
    }

    #[test]
    fn command_after_a_heredoc_terminator_is_still_checked() -> TestResult {
        let command = "cat <<EOF\nnpm run dev\nEOF\nnpm run dev";
        let hit = check(command, "/repo/web").ok_or("the command is not denied")?;
        assert_eq!(hit, ("web".to_owned(), "npm run dev".to_owned()));
        Ok(())
    }

    #[test]
    fn empty_prefix_never_matches() {
        let empty = sig("none", Vec::new(), None);
        assert_eq!(
            guard_check("npm run dev", Path::new("/repo"), &[empty]),
            None
        );
    }

    #[test]
    fn command_lookup_is_not_a_launch() {
        assert_eq!(check("command -v npm", "/repo/web"), None);
    }

    #[test]
    fn bash_dash_c_recurses_once_and_keeps_cd_local() {
        let nested = "bash -c \"bash -c 'npm run dev'\"";
        assert_eq!(check(nested, "/repo/web"), None);
        assert_eq!(
            service_of("bash -c 'cd /tmp' && npm run dev", "/repo/web").as_deref(),
            Some("web")
        );
    }

    #[test]
    fn bash_script_in_the_current_dir_matches_the_guard_pattern() {
        assert_eq!(
            service_of("cd scripts && bash launch-dev.sh", "/repo").as_deref(),
            Some("guard")
        );
        assert_eq!(
            service_of("bash -x ./scripts/launch-dev.sh", "/repo").as_deref(),
            Some("guard")
        );
    }

    fn shell_script_sigs() -> Vec<ServiceSignature> {
        vec![sig(
            "guard",
            vec![exact("/repo/scripts/sh/launch-dev.sh")],
            None,
        )]
    }

    #[test]
    fn shell_syntax_check_is_not_a_launch() {
        for command in [
            "bash -n scripts/sh/launch-dev.sh",
            "sh -n ./scripts/sh/launch-dev.sh",
            "bash -nv scripts/sh/launch-dev.sh",
            "bash -o noexec scripts/sh/launch-dev.sh",
            "bash -n /repo/scripts/sh/launch-dev.sh && echo ok",
        ] {
            assert_eq!(
                guard_check(command, Path::new("/repo"), &shell_script_sigs()),
                None,
                "{command}"
            );
        }
    }

    #[test]
    fn shell_run_with_other_options_is_still_a_launch() {
        for command in [
            "bash scripts/sh/launch-dev.sh",
            "bash -x scripts/sh/launch-dev.sh",
            "bash -e scripts/sh/launch-dev.sh",
            "bash -o pipefail scripts/sh/launch-dev.sh",
            "bash +n scripts/sh/launch-dev.sh",
        ] {
            assert!(
                guard_check(command, Path::new("/repo"), &shell_script_sigs()).is_some(),
                "{command}"
            );
        }
    }

    #[test]
    fn noexec_with_inline_script_is_not_a_launch() {
        assert_eq!(check("bash -nc 'dotnet run'", "/repo/src/Api"), None);
        assert!(check("bash -c 'dotnet run'", "/repo/src/Api").is_some());
    }

    #[test]
    fn script_paths_resolve_lexically() {
        assert_eq!(
            service_of("../scripts/launch-dev.sh", "/repo/web").as_deref(),
            Some("guard")
        );
        assert_eq!(
            service_of("/repo/scripts/launch-dev.sh", "/tmp").as_deref(),
            Some("guard")
        );
        assert_eq!(service_of("./scripts/launch-dev.sh", "/tmp"), None);
        assert_eq!(service_of("launch-dev.sh", "/repo/scripts"), None);
    }

    #[test]
    fn pattern_starting_with_dash_must_match_literally() {
        assert_eq!(service_of("python3 -x http.server", "/repo"), None);
        assert_eq!(service_of("python3 http.server", "/repo"), None);
    }

    #[test]
    fn hit_reports_the_matching_segment_with_single_spaces() -> TestResult {
        let hit = check("echo hi;  cd web  &&   npm   run dev", "/repo")
            .ok_or("the command is not denied")?;
        assert_eq!(hit, ("web".to_owned(), "npm run dev".to_owned()));
        Ok(())
    }

    #[test]
    fn first_hit_wins_in_segment_order() -> TestResult {
        let hit = check("python3 -m http.server && npm run dev", "/repo/web")
            .ok_or("the command is not denied")?;
        assert_eq!(hit.0, "docs");
        Ok(())
    }

    #[test]
    fn matches_inside_pipelines_and_after_other_commands() {
        assert_eq!(
            service_of("echo hi | npm run dev", "/repo/web").as_deref(),
            Some("web")
        );
        assert_eq!(
            service_of("true; npm run dev\nls", "/repo/web").as_deref(),
            Some("web")
        );
    }

    #[test]
    fn signature_without_workdir_matches_anywhere() {
        assert_eq!(
            service_of("cd /tmp && python3 -m http.server", "/repo").as_deref(),
            Some("docs")
        );
    }
}

#[cfg(test)]
mod boundary_tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn a_timeshare_up_call_is_found_in_any_segment() {
        for command in [
            "timeshare up web --json",
            "cd x && timeshare up api",
            "/usr/bin/timeshare up",
            "FOO=1 timeshare up web",
            "env -C sub timeshare up web",
            "nohup timeout 5 timeshare up web",
            "timeshare --session abc up web",
            "timeshare --json --as bot up web",
            "timeshare --session=abc up web",
            "bash -c 'timeshare up web'",
            "echo hi; timeshare up web | cat",
        ] {
            assert!(is_timeshare_up(command), "{command}");
        }
    }

    #[test]
    fn other_commands_are_not_a_timeshare_up_call() {
        for command in [
            "",
            "timeshare",
            "timeshare ls",
            "timeshare dev up",
            "timeshare --as up ls",
            "timeshare --session up",
            "timeshare --json",
            "echo timeshare up",
            "grep 'timeshare up' README.md",
            "my-timeshare up",
            "timeshare-x up",
            "cat timeshare up",
            "bash -c 'bash -c \"timeshare up\"'",
        ] {
            assert!(!is_timeshare_up(command), "{command}");
        }
    }

    proptest! {
        #[test]
        fn is_timeshare_up_never_panics(command in "\\PC{0,60}") {
            let _ = is_timeshare_up(&command);
        }

        #[test]
        fn a_shell_word_soup_never_panics_is_timeshare_up(
            words in prop::collection::vec(
                prop::sample::select(vec![
                    "timeshare", "up", "--session", "--as", "-", "--", "&&", ";", "|",
                    "env", "nohup", "bash", "-c", "'", "\"", "FOO=1", "x",
                ]),
                0..10,
            ),
        ) {
            let _ = is_timeshare_up(&words.join(" "));
        }

        #[test]
        fn timeshare_up_behind_a_cd_is_always_found(dir in "[a-z]{1,8}", service in "[a-z]{1,8}") {
            let command = format!("cd {dir} && timeshare up {service}");
            prop_assert!(is_timeshare_up(&command));
        }
    }

    fn one_sig(
        prefix: &[&str],
        workdir: Option<&str>,
        dir_flags: &[&str],
    ) -> Vec<ServiceSignature> {
        vec![ServiceSignature {
            service: ServiceName("svc".into()),
            sig: LaunchSignature {
                prefix: prefix
                    .iter()
                    .map(|p| TokenPattern::Exact((*p).into()))
                    .collect(),
                workdir: workdir.map(PathBuf::from),
                dir_flags: dir_flags.iter().map(|f| (*f).to_owned()).collect(),
                target_files: Vec::new(),
                target_extensions: Vec::new(),
                excluded_words: Vec::new(),
                shape: GuardShape::Direct,
            },
        }]
    }

    fn hits(command: &str, cwd: &str, sigs: &[ServiceSignature]) -> bool {
        guard_check(command, Path::new(cwd), sigs).is_some()
    }

    #[test]
    fn a_script_run_by_a_shell_keeps_its_arguments() {
        let sigs = one_sig(&["./serve.sh", "dev"], None, &[]);
        assert!(hits("bash serve.sh dev", "/repo", &sigs));
        assert!(!hits("bash serve.sh build", "/repo", &sigs));
    }

    #[test]
    fn a_shell_option_that_is_not_dash_c_is_skipped() {
        let sigs = one_sig(&["./serve.sh", "dev"], None, &[]);
        assert!(hits("bash -x serve.sh dev", "/repo", &sigs));
        assert!(hits("bash --norc serve.sh dev", "/repo", &sigs));
    }

    #[test]
    fn environment_assignments_are_skipped_only_when_the_name_is_valid() {
        let sigs = one_sig(&["npm", "run", "dev"], None, &[]);
        assert!(hits("MY_VAR=1 npm run dev", "/repo", &sigs));
        assert!(hits("_X=1 npm run dev", "/repo", &sigs));
        assert!(!hits("9X=1 npm run dev", "/repo", &sigs));
        assert!(!hits("A-B=1 npm run dev", "/repo", &sigs));
    }

    #[test]
    fn only_a_listed_flag_changes_the_directory() {
        let sigs = one_sig(&["dotnet", "run"], Some("/repo/api"), &["--project"]);
        assert!(hits("dotnet run --env=x", "/repo/api", &sigs));
        assert!(!hits("dotnet run --project=sub", "/repo/api", &sigs));
    }

    fn web_sig() -> Vec<ServiceSignature> {
        one_sig(&["npm", "run", "dev"], Some("/repo/web"), &[])
    }

    fn cwds() -> impl Strategy<Value = &'static str> {
        prop::sample::select(vec!["/repo", "/repo/web", "/repo/web/src", "/tmp"])
    }

    fn shell_value_options() -> impl Strategy<Value = String> {
        let option = prop::sample::select(vec![
            "-o",
            "-O",
            "+o",
            "+O",
            "-eo",
            "-euo",
            "--rcfile",
            "--init-file",
        ]);
        prop::collection::vec((option, "[a-z]{1,8}"), 0..4).prop_map(|pairs| {
            pairs
                .iter()
                .map(|(option, value)| format!("{option} {value} "))
                .collect::<Vec<_>>()
                .concat()
        })
    }

    proptest! {
        #[test]
        fn noexec_never_hits(
            before in "[a-np-zA-NP-Z]{0,4}",
            after in "[a-np-zA-NP-Z]{0,4}",
        ) {
            let sigs = one_sig(&["/repo/scripts/sh/launch-dev.sh"], None, &[]);
            let command = format!("bash -{before}n{after} scripts/sh/launch-dev.sh");
            prop_assert!(!hits(&command, "/repo", &sigs), "{}", command);
        }

        #[test]
        fn a_shell_option_with_a_value_never_changes_the_verdict(
            shell in prop::sample::select(vec!["bash", "sh", "zsh", "dash", "/bin/bash"]),
            options in shell_value_options(),
            tail in prop::sample::select(vec![
                "-c 'npm run dev'",
                "-lc 'npm run dev'",
                "-c 'cd web && npm run dev'",
                "-c 'cd .. && npm run dev'",
                "-c 'npm run build'",
                "-c 'echo npm run dev'",
                "-c",
                "npm run dev",
                "run.sh",
            ]),
            cwd in cwds(),
        ) {
            let sigs = web_sig();
            let plain = format!("{shell} {tail}");
            let with_options = format!("{shell} {options}{tail}");
            prop_assert_eq!(hits(&with_options, cwd, &sigs), hits(&plain, cwd, &sigs));
        }

        #[test]
        fn an_env_option_with_an_unused_value_never_changes_the_verdict(
            pairs in prop::collection::vec(
                (
                    prop::sample::select(vec!["-u ", "-u", "--unset ", "--unset=", "-a ", "--argv0="]),
                    "[A-Z]{1,6}",
                ),
                0..4,
            ),
            command in prop::sample::select(vec![
                "npm run dev",
                "npm run build",
                "bash -c 'npm run dev'",
                "FOO=1 npm run dev",
                "ls",
            ]),
            cwd in cwds(),
        ) {
            let sigs = web_sig();
            let options = pairs
                .iter()
                .map(|(o, v)| format!("{o}{v} "))
                .collect::<Vec<_>>()
                .concat();
            let with_options = format!("env {options}{command}");
            prop_assert_eq!(hits(&with_options, cwd, &sigs), hits(command, cwd, &sigs));
        }

        #[test]
        fn env_chdir_gives_the_verdict_of_cd(
            form in prop::sample::select(vec!["-C ", "-C", "--chdir ", "--chdir="]),
            dir in prop::sample::select(vec!["web", "/repo/web", "..", ".", "other", "../web"]),
            command in prop::sample::select(vec![
                "npm run dev",
                "npm run build",
                "bash -c 'npm run dev'",
                "bash -o pipefail -c 'npm run dev'",
            ]),
            cwd in cwds(),
        ) {
            let sigs = web_sig();
            let with_env = format!("env {form}{dir} {command}");
            let with_cd = format!("cd {dir} && {command}");
            prop_assert_eq!(hits(&with_env, cwd, &sigs), hits(&with_cd, cwd, &sigs));
        }

        #[test]
        fn env_split_string_gives_the_verdict_of_the_words(
            command in prop::sample::select(vec![
                "npm run dev",
                "npm run build",
                "FOO=1 npm run dev",
                "-u HOME npm run dev",
                "ls",
            ]),
            form in prop::sample::select(vec!["-S ", "-S", "--split-string ", "--split-string="]),
            cwd in cwds(),
        ) {
            let sigs = web_sig();
            let split = format!("env {form}'{command}'");
            let plain = format!("env {command}");
            prop_assert_eq!(hits(&split, cwd, &sigs), hits(&plain, cwd, &sigs));
        }

        #[test]
        fn wrappers_with_arbitrary_arguments_never_panic(
            words in prop::collection::vec(
                prop_oneof![
                    prop::sample::select(vec![
                        "env", "bash", "sh", "-c", "-o", "-O", "+o", "-C", "--chdir", "-S", "-u",
                        "--rcfile", "timeout", "nohup", "A=1", "npm", "run", "dev", "'npm run dev'",
                    ]).prop_map(str::to_owned),
                    "[ -~]{0,6}",
                ],
                0..10,
            ),
        ) {
            let _ = hits(&words.join(" "), "/repo/web", &web_sig());
        }
    }

    proptest! {
        #[test]
        fn valid_names_are_assignments(
            name in "[A-Za-z_][A-Za-z0-9_]{0,8}",
            value in "[ -~]{0,8}",
        ) {
            let token = format!("{name}={value}");
            prop_assert!(is_assignment(&token));
        }

        #[test]
        fn invalid_names_are_not_assignments(
            bad in prop_oneof![
                "[0-9][A-Za-z0-9_]{0,5}",
                "[A-Za-z_]{1,3}[-.:/@ ][A-Za-z0-9_]{0,3}",
                Just(String::new()),
            ],
            value in "[ -~]{0,8}",
        ) {
            let token = format!("{bad}={value}");
            prop_assert!(!is_assignment(&token));
        }

        #[test]
        fn a_word_without_equals_is_not_an_assignment(word in "[A-Za-z_][A-Za-z0-9_]{0,8}") {
            prop_assert!(!is_assignment(&word));
        }

        #[test]
        fn normalize_is_idempotent_and_removes_dots(
            parts in prop::collection::vec(prop::sample::select(vec!["a", "b", "..", "."]), 0..8),
            rooted in any::<bool>(),
        ) {
            let raw = format!("{}{}", if rooted { "/" } else { "" }, parts.join("/"));
            let once = normalize(Path::new(&raw));
            prop_assert_eq!(&normalize(&once), &once);
            if rooted {
                prop_assert!(once.is_absolute());
                prop_assert!(
                    once.components()
                        .all(|c| !matches!(c, Component::ParentDir | Component::CurDir))
                );
            }
        }
    }
}
