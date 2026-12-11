use crate::ids::ServiceName;
use crate::shell::{COMMAND_KEYWORDS, split_commands};
use std::path::{Component, Path, PathBuf};

/// One token position in a launch command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TokenPattern {
    Exact(String),
    AnyOf(Vec<String>),
    /// A token whose last path component is this name, at any position.
    Basename(String),
    /// The command name, or the same name inside a `node_modules/.bin` directory
    /// (`vite`, `node_modules/.bin/vite`). A script of the project with that name is not it.
    NodeBin(String),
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
    /// After the prefix only flags and the values of `--flag value` pairs may follow: any
    /// other token (a subcommand) makes the command a non-launch.
    pub no_arguments: bool,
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

/// Child scripts deeper than this are not read, so a crafted command cannot exhaust the stack.
const MAX_NESTING: usize = 16;

/// Finds the first segment of `command` (run from `cwd`) that matches a signature.
pub fn guard_check(command: &str, cwd: &Path, sigs: &[ServiceSignature]) -> Option<GuardHit> {
    scan(command, cwd, sigs, true, 0)
}

/// Whether any segment of `command` is a `timeshare up` call: the program is `timeshare`
/// (behind the same wrappers that the guard removes) and the first argument that is not a
/// flag is `up`.
pub fn is_timeshare_up(command: &str) -> bool {
    calls_up(command, true, 0)
}

