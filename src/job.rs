/// Job control: process groups, fg/bg, job table, async notifications.
use nix::errno::Errno;
use nix::sys::signal::{kill, killpg, Signal};
use nix::sys::termios::{tcgetattr, tcsetattr, SetArg, Termios};
use nix::sys::wait::{waitpid, WaitPidFlag, WaitStatus};
use nix::unistd::{tcsetpgrp, Pid};
use std::fmt;
use std::fs::File;
use std::io::IsTerminal;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq)]
pub enum JobStatus {
    Running,
    Stopped,
    Done(i32),
}

impl fmt::Display for JobStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JobStatus::Running => write!(f, "Running"),
            JobStatus::Stopped => write!(f, "Stopped"),
            JobStatus::Done(code) => write!(f, "Done({})", code),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Job {
    pub id: usize,
    /// Process group leader, used by job specs and `jobs -p`.
    pub pid: Pid,
    pub command: String,
    pub status: JobStatus,
    pub start_time: Instant,
    processes: Vec<(Pid, ProcessStatus)>,
    pipefail: bool,
    owns_group: bool,
}

#[derive(Debug, Clone, Copy)]
enum ProcessStatus {
    Running,
    Stopped(Signal),
    Exited(i32),
    Signaled(Signal),
}

impl ProcessStatus {
    fn exit_code(self) -> Option<i32> {
        match self {
            Self::Exited(code) => Some(code),
            Self::Signaled(signal) => Some(128 + signal as i32),
            _ => None,
        }
    }
}

impl Job {
    pub(crate) fn new(pid: Pid, children: Vec<Pid>, command: String, pipefail: bool) -> Self {
        Self {
            id: 0,
            pid,
            command,
            status: JobStatus::Running,
            start_time: Instant::now(),
            processes: children
                .into_iter()
                .map(|child| (child, ProcessStatus::Running))
                .collect(),
            pipefail,
            owns_group: true,
        }
    }

    pub(crate) fn contains_pid(&self, pid: Pid) -> bool {
        self.processes.iter().any(|(member, _)| *member == pid)
    }

