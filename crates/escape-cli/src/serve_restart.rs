//! Pure self-restart planning and platform exec/detach helpers for `escape-agent serve`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use anyhow::Context;

/// Action decided for a requested self-restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RestartAction {
    /// No restart was requested.
    None,
    /// A supervisor manages the process (systemd `INVOCATION_ID` / `NOTIFY_SOCKET`);
    /// exit cleanly and let it respawn.
    ExitForSupervisor,
    /// Restart was requested, but the running executable could not be resolved.
    MissingExecutable,
    /// Unix: `exec` the same binary with the same arguments.
    Reexec { exe: PathBuf, args: Vec<OsString> },
    /// Windows: spawn the same binary detached with the same arguments.
    SpawnDetached { exe: PathBuf, args: Vec<OsString> },
}

/// Raw arguments preserved for the restarted process.
pub(crate) fn restart_arguments<I>(args: I) -> Vec<OsString>
where
    I: IntoIterator<Item = OsString>,
{
    args.into_iter().collect()
}

/// Whether the process runs under a supervisor that will respawn it.
pub(crate) fn supervised_restart<F>(get: F) -> bool
where
    F: Fn(&str) -> Option<OsString>,
{
    get("INVOCATION_ID").is_some() || get("NOTIFY_SOCKET").is_some()
}

/// Pure restart decision: `windows` carries `cfg!(windows)` in production so
/// tests can verify both platform actions (including argument preservation).
pub(crate) fn plan_restart(
    restart_now: bool,
    supervised: bool,
    exe: Option<PathBuf>,
    args: Vec<OsString>,
    windows: bool,
) -> RestartAction {
    if !restart_now {
        return RestartAction::None;
    }
    if supervised {
        return RestartAction::ExitForSupervisor;
    }
    let Some(exe) = exe else {
        return RestartAction::MissingExecutable;
    };
    if windows {
        RestartAction::SpawnDetached { exe, args }
    } else {
        RestartAction::Reexec { exe, args }
    }
}

pub(crate) fn finish_or_exec_restart(restart_now: bool) -> anyhow::Result<()> {
    let supervised = supervised_restart(|key| std::env::var_os(key));
    let exe = if restart_now && !supervised {
        Some(std::env::current_exe().context("resolve current binary for self-restart")?)
    } else {
        None
    };
    let action = plan_restart(
        restart_now,
        supervised,
        exe,
        restart_arguments(std::env::args_os().skip(1)),
        cfg!(windows),
    );
    match action {
        RestartAction::None => Ok(()),
        RestartAction::ExitForSupervisor => {
            tracing::info!("self-restart requested under supervisor; exiting cleanly for respawn");
            Ok(())
        }
        RestartAction::MissingExecutable => {
            anyhow::bail!("resolve current binary for self-restart")
        }
        RestartAction::Reexec { exe, args } => {
            tracing::info!(exe = %exe.display(), "self-restart re-executing escape-agent serve");
            exec_self_restart(&exe, &args)
        }
        RestartAction::SpawnDetached { exe, args } => {
            tracing::info!(exe = %exe.display(), "self-restart spawning detached escape-agent serve");
            spawn_detached_self_restart(&exe, &args)
        }
    }
}

#[cfg(unix)]
fn exec_self_restart(exe: &Path, args: &[OsString]) -> anyhow::Result<()> {
    use std::os::unix::process::CommandExt;
    let err = std::process::Command::new(exe).args(args).exec();
    Err(anyhow::Error::new(err).context("re-exec escape-agent serve"))
}

#[cfg(not(unix))]
fn exec_self_restart(_exe: &Path, _args: &[OsString]) -> anyhow::Result<()> {
    anyhow::bail!("self-restart re-exec is only supported on unix")
}

/// Windows `DETACHED_PROCESS` creation flag: the restarted server has no console.
#[cfg(any(windows, test))]
const DETACHED_PROCESS: u32 = 0x0000_0008;
/// Windows `CREATE_NEW_PROCESS_GROUP` creation flag: own process group.
#[cfg(any(windows, test))]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

/// Creation flags for the detached Windows self-restart spawn.
#[cfg(any(windows, test))]
const fn detached_creation_flags() -> u32 {
    DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
}

#[cfg(windows)]
fn spawn_detached_self_restart(exe: &Path, args: &[OsString]) -> anyhow::Result<()> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(detached_creation_flags())
        .spawn()
        .with_context(|| format!("spawn detached {} for self-restart", exe.display()))?;
    Ok(())
}

#[cfg(not(windows))]
fn spawn_detached_self_restart(_exe: &Path, _args: &[OsString]) -> anyhow::Result<()> {
    anyhow::bail!("detached self-restart is only supported on windows")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_plan_preserves_arguments_for_reexec_and_detached_spawn() {
        let exe = PathBuf::from("/opt/escape-agent/escape-agent");
        let args: Vec<OsString> = ["serve", "--port", "4096", "--directory", "/work dir"]
            .into_iter()
            .map(OsString::from)
            .collect();
        assert_eq!(
            plan_restart(false, false, Some(exe.clone()), args.clone(), false),
            RestartAction::None
        );
        assert_eq!(
            plan_restart(true, true, Some(exe.clone()), args.clone(), false),
            RestartAction::ExitForSupervisor
        );
        assert_eq!(
            plan_restart(true, false, Some(exe.clone()), args.clone(), false),
            RestartAction::Reexec {
                exe: exe.clone(),
                args: args.clone(),
            }
        );
        assert_eq!(
            plan_restart(true, false, Some(exe.clone()), args.clone(), true),
            RestartAction::SpawnDetached {
                exe: exe.clone(),
                args: args.clone(),
            }
        );
        assert_eq!(
            plan_restart(true, false, None, args, true),
            RestartAction::MissingExecutable
        );
    }

    #[test]
    fn restart_arguments_preserve_raw_os_arguments() {
        let raw = vec![
            OsString::from("serve"),
            OsString::from("--port"),
            OsString::from("4096"),
            OsString::from("--directory"),
            OsString::from("/tmp/space dir"),
        ];
        assert_eq!(restart_arguments(raw.clone()), raw);
    }

    #[test]
    fn supervised_restart_detects_systemd_markers() {
        assert!(supervised_restart(|key| {
            (key == "INVOCATION_ID").then(|| OsString::from("unit"))
        }));
        assert!(supervised_restart(|key| {
            (key == "NOTIFY_SOCKET").then(|| OsString::from("/run/systemd/notify"))
        }));
        assert!(!supervised_restart(|_| None));
    }

    #[test]
    fn detached_spawn_uses_detached_process_and_new_process_group_flags() {
        assert_eq!(detached_creation_flags(), 0x0000_0208);
    }
}