/// `may_recurse` is false inside a `bash -c` string, as in `scan`.
fn calls_up(command: &str, may_recurse: bool, nesting: usize) -> bool {
    split_commands(command).iter().any(|c| {
        let in_child = nesting < MAX_NESTING
            && c.child_scripts
                .iter()
                .any(|script| calls_up(script, may_recurse, nesting + 1));
        in_child
            || match unwrap_segment(&c.words).command {
                Unwrapped::Inline(script) => may_recurse && calls_up(&script, false, nesting),
                Unwrapped::Run(tokens) => is_up_call(&tokens),
            }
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

/// `may_recurse` is false inside a `bash -c` string, so nesting is followed once. A child
/// script (a subshell, a substitution) is scanned with a copy of the cwd: its `cd` stays local.
fn scan(
    command: &str,
    cwd: &Path,
    sigs: &[ServiceSignature],
    may_recurse: bool,
    nesting: usize,
) -> Option<GuardHit> {
    let mut cwd = normalize(cwd);
    let mut dir_stack: Vec<PathBuf> = Vec::new();
    for command in split_commands(command) {
        if nesting < MAX_NESTING
            && let Some(hit) = command
                .child_scripts
                .iter()
                .find_map(|script| scan(script, &cwd, sigs, may_recurse, nesting + 1))
        {
            return Some(hit);
        }
        let segment = command.words;
        let unwrapped = unwrap_segment(&segment);
        let here = unwrapped
            .dir
            .map_or_else(|| cwd.clone(), |dir| normalize(&cwd.join(dir)));
        match unwrapped.command {
            Unwrapped::Inline(script) => {
                if may_recurse && let Some(hit) = scan(&script, &here, sigs, false, nesting) {
                    return Some(hit);
                }
            }
            Unwrapped::Run(tokens) => {
                if change_directory(&tokens, &mut cwd, &mut dir_stack) {
                    continue;
                }
                if let Some((found, shape)) = find_signature(&tokens, &here, sigs) {
                    return Some(GuardHit {
                        service: found.service.clone(),
                        segment: segment.join(" "),
                        shape,
                    });
                }
            }
        }
    }
    None
}

/// The signature that `tokens` match, and the shape of the hit. When no signature matches,
/// a program with a `/` in front of the command is read once as a wrapper script and the
/// tokens behind it get one more try.
fn find_signature<'a>(
    tokens: &[String],
    cwd: &Path,
    sigs: &'a [ServiceSignature],
) -> Option<(&'a ServiceSignature, GuardShape)> {
    let find = |tokens: &[String]| sigs.iter().find(|s| matches(tokens, cwd, &s.sig));
    if let Some(found) = find(tokens) {
        return Some((found, found.sig.shape));
    }
    let (program, behind) = tokens.split_first()?;
    if !program.contains('/') || is_system_tool(program) {
        return None;
    }
    find(behind).map(|found| (found, GuardShape::Wrapper))
}

/// The directories of the system's tools. A program there is `echo` or `grep`, not a
/// wrapper script of the project.
const SYSTEM_BIN_DIRS: [&str; 5] = ["/bin", "/usr/bin", "/usr/local/bin", "/sbin", "/usr/sbin"];

fn is_system_tool(program: &str) -> bool {
    let path = Path::new(program);
    path.is_absolute() && {
        let path = normalize(path);
        SYSTEM_BIN_DIRS.iter().any(|dir| path.starts_with(dir))
    }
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
            "command" if is_lookup(rest) => break Unwrapped::Run(Vec::new()),
            "nohup" | "exec" | "command" => rest.to_vec(),
            "setsid" | "time" => skip_while_flag(rest).to_vec(),
            "timeout" => skip_timeout_arguments(rest).to_vec(),
            "bash" | "sh" | "zsh" | "dash" => break shell_invocation(rest),
            keyword if COMMAND_KEYWORDS.contains(&keyword) => rest.to_vec(),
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

/// `command -v name` and `command -V name` describe a command and run nothing.
fn is_lookup(args: &[String]) -> bool {
    args.iter()
        .take_while(|arg| arg.starts_with('-'))
        .any(|arg| !arg.starts_with("--") && arg.contains(['v', 'V']))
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
            if sig.no_arguments && i + 1 < tokens.len() {
                return false;
            }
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
            if sig.no_arguments && !is_flag_value(tokens, i) {
                return false;
            }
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

/// Whether `tokens[at]` is the value of the `--flag value` pair before it. A
/// `--flag=value` token has its value inside.
fn is_flag_value(tokens: &[String], at: usize) -> bool {
    at.checked_sub(1)
        .and_then(|before| tokens.get(before))
        .is_some_and(|flag| flag.starts_with("--") && !flag.contains('='))
}

fn in_node_bin(token: &str, name: &str) -> bool {
    let path = Path::new(token);
    path.file_name().is_some_and(|file| file == name)
        && path
            .parent()
            .is_some_and(|dir| dir.ends_with("node_modules/.bin"))
}

fn pattern_matches(pattern: &TokenPattern, token: &str, program: bool, cwd: &Path) -> bool {
    let candidates = match pattern {
        TokenPattern::Exact(s) => std::slice::from_ref(s),
        TokenPattern::AnyOf(items) => items.as_slice(),
        TokenPattern::Basename(name) => return basename(token) == name,
        TokenPattern::NodeBin(name) => return token == name || in_node_bin(token, name),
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
                no_arguments: false,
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
    fn launches_in_groups_keywords_and_substitutions_are_denied() {
        let cases = [
            ("subshell", "(npm run dev)"),
            ("background subshell", "(nohup npm run dev > log 2>&1 &)"),
            ("subshell with cd", "(cd /repo/web && npm run dev)"),
            ("nested subshell", "( (npm run dev) )"),
            ("brace group", "{ npm run dev; }"),
            ("command substitution", "x=$(npm run dev)"),
            ("quoted substitution", r#"echo "$(npm run dev)""#),
            ("backticks", "echo `npm run dev`"),
            ("process substitution", "cat <(npm run dev)"),
            ("if", "if npm run dev; then true; fi"),
            ("then", "if true; then npm run dev; fi"),
            ("else", "if false; then true; else npm run dev; fi"),
            ("while do", "while true; do npm run dev; done"),
            ("for do", "for i in 1; do npm run dev; done"),
            ("negation", "! npm run dev"),
            ("keyword before subshell", "if (npm run dev); then true; fi"),
            ("bash -c in a subshell", "(bash -c 'npm run dev')"),
        ];
        for (label, command) in cases {
            let cwd = if command.contains("/repo/web") {
                "/repo"
            } else {
                "/repo/web"
            };
            assert_eq!(
                service_of(command, cwd).as_deref(),
                Some("web"),
                "{label}: {command}"
            );
        }
    }

    #[test]
    fn a_cd_in_a_child_shell_stays_local_and_in_a_brace_group_does_not() {
        assert_eq!(check("(cd /repo/web) && npm run dev", "/repo"), None);
        assert_eq!(check("x=$(cd /repo/web) && npm run dev", "/repo"), None);
        assert_eq!(
            service_of("{ cd /repo/web; } && npm run dev", "/repo").as_deref(),
            Some("web")
        );
    }

    #[test]
    fn a_hit_in_a_subshell_reports_the_inner_segment() -> TestResult {
        let hit = check("(cd web && npm run dev)", "/repo").ok_or("the command is not denied")?;
        assert_eq!(hit, ("web".to_owned(), "npm run dev".to_owned()));
        Ok(())
    }

    #[test]
    fn groups_without_a_launch_are_allowed() {
        for command in [
            "(cd /repo/web && npm ci)",
            "x=$(git rev-parse HEAD) && echo $x",
            "if test -f x; then echo yes; fi",
            "echo '(npm run dev)'",
            "git commit -m \"$(cat <<'EOF'\nfix: npm run dev\nnpm run dev\nEOF\n)\"",
            "git commit -m \"$(cat <<'EOF'\nit's npm run dev\nnpm run dev\nEOF\n)\"",
            "gh pr create --body \"$(cat <<EOF\n(npm run dev)\n\\`npm run dev\\`\nEOF\n)\"",
        ] {
            assert_eq!(check(command, "/repo/web"), None, "{command}");
        }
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
            "(timeshare up web)",
            "x=$(timeshare up web --json)",
            "if true; then timeshare up web; fi",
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
                no_arguments: false,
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
        fn any_nesting_of_groups_keeps_the_verdict(
            wrappers in prop::collection::vec(
                prop::sample::select(vec![
                    ("(", ")"),
                    ("{ ", "; }"),
                    ("x=$(", ")"),
                    ("echo \"$(", ")\""),
                    ("echo `", "`"),
                    ("cat <(", ")"),
                    ("if true; then ", "; fi"),
                    ("while true; do ", "; done"),
                    ("! ", ""),
                ]),
                0..4,
            ),
            inner in prop::sample::select(vec!["npm run dev", "npm run build", "cd web && npm run dev"]),
            cwd in cwds(),
        ) {
            let sigs = web_sig();
            let mut command = inner.to_owned();
            for (open, close) in &wrappers {
                // A backtick pair cannot hold another one unescaped.
                if *open == "echo `" && command.contains('`') {
                    continue;
                }
                command = format!("{open}{command}{close}");
            }
            prop_assert_eq!(hits(&command, cwd, &sigs), hits(inner, cwd, &sigs), "{}", command);
        }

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

#[cfg(test)]
mod shape_tests {
    use super::*;
    use crate::testing::TestResult;
    use proptest::prelude::*;

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    fn signature(prefix: Vec<TokenPattern>, workdir: Option<&str>) -> LaunchSignature {
        LaunchSignature {
            prefix,
            workdir: workdir.map(PathBuf::from),
            dir_flags: Vec::new(),
            target_files: Vec::new(),
            target_extensions: Vec::new(),
            excluded_words: Vec::new(),
            no_arguments: false,
            shape: GuardShape::Direct,
        }
    }

    fn service(name: &str, sig: LaunchSignature) -> ServiceSignature {
        ServiceSignature {
            service: ServiceName(name.into()),
            sig,
        }
    }

    fn exact(word: &str) -> TokenPattern {
        TokenPattern::Exact(word.into())
    }

    /// `dotnet run` and `dotnet watch` of the project in `/repo/src/backend/Rota.Api`.
    fn api() -> Vec<ServiceSignature> {
        ["run", "watch"]
            .into_iter()
            .map(|verb| {
                let mut sig = signature(
                    vec![exact("dotnet"), exact(verb)],
                    Some("/repo/src/backend/Rota.Api"),
                );
                sig.dir_flags = strings(&["--project", "-p"]);
                sig.excluded_words = strings(&["test", "build", "--list"]);
                service("api", sig)
            })
            .collect()
    }

    /// `dotnet <name>.dll` from any directory, with flags only.
    fn dll(name: &str) -> Vec<ServiceSignature> {
        let mut sig = signature(
            vec![
                exact("dotnet"),
                TokenPattern::Basename(format!("{name}.dll")),
            ],
            None,
        );
        sig.no_arguments = true;
        sig.shape = GuardShape::Dll;
        vec![service("api", sig)]
    }

    fn shape(command: &str, cwd: &str, sigs: &[ServiceSignature]) -> Option<GuardShape> {
        guard_check(command, Path::new(cwd), sigs).map(|hit| hit.shape)
    }

    #[test]
    fn wrapper_script_before_a_launch_is_denied() -> TestResult {
        let sigs = api();
        for command in [
            "nohup ./with-test-db.sh dotnet run --project src/backend/Rota.Api --no-launch-profile --urls http://localhost:5227",
            "/abs/tmp/with-test-db.sh dotnet run --project src/backend/Rota.Api",
            "FOO=1 nohup setsid ./w.sh dotnet watch --project src/backend/Rota.Api &",
            "bash ./w.sh dotnet run --project src/backend/Rota.Api",
            "bash w.sh dotnet run --project src/backend/Rota.Api",
            "env -C src/backend/Rota.Api ./w.sh dotnet run",
            "cd src/backend/Rota.Api && ../../../scripts/w.sh dotnet run",
        ] {
            let hit = guard_check(command, Path::new("/repo"), &sigs)
                .ok_or_else(|| format!("no hit: {command}"))?;
            assert_eq!(hit.shape, GuardShape::Wrapper, "{command}");
            assert_eq!(hit.service, ServiceName("api".into()), "{command}");
        }
        assert_eq!(
            shape("dotnet run --project src/backend/Rota.Api", "/repo", &sigs),
            Some(GuardShape::Direct)
        );
        Ok(())
    }

    #[test]
    fn a_bare_command_before_launch_words_is_not_a_wrapper() {
        let sigs = api();
        for command in [
            "echo dotnet run --project src/backend/Rota.Api",
            "grep -rn dotnet run src",
            "git commit -m x dotnet run",
            "echo ./w.sh dotnet run",
            "./run-tests.sh dotnet test",
        ] {
            assert_eq!(
                shape(command, "/repo/src/backend/Rota.Api", &sigs),
                None,
                "{command}"
            );
        }
    }

    #[test]
    fn the_wrapper_rule_applies_once() {
        let sigs = api();
        let cwd = "/repo/src/backend/Rota.Api";
        assert_eq!(shape("./a.sh ./b.sh dotnet run", cwd, &sigs), None);
        assert_eq!(shape("./a.sh nohup dotnet run", cwd, &sigs), None);
        assert_eq!(
            shape("./a.sh dotnet run", cwd, &sigs),
            Some(GuardShape::Wrapper)
        );
    }

    #[test]
    fn a_wrapper_before_something_that_is_not_the_launch_is_allowed() {
        let sigs = api();
        for (command, cwd) in [
            ("./w.sh dotnet build", "/repo/src/backend/Rota.Api"),
            ("./w.sh dotnet test --project src/backend/Rota.Api", "/repo"),
            ("./w.sh dotnet run", "/repo/src/other"),
            ("./w.sh dotnet run --project src/other", "/repo"),
            ("./w.sh", "/repo/src/backend/Rota.Api"),
            ("./w.sh -x", "/repo/src/backend/Rota.Api"),
            ("./w.sh --help dotnet", "/repo/src/backend/Rota.Api"),
            ("bash -n ./w.sh dotnet run", "/repo/src/backend/Rota.Api"),
        ] {
            assert_eq!(shape(command, cwd, &sigs), None, "{command} in {cwd}");
        }
    }

    #[test]
    fn a_built_dll_is_a_launch_from_any_directory() {
        let sigs = dll("Rota.Api");
        for (command, cwd) in [
            (
                "dotnet Rota.Api.dll",
                "/repo/artifacts/bin/Rota.Api/release",
            ),
            (
                "dotnet artifacts/bin/Rota.Api/release/Rota.Api.dll",
                "/repo",
            ),
            (
                "nohup dotnet /abs/Rota.Api.dll --urls http://127.0.0.1:5391",
                "/tmp",
            ),
            ("dotnet ./Rota.Api.dll --urls=http://x:1 --no-color", "/tmp"),
            ("./w.sh dotnet Rota.Api.dll", "/tmp"),
        ] {
            assert!(shape(command, cwd, &sigs).is_some(), "{command}");
        }
        assert_eq!(
            shape("dotnet Rota.Api.dll", "/tmp", &sigs),
            Some(GuardShape::Dll)
        );
        assert_eq!(
            shape("./w.sh dotnet Rota.Api.dll", "/tmp", &sigs),
            Some(GuardShape::Wrapper)
        );
    }

    #[test]
    fn a_dll_that_is_not_the_service_or_has_a_subcommand_is_allowed() {
        let sigs = dll("Rota.Api");
        for command in [
            "dotnet Other.dll",
            "dotnet Rota.Api.dll.bak",
            "dotnet Rota.Api.Tests.dll",
            "dotnet NotRota.Api.dll",
            "dotnet Rota.Api.dll migrate-database",
            "dotnet Rota.Api.dll --urls http://x:1 migrate-database",
            "dotnet Rota.Api.dll --urls=http://x:1 migrate-database",
            "dotnet Rota.Api.dll -p 5000",
            "dotnet --roll-forward Major Other.dll",
            "echo dotnet Rota.Api.dll",
            "cat Rota.Api.dll",
            "ls Rota.Api.dll",
            "Rota.Api.dll",
        ] {
            assert_eq!(shape(command, "/tmp", &sigs), None, "{command}");
        }
    }

    #[test]
    fn a_dll_flag_value_may_follow_a_long_flag() {
        let sigs = dll("Rota.Api");
        assert!(hits(
            "dotnet Rota.Api.dll --urls http://x:1 --environment Development",
            &sigs
        ));
        assert!(hits("dotnet Rota.Api.dll --urls=http://x:1", &sigs));
        assert!(!hits("dotnet Rota.Api.dll --urls http://x:1 extra", &sigs));
    }

    fn hits(command: &str, sigs: &[ServiceSignature]) -> bool {
        guard_check(command, Path::new("/tmp"), sigs).is_some()
    }

    /// `vite` and the ways to run it, in `/repo/web`.
    fn vite() -> Vec<ServiceSignature> {
        let patterns: [Vec<TokenPattern>; 5] = [
            vec![TokenPattern::NodeBin("vite".into())],
            vec![exact("npx"), exact("vite")],
            vec![exact("pnpm"), exact("exec"), exact("vite")],
            vec![exact("yarn"), exact("vite")],
            vec![exact("bunx"), exact("vite")],
        ];
        patterns
            .into_iter()
            .map(|prefix| {
                let mut sig = signature(prefix, Some("/repo/web"));
                sig.dir_flags = strings(&["--prefix", "-C", "--cwd", "--dir"]);
                sig.excluded_words = strings(&[
                    "build",
                    "preview",
                    "optimize",
                    "--help",
                    "--version",
                    "-h",
                    "-v",
                ]);
                sig.shape = GuardShape::Binary;
                service("web", sig)
            })
            .collect()
    }

    #[test]
    fn the_binary_of_a_script_is_a_launch_in_its_directory() {
        let sigs = vite();
        for command in [
            "npx vite --port 5299",
            "vite",
            "pnpm exec vite",
            "yarn vite --host",
            "bunx vite",
            "node_modules/.bin/vite --host 127.0.0.1",
            "./node_modules/.bin/vite",
            "nohup npx vite --port 5299 &",
            "npx --yes vite",
        ] {
            assert_eq!(
                shape(command, "/repo/web", &sigs),
                Some(GuardShape::Binary),
                "{command}"
            );
        }
        assert_eq!(
            shape("npx vite --prefix web", "/repo", &sigs),
            Some(GuardShape::Binary)
        );
    }

    #[test]
    fn the_binary_of_a_script_that_does_not_launch_is_allowed() {
        let sigs = vite();
        for (command, cwd) in [
            ("vite build", "/repo/web"),
            ("npx vite preview --outDir x", "/repo/web"),
            ("npx vite --help", "/repo/web"),
            ("npx vite --version", "/repo/web"),
            ("npx vite optimize", "/repo/web"),
            ("npx vite --port 5299", "/repo/other"),
            ("vite", "/repo"),
            ("node_modules/.bin/vite --host 127.0.0.1", "/repo/api"),
            ("pnpm exec vite", "/repo"),
            ("echo vite", "/repo/web"),
            ("grep vite package.json", "/repo/web"),
            ("cat node_modules/.bin/vite", "/repo/web"),
            ("npm run vite", "/repo/web"),
            ("./scripts/vitest", "/repo/web"),
        ] {
            assert_eq!(shape(command, cwd, &sigs), None, "{command} in {cwd}");
        }
    }

    #[test]
    fn a_lookup_of_a_command_is_not_a_run() {
        let mut sigs = vite();
        sigs.extend(api());
        for command in [
            "command -v vite",
            "command -V vite",
            "command -pv vite",
            "command -vp vite",
            "command -v dotnet run",
            "nohup command -v vite",
            "which vite",
            "type vite",
            "type -a vite",
            "hash vite",
            "whereis vite",
            "env which vite",
        ] {
            assert_eq!(shape(command, "/repo/web", &sigs), None, "{command}");
        }
        assert_eq!(
            shape("command vite", "/repo/web", &sigs),
            Some(GuardShape::Binary)
        );
        assert_eq!(
            shape("command -p vite", "/repo/web", &sigs),
            Some(GuardShape::Binary)
        );
    }

    #[test]
    fn an_ordinary_tool_by_its_system_path_is_not_a_wrapper() {
        let mut sigs = api();
        sigs.extend(vite());
        sigs.push(service(
            "guarded",
            signature(vec![exact("/repo/scripts/dev.sh")], None),
        ));
        for (command, cwd) in [
            (
                "/bin/echo dotnet run --project src/backend/Rota.Api",
                "/repo",
            ),
            (
                "/usr/bin/grep -rn dotnet run src",
                "/repo/src/backend/Rota.Api",
            ),
            ("/usr/bin/which vite", "/repo/web"),
            ("/usr/bin/shellcheck scripts/dev.sh", "/repo"),
            (
                "/usr/local/bin/tool dotnet run",
                "/repo/src/backend/Rota.Api",
            ),
            ("/sbin/tool dotnet run", "/repo/src/backend/Rota.Api"),
            ("/usr/sbin/tool dotnet run", "/repo/src/backend/Rota.Api"),
            (
                "nohup /usr/bin/echo dotnet run",
                "/repo/src/backend/Rota.Api",
            ),
        ] {
            assert_eq!(shape(command, cwd, &sigs), None, "{command}");
        }
        // The same path in a directory that is not a system one stays a wrapper.
        for command in [
            "/usr/binx/w.sh dotnet run --project src/backend/Rota.Api",
            "/opt/bin/w.sh dotnet run --project src/backend/Rota.Api",
            "/usr/bin/../../tmp/w.sh dotnet run --project src/backend/Rota.Api",
            "./bin/w.sh dotnet run --project src/backend/Rota.Api",
        ] {
            assert_eq!(
                shape(command, "/repo", &sigs),
                Some(GuardShape::Wrapper),
                "{command}"
            );
        }
    }

    #[test]
    fn nothing_after_a_double_dash_is_a_dll_launch() {
        let sigs = dll("Rota.Api");
        for command in [
            "dotnet Rota.Api.dll -- migrate",
            "dotnet Rota.Api.dll --urls http://x:1 -- migrate",
            "dotnet Rota.Api.dll -- --urls http://x:1",
            "dotnet Rota.Api.dll -- a b c",
        ] {
            assert_eq!(shape(command, "/tmp", &sigs), None, "{command}");
        }
        assert_eq!(
            shape("dotnet Rota.Api.dll --", "/tmp", &sigs),
            Some(GuardShape::Dll)
        );
        assert_eq!(
            shape("dotnet Rota.Api.dll --verbose seed", "/tmp", &sigs),
            Some(GuardShape::Dll)
        );
    }

    fn word() -> impl Strategy<Value = String> {
        prop_oneof![
            prop::sample::select(vec![
                "dotnet",
                "Rota.Api.dll",
                "--urls",
                "http://x:1",
                "-p",
                "--",
                "./w.sh",
                "nohup",
                "vite",
                "npx",
                "build",
                "bash",
                "-c",
                "'dotnet Rota.Api.dll'",
                "cd",
                "&&",
                "env",
            ])
            .prop_map(str::to_owned),
            "[ -~]{0,6}",
        ]
    }

    proptest! {
        #[test]
        fn the_new_pattern_and_flag_never_panic(words in prop::collection::vec(word(), 0..12)) {
            let command = words.join(" ");
            let mut sigs = dll("Rota.Api");
            sigs.extend(vite());
            sigs.extend(api());
            let _ = guard_check(&command, Path::new("/repo/web"), &sigs);
        }

        #[test]
        fn a_dll_with_only_flags_and_values_after_it_is_a_launch(
            flags in prop::collection::vec(
                ("--[a-z]{1,8}", prop::option::of("[a-z0-9:/.]{1,10}")),
                0..4,
            ),
        ) {
            let tail = flags
                .iter()
                .map(|(flag, value)| value.as_ref().map_or_else(
                    || flag.clone(),
                    |v| format!("{flag} {v}"),
                ))
                .collect::<Vec<_>>()
                .join(" ");
            let command = format!("dotnet Rota.Api.dll {tail}");
            prop_assert!(hits(&command, &dll("Rota.Api")), "{}", command);
        }

        #[test]
        fn a_dll_followed_by_a_bare_word_is_never_a_launch(
            word in "[a-z][a-z-]{0,10}",
            flag in prop::option::of("--[a-z]{1,6}=[a-z]{1,6}"),
        ) {
            let command = format!(
                "dotnet Rota.Api.dll {} {word}",
                flag.unwrap_or_default()
            );
            prop_assert!(!hits(&command, &dll("Rota.Api")), "{}", command);
        }

        #[test]
        fn a_wrapper_path_before_a_launch_is_always_a_wrapper(
            dir in "[a-z]{1,6}",
            script in "[a-z]{1,6}",
        ) {
            let command = format!("./{dir}/{script}.sh dotnet run --project src/backend/Rota.Api");
            prop_assert_eq!(
                shape(&command, "/repo", &api()),
                Some(GuardShape::Wrapper),
                "{}",
                command
            );
        }

        #[test]
        fn a_program_under_a_system_bin_dir_is_never_a_wrapper(
            dir in prop::sample::select(vec![
                "/bin", "/usr/bin", "/usr/local/bin", "/sbin", "/usr/sbin", "//usr//bin", "/usr/bin/.",
            ]),
            program in "[a-z]{1,8}".prop_filter("not a wrapper word of the scanner", |p| {
                !["dotnet", "sh", "env", "exec", "time", "nohup", "bash", "zsh", "dash", "setsid", "command", "timeout"]
                    .contains(&p.as_str())
            }),
            tail in prop::sample::select(vec![
                "dotnet run --project src/backend/Rota.Api",
                "dotnet watch",
                "-x dotnet run",
            ]),
        ) {
            let command = format!("{dir}/{program} {tail}");
            prop_assert_ne!(
                shape(&command, "/repo/src/backend/Rota.Api", &api()),
                Some(GuardShape::Wrapper),
                "{}",
                command
            );
        }

        #[test]
        fn nothing_after_a_double_dash_is_ever_a_dll_launch(
            before in "( --?[a-z]{1,6}( [a-z0-9]{1,5})?){0,2}",
            after in "[a-z0-9]{1,6}( [ -~]{0,6})?",
        ) {
            let command = format!("dotnet Rota.Api.dll{before} -- {after}");
            prop_assert!(!hits(&command, &dll("Rota.Api")), "{}", command);
        }

        #[test]
        fn a_word_without_a_slash_is_never_a_wrapper(
            program in "[a-z]{1,8}".prop_filter("not a wrapper word of the scanner", |p| {
                !COMMAND_KEYWORDS.contains(&p.as_str())
                    && !["dotnet", "sh", "env", "exec", "nohup", "bash", "zsh", "dash", "setsid", "command", "timeout"]
                        .contains(&p.as_str())
            }),
        ) {
            let command = format!("{program} dotnet run --project src/backend/Rota.Api");
            prop_assert_eq!(shape(&command, "/repo", &api()), None, "{}", command);
        }
    }
}
