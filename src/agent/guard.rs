//! Direct-child and process-group ownership for the ACP transport.

use super::link::{AgentError, IoOperation, Launch};
use std::io;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// `CREATE_NO_WINDOW` (Win32 process creation flag): the child gets a console of its own that has no window, instead of
/// sharing vtteams's.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The three child pipes, each moved to an independent I/O task.
pub(crate) struct ProcessPipes {
    pub(crate) stdin: ChildStdin,
    pub(crate) stdout: ChildStdout,
    pub(crate) stderr: ChildStderr,
}

/// A child process whose direct child is always reaped and whose Unix process group can be signalled.
///
/// On Windows, `std::process::Child` controls only the direct child; descendants are not guaranteed to be stopped.
#[derive(Debug)]
pub(crate) struct AgentGuard {
    child: Child,
    #[cfg(unix)]
    group_owned: bool,
}

impl AgentGuard {
    /// Spawn with inherited environment, explicit argv/cwd, and independent piped standard streams.
    pub(crate) fn spawn(launch: &Launch) -> Result<(Self, ProcessPipes), AgentError> {
        if !launch.program.is_absolute() || !launch.cwd.is_absolute() {
            return Err(AgentError::InvalidState(
                "agent executable and working directory must be absolute",
            ));
        }
        let mut command = Command::new(&launch.program);
        command
            .args(&launch.args)
            .current_dir(&launch.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        // A console program started from vtteams would share its console, so whatever the agent or anything it starts
        // does to "the console" lands on vtteams: Claude Code names itself `claude`, which on Windows sets the console's
        // title, and Windows Terminal shows that as the tab's. A console of its own, with no window, keeps all of that
        // (the title, console modes, Ctrl-C) off ours; its standard streams are the pipes either way.
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let child = command.spawn().map_err(|source| AgentError::Io {
            operation: IoOperation::Spawn,
            kind: source.kind(),
            source,
        })?;
        let mut guard = Self {
            child,
            #[cfg(unix)]
            group_owned: true,
        };
        let Some(stdin) = guard.child.stdin.take() else {
            return Err(guard.failed_pipe());
        };
        let Some(stdout) = guard.child.stdout.take() else {
            return Err(guard.failed_pipe());
        };
        let Some(stderr) = guard.child.stderr.take() else {
            return Err(guard.failed_pipe());
        };
        Ok((
            guard,
            ProcessPipes {
                stdin,
                stdout,
                stderr,
            },
        ))
    }

    /// Observe and reap an exited direct child.
    pub(crate) fn try_wait(&mut self) -> Result<Option<Option<i32>>, AgentError> {
        match self.child.try_wait() {
            Ok(Some(status)) => {
                // A natural direct-child exit can leave same-group descendants holding pipes open.
                // Stop that group before releasing ownership of its id.
                self.signal_group_or_child(true);
                #[cfg(unix)]
                {
                    self.group_owned = false;
                }
                Ok(Some(status.code()))
            }
            Ok(None) => Ok(None),
            Err(source) => Err(AgentError::Io {
                operation: IoOperation::Wait,
                kind: source.kind(),
                source,
            }),
        }
    }

    /// Request graceful termination, then force termination and reap within the supplied budget.
    pub(crate) fn shutdown(&mut self, budget: Duration) -> Option<i32> {
        if let Ok(Some(code)) = self.try_wait() {
            return code;
        }
        let started = Instant::now();
        let graceful = budget.mul_f32(0.45);
        self.signal_group_or_child(false);
        let graceful_deadline = started + graceful;
        while Instant::now() < graceful_deadline {
            if let Ok(Some(code)) = self.try_wait() {
                return code;
            }
            thread::sleep(Duration::from_millis(10));
        }

        self.signal_group_or_child(true);
        if let Ok(Some(code)) = self.try_wait() {
            return code;
        }
        // SIGKILL/Child::kill makes this wait finite in normal OS operation and is required to reap
        // the direct child. The parent-facing supervisor bounds the wait before invoking this path.
        let status = self.child.wait().ok();
        #[cfg(unix)]
        {
            self.group_owned = false;
        }
        status.and_then(|status| status.code())
    }

    fn signal_group_or_child(&mut self, force: bool) {
        let _ = force;
        #[cfg(unix)]
        if self.group_owned {
            use rustix::process::{Pid, Signal, kill_process_group};
            let pid = i32::try_from(self.child.id()).ok().and_then(Pid::from_raw);
            if let Some(pid) = pid {
                let signal = if force { Signal::KILL } else { Signal::TERM };
                if kill_process_group(pid, signal).is_ok() {
                    return;
                }
            }
        }
        let _ = self.child.kill();
    }

    fn failed_pipe(&mut self) -> AgentError {
        self.signal_group_or_child(true);
        let _ = self.child.wait();
        #[cfg(unix)]
        {
            self.group_owned = false;
        }
        io_error(IoOperation::Spawn)
    }
}

impl Drop for AgentGuard {
    fn drop(&mut self) {
        match self.try_wait() {
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => {
                self.signal_group_or_child(true);
                let _ = self.child.wait();
            }
        }
    }
}

fn io_error(operation: IoOperation) -> AgentError {
    let source = io::Error::other("child pipe was not created");
    AgentError::Io {
        operation,
        kind: source.kind(),
        source,
    }
}
