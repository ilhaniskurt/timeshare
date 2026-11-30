use crate::identity::LinuxIdentityProbe;
use crate::procfs;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use timeshare_app::ports::process::ProcessIdentityProbe;
use timeshare_app::ports::session::{
    CallerHint, CallerIdentity, CallerMode, EnvSnapshot, IdSourceKind, IdentityError,
    SessionResolver, env,
};
use timeshare_app::ports::store::StateStore;
use timeshare_domain::ids::{SessionId, hex};
use timeshare_domain::process::ProcessIdentity;
use timeshare_domain::session::{HolderKind, SessionKey};

/// Test-only opt-in: accept a live `CLAUDE_PID` that is not an ancestor of the caller
/// (tests point it at a `sleep` they own). Release builds ignore it.
const TEST_ACCEPT_CLAUDE_PID: &str = "TIMESHARE_TEST_ACCEPT_CLAUDE_PID";

const SHELLS: [&str; 5] = ["sh", "bash", "zsh", "fish", "dash"];
const MAX_DEPTH: usize = 128;

/// Resolves callers from the environment, the parent process chain and the anchor registry.
pub struct LinuxSessionResolver {
    env: EnvSnapshot,
    store: Arc<dyn StateStore>,
    probe: Arc<LinuxIdentityProbe>,
    mode: CallerMode,
}

impl LinuxSessionResolver {
    pub fn new(
        env: EnvSnapshot,
        store: Arc<dyn StateStore>,
        probe: Arc<LinuxIdentityProbe>,
        mode: CallerMode,
    ) -> Self {
        Self {
            env,
            store,
            probe,
            mode,
        }
    }

    /// The agent anchor is only ever the nearest `claude` ancestor, so hook, Bash and MCP
    /// callers of one session get one key. `CLAUDE_PID` never overrides it (nested sessions
    /// can inherit an outer session's value).
    fn agent_anchor(&self, chain: &[Ancestor]) -> Option<ProcessIdentity> {
        self.test_foreign_anchor(chain)
            .or_else(|| nearest_claude(chain).and_then(|a| self.identity_of(a)))
    }

    /// A live `CLAUDE_PID` that is not in the chain. `None` unless this is a debug build,
    /// the test opt-in is set and the caller is not the MCP server.
    fn test_foreign_anchor(&self, chain: &[Ancestor]) -> Option<ProcessIdentity> {
        if !cfg!(debug_assertions)
            || self.mode == CallerMode::Mcp
            || self.env.get(TEST_ACCEPT_CLAUDE_PID) != Some("1")
        {
            return None;
        }
        let pid: u32 = self.env.get("CLAUDE_PID")?.parse().ok()?;
        if chain.iter().any(|a| a.pid == pid) {
            return None;
        }
        self.probe.current(pid)
    }

    /// The identity of a chain entry, if it is still the same process the walk read.
    fn identity_of(&self, a: &Ancestor) -> Option<ProcessIdentity> {
        self.probe
            .current(a.pid)
            .filter(|id| id.start_ticks == a.start_ticks)
    }

    fn registry(&self, anchor: &ProcessIdentity) -> Option<SessionId> {
        let key = SessionKey::Anchor {
            pid: anchor.pid,
            start_ticks: anchor.start_ticks,
            boot_id: anchor.boot_id.clone(),
        };
        let s = self.store.session(&key).ok()??;
        (s.kind == HolderKind::Agent).then_some(s.session_id)
    }
}

impl SessionResolver for LinuxSessionResolver {
    fn resolve(&self, hint: &CallerHint) -> Result<CallerIdentity, IdentityError> {
        let chain = walk_ancestors();
        let evidence = Evidence {
            env: &self.env,
            mode: self.mode,
            hint,
            anchor: self.agent_anchor(&chain),
        };
        let found = evidence.session_id(|a| self.registry(a));
        evidence.classify(found, || Human {
            uid: nix::unistd::getuid().as_raw(),
            tty: stdin_tty(),
            shell: nearest_shell(&chain).and_then(|a| self.identity_of(a)),
        })
    }

    fn agent_session_detected(&self) -> bool {
        self.env.has_claude_env()
    }
}

/// One process above the caller, as the walk read it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Ancestor {
    pid: u32,
    start_ticks: u64,
    comm: String,
    argv: Vec<String>,
    exe: Option<String>,
}

