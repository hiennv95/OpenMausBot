use rustix::{
    io::Errno,
    process::{Pid, Signal, WaitId, WaitIdOptions, WaitIdStatus, kill_process_group, waitid},
};
use serde::{Deserialize, Serialize};
use std::{
    io,
    time::{Duration, SystemTime},
};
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
        RunnerGroup::leader(self.group?.as_raw_pid())
    }

    pub fn id(&self) -> Option<u32> {
        self.child.id()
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
            end_exited_group(pid, cause)?;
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
    leader_started: String,
    boot: String,
}

impl RunnerGroup {
    /// The group a process spawned as its own group leader runs in.
    pub fn leader(pgid: i32) -> Option<Self> {
        let leader_started = started(PS, pgid).ok().flatten();
        Self::identified(pgid, leader_started, crate::workspace_lease::boot_session())
    }

    fn identified(pgid: i32, leader_started: Option<String>, boot: Option<String>) -> Option<Self> {
        Some(Self {
            pgid,
            leader_started: leader_started?,
            boot: boot?,
        })
    }

    /// Returns only once no process of the group is left. A process outside the group escapes this.
    pub fn terminate(&self) -> io::Result<()> {
        self.terminate_reading_leader_with(PS)
    }

    fn terminate_reading_leader_with(&self, ps: &str) -> io::Result<()> {
        let pid = signalable(self.pgid)?;
        if !same_boot(&self.boot, crate::workspace_lease::boot_session())? {
            return Ok(());
        }
        // A pid is not reused while its group has members, so a different leader means ours is gone.
        if started(ps, self.pgid)?.is_some_and(|leader| leader != self.leader_started) {
            return Ok(());
        }
        kill_until_gone(|| kill_process_group(pid, Signal::KILL))
    }
}

/// killpg(1) reaches every process this user owns.
fn signalable(pgid: i32) -> io::Result<Pid> {
    (pgid > 1)
        .then(|| Pid::from_raw(pgid))
        .flatten()
        .ok_or_else(|| io::Error::other("invalid engine process group"))
}

fn same_boot(recorded: &str, current: Option<String>) -> io::Result<bool> {
    current
        .map(|current| current == recorded)
        .ok_or_else(|| io::Error::other("cannot read this boot's identity"))
}