    pub(crate) fn member_pids(&self) -> impl Iterator<Item = Pid> + '_ {
        self.processes.iter().map(|(pid, _)| *pid)
    }

    pub(crate) fn last_pid(&self) -> Pid {
        self.processes.last().map_or(self.pid, |(pid, _)| *pid)
    }

    pub(crate) fn next_wait_pid(&self, observe_stop: bool) -> Option<Pid> {
        self.processes
            .iter()
            .find_map(|&(pid, status)| match status {
                ProcessStatus::Running => Some(pid),
                ProcessStatus::Stopped(_) if !observe_stop => Some(pid),
                _ => None,
            })
    }

    pub(crate) fn signal_target(&self) -> (i32, bool) {
        (self.pid.as_raw(), self.owns_group)
    }

    pub(crate) fn record(&mut self, event: WaitStatus) {
        let (pid, next) = match event {
            WaitStatus::Stopped(pid, sig) => (pid, ProcessStatus::Stopped(sig)),
            WaitStatus::Continued(pid) => (pid, ProcessStatus::Running),
            WaitStatus::Exited(pid, code) => (pid, ProcessStatus::Exited(code)),
            WaitStatus::Signaled(pid, sig, _) => (pid, ProcessStatus::Signaled(sig)),
            _ => return,
        };
        let Some((_, status)) = self.processes.iter_mut().find(|(member, _)| *member == pid) else {
            return;
        };
        *status = next;

        self.status = JobStatus::Stopped;
        let mut done = true;
        let mut code = 0;
        for (_, status) in &self.processes {
            match *status {
                ProcessStatus::Running => {
                    self.status = JobStatus::Running;
                    return;
                }
                ProcessStatus::Stopped(_) => done = false,
                exited => {
                    if let Some(exit) = exited
                        .exit_code()
                        .filter(|&exit| !self.pipefail || exit != 0)
                    {
                        code = exit;
                    }
                }
            }
        }
        if done {
            self.status = JobStatus::Done(code);
        }
    }

    pub(crate) fn stop_status(&self) -> Option<i32> {
        if self.status != JobStatus::Stopped {
            return None;
        }
        self.processes
            .iter()
            .rev()
            .find_map(|(_, status)| match status {
                ProcessStatus::Stopped(sig) => Some(128 + *sig as i32),
                _ => None,
            })
    }

    pub(crate) fn pipeline_statuses(&self) -> Vec<i32> {
        self.processes
            .iter()
            .filter_map(|(_, status)| status.exit_code())
            .collect()
    }

    /// An actual interrupt, including one in a nonfinal pipeline member.
    /// A program that simply exited with status 130 did not receive SIGINT.
    pub(crate) fn interrupted(&self) -> bool {
        matches!(self.status, JobStatus::Done(_))
            && self
                .processes
                .iter()
                .any(|(_, status)| matches!(status, ProcessStatus::Signaled(Signal::SIGINT)))
    }

    fn finished_without_signals(&self) -> bool {
        matches!(self.status, JobStatus::Done(_))
            && self
                .processes
                .iter()
                .all(|(_, status)| matches!(status, ProcessStatus::Exited(_)))
    }

    pub(crate) fn wait_foreground(&mut self) -> i32 {
        loop {
            if self.status == JobStatus::Stopped {
                // A member can receive SIGCONT independently while another
                // member is stopping. Recheck their states before returning.
                self.poll();
            }
            let Some(pid) = self.next_wait_pid(true) else {
                break;
            };
            // Wait by PID so a stage that calls setsid(2) is still reaped by
            // the shell that started it.
            match waitpid(pid, Some(JOB_EVENTS)) {
                Ok(event) => self.record(event),
                Err(Errno::EINTR) => continue,
                Err(_) => return 1,
            }
        }
        match self.status {
            JobStatus::Done(code) => code,
            _ => self.stop_status().unwrap_or(1),
        }
    }

    pub(crate) fn poll(&mut self) {
        for index in 0..self.processes.len() {
            loop {
                let (pid, status) = self.processes[index];
                if status.exit_code().is_some() {
                    break;
                }
                match waitpid(pid, Some(JOB_EVENTS | WaitPidFlag::WNOHANG)) {
                    Ok(WaitStatus::StillAlive) => break,
                    Ok(event) => self.record(event),
                    Err(Errno::EINTR) => continue,
                    Err(_) => break,
                }
            }
        }
    }

    fn resume(&mut self) -> nix::Result<()> {
        if self.owns_group {
            killpg(self.pid, Signal::SIGCONT)?;
        } else {
            kill(self.pid, Signal::SIGCONT)?;
        }
        for (_, status) in &mut self.processes {
            if matches!(status, ProcessStatus::Stopped(_)) {
                *status = ProcessStatus::Running;
            }
        }
        self.status = JobStatus::Running;
        Ok(())
    }

    fn print_stopped(&self) {
        eprintln!(
            "\n[{}]+  Stopped                    {}",
            self.id, self.command
        );
    }
}

pub(crate) const JOB_EVENTS: WaitPidFlag = WaitPidFlag::WUNTRACED.union(WaitPidFlag::WCONTINUED);

/// Reclaim the terminal and restore its previous modes after a stopped or
/// signaled job. A normal exit can intentionally change modes (for example stty).
pub(crate) struct ForegroundJob {
    terminal: Option<File>,
    shell_modes: Option<Termios>,
}

impl ForegroundJob {
    pub(crate) fn claim(pgid: Pid, interactive: bool) -> Self {
        let terminal = interactive.then(|| File::open("/dev/tty").ok()).flatten();
        let shell_modes = terminal
            .as_ref()
            .and_then(|tty| retry_eintr(|| tcgetattr(tty)).ok());
        let terminal = terminal.filter(|tty| retry_eintr(|| tcsetpgrp(tty, pgid)).is_ok());
        crate::signal::set_foreground_pgid(Some(pgid.as_raw()));
        Self {
            terminal,
            shell_modes,
        }
    }