/// The caller's ancestors, nearest first, from the parent up to and including pid 1.
/// Stops at a parent that started after its child: the parent died and its pid was reused.
fn walk_ancestors() -> Vec<Ancestor> {
    let mut out = Vec::new();
    let Ok(me) = procfs::read_stat(std::process::id()) else {
        return out;
    };
    let (mut pid, mut child_start) = (me.ppid, me.start_ticks);
    while pid != 0 && out.len() < MAX_DEPTH {
        let Ok(stat) = procfs::read_stat(pid) else {
            break;
        };
        if stat.start_ticks > child_start {
            break;
        }
        out.push(Ancestor {
            pid,
            start_ticks: stat.start_ticks,
            comm: procfs::read_comm(pid).unwrap_or_default(),
            argv: procfs::read_argv(pid).unwrap_or_default(),
            exe: procfs::read_exe(pid),
        });
        (pid, child_start) = (stat.ppid, stat.start_ticks);
    }
    out
}

/// A process started as `<prog> daemon ...` (`claude daemon run`): never an anchor.
fn is_daemon(a: &Ancestor) -> bool {
    a.argv.get(1).is_some_and(|arg| arg == "daemon")
}

/// A `claude` session process.
fn is_claude(a: &Ancestor) -> bool {
    if is_daemon(a) {
        return false;
    }
    let argv0 = a.argv.first().map(|s| s.rsplit('/').next().unwrap_or(s));
    // The glob `*/claude/versions/*`.
    let versioned_exe = a.exe.as_deref().is_some_and(|e| {
        e.split_once("/claude/versions/")
            .is_some_and(|(_, rest)| !rest.is_empty())
    });
    a.comm == "claude" || argv0 == Some("claude") || versioned_exe
}

fn is_shell(a: &Ancestor) -> bool {
    SHELLS.contains(&a.comm.as_str())
}

fn nearest_claude(chain: &[Ancestor]) -> Option<&Ancestor> {
    chain.iter().find(|a| is_claude(a))
}

fn nearest_shell(chain: &[Ancestor]) -> Option<&Ancestor> {
    chain.iter().find(|a| is_shell(a))
}

/// The stdin tty without `/dev/` (`pts/3`), else `notty`.
fn stdin_tty() -> String {
    nix::unistd::ttyname(std::io::stdin())
        .ok()
        .map_or_else(|| "notty".into(), |p| tty_label(&p))
}

fn tty_label(path: &std::path::Path) -> String {
    let path = path.to_string_lossy();
    path.strip_prefix("/dev/").unwrap_or(&path).to_owned()
}

/// What a human caller is, read only when the caller turns out to be human.
struct Human {
    uid: u32,
    tty: String,
    shell: Option<ProcessIdentity>,
}

/// What was gathered about the caller. `anchor` is the agent anchor, if any.
struct Evidence<'a> {
    env: &'a EnvSnapshot,
    mode: CallerMode,
    hint: &'a CallerHint,
    anchor: Option<ProcessIdentity>,
}

fn given(v: Option<&String>) -> Option<String> {
    v.filter(|s| !s.is_empty()).cloned()
}