fn kill_until_gone(mut kill: impl FnMut() -> rustix::io::Result<()>) -> io::Result<()> {
    for _ in 0..200 {
        match kill() {
            // EPERM: no member is this user's to signal, so the recorded engine is not among them.
            Err(Errno::SRCH | Errno::PERM) => return Ok(()),
            Ok(()) => {}
            Err(cause) => return Err(cause.into()),
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Err(io::Error::other("the previous engine is still running"))
}

const PS: &str = "/bin/ps";

/// `None` only when `ps` ran and found no such process.
fn started(ps: &str, pid: i32) -> io::Result<Option<String>> {
    let output = std::process::Command::new(ps)
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .envs([("LC_ALL", "C"), ("TZ", "UTC")])
        .output()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let text = text.trim();
    // `ps` exits 1 without a word when no process matches.
    match output.status.code() {
        Some(0 | 1) if text.is_empty() && output.stderr.is_empty() => Ok(None),
        Some(0) if text.split_whitespace().count() == 5 => Ok(Some(text.to_owned())),
        _ => Err(io::Error::other(
            "cannot tell whether the engine is still running",
        )),
    }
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

/// XNU also answers EPERM while the group holds zombies besides its leader; whoever inherited them
/// reaps them shortly. A member this user may not signal stays, and is still an error.
fn end_exited_group(leader: Pid, mut cause: Errno) -> io::Result<()> {
    for _ in 0..100 {
        if cause != Errno::PERM || group_contains_only_exited_leader(leader, cause) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
        match kill_process_group(leader, Signal::KILL) {
            Ok(()) => return Ok(()),
            Err(next) => cause = next,
        }
    }
    if cause == Errno::SRCH || group_contains_only_exited_leader(leader, cause) {
        return Ok(());
    }
    Err(cause.into())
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

struct ProcessRow {
    pid: u32,
    ppid: u32,
    cpu_ms: Option<u64>,
    started: Option<SystemTime>,
}

/// The CPU time, in milliseconds, of the processes `root` started from `since` on, without `root` itself: what one
/// tool call runs, not the engine or its tool servers. `None` when `root` is gone, started nothing since, or the
/// process table cannot be read.
pub async fn command_cpu_ms(root: u32, since: SystemTime) -> Option<u64> {
    #[cfg(target_os = "linux")]
    let rows = tokio::task::spawn_blocking(proc_table).await.ok()??;
    #[cfg(not(target_os = "linux"))]
    let rows = ps_table().await?;
    cpu_started_since(&rows, root, since)
}

/// `ps` etime is whole seconds, so a call's own processes may look this much older than the call.
const START_SLACK: Duration = Duration::from_secs(2);
const TREE_LIMIT: usize = 512;

fn cpu_started_since(rows: &[ProcessRow], root: u32, since: SystemTime) -> Option<u64> {
    if !rows.iter().any(|row| row.pid == root) {
        return None;
    }
    let from = since.checked_sub(START_SLACK)?;
    let mut tree = Vec::new();
    let mut queue = std::collections::VecDeque::from([root]);
    while tree.len() < TREE_LIMIT
        && let Some(pid) = queue.pop_front()
    {
        if !tree.contains(&pid) {
            tree.push(pid);
            queue.extend(rows.iter().filter(|row| row.ppid == pid).map(|row| row.pid));
        }
    }
    let command = rows.iter().filter(|row| {
        row.pid != root && tree.contains(&row.pid) && row.started.is_some_and(|at| at >= from)
    });
    let mut cpu_ms = None;
    for row in command {
        cpu_ms = Some(cpu_ms.unwrap_or(0) + row.cpu_ms.unwrap_or(0));
    }
    cpu_ms
}

#[cfg(not(target_os = "linux"))]
async fn ps_table() -> Option<Vec<ProcessRow>> {
    let mut ps = tokio::process::Command::new(PS);
    ps.args(["-A", "-o", "pid=,ppid=,time=,etime="])
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(4), ps.output())
        .await
        .ok()?
        .ok()?;
    output
        .status
        .success()
        .then(|| ps_rows(&String::from_utf8_lossy(&output.stdout), SystemTime::now()))
}

#[cfg(any(not(target_os = "linux"), test))]
fn ps_rows(table: &str, now: SystemTime) -> Vec<ProcessRow> {
    table
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let (pid, ppid, time) = (fields.next()?, fields.next()?, fields.next()?);
            Some(ProcessRow {
                pid: pid.parse().ok()?,
                ppid: ppid.parse().ok()?,
                cpu_ms: ps_time_ms(time),
                started: fields
                    .next()
                    .and_then(ps_time_ms)
                    .and_then(|age| now.checked_sub(Duration::from_millis(age))),
            })
        })
        .collect()
}

/// `ps` TIME and ELAPSED: `[[dd-]hh:]mm:ss[.cc]`.
#[cfg(any(not(target_os = "linux"), test))]
fn ps_time_ms(raw: &str) -> Option<u64> {
    let number = |text: &str| {
        (!text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| text.parse::<u64>().ok())
            .flatten()
    };
    let raw = raw.trim();
    let (days, clock) = match raw.split_once('-') {
        Some((days, clock)) => (number(days)?, clock),
        None => (0, raw),
    };
    let mut parts = clock.rsplit(':');
    let seconds = parts.next()?;
    let minutes = number(parts.next()?)?;
    let hours = parts.next().map_or(Some(0), number)?;
    if parts.next().is_some() {
        return None;
    }
    let (whole, fraction) = seconds.split_once('.').unwrap_or((seconds, "0"));
    number(whole)?;
    number(fraction)?;
    let seconds: f64 = seconds.parse().ok()?;
    let clock_ms = ((days * 24 + hours) * 60 + minutes) * 60_000;
    Some(clock_ms + (seconds * 1000.0).round() as u64)
}

/// Linux `/proc/<pid>/stat` counts CPU and start time in USER_HZ ticks, 100 a second on every Linux this runs on.
#[cfg(any(target_os = "linux", test))]
const PROC_TICK_MS: u64 = 10;

#[cfg(target_os = "linux")]
fn proc_table() -> Option<Vec<ProcessRow>> {
    let entries = std::fs::read_dir("/proc").ok()?;
    let boot = std::fs::read_to_string("/proc/stat")
        .ok()
        .and_then(|stat| {
            stat.lines()
                .find_map(|line| line.strip_prefix("btime ")?.parse::<u64>().ok())
        })
        .filter(|seconds| *seconds > 0)
        .map(|seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds));
    Some(
        entries
            .filter_map(|entry| {
                let pid = entry.ok()?.file_name().to_str()?.parse().ok()?;
                let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
                proc_row(pid, &stat, boot)
            })
            .collect(),
    )
}

