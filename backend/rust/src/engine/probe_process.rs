use rustix::{
    io::Errno,
    process::{Pid, Signal, WaitId, WaitIdOptions, WaitIdStatus, kill_process_group, waitid},
};
use serde::{Deserialize, Serialize};
use std::{io, time::Duration};
use tokio::{
    process::{Child, ChildStderr, ChildStdin, ChildStdout, Command},
    signal::unix::{SignalKind, signal},
};

pub struct ProbeProcess {
    child: Child,
    group: Option<Pid>,
}

pub struct ProbeExit {
    pub code: Option<i32>,
    pub signal: Option<i32>,
}

impl ProbeProcess {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        let child = command.process_group(0).kill_on_drop(false).spawn()?;
        let group = child.id().and_then(|id| Pid::from_raw(id as i32));
        Ok(Self { child, group })
    }

    pub fn group(&self) -> Option<RunnerGroup> {
        let pgid = self.group?.as_raw_pid();
        Some(RunnerGroup {
            pgid,
            leader_started: started(pgid),
            boot: crate::workspace_lease::boot_session(),
        })
    }

    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.child.stdin.take()
    }

    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.child.stdout.take()
    }

    pub fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.child.stderr.take()
    }

    pub async fn cleanup_on_exit(&mut self) -> io::Result<ProbeExit> {
        let status = self.observe_exit().await?;
        self.stop_group()?;
        Ok(status)
    }

    async fn observe_exit(&mut self) -> io::Result<ProbeExit> {
        let pid = self
            .group
            .ok_or_else(|| io::Error::other("missing child process group"))?;
        wait_for_exit(pid).await
    }

    fn stop_group(&mut self) -> io::Result<()> {
        let Some(pid) = self.group else {
            return Ok(());
        };
        exit_status(pid)?;
        if let Err(cause) = kill_process_group(pid, Signal::KILL) {
            if exit_status(pid)?.is_none() {
                let _ = self.child.start_kill();
                return Err(cause.into());
            }
            if cause != Errno::SRCH && !group_contains_only_exited_leader(pid, cause) {
                return Err(cause.into());
            }
        }
        self.group = None;
        Ok(())
    }

    pub async fn finish(mut self) -> io::Result<()> {
        tokio::time::timeout(Duration::from_secs(1), async {
            let mut group = self.stop_group();
            if let Some(pid) = self.group
                && let Some(code) = group.as_ref().err().and_then(io::Error::raw_os_error)
                && (code == Errno::PERM.raw_os_error() || code == Errno::SRCH.raw_os_error())
            {
                wait_for_exit(pid).await?;
                group = self.stop_group();
            }
            self.group = None;
            group.and(self.child.wait().await.map(drop))
        })
        .await?
    }
}

/// What a later backend needs to recognise and end the process group of an engine it did not spawn.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunnerGroup {
    pgid: i32,
    leader_started: Option<String>,
    boot: Option<String>,
}