impl Evidence<'_> {
    /// The caller's session id and where it came from: the flag, then the hook's stdin,
    /// then the env and the anchor registry (the MCP server asks the registry first).
    fn session_id(
        &self,
        registry: impl Fn(&ProcessIdentity) -> Option<SessionId>,
    ) -> Option<(String, IdSourceKind)> {
        let from_env = || {
            self.env
                .get(env::CLAUDE_CODE_SESSION_ID)
                .map(|v| (v.to_owned(), IdSourceKind::EnvClaudeSessionId))
                .or_else(|| {
                    self.env
                        .get(env::SESSION)
                        .map(|v| (v.to_owned(), IdSourceKind::EnvTimeshareSession))
                })
        };
        // A CLI call without Claude env is a human shell below claude, not that session.
        let cli_without_claude_env = self.mode == CallerMode::Cli && !self.env.has_claude_env();
        let from_registry = || {
            self.anchor
                .as_ref()
                .filter(|_| !cli_without_claude_env)
                .and_then(&registry)
                .map(|id| (id.0, IdSourceKind::AnchorRegistry))
        };
        given(self.hint.explicit_session.as_ref())
            .map(|v| (v, IdSourceKind::Flag))
            .or_else(|| {
                given(self.hint.hook_session.as_ref()).map(|v| (v, IdSourceKind::HookStdin))
            })
            .or_else(|| match self.mode {
                CallerMode::Mcp => from_registry().or_else(from_env),
                CallerMode::Cli | CallerMode::Hook => from_env().or_else(from_registry),
            })
    }

    /// The caller's kind and identity, given the id that [`Self::session_id`] found.
    ///
    /// A call with Claude env but no visible claude ancestor is still that agent: a
    /// sandboxed Bash (a PID namespace) hides the ancestor. It is keyed by the env id with
    /// no anchor. A tmux pane started from claude gets agent semantics too; that is the
    /// milder failure.
    fn classify(
        self,
        found: Option<(String, IdSourceKind)>,
        human: impl FnOnce() -> Human,
    ) -> Result<CallerIdentity, IdentityError> {
        let label = given(self.hint.label.as_ref());
        let (id, source) = match (found, &self.anchor) {
            (Some(found), _) => found,
            (None, _) if !self.env.has_claude_env() => {
                let h = human();
                return Ok(CallerIdentity::human(h.uid, &h.tty, label, h.shell));
            }
            // The key is the anchor; the id is only a label until a hook records one.
            (None, Some(a)) => (
                format!("{ANCHOR_ID_PREFIX}{}-{}", a.pid, a.start_ticks),
                IdSourceKind::Anchor,
            ),
            (None, None) => {
                return Err(IdentityError::NotFound(
                    "agent session without an id; set TIMESHARE_SESSION".into(),
                ));
            }
        };
        Ok(CallerIdentity {
            label: label.unwrap_or_else(|| agent_label(&id)),
            session_id: SessionId(id),
            kind: HolderKind::Agent,
            anchor: self.anchor,
            source,
        })
    }
}

const ANCHOR_ID_PREFIX: &str = "anchor-";