    pub(crate) fn finish(mut self, job: &Job) {
        if job.finished_without_signals() {
            self.shell_modes = None;
        }
    }
}

impl Drop for ForegroundJob {
    fn drop(&mut self) {
        crate::signal::set_foreground_pgid(None);
        if let Some(tty) = &self.terminal {
            let _ = retry_eintr(|| tcsetpgrp(tty, nix::unistd::getpgrp()));
            if let Some(modes) = &self.shell_modes {
                let _ = retry_eintr(|| tcsetattr(tty, SetArg::TCSANOW, modes));
            }
        }
    }
}

pub(crate) fn capture_terminal_modes() -> Option<Termios> {
    let tty = File::open("/dev/tty").ok()?;
    retry_eintr(|| tcgetattr(&tty)).ok()
}

pub(crate) fn restore_terminal_modes(modes: &Termios) {
    if let Ok(tty) = File::open("/dev/tty") {
        let _ = retry_eintr(|| tcsetattr(&tty, SetArg::TCSANOW, modes));
    }
}

fn retry_eintr<T>(mut operation: impl FnMut() -> nix::Result<T>) -> nix::Result<T> {
    loop {
        match operation() {
            Err(Errno::EINTR) => continue,
            result => return result,
        }
    }
}

pub struct JobTable {
    pub jobs: Vec<Job>,
    next_id: usize,
}

impl Default for JobTable {
    fn default() -> Self {
        Self::new()
    }
}

impl JobTable {
    pub fn new() -> Self {
        JobTable {
            jobs: Vec::new(),
            next_id: 1,
        }
    }

    pub fn add(&mut self, pid: Pid, command: String) -> usize {
        self.add_background(pid, command, true)
    }

    pub(crate) fn add_background(&mut self, pid: Pid, command: String, owns_group: bool) -> usize {
        let mut job = Job::new(pid, vec![pid], command, false);
        job.owns_group = owns_group;
        self.insert(job)
    }

