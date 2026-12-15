use rustix::process::{Pid, Signal, kill_process_group};
use std::{io, time::Duration};
use tokio::process::{Child, Command};

pub(super) struct ProbeProcess {
    pub child: Child,
    group: Option<Pid>,
}

impl ProbeProcess {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        let child = command.process_group(0).kill_on_drop(true).spawn()?;
        let group = child.id().and_then(|id| Pid::from_raw(id as i32));
        Ok(Self { child, group })
    }

    fn stop_group(&mut self) {
        if let Some(pid) = self.group.take() {
            let _ = kill_process_group(pid, Signal::KILL);
        }
    }

    pub async fn finish(mut self) -> io::Result<()> {
        self.stop_group();
        tokio::time::timeout(Duration::from_secs(1), self.child.wait()).await??;
        Ok(())
    }
}

impl Drop for ProbeProcess {
    fn drop(&mut self) {
        self.stop_group();
    }
}