impl RunnerGroup {
    /// Returns only once no process of the group is left. A process outside the group escapes this.
    pub fn terminate(&self) -> io::Result<()> {
        let Some(pid) = Pid::from_raw(self.pgid) else {
            return Err(io::Error::other("invalid engine process group"));
        };
        let boot = crate::workspace_lease::boot_session();
        if self.boot.is_some() && boot.is_some() && self.boot != boot {
            return Ok(());
        }
        // A pid is not reused while its group has members, so a different leader means ours is gone.
        let leader = started(self.pgid);
        if leader.is_some() && leader != self.leader_started {
            return Ok(());
        }
        for _ in 0..200 {
            match kill_process_group(pid, Signal::KILL) {
                Err(Errno::SRCH) => return Ok(()),
                Ok(()) | Err(Errno::PERM) => {}
                Err(cause) => return Err(cause.into()),
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Err(io::Error::other("the previous engine is still running"))
    }
}

fn started(pid: i32) -> Option<String> {
    let output = std::process::Command::new("/bin/ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .envs([("LC_ALL", "C"), ("TZ", "UTC")])
        .output()
        .ok()?;
    let started = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (!started.is_empty()).then_some(started)
}

async fn wait_for_exit(pid: Pid) -> io::Result<ProbeExit> {
    let mut exits = signal(SignalKind::child())?;
    loop {
        if let Some(status) = exit_status(pid)? {
            return Ok(ProbeExit {
                code: status.exit_status(),
                signal: status.terminating_signal(),
            });
        }
        if exits.recv().await.is_none() {
            return Err(io::Error::other("child exit notification closed"));
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn group_contains_only_exited_leader(_: Pid, _: Errno) -> bool {
    false
}

#[cfg(target_os = "macos")]
fn group_contains_only_exited_leader(leader: Pid, cause: Errno) -> bool {
    use std::ffi::{c_int, c_void};

    #[link(name = "proc")]
    unsafe extern "C" {
        fn proc_listpgrppids(group: c_int, buffer: *mut c_void, size: c_int) -> c_int;
    }

    if cause != Errno::PERM {
        return false;
    }
    // XNU 12377.121.6 can return EPERM for a group with only an unreaped zombie.
    let mut members = [0_i32; 2];
    let group = leader.as_raw_pid();
    // SAFETY: The buffer is writable, aligned for pid_t and sized in bytes for the call.
    let count = unsafe {
        proc_listpgrppids(
            group,
            members.as_mut_ptr().cast(),
            size_of_val(&members) as c_int,
        )
    };
    count == 1 && members[0] == group
}

impl Drop for ProbeProcess {
    fn drop(&mut self) {
        let _ = self.stop_group();
    }
}

fn exit_status(pid: Pid) -> rustix::io::Result<Option<WaitIdStatus>> {
    // The unreaped child keeps its PID reserved until group signaling completes.
    loop {
        match waitid(
            WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::NOHANG,
        ) {
            Err(Errno::INTR) => continue,
            status => return status,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, BufReader},
        time::timeout,
    };

    #[tokio::test]
    async fn a_recorded_group_is_ended_only_while_its_leader_is_the_same_process() -> io::Result<()>
    {
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "sleep 30 & echo $!; wait"])
            .stdout(Stdio::piped());
        let mut process = ProbeProcess::spawn(&mut command)?;
        let mut line = String::new();
        BufReader::new(process.take_stdout().expect("fixture pipe"))
            .read_line(&mut line)
            .await?;
        let descendant: i32 = line.trim().parse().expect("descendant pid");
        let group = process.group().expect("process group");
        RunnerGroup {
            leader_started: Some("another process".to_owned()),
            ..group.clone()
        }
        .terminate()?;
        assert!(started(descendant).is_some());

        let exit = tokio::spawn(async move { process.cleanup_on_exit().await.map(drop) });
        tokio::task::spawn_blocking(move || group.terminate()).await??;
        assert!(started(descendant).is_none());
        exit.await?
    }

    #[tokio::test]
    async fn exited_leader_with_no_descendants_preserves_the_exit_status() -> io::Result<()> {
        let mut process = ProbeProcess::spawn(Command::new("/bin/sh").args(["-c", "exit 23"]))?;
        let observed = timeout(Duration::from_secs(3), process.cleanup_on_exit()).await??;
        process.finish().await?;
        assert_eq!(observed.code, Some(23));
        Ok(())
    }

    #[tokio::test]
    async fn observing_exit_reserves_the_group_leader_until_cleanup() -> io::Result<()> {
        let mut process = ProbeProcess::spawn(
            Command::new("/bin/sh")
                .args(["-c", "/bin/sleep 8 & exit 23"])
                .stdout(Stdio::piped()),
        )?;
        let group = process.group.expect("child process group");
        let mut stdout = process.take_stdout().expect("piped stdout");
        let observed = timeout(Duration::from_secs(3), process.observe_exit()).await??;
        let still_waitable = exit_status(group);
        let descendant_holds_stdout = timeout(Duration::from_millis(50), stdout.read_u8())
            .await
            .is_err();
        timeout(Duration::from_secs(3), process.cleanup_on_exit()).await??;
        let mut output = Vec::new();
        timeout(Duration::from_secs(3), stdout.read_to_end(&mut output)).await??;
        process.finish().await?;
        assert_eq!(observed.code, Some(23));
        assert!(descendant_holds_stdout);
        assert_eq!(
            still_waitable?.and_then(|status| status.exit_status()),
            Some(23)
        );
        assert!(output.is_empty());
        Ok(())
    }
}