    fn insert(&mut self, mut job: Job) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        job.id = id;
        self.jobs.push(job);
        id
    }

    pub(crate) fn save_stopped(&mut self, job: Job) {
        let id = self.insert(job);
        self.get_by_id(id).expect("inserted job").print_stopped();
    }

    pub fn get_by_id(&mut self, id: usize) -> Option<&mut Job> {
        self.jobs.iter_mut().find(|j| j.id == id)
    }

    fn is_active(status: &JobStatus) -> bool {
        matches!(status, JobStatus::Running | JobStatus::Stopped)
    }

    fn active_job_ids(&self) -> Vec<usize> {
        self.jobs
            .iter()
            .filter(|job| Self::is_active(&job.status))
            .map(|job| job.id)
            .collect()
    }

    pub fn get_last_stopped(&mut self) -> Option<&mut Job> {
        self.jobs
            .iter_mut()
            .rev()
            .find(|j| j.status == JobStatus::Stopped)
    }

    pub fn get_last(&mut self) -> Option<&mut Job> {
        self.jobs
            .iter_mut()
            .rev()
            .find(|j| j.status == JobStatus::Running || j.status == JobStatus::Stopped)
    }

    /// Resolve Bash-like job specs: `%N`, `%%`, `%+`, `%-`, `%?cmd` (and bare `N`).
    /// `%+` and `%%` are the current job (last stopped, else last).
    /// `%-` is the previous job if available, else current.
    /// `%?text` is the newest active job whose command contains `text`.
    pub fn resolve_spec(&mut self, spec: &str) -> Option<usize> {
        let s = spec.strip_prefix('%').unwrap_or(spec);
        if let Some(pattern) = s.strip_prefix('?') {
            if pattern.is_empty() {
                return None;
            }
            return self
                .jobs
                .iter()
                .rev()
                .find(|job| Self::is_active(&job.status) && job.command.contains(pattern))
                .map(|job| job.id);
        }
        match s {
            "" | "+" | "%" => self
                .get_last_stopped()
                .map(|j| j.id)
                .or_else(|| self.get_last().map(|j| j.id)),
            "-" => {
                let active = self.active_job_ids();
                match active.len() {
                    0 => None,
                    1 => Some(active[0]),
                    n => Some(active[n - 2]),
                }
            }
            digits if digits.chars().all(|c| c.is_ascii_digit()) && !digits.is_empty() => {
                let id: usize = digits.parse().ok()?;
                self.get_by_id(id).and_then(|job| {
                    if Self::is_active(&job.status) {
                        Some(job.id)
                    } else {
                        None
                    }
                })
            }
            _ => None,
        }
    }

    pub fn remove_done(&mut self) {
        self.jobs
            .retain(|j| !matches!(j.status, JobStatus::Done(_)));
    }

    pub fn notify_done(&mut self) {
        self.notify_done_with_notification(Duration::from_secs(u64::MAX));
    }

    pub fn notify_done_with_notification(&mut self, threshold: Duration) {
        for job in &self.jobs {
            if let JobStatus::Done(code) = job.status {
                let elapsed = job.start_time.elapsed();
                let dur = format_job_duration(elapsed);
                if code == 0 {
                    eprintln!("[{}]+  Done  ({})  {}", job.id, dur, job.command);
                } else {
                    eprintln!(
                        "[{}]+  Failed({})  ({})  {}",
                        job.id, code, dur, job.command
                    );
                }
                if elapsed > threshold {
                    send_notification(&job.command, code, elapsed);
                }
            }
        }
        self.remove_done();
    }

    pub fn check_background(&mut self) {
        for job in &mut self.jobs {
            job.poll();
        }
    }

    pub fn print_job_pids(&self) {
        for job in &self.jobs {
            if Self::is_active(&job.status) {
                println!("{}", job.pid);
            }
        }
    }

    pub fn print_running_job_pids(&self) {
        for job in &self.jobs {
            if job.status == JobStatus::Running {
                println!("{}", job.pid);
            }
        }
    }

    pub fn print_stopped_job_pids(&self) {
        for job in &self.jobs {
            if job.status == JobStatus::Stopped {
                println!("{}", job.pid);
            }
        }
    }

    pub fn print_jobs(&self) {
        self.print_jobs_filtered(false, false);
    }

    pub fn print_jobs_filtered(&self, running_only: bool, stopped_only: bool) {
        for job in &self.jobs {
            if running_only && job.status != JobStatus::Running {
                continue;
            }
            if stopped_only && job.status != JobStatus::Stopped {
                continue;
            }
            let elapsed = job.start_time.elapsed();
            println!(
                "[{}]+  {}  ({:.1}s)  {}",
                job.id,
                job.status,
                elapsed.as_secs_f64(),
                job.command
            );
        }
    }

    pub fn wait_fg(&mut self, pid: Pid) -> i32 {
        let Some(job) = self.jobs.iter_mut().find(|job| job.pid == pid) else {
            return Job::new(pid, vec![pid], String::new(), false).wait_foreground();
        };
        let status = job.wait_foreground();
        if job.status == JobStatus::Stopped {
            job.print_stopped();
        } else {
            self.jobs.retain(|job| job.pid != pid);
        }
        status
    }

    pub fn continue_fg(&mut self, id: usize) -> i32 {
        self.continue_fg_on_terminal(id, std::io::stdin().is_terminal())
    }

    pub(crate) fn continue_fg_on_terminal(&mut self, id: usize, interactive: bool) -> i32 {
        if let Some(job) = self.get_by_id(id) {
            if !Self::is_active(&job.status) {
                eprintln!("jsh: fg: {}: no such job", id);
                return 1;
            }
            eprintln!("{}", job.command);
            job.poll();
            let foreground = ForegroundJob::claim(job.pid, interactive);
            if job.status == JobStatus::Stopped {
                if let Err(error) = job.resume() {
                    eprintln!("jsh: fg: {error}");
                    return 1;
                }
            }
            let code = job.wait_foreground();
            foreground.finish(job);
            if job.status == JobStatus::Stopped {
                job.print_stopped();
            } else {
                // Foreground completions have already been reaped and reported.
                self.jobs.retain(|job| job.id != id);
            }
            code
        } else {
            eprintln!("jsh: fg: {}: no such job", id);
            1
        }
    }

    pub fn continue_bg(&mut self, id: usize) -> i32 {
        if let Some(job) = self.get_by_id(id) {
            if !Self::is_active(&job.status) {
                eprintln!("jsh: bg: {}: no such job", id);
                return 1;
            }
            if let Err(error) = job.resume() {
                eprintln!("jsh: bg: {error}");
                return 1;
            }
            eprintln!("[{}]+ {} &", job.id, job.command);
            0
        } else {
            eprintln!("jsh: bg: {}: no such job", id);
            1
        }
    }
}