/// `pid (comm) state ppid …`: comm may hold spaces and parentheses; utime, stime and starttime are fields 14, 15 and 22.
#[cfg(any(target_os = "linux", test))]
fn proc_row(pid: u32, stat: &str, boot: Option<SystemTime>) -> Option<ProcessRow> {
    let fields: Vec<&str> = stat.get(stat.rfind(')')? + 2..)?.split(' ').collect();
    let field = |index: usize| {
        fields
            .get(index)
            .and_then(|value| value.parse::<u64>().ok())
    };
    let ticks = field(11).unwrap_or(0) + field(12).unwrap_or(0);
    Some(ProcessRow {
        pid,
        ppid: fields.get(1)?.parse().ok()?,
        cpu_ms: Some(ticks * PROC_TICK_MS),
        started: boot
            .zip(field(19))
            .map(|(boot, ticks)| boot + Duration::from_millis(ticks * PROC_TICK_MS)),
    })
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
    #[cfg(target_os = "macos")]
    use std::os::unix::process::CommandExt;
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
            leader_started: "another process".to_owned(),
            ..group.clone()
        }
        .terminate()?;
        assert!(started(PS, descendant)?.is_some());

        let exit = tokio::spawn(async move { process.cleanup_on_exit().await.map(drop) });
        tokio::task::spawn_blocking(move || group.terminate()).await??;
        assert!(started(PS, descendant)?.is_none());
        exit.await?
    }

    #[tokio::test]
    async fn a_ps_that_fails_leaves_the_group_running() -> io::Result<()> {
        let mut process = ProbeProcess::spawn(Command::new("/bin/sleep").arg("30"))?;
        let group = process.group().expect("process group");
        let pid = process.group.expect("child process group");
        assert!(
            group
                .terminate_reading_leader_with("/nonexistent/ps")
                .is_err()
        );
        assert!(exit_status(pid)?.is_none());
        // Prints its arguments: it runs, but that is no start time.
        assert!(started("/bin/echo", group.pgid).is_err());
        #[cfg(not(target_os = "linux"))]
        assert!(started(PS, i32::MAX).is_err());
        // procps-ng 4.0.4 answers an unused pid like any absent one and rejects pid 0 on stderr.
        #[cfg(target_os = "linux")]
        {
            assert!(started(PS, i32::MAX)?.is_none());
            assert!(started(PS, 0).is_err());
        }
        process.stop_group()?;
        Ok(())
    }

    #[test]
    fn ps_cpu_and_elapsed_times_read_like_pinned_node() {
        for (raw, ms) in [
            ("0:00.03", Some(30)),
            ("1:02", Some(62_000)),
            ("125:03.12", Some(7_503_120)),
            (" 01:02:03 ", Some(3_723_000)),
            ("2-01:02:03", Some(176_523_000)),
            ("2-03:04", Some(172_984_000)),
            ("", None),
            ("12", None),
            ("1:2:3:4", None),
            ("a:01", None),
            ("1:0x", None),
            ("1:02.", None),
        ] {
            assert_eq!(ps_time_ms(raw), ms, "{raw:?}");
        }
    }

    #[test]
    fn a_command_counts_the_processes_its_engine_started_since_it_began() {
        let since = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let at = |seconds| Some(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds));
        let row = |pid, ppid, cpu_ms, started| ProcessRow {
            pid,
            ppid,
            cpu_ms,
            started,
        };
        let rows = [
            row(10, 1, Some(5_000), at(400)),
            row(11, 10, Some(900), at(400)),
            row(12, 10, Some(100), at(1_000)),
            row(13, 12, Some(50), at(1_001)),
            row(14, 10, Some(3), at(999)),
            row(15, 10, Some(1_000), None),
            row(16, 11, Some(20), at(1_005)),
            row(17, 10, None, at(1_002)),
            row(18, 10, Some(4_000), at(997)),
            row(20, 1, Some(7), at(1_000)),
        ];
        assert_eq!(cpu_started_since(&rows, 10, since), Some(173));
        assert_eq!(cpu_started_since(&rows, 12, since), Some(50));
        assert_eq!(cpu_started_since(&rows, 13, since), None);
        assert_eq!(cpu_started_since(&rows, 99, since), None);
        assert_eq!(cpu_started_since(&rows[..2], 10, since), None);
    }

    #[test]
    fn a_ps_table_reads_into_rows_started_that_long_ago() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(10_000);
        let rows = ps_rows(
            "   10     1   0:05.00 01:00:00\n   12    10   0:00.25    00:02\n junk\n  13 12 bad 00:01\n 14 12 0:01.00\n",
            now,
        );
        let read: Vec<_> = rows
            .iter()
            .map(|row| {
                (
                    row.pid,
                    row.ppid,
                    row.cpu_ms,
                    row.started
                        .map(|at| now.duration_since(at).unwrap().as_secs()),
                )
            })
            .collect();
        assert_eq!(
            read,
            [
                (10, 1, Some(5_000), Some(3_600)),
                (12, 10, Some(250), Some(2)),
                (13, 12, None, Some(1)),
                (14, 12, Some(1_000), None),
            ]
        );
    }

    #[test]
    fn a_proc_stat_line_reads_cpu_ticks_parent_and_start() {
        let boot = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let stat = "12 (sh (x) y) S 10 12 12 0 -1 4194560 100 0 0 0 7 3 0 0 20 0 1 0 500 1000";
        let row = proc_row(12, stat, Some(boot)).unwrap();
        assert_eq!((row.pid, row.ppid, row.cpu_ms), (12, 10, Some(100)));
        assert_eq!(row.started, Some(boot + Duration::from_secs(5)));
        assert_eq!(proc_row(12, stat, None).unwrap().started, None);
        assert!(proc_row(12, "12 no parenthesis", Some(boot)).is_none());
    }

    #[tokio::test]
    async fn a_busy_command_gains_cpu_time_and_an_idle_or_gone_one_reads_nothing() -> io::Result<()>
    {
        let since = SystemTime::now();
        let mut idle = ProbeProcess::spawn(Command::new("/bin/sleep").arg("30"))?;
        let mut busy = ProbeProcess::spawn(
            Command::new("/bin/sh").args(["-c", "while :; do :; done & wait"]),
        )?;
        let busy_pid = busy.id().expect("busy pid");
        tokio::time::sleep(Duration::from_millis(400)).await;
        let first = command_cpu_ms(busy_pid, since).await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        let second = command_cpu_ms(busy_pid, since).await;
        let later = command_cpu_ms(busy_pid, SystemTime::now() + Duration::from_secs(60)).await;
        let childless = command_cpu_ms(idle.id().expect("idle pid"), since).await;
        let gone = command_cpu_ms(i32::MAX as u32, since).await;
        busy.stop_group()?;
        idle.stop_group()?;
        busy.finish().await?;
        idle.finish().await?;
        assert!(
            first
                .zip(second)
                .is_some_and(|(first, second)| second > first),
            "{first:?} {second:?}"
        );
        assert_eq!((later, childless, gone), (None, None, None));
        Ok(())
    }

    #[test]
    fn an_engine_is_not_recorded_without_both_identity_fields() {
        let read = || Some("read".to_owned());
        assert!(RunnerGroup::identified(2, read(), read()).is_some());
        assert!(RunnerGroup::identified(2, None, read()).is_none());
        assert!(RunnerGroup::identified(2, read(), None).is_none());
    }

    #[test]
    fn a_group_nobody_here_can_signal_counts_as_gone() -> io::Result<()> {
        kill_until_gone(|| Err(Errno::PERM))?;
        kill_until_gone(|| Err(Errno::SRCH))?;
        assert!(kill_until_gone(|| Ok(())).is_err());
        assert!(kill_until_gone(|| Err(Errno::INVAL)).is_err());
        Ok(())
    }

    #[test]
    fn only_the_recorded_boot_is_the_same_boot() -> io::Result<()> {
        assert!(same_boot("a", Some("a".to_owned()))?);
        assert!(!same_boot("a", Some("b".to_owned()))?);
        assert!(same_boot("a", None).is_err());
        assert!(crate::workspace_lease::boot_session().is_some());
        Ok(())
    }

    #[test]
    fn a_group_id_that_names_more_than_one_engine_is_refused() {
        for pgid in [i32::MIN, -1, 0, 1] {
            assert!(signalable(pgid).is_err(), "{pgid}");
        }
        assert!(signalable(2).is_ok());
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn cleanup_waits_for_the_zombies_of_its_group_to_be_reaped() -> io::Result<()> {
        let mut process = ProbeProcess::spawn(Command::new("/bin/sleep").arg("30"))?;
        let pid = process.group.expect("child process group");
        // A member this test has not reaped stays a zombie in the group for as long as the test likes.
        let mut member = std::process::Command::new("/bin/sleep")
            .arg("30")
            .process_group(pid.as_raw_pid())
            .spawn()?;
        let member_pid = Pid::from_raw(member.id() as i32).expect("member pid");
        kill_process_group(pid, Signal::KILL)?;
        wait_for_exit(pid).await?;
        wait_for_exit(member_pid).await?;
        assert!(process.stop_group().is_err());

        let reaper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            member.wait()
        });
        let stopped = process.stop_group();
        reaper.join().expect("reaper thread")?;
        stopped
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