/// `s-` and 4 hex digits: from a sha256 of an `anchor-` id (its digits would be the pid),
/// else the start of the first run of 4 or more hex digits, so a non-hex prefix such as
/// `sess-` is skipped (the first 4 characters if there is no such run).
fn agent_label(id: &str) -> String {
    let short: String = if id.starts_with(ANCHOR_ID_PREFIX) {
        hex(&Sha256::digest(id.as_bytes())[..2])
    } else {
        id.split(|c: char| !c.is_ascii_hexdigit())
            .find(|run| run.len() >= 4)
            .map_or_else(
                || id.chars().take(4).collect(),
                |run| {
                    run.chars()
                        .take(4)
                        .map(|c| c.to_ascii_lowercase())
                        .collect()
                },
            )
    };
    format!("s-{short}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use timeshare_app::testing::TestResult;

    fn proc(pid: u32, comm: &str, argv: &[&str], exe: Option<&str>) -> Ancestor {
        Ancestor {
            pid,
            start_ticks: u64::from(pid) * 10,
            comm: comm.into(),
            argv: argv.iter().map(ToString::to_string).collect(),
            exe: exe.map(str::to_owned),
        }
    }

    /// The anchor pid a chain yields, with no test opt-in.
    fn anchor_pid(chain: &[Ancestor]) -> Option<u32> {
        nearest_claude(chain).map(|a| a.pid)
    }

    fn ident(pid: u32) -> ProcessIdentity {
        ProcessIdentity {
            pid,
            start_ticks: 1,
            boot_id: "b".into(),
        }
    }

    fn human() -> Human {
        Human {
            uid: 1000,
            tty: "pts/3".into(),
            shell: Some(ident(50)),
        }
    }

    fn env(pairs: &[(&str, &str)]) -> EnvSnapshot {
        pairs.iter().copied().collect()
    }

    fn claude_env() -> EnvSnapshot {
        env(&[("CLAUDECODE", "1"), ("CLAUDE_CODE_SESSION_ID", "inherited")])
    }

    /// Resolves a caller whose ancestors are `chain`, as the resolver would.
    fn resolve_on(
        chain: &[Ancestor],
        env: &EnvSnapshot,
        mode: CallerMode,
    ) -> Result<CallerIdentity, IdentityError> {
        let anchor = anchor_pid(chain).map(ident);
        let hint = CallerHint::default();
        decide(
            Evidence {
                env,
                mode,
                hint: &hint,
                anchor,
            },
            |_| None,
        )
    }

    /// The two steps of `resolve`, for a caller that is the test `human()` if it is human.
    fn decide(
        evidence: Evidence<'_>,
        registry: impl Fn(&ProcessIdentity) -> Option<SessionId>,
    ) -> Result<CallerIdentity, IdentityError> {
        let found = evidence.session_id(registry);
        evidence.classify(found, human)
    }

    /// A resolver with real probes, for the test opt-in.
    fn resolver(pairs: &[(&str, &str)], mode: CallerMode) -> LinuxSessionResolver {
        LinuxSessionResolver::new(
            env(pairs),
            Arc::new(timeshare_app::testing::MemStore::default()),
            Arc::new(LinuxIdentityProbe::new()),
            mode,
        )
    }

    fn tmux_chain() -> Vec<Ancestor> {
        vec![
            proc(40, "zsh", &["-zsh"], None),
            proc(30, "tmux: server", &["tmux"], None),
            proc(1, "init", &["/init"], None),
        ]
    }

    #[test]
    fn daemon_ancestor_is_never_anchor() {
        let chain = [
            proc(40, "sh", &["sh", "-c", "x"], None),
            proc(30, "claude", &["claude", "daemon", "run"], None),
            proc(20, "node", &["node"], None),
            proc(1, "init", &["/init"], None),
        ];
        assert!(!is_claude(&chain[1]));
        assert_eq!(anchor_pid(&chain), None);
    }

    #[test]
    fn nearest_claude_ancestor_wins() {
        let chain = [
            proc(40, "zsh", &["/bin/zsh"], None),
            proc(35, "node", &["node", "x.js"], None),
            proc(30, "2.1.329", &["claude", "bg-spare"], None),
            proc(20, "claude", &["claude"], None),
            proc(1, "init", &["/init"], None),
        ];
        assert_eq!(anchor_pid(&chain), Some(30));
    }

    #[test]
    fn mcp_chain_sh_then_claude() {
        let chain = [
            proc(40, "sh", &["sh", "-c", "timeshare mcp"], None),
            proc(30, "claude", &["claude"], None),
            proc(1, "init", &["/init"], None),
        ];
        assert_eq!(anchor_pid(&chain), Some(30));
    }

    #[test]
    fn wsl_init_processes_are_not_anchors() {
        let wsl = [
            proc(400, "zsh", &["-zsh"], None),
            proc(399, "init", &["/init"], Some("/init")),
            proc(398, "init", &["/init"], Some("/init")),
            proc(1, "init", &["/init"], Some("/init")),
        ];
        assert_eq!(anchor_pid(&wsl), None);
        let mut under_claude = wsl.to_vec();
        under_claude.insert(1, proc(390, "claude", &["claude"], None));
        assert_eq!(anchor_pid(&under_claude), Some(390));
    }

    #[test]
    fn claude_is_recognised_by_comm_argv0_or_versioned_exe() {
        let exe = Some("/home/u/.local/share/claude/versions/2.1.329");
        assert!(is_claude(&proc(1, "claude", &[], None)));
        assert!(is_claude(&proc(1, "x", &["/usr/bin/claude", "-p"], None)));
        assert!(is_claude(&proc(1, "2.1.329", &["node"], exe)));
        let lookalike = proc(1, "claude-tool", &["claudex"], Some("/usr/bin/claude"));
        assert!(!is_claude(&lookalike));
        assert!(!is_claude(&proc(1, "claude", &["claude", "daemon"], exe)));
    }

    #[test]
    fn outer_claude_pid_loses_to_the_nearer_claude() {
        let chain = [
            proc(40, "sh", &["sh"], None),
            proc(35, "python3", &["python3"], None),
            proc(30, "claude", &["claude"], None),
            proc(20, "claude", &["claude"], None),
        ];
        assert_eq!(anchor_pid(&chain), Some(30));
        // Without the opt-in no `CLAUDE_PID` is a foreign anchor, alive or not.
        let me = std::process::id().to_string();
        for claude_pid in ["20", "35", "999", "30", me.as_str()] {
            let r = resolver(&[("CLAUDE_PID", claude_pid)], CallerMode::Cli);
            assert_eq!(r.test_foreign_anchor(&chain), None, "{claude_pid}");
        }
    }

    #[test]
    fn test_opt_in_accepts_only_a_live_pid_outside_the_chain() {
        let chain = [
            proc(40, "sh", &["sh"], None),
            proc(30, "claude", &["claude"], None),
        ];
        let me = std::process::id();
        let pick = |pid: u32, mode| {
            let pid = pid.to_string();
            let pairs = [("CLAUDE_PID", pid.as_str()), (TEST_ACCEPT_CLAUDE_PID, "1")];
            resolver(&pairs, mode).test_foreign_anchor(&chain)
        };
        let foreign = pick(me, CallerMode::Cli).map(|id| id.pid);
        assert_eq!(foreign, cfg!(debug_assertions).then_some(me));
        // No process has a pid above the kernel's largest `pid_max`.
        assert_eq!(pick(u32::MAX, CallerMode::Cli), None);
        assert_eq!(pick(40, CallerMode::Cli), None);
        assert_eq!(pick(me, CallerMode::Mcp), None);
    }

    #[test]
    fn no_claude_ancestor_means_no_anchor() -> TestResult {
        let chain = [
            proc(50, "timeshare", &["timeshare", "up"], None),
            proc(45, "bash", &["bash"], None),
            proc(40, "codex", &["codex"], None),
            proc(1, "init", &["/init"], None),
        ];
        assert_eq!(anchor_pid(&chain), None);
        assert_eq!(nearest_shell(&chain).map(|a| a.pid), Some(45));
        // An agent with an id but no claude above it is keyed by its id.
        let named = env(&[("TIMESHARE_SESSION", "codex-1")]);
        let c = resolve_on(&chain, &named, CallerMode::Cli)?;
        assert_eq!(c.kind, HolderKind::Agent);
        assert_eq!(c.anchor, None);
        assert_eq!(c.key(), SessionKey::Id(SessionId("codex-1".into())));
        Ok(())
    }

    #[test]
    fn claude_env_without_a_claude_ancestor_in_cli_is_agent_by_id() -> TestResult {
        // A sandboxed Bash or a tmux pane started from claude.
        let c = resolve_on(&tmux_chain(), &claude_env(), CallerMode::Cli)?;
        assert_eq!(c.kind, HolderKind::Agent);
        assert_eq!(c.session_id.0, "inherited");
        assert_eq!(c.source, IdSourceKind::EnvClaudeSessionId);
        assert_eq!(c.anchor, None);
        assert_eq!(c.key(), SessionKey::Id(SessionId("inherited".into())));
        Ok(())
    }

    #[test]
    fn claudecode_without_an_id_or_ancestor_in_cli_is_refused() {
        let r = resolve_on(&tmux_chain(), &env(&[("CLAUDECODE", "1")]), CallerMode::Cli);
        assert_eq!(
            r,
            Err(IdentityError::NotFound(
                "agent session without an id; set TIMESHARE_SESSION".into()
            ))
        );
    }

    #[test]
    fn claude_env_with_timeshare_session_and_flag() -> TestResult {
        let e = env(&[
            ("CLAUDECODE", "1"),
            ("CLAUDE_CODE_SESSION_ID", "inherited"),
            ("TIMESHARE_SESSION", "named"),
        ]);
        // The Claude env id comes before TIMESHARE_SESSION.
        let c = resolve_on(&tmux_chain(), &e, CallerMode::Cli)?;
        assert_eq!(c.kind, HolderKind::Agent);
        assert_eq!(c.session_id.0, "inherited");
        assert_eq!(c.source, IdSourceKind::EnvClaudeSessionId);
        assert_eq!(c.anchor, None);
        let named = env(&[("CLAUDECODE", "1"), ("TIMESHARE_SESSION", "named")]);
        let c = resolve_on(&tmux_chain(), &named, CallerMode::Cli)?;
        assert_eq!(c.session_id.0, "named");
        assert_eq!(c.source, IdSourceKind::EnvTimeshareSession);

        let flag = CallerHint {
            explicit_session: Some("flagged".into()),
            ..CallerHint::default()
        };
        let c = decide(
            Evidence {
                env: &claude_env(),
                mode: CallerMode::Cli,
                hint: &flag,
                anchor: None,
            },
            |_| None,
        )?;
        assert_eq!(
            (c.kind, c.session_id.0.as_str()),
            (HolderKind::Agent, "flagged")
        );
        Ok(())
    }

    #[test]
    fn hook_and_mcp_keep_the_claude_env_id_without_an_anchor() -> TestResult {
        for mode in [CallerMode::Hook, CallerMode::Mcp] {
            let c = resolve_on(&tmux_chain(), &claude_env(), mode)?;
            assert_eq!(c.source, IdSourceKind::EnvClaudeSessionId, "{mode:?}");
            assert_eq!(c.anchor, None);
        }
        Ok(())
    }

    #[test]
    fn mcp_takes_the_registry_id_before_the_env_id() -> TestResult {
        let registry = |_: &ProcessIdentity| Some(SessionId("after-clear".into()));
        let hint = CallerHint::default();
        let anchor = Some(ident(30));
        let mcp = decide(
            Evidence {
                env: &claude_env(),
                mode: CallerMode::Mcp,
                hint: &hint,
                anchor: anchor.clone(),
            },
            registry,
        );
        assert_eq!(mcp?.source, IdSourceKind::AnchorRegistry);
        let hook = decide(
            Evidence {
                env: &claude_env(),
                mode: CallerMode::Hook,
                hint: &hint,
                anchor,
            },
            registry,
        );
        assert_eq!(hook?.source, IdSourceKind::EnvClaudeSessionId);
        Ok(())
    }

    #[test]
    fn agent_without_id_or_anchor_refused() {
        let r = decide(
            Evidence {
                env: &env(&[("CLAUDECODE", "1")]),
                mode: CallerMode::Hook,
                hint: &CallerHint::default(),
                anchor: None,
            },
            |_| None,
        );
        assert!(matches!(r, Err(IdentityError::NotFound(_))));
    }

    #[test]
    fn claude_anchor_without_any_id_keys_by_anchor() -> TestResult {
        let c = decide(
            Evidence {
                env: &env(&[("CLAUDECODE", "1")]),
                mode: CallerMode::Mcp,
                hint: &CallerHint::default(),
                anchor: Some(ident(30)),
            },
            |_| None,
        )?;
        assert_eq!(c.kind, HolderKind::Agent);
        assert_eq!(c.session_id.0, "anchor-30-1");
        assert_eq!(c.source, IdSourceKind::Anchor);
        assert_eq!(
            c.key(),
            SessionKey::Anchor {
                pid: 30,
                start_ticks: 1,
                boot_id: "b".into()
            }
        );
        Ok(())
    }

    #[test]
    fn cli_without_claude_env_ignores_the_registry() -> TestResult {
        // A claude ancestor with a registry entry, but no Claude env: a human.
        let registry = |_: &ProcessIdentity| Some(SessionId("perf-b".into()));
        let c = decide(
            Evidence {
                env: &EnvSnapshot::default(),
                mode: CallerMode::Cli,
                hint: &CallerHint::default(),
                anchor: Some(ident(30)),
            },
            registry,
        )?;
        assert_eq!(c.kind, HolderKind::Human);
        assert_eq!(c.source, IdSourceKind::Human);
        let with_env = decide(
            Evidence {
                env: &env(&[("CLAUDECODE", "1")]),
                mode: CallerMode::Cli,
                hint: &CallerHint::default(),
                anchor: Some(ident(30)),
            },
            registry,
        )?;
        assert_eq!(with_env.source, IdSourceKind::AnchorRegistry);
        Ok(())
    }

    #[test]
    fn human_is_keyed_by_uid_and_labelled_by_the_shell() -> TestResult {
        let c = decide(
            Evidence {
                env: &EnvSnapshot::default(),
                mode: CallerMode::Cli,
                hint: &CallerHint::default(),
                anchor: Some(ident(30)),
            },
            |_| None,
        )?;
        assert_eq!(c.session_id.0, "user:1000:pts/3");
        assert_eq!(c.label, "you@pts/3");
        assert_eq!(c.anchor, Some(ident(50)));
        assert_eq!(c.key(), SessionKey::Human { uid: 1000 });
        Ok(())
    }

    #[test]
    fn tty_label_strips_dev() {
        assert_eq!(tty_label(std::path::Path::new("/dev/pts/3")), "pts/3");
        assert_eq!(tty_label(std::path::Path::new("/dev/tty1")), "tty1");
    }

    #[test]
    fn agent_label_takes_four_hex_digits() {
        assert_eq!(agent_label("3F2a9c1d-0000"), "s-3f2a");
        assert_eq!(agent_label("sess-a1b2c3"), "s-a1b2");
        assert_eq!(agent_label("zzzz-qq"), "s-zzzz");
        assert_eq!(agent_label("sess-test"), "s-sess");
    }

    #[test]
    fn anchor_id_label_hashes_the_id() -> TestResult {
        let a = agent_label("anchor-30-1");
        assert!(a.starts_with("s-") && a.len() == 6, "{a}");
        let tail = a.get(2..).ok_or("the label has a tail")?;
        assert!(tail.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, agent_label("anchor-30-2"));
        assert_ne!(a, "s-a301");
        Ok(())
    }
}