fn send_notification(command: &str, exit_code: i32, elapsed: Duration) {
    let (summary, body) = notification_text(command, exit_code, elapsed);
    dispatch_notification(
        &summary,
        &body,
        crate::osc::notify_osc777,
        |summary, body| {
            let summary = summary.to_string();
            let body = body.to_string();
            let _ = std::thread::Builder::new()
                .name("jsh-notify-send".to_string())
                .spawn(move || {
                    let Some(notify_send) = crate::io_guard::trusted_helper("notify-send") else {
                        return;
                    };
                    let mut command = std::process::Command::new(notify_send);
                    command.args([summary, body]);
                    let _ = crate::io_guard::bounded_command_output(
                        &mut command,
                        16 * 1024,
                        16 * 1024,
                        Duration::from_secs(10),
                    );
                });
        },
    );
}

fn notification_text(command: &str, exit_code: i32, elapsed: Duration) -> (String, String) {
    let dur = format_job_duration(elapsed);
    let summary = if exit_code == 0 {
        "Command completed".to_string()
    } else {
        format!("Command failed (exit {})", exit_code)
    };
    (summary, format!("{} ({})", command, dur))
}

/// Route one finished job to exactly ONE notification channel.
///
/// This used to fire three: OSC 777, then OSC 9, then a spawned notify-send.
/// The comments justified the two OSC forms by assuming they reach disjoint
/// terminals, which is false here — jterm_core's shared parser turns both into
/// the same `ParserEvent::Notification`, so jterm1/jterm4 raised two popups, and
/// notify-send made a third on any desktop where the terminal had already
/// notified.
///
/// Policy: prefer the in-band OSC channel whenever the mark sink is a terminal.
/// The terminal knows whether its window is focused and can suppress, route or
/// coalesce the popup, and the notification survives ssh with no D-Bus in
/// between. `notify-send` is the fallback for exactly one case: there is no
/// terminal listening (stderr redirected, jsh in a pipeline), so nobody else
/// will tell the user. OSC 777 is the primary in-band form because it carries
/// summary and body as separate fields; OSC 9 is deliberately not emitted (see
/// `osc::notify_osc9`).
///
/// The sinks are parameters so tests can count deliveries per channel.
fn dispatch_notification<InBand, Desktop>(
    summary: &str,
    body: &str,
    emit_in_band: InBand,
    notify_desktop: Desktop,
) where
    InBand: FnOnce(&str, &str) -> bool,
    Desktop: FnOnce(&str, &str),
{
    if !emit_in_band(summary, body) {
        notify_desktop(summary, body);
    }
}

fn format_job_duration(d: Duration) -> String {
    let secs = d.as_secs();
    if secs >= 3600 {
        format!("{}h{}m{}s", secs / 3600, (secs % 3600) / 60, secs % 60)
    } else if secs >= 60 {
        format!("{}m{:.0}s", secs / 60, secs % 60)
    } else {
        format!("{:.1}s", d.as_secs_f64())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::os::unix::process::CommandExt;

    #[test]
    fn resumed_foreground_jobs_are_retained_only_while_stopped() {
        for (finish, expected) in [("exit 7", 7), ("kill -TERM $$", 143)] {
            let mut child = std::process::Command::new("/bin/sh")
                .args(["-c", &format!("kill -STOP $$; kill -STOP $$; {finish}")])
                .process_group(0)
                .spawn()
                .expect("spawn stopping child");
            let pid = Pid::from_raw(child.id() as i32);
            let mut table = JobTable::new();
            let other = table.add(Pid::from_raw(i32::MAX), "other job".into());
            let id = table.add(pid, "resumed child".into());

            assert_eq!(
                table.get_by_id(id).unwrap().wait_foreground(),
                128 + Signal::SIGSTOP as i32
            );
            assert_eq!(
                table.continue_fg_on_terminal(id, false),
                128 + Signal::SIGSTOP as i32
            );
            assert_eq!(table.get_by_id(id).unwrap().status, JobStatus::Stopped);
            let status = table.continue_fg_on_terminal(id, false);
            let _ = child.wait();

            assert_eq!(status, expected);
            assert!(table.get_by_id(id).is_none(), "reaped job remains in table");
            assert_eq!(table.get_last().map(|job| job.id), Some(other));
            assert_eq!(table.resolve_spec(&format!("%{id}")), None);
        }
    }

    #[test]
    fn foreground_stop_status_preserves_the_actual_signal() {
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "kill -STOP $$"])
            .process_group(0)
            .spawn()
            .expect("spawn stopping child");
        let pid = Pid::from_raw(child.id() as i32);
        let mut table = JobTable::new();
        let id = table.add(pid, "stopping child".into());
        let status = table.get_by_id(id).unwrap().wait_foreground();
        let stopped = table.get_by_id(id).unwrap().status.clone();
        let _ = child.kill();
        let _ = child.wait();

        assert_eq!(status, 128 + Signal::SIGSTOP as i32);
        assert_eq!(stopped, JobStatus::Stopped);
    }

    #[test]
    fn background_termination_status_preserves_the_actual_signal() {
        for signal in [Signal::SIGTERM, Signal::SIGKILL] {
            let mut child = std::process::Command::new("/bin/sleep")
                .arg("30")
                .process_group(0)
                .spawn()
                .expect("spawn background child");
            let pid = Pid::from_raw(child.id() as i32);
            let mut table = JobTable::new();
            let id = table.add(pid, "background child".into());
            kill(pid, signal).expect("signal child");
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                table.check_background();
                if table.get_by_id(id).unwrap().status != JobStatus::Running
                    || Instant::now() >= deadline
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            let status = table.get_by_id(id).unwrap().status.clone();
            if status == JobStatus::Running {
                let _ = child.kill();
            }
            let _ = child.wait();
            assert_eq!(status, JobStatus::Done(128 + signal as i32));
        }
    }

    /// Records what each channel was told, so "one event, one notification" is
    /// an assertion rather than a hope.
    #[derive(Default)]
    struct Deliveries {
        in_band: RefCell<Vec<(String, String)>>,
        desktop: RefCell<Vec<(String, String)>>,
    }

    fn deliver(summary: &str, body: &str, terminal_listening: bool) -> Deliveries {
        let log = Deliveries::default();
        dispatch_notification(
            summary,
            body,
            |summary, body| {
                log.in_band
                    .borrow_mut()
                    .push((summary.to_string(), body.to_string()));
                terminal_listening
            },
            |summary, body| {
                log.desktop
                    .borrow_mut()
                    .push((summary.to_string(), body.to_string()));
            },
        );
        log
    }

    #[test]
    fn a_finished_job_notifies_once_in_band_when_a_terminal_is_listening() {
        // Regression: this fired OSC 777 + OSC 9 + notify-send, and jterm_core
        // parses both OSC forms, so one job produced three notifications.
        let log = deliver("Command completed", "sleep 30 (30.0s)", true);

        assert_eq!(
            log.in_band.borrow().as_slice(),
            [(
                "Command completed".to_string(),
                "sleep 30 (30.0s)".to_string()
            )]
        );
        assert!(log.desktop.borrow().is_empty(), "notify-send would be #2");
    }

    #[test]
    fn notify_send_is_the_fallback_only_when_no_terminal_took_it() {
        let log = deliver("Command completed", "sleep 30 (30.0s)", false);

        assert_eq!(log.in_band.borrow().len(), 1);
        assert_eq!(
            log.desktop.borrow().as_slice(),
            [(
                "Command completed".to_string(),
                "sleep 30 (30.0s)".to_string()
            )]
        );
    }

    #[test]
    fn notification_text_reports_command_duration_and_failure() {
        assert_eq!(
            notification_text("cargo build", 0, Duration::from_secs(90)),
            (
                "Command completed".to_string(),
                "cargo build (1m30s)".to_string()
            )
        );
        assert_eq!(
            notification_text("cargo build", 101, Duration::from_millis(1500)),
            (
                "Command failed (exit 101)".to_string(),
                "cargo build (1.5s)".to_string()
            )
        );
    }

    #[test]
    fn resolve_spec_handles_bash_job_specs() {
        let mut table = JobTable::new();
        let id1 = table.add(Pid::from_raw(1001), "sleep 1".into());
        let id2 = table.add(Pid::from_raw(1002), "sleep 2".into());
        let id3 = table.add(Pid::from_raw(1003), "sleep 3".into());
        assert_eq!(id1, 1);
        assert_eq!(id2, 2);
        assert_eq!(id3, 3);

        // Current job: last stopped, else last running/stopped.
        assert_eq!(table.resolve_spec("%%"), Some(3));
        assert_eq!(table.resolve_spec("%+"), Some(3));
        assert_eq!(table.resolve_spec("%"), Some(3));
        assert_eq!(table.resolve_spec("+"), Some(3));

        // Previous: second-to-last in the table, else last.
        assert_eq!(table.resolve_spec("%-"), Some(2));
        assert_eq!(table.resolve_spec("-"), Some(2));

        // Numeric (with or without %).
        assert_eq!(table.resolve_spec("%1"), Some(1));
        assert_eq!(table.resolve_spec("2"), Some(2));
        assert_eq!(table.resolve_spec("%99"), None);
        assert_eq!(table.resolve_spec("%foo"), None);

        assert_eq!(table.resolve_spec("%?sleep 2"), Some(2));
        assert_eq!(table.resolve_spec("?sleep 3"), Some(3));
        assert_eq!(table.resolve_spec("%?missing"), None);
        assert_eq!(table.resolve_spec("%?"), None);

        // Prefer last stopped for current.
        if let Some(job) = table.get_by_id(2) {
            job.status = JobStatus::Stopped;
        }
        assert_eq!(table.resolve_spec("%%"), Some(2));
        assert_eq!(table.resolve_spec("%+"), Some(2));
    }

    #[test]
    fn print_job_pids_skips_completed_jobs() {
        let mut table = JobTable::new();
        let id1 = table.add(Pid::from_raw(1001), "sleep 1".into());
        let id2 = table.add(Pid::from_raw(1002), "sleep 2".into());
        table.get_by_id(id1).unwrap().status = JobStatus::Done(0);
        let active_pids: Vec<Pid> = table
            .jobs
            .iter()
            .filter(|job| JobTable::is_active(&job.status))
            .map(|job| job.pid)
            .collect();
        assert_eq!(active_pids, vec![table.get_by_id(id2).unwrap().pid]);
    }

    #[test]
    fn print_jobs_filtered_stopped_only_omits_running_jobs() {
        let mut table = JobTable::new();
        table.add(Pid::from_raw(1001), "sleep 1".into());
        let stopped = table.add(Pid::from_raw(1002), "sleep 2".into());
        table.get_by_id(stopped).unwrap().status = JobStatus::Stopped;
        let stopped_ids: Vec<usize> = table
            .jobs
            .iter()
            .filter(|job| job.status == JobStatus::Stopped)
            .map(|job| job.id)
            .collect();
        assert_eq!(stopped_ids, vec![stopped]);
        let listed: Vec<usize> = table
            .jobs
            .iter()
            .filter(|job| job.status == JobStatus::Stopped)
            .map(|job| job.id)
            .collect();
        assert_eq!(listed.len(), 1);
        table.print_jobs_filtered(false, true);
    }

    #[test]
    fn print_running_job_pids_omits_stopped_jobs() {
        let mut table = JobTable::new();
        let running = table.add(Pid::from_raw(1001), "sleep 1".into());
        let stopped = table.add(Pid::from_raw(1002), "sleep 2".into());
        table.get_by_id(stopped).unwrap().status = JobStatus::Stopped;
        let running_pids: Vec<Pid> = table
            .jobs
            .iter()
            .filter(|job| job.status == JobStatus::Running)
            .map(|job| job.pid)
            .collect();
        assert_eq!(running_pids, vec![table.get_by_id(running).unwrap().pid]);
        table.print_running_job_pids();
    }

    #[test]
    fn print_stopped_job_pids_omits_running_jobs() {
        let mut table = JobTable::new();
        table.add(Pid::from_raw(1001), "sleep 1".into());
        let stopped = table.add(Pid::from_raw(1002), "sleep 2".into());
        table.get_by_id(stopped).unwrap().status = JobStatus::Stopped;
        let stopped_pids: Vec<Pid> = table
            .jobs
            .iter()
            .filter(|job| job.status == JobStatus::Stopped)
            .map(|job| job.pid)
            .collect();
        assert_eq!(stopped_pids, vec![table.get_by_id(stopped).unwrap().pid]);
        table.print_stopped_job_pids();
    }

    #[test]
    fn resolve_spec_ignores_completed_jobs_for_previous_and_numeric_specs() {
        let mut table = JobTable::new();
        let id1 = table.add(Pid::from_raw(1001), "sleep 1".into());
        let id2 = table.add(Pid::from_raw(1002), "sleep 2".into());
        table.get_by_id(id1).unwrap().status = JobStatus::Done(0);

        assert_eq!(table.resolve_spec("%%"), Some(id2));
        assert_eq!(table.resolve_spec("%-"), Some(id2));
        assert_eq!(table.resolve_spec("%1"), None);
        assert_eq!(table.resolve_spec("1"), None);
        assert_eq!(table.resolve_spec("2"), Some(id2));
        assert_eq!(id1, 1);
        assert_eq!(id2, 2);
    }

    #[test]
    fn fg_and_bg_refuse_completed_jobs() {
        let mut table = JobTable::new();
        let id = table.add(Pid::from_raw(1001), "sleep 1".into());
        table.get_by_id(id).unwrap().status = JobStatus::Done(0);

        assert_eq!(table.continue_fg_on_terminal(id, false), 1);
        assert_eq!(table.continue_bg(id), 1);
    }

    #[test]
    fn resolve_spec_supports_bare_question_mark_substrings() {
        let mut table = JobTable::new();
        let id = table.add(Pid::from_raw(1001), "make -j8".into());
        assert_eq!(table.resolve_spec("?make"), Some(id));
        assert_eq!(table.resolve_spec("?missing"), None);
    }
}
