/// Signal handling for the shell.
use nix::libc;
use nix::sys::signal::{self, SaFlags, SigAction, SigHandler, SigSet, SigmaskHow, Signal};
use nix::sys::wait::{waitpid, WaitPidFlag, WaitStatus};
use nix::unistd::Pid;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};

pub static SIGCHLD_RECEIVED: AtomicBool = AtomicBool::new(false);
pub static SIGWINCH_RECEIVED: AtomicBool = AtomicBool::new(false);
pub static SIGINT_RECEIVED: AtomicBool = AtomicBool::new(false);
pub static SIGHUP_RECEIVED: AtomicBool = AtomicBool::new(false);
pub static TERMINATION_SIGNAL: AtomicI32 = AtomicI32::new(0);
static FOREGROUND_PGID: AtomicI32 = AtomicI32::new(0);

// The child may already be running while its parent is still returning
// from fork. Either the handler or foreground registration relays a pending
// cancellation. An interrupt consumed by the editor must not hit a later job.
static FORWARD_PENDING: AtomicBool = AtomicBool::new(false);

fn relay_pending_cancellation() {
    let pgid = FOREGROUND_PGID.load(Ordering::SeqCst);
    if pgid > 0 && FORWARD_PENDING.swap(false, Ordering::SeqCst) {
        if let Some(status) = pending_status() {
            forward_to_foreground(pgid, status - 128);
        }
    }
}

fn request_cancellation(signal: libc::c_int) {
    let pgid = FOREGROUND_PGID.load(Ordering::SeqCst);
    if pgid > 0 {
        // Relay the actual signal even if an earlier termination request
        // has priority when the shell chooses its own exit status.
        forward_to_foreground(pgid, signal);
    } else {
        FORWARD_PENDING.store(true, Ordering::SeqCst);
        // Registration may have raced the first load.
        relay_pending_cancellation();
    }
}

fn forward_to_foreground(pgid: i32, signal: libc::c_int) {
    if pgid > 0 {
        // `kill` is async-signal-safe. The shell itself is not a member of the
        // foreground child's process group, so this cannot recurse back into
        // the shell handler.
        unsafe {
            libc::kill(-pgid, signal);
        }
    }
}

extern "C" fn sigchld_handler(_: libc::c_int) {
    SIGCHLD_RECEIVED.store(true, Ordering::SeqCst);
}

extern "C" fn sigwinch_handler(_: libc::c_int) {
    SIGWINCH_RECEIVED.store(true, Ordering::SeqCst);
}

extern "C" fn sigint_handler(_: libc::c_int) {
    SIGINT_RECEIVED.store(true, Ordering::SeqCst);
    request_cancellation(libc::SIGINT);
}

extern "C" fn sighup_handler(_: libc::c_int) {
    SIGHUP_RECEIVED.store(true, Ordering::SeqCst);
    TERMINATION_SIGNAL.store(libc::SIGHUP, Ordering::SeqCst);
    request_cancellation(libc::SIGHUP);
}

extern "C" fn sigterm_handler(_: libc::c_int) {
    SIGHUP_RECEIVED.store(true, Ordering::SeqCst);
    TERMINATION_SIGNAL.store(libc::SIGTERM, Ordering::SeqCst);
    request_cancellation(libc::SIGTERM);
}

/// Highest signal number a trap can name: Linux numbers its real-time
/// signals up to 64, and one bit per signal must fit in a `u64` mask.
pub const MAX_TRAP_SIGNAL: i32 = 64;

/// Per-signal "a trapped signal arrived" flags, consumed at the executor's
/// safe points. Only atomics are touched in the handler, so it stays
/// async-signal-safe however much shell code the trap action later runs.
static TRAP_PENDING: [AtomicBool; MAX_TRAP_SIGNAL as usize + 1] =
    [const { AtomicBool::new(false) }; MAX_TRAP_SIGNAL as usize + 1];
/// Summary of `TRAP_PENDING`, so a safe point with nothing to do costs one load.
static ANY_TRAP_PENDING: AtomicBool = AtomicBool::new(false);
/// Bit `n - 1` set: `trap '' n` is in force. Children keep ignoring these signals
/// (bash's rule, and how `nohup`-style protection reaches exec'd programs),
/// so `reset_child_signals` must not hand them back their default action.
static USER_IGNORED: AtomicU64 = AtomicU64::new(0);
// Local to the forked job. Bash 5.3 passes these temporary ignores to
// descendants without making them unchangeable shell-entry ignores.
// Catching a signal suspends its ignore until that trap is reset.
static ASYNC_IGNORED: AtomicU64 = AtomicU64::new(0);
static ASYNC_CAUGHT: AtomicU64 = AtomicU64::new(0);

/// Noninteractive Bash cannot install traps for these signals when the
/// invoker already ignored them. In particular, a background job commonly
/// inherits ignored INT and QUIT. Do not confuse these with a script's
/// own resettable ignores, or Rust's implicit SIGPIPE disposition.
const ENTRY_SIGNALS: [i32; 4] = [libc::SIGHUP, libc::SIGINT, libc::SIGQUIT, libc::SIGTERM];
// install_handlers can collect these directly from sigaction's result.
const REPLACED_SIGNALS: [i32; 5] = [
    libc::SIGTSTP,
    libc::SIGTTIN,
    libc::SIGTTOU,
    libc::SIGCHLD,
    libc::SIGWINCH,
];
static ENTRY_IGNORED: AtomicU64 = AtomicU64::new(0);
static CHECK_REMAINING: AtomicBool = AtomicBool::new(false);

fn currently_ignored(number: i32) -> bool {
    // SAFETY: a null action only queries the current disposition.
    // Inspect the initialized output only on success.
    let mut old = std::mem::MaybeUninit::<Disposition>::zeroed();
    unsafe {
        libc::sigaction(number, std::ptr::null(), old.as_mut_ptr()) == 0
            && old.assume_init().sa_sigaction == libc::SIG_IGN
    }
}

// Set only by the jsh executable. Embedders must never try to run
// their own executable as a shell when a script lacks an interpreter.
static CLI_BINARY: AtomicBool = AtomicBool::new(false);
static INHERITED_PIPE: AtomicBool = AtomicBool::new(false);

pub(crate) fn is_cli() -> bool {
    CLI_BINARY.load(Ordering::Relaxed)
}

/// Binary initializer, before the standard library sets its own ignore.
#[doc(hidden)]
pub extern "C" fn save_inherited_pipe() {
    CLI_BINARY.store(true, Ordering::Relaxed);
    INHERITED_PIPE.store(currently_ignored(libc::SIGPIPE), Ordering::Relaxed);
}

pub(crate) fn capture_cli_ignores() {
    let mut mask = if INHERITED_PIPE.load(Ordering::Relaxed) {
        signal_bit(libc::SIGPIPE)
    } else {
        0
    };
    for number in ENTRY_SIGNALS {
        if currently_ignored(number) {
            mask |= signal_bit(number);
        }
    }
    ENTRY_IGNORED.store(mask, Ordering::SeqCst);
    CHECK_REMAINING.store(true, Ordering::SeqCst);
}

pub(crate) fn ignored_on_entry(number: i32) -> bool {
    ENTRY_IGNORED.load(Ordering::SeqCst) & signal_bit(number) != 0
}

/// Called before the first noninteractive trap can alter a disposition.
/// PIPE was sampled before Rust startup. Never infer it from the runtime
/// disposition or a temporary ignore installed by the shell.
pub(crate) fn take_entry_ignores() -> Option<impl Iterator<Item = i32>> {
    if !CHECK_REMAINING.swap(false, Ordering::SeqCst) {
        return None;
    }
    let mut mask = ENTRY_IGNORED.load(Ordering::SeqCst);
    for n in 1..=MAX_TRAP_SIGNAL {
        if n != libc::SIGPIPE
            && !ENTRY_SIGNALS.contains(&n)
            && !REPLACED_SIGNALS.contains(&n)
            && currently_ignored(n)
        {
            mask |= signal_bit(n);
        }
    }
    ENTRY_IGNORED.store(mask, Ordering::SeqCst);
    Some((1..=MAX_TRAP_SIGNAL).filter(move |&n| mask & signal_bit(n) != 0))
}

fn signal_bit(signal: i32) -> u64 {
    if (1..=MAX_TRAP_SIGNAL).contains(&signal) {
        1u64 << (signal - 1)
    } else {
        0
    }
}

extern "C" fn trap_handler(signal: libc::c_int, info: *mut libc::siginfo_t, _: *mut libc::c_void) {
    if (1..=MAX_TRAP_SIGNAL).contains(&signal) {
        TRAP_PENDING[signal as usize].store(true, Ordering::SeqCst);
        ANY_TRAP_PENDING.store(true, Ordering::SeqCst);
    }
    match signal {
        // Trapping these must not starve the shell's own bookkeeping.
        libc::SIGCHLD => SIGCHLD_RECEIVED.store(true, Ordering::SeqCst),
        libc::SIGWINCH => SIGWINCH_RECEIVED.store(true, Ordering::SeqCst),
        libc::SIGINT | libc::SIGQUIT | libc::SIGHUP | libc::SIGTERM => {
            // In bash a terminal's ^C reaches the shell and its foreground
            // job together, because both share a process group. jsh runs
            // children in their own groups and forwards instead, but only a
            // kernel-generated signal (positive `si_code`): one sent with
            // kill(2) was addressed to the shell alone, and bash's trap then
            // waits for the foreground command rather than killing it.
            //
            // SAFETY: an SA_SIGINFO handler receives a valid `siginfo_t`.
            let from_kernel = !info.is_null() && unsafe { (*info).si_code } > 0;
            if from_kernel {
                forward_to_foreground(FOREGROUND_PGID.load(Ordering::SeqCst), signal);
            }
        }
        _ => {}
    }
}

/// A signal disposition as the kernel stores it. Raw `libc` rather than
/// `nix::sys::signal::Signal`, which cannot name real-time signals.
pub type Disposition = libc::sigaction;

/// Install `handler` (a function address, `SIG_IGN` or `SIG_DFL`) for
/// `signal`, returning the disposition it replaced.
fn set_disposition(
    signal: i32,
    handler: libc::sighandler_t,
    flags: libc::c_int,
) -> std::io::Result<Disposition> {
    if !(1..=MAX_TRAP_SIGNAL).contains(&signal) {
        return Err(std::io::Error::from_raw_os_error(libc::EINVAL));
    }
    // SAFETY: a zeroed sigaction is valid once its mask is initialised; the
    // installed handler is async-signal-safe (atomics and kill(2) only).
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = handler;
        action.sa_flags = flags;
        libc::sigemptyset(&mut action.sa_mask);
        let mut previous: libc::sigaction = std::mem::zeroed();
        if libc::sigaction(signal, &action, &mut previous) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(previous)
    }
}

/// Bash 5.2 treats an explicit reset of an inherited, ignored INT
/// specially. The shell itself may now die on INT, but trap -p and
/// executed children still see the inherited ignore.
pub(crate) fn reset_inherited_interrupt() {
    let _ = set_disposition(libc::SIGINT, libc::SIG_DFL, 0);
}

/// A background shell initially ignores both INT and QUIT, without a
/// corresponding trap entry. Bash's explicit reset restores default INT
/// but keeps QUIT ignored in the shell, even after a temporary handler.
pub(crate) fn reset_explicit_trap(number: i32, previous: Option<&Disposition>) {
    let bit = signal_bit(number);
    if ASYNC_IGNORED.load(Ordering::Relaxed) & bit != 0 {
        // A bare reset drops the job's ignore for future programs. With
        // an installed trap it undoes that trap, restoring the job ignore.
        // The shell's own dispositions below are distinct in either case.
        if previous.is_none() {
            ASYNC_IGNORED.fetch_and(!bit, Ordering::Relaxed);
        }
        ASYNC_CAUGHT.fetch_and(!bit, Ordering::Relaxed);
        let handler = if number == libc::SIGINT {
            libc::SIG_DFL
        } else {
            libc::SIG_IGN
        };
        let _ = set_disposition(number, handler, 0);
        clear_trap(number);
    } else if let Some(previous) = previous {
        restore_after_trap(number, previous);
    }
}

/// Route `signal` to the trap machinery. Returns the disposition it replaced
/// so `trap - SIG` can restore exactly what the shell had before. Fails for
/// SIGKILL and SIGSTOP, which cannot be caught.
pub fn catch_for_trap(signal: i32) -> std::io::Result<Disposition> {
    let mut flags = libc::SA_SIGINFO | libc::SA_RESTART;
    if signal == libc::SIGCHLD {
        flags |= libc::SA_NOCLDSTOP;
    }
    let handler = trap_handler as *const () as libc::sighandler_t;
    let previous = set_disposition(signal, handler, flags)?;
    USER_IGNORED.fetch_and(!signal_bit(signal), Ordering::SeqCst);
    if ASYNC_IGNORED.load(Ordering::Relaxed) & signal_bit(signal) != 0 {
        ASYNC_CAUGHT.fetch_or(signal_bit(signal), Ordering::Relaxed);
    }
    Ok(previous)
}

/// `trap '' SIG`: ignore the signal here and in every child.
pub fn ignore_for_trap(signal: i32) -> std::io::Result<Disposition> {
    // SIG_IGN for CHLD would cause the kernel to discard wait statuses.
    let handler = if signal == libc::SIGCHLD {
        libc::SIG_DFL
    } else {
        libc::SIG_IGN
    };
    let previous = set_disposition(signal, handler, 0)?;
    USER_IGNORED.fetch_or(signal_bit(signal), Ordering::SeqCst);
    // A signal that arrived while it was still caught must not run the trap
    // the user has just replaced.
    TRAP_PENDING[signal as usize].store(false, Ordering::SeqCst);
    Ok(previous)
}

/// Put back the disposition a trap replaced (`trap - SIG`, or a subshell
/// dropping its parent's traps).
pub fn restore_after_trap(signal: i32, previous: &Disposition) {
    if !(1..=MAX_TRAP_SIGNAL).contains(&signal) {
        return;
    }
    // SAFETY: `previous` is a disposition sigaction(2) returned earlier.
    unsafe {
        libc::sigaction(signal, previous, std::ptr::null_mut());
    }
    clear_trap(signal);
}

fn clear_trap(signal: i32) {
    USER_IGNORED.fetch_and(!signal_bit(signal), Ordering::SeqCst);
    TRAP_PENDING[signal as usize].store(false, Ordering::SeqCst);
}

/// True for both an inherited ignore and a script's explicit ignore.
pub fn is_user_ignored(signal: i32) -> bool {
    ignored_on_entry(signal) || USER_IGNORED.load(Ordering::SeqCst) & signal_bit(signal) != 0
}

fn async_ignores() -> u64 {
    ASYNC_IGNORED.load(Ordering::Relaxed) & !ASYNC_CAUGHT.load(Ordering::Relaxed)
}

/// A listing in a Bash 5.2 background group can expose the implicit
/// interrupt ignore. Explicit ignores remain resettable, and a prior
/// reset may have restored SIG_DFL in the shell itself.
pub(crate) fn promote_async_interrupt() -> bool {
    let bit = signal_bit(libc::SIGINT);
    if async_ignores() & bit == 0
        || is_user_ignored(libc::SIGINT)
        || !currently_ignored(libc::SIGINT)
    {
        return false;
    }
    ENTRY_IGNORED.fetch_or(bit, Ordering::SeqCst);
    true
}

/// Bash 5.2 strips only the job's temporary ignores at explicit exec.
pub(crate) fn ignored_for_exec(signal: i32, bash52: bool) -> bool {
    is_user_ignored(signal) || (!bash52 && async_ignores() & signal_bit(signal) != 0)
}

/// True when some trapped signal is waiting for its action to run.
pub fn trap_pending() -> bool {
    ANY_TRAP_PENDING.load(Ordering::SeqCst)
}

/// Take every pending trapped signal, lowest number first (bash's order).
pub fn take_pending_traps() -> Vec<i32> {
    if !ANY_TRAP_PENDING.swap(false, Ordering::SeqCst) {
        return Vec::new();
    }
    (1..=MAX_TRAP_SIGNAL)
        .filter(|&signal| TRAP_PENDING[signal as usize].swap(false, Ordering::SeqCst))
        .collect()
}

/// Mark `signal` pending again: a trap that could not run yet (another trap
/// action is still executing) keeps its place in the queue.
pub fn requeue_trap(signal: i32) {
    if (1..=MAX_TRAP_SIGNAL).contains(&signal) {
        TRAP_PENDING[signal as usize].store(true, Ordering::SeqCst);
        ANY_TRAP_PENDING.store(true, Ordering::SeqCst);
    }
}

fn first_pending_trap() -> Option<i32> {
    if !ANY_TRAP_PENDING.load(Ordering::SeqCst) {
        return None;
    }
    (1..=MAX_TRAP_SIGNAL).find(|&signal| TRAP_PENDING[signal as usize].load(Ordering::SeqCst))
}

/// How a `wait` for one child ended.
#[derive(Debug)]
pub enum WaitOutcome {
    /// waitpid's own answer: the child's status, or an error such as ECHILD.
    Done(nix::Result<WaitStatus>),
    /// A trapped signal arrived first. Bash's `wait` then returns 128+N and
    /// the trap runs; the signal stays pending for the executor to dispatch.
    Trapped(i32),
    /// A terminating signal is latched; the caller should unwind.
    Terminating(i32),
}

/// Wait for `pid` like waitpid(2), but give up as soon as a trapped signal
/// arrives, as bash's `wait` builtin does.
///
/// Trap handlers use SA_RESTART so foreground commands are never cut short;
/// this wait therefore cannot rely on EINTR. Instead every signal is blocked,
/// the child and the pending flags are polled, and `sigsuspend` atomically
/// unblocks and sleeps: a signal landing between the poll and the sleep is
/// delivered inside `sigsuspend` and wakes it, so none is lost. SIGCHLD
/// wakes it when a child changes state.
pub fn wait_interruptibly(pid: Pid) -> WaitOutcome {
    wait_interruptibly_with_events(pid, WaitPidFlag::empty())
}

pub(crate) fn wait_interruptibly_with_events(pid: Pid, events: WaitPidFlag) -> WaitOutcome {
    let Ok(old_mask) = SigSet::thread_get_mask() else {
        return WaitOutcome::Done(waitpid(pid, Some(events)));
    };
    // A subshell resets SIGCHLD to its default, which discards the signal
    // without waking `sigsuspend`. Catch it for the duration of the wait.
    let observe_changes = events.intersects(WaitPidFlag::WUNTRACED | WaitPidFlag::WCONTINUED);
    let mut flags = SaFlags::SA_RESTART;
    if !observe_changes {
        flags |= SaFlags::SA_NOCLDSTOP;
    }
    let chld = SigAction::new(SigHandler::Handler(sigchld_handler), flags, SigSet::empty());
    // SAFETY: the handler only stores to an atomic.
    let saved_chld = unsafe { signal::sigaction(Signal::SIGCHLD, &chld) }.ok();
    if let Some(previous) = saved_chld {
        if matches!(previous.handler(), SigHandler::SigAction(_)) {
            // Keep a user CHLD trap active while waiting. When stop/continue
            // events matter, also make them wake sigsuspend.
            let mut flags = previous.flags();
            if observe_changes {
                flags.remove(SaFlags::SA_NOCLDSTOP);
            }
            let action = SigAction::new(previous.handler(), flags, previous.mask());
            // SAFETY: this is the already installed handler and mask.
            let _ = unsafe { signal::sigaction(Signal::SIGCHLD, &action) };
        }
    }
    let _ = signal::pthread_sigmask(SigmaskHow::SIG_BLOCK, Some(&SigSet::all()), None);
    let mut sleep_mask = old_mask;
    sleep_mask.remove(Signal::SIGCHLD);

    let outcome = loop {
        match waitpid(pid, Some(WaitPidFlag::WNOHANG | events)) {
            Ok(WaitStatus::StillAlive) => {}
            other => break WaitOutcome::Done(other),
        }
        if let Some(signal) = first_pending_trap() {
            break WaitOutcome::Trapped(signal);
        }
        if let Some(status) = pending_status() {
            break WaitOutcome::Terminating(status);
        }
        // Returns (with EINTR) once any unblocked signal has been handled.
        let _ = sleep_mask.suspend();
    };

    let _ = signal::pthread_sigmask(SigmaskHow::SIG_SETMASK, Some(&old_mask), None);
    if let Some(previous) = saved_chld {
        // SAFETY: restoring the disposition that was just replaced.
        let _ = unsafe { signal::sigaction(Signal::SIGCHLD, &previous) };
    }
    outcome
}

pub fn set_foreground_pgid(pgid: Option<i32>) {
    FOREGROUND_PGID.store(pgid.unwrap_or(0), Ordering::SeqCst);
    if pgid.is_some() && FORWARD_PENDING.load(Ordering::SeqCst) {
        relay_pending_cancellation();
    }
}

pub fn reset_pending_signals() {
    FORWARD_PENDING.store(false, Ordering::SeqCst);
    SIGINT_RECEIVED.store(false, Ordering::SeqCst);
    SIGHUP_RECEIVED.store(false, Ordering::SeqCst);
    TERMINATION_SIGNAL.store(0, Ordering::SeqCst);
    set_foreground_pgid(None);
}

/// Return a pending signal's shell exit status.
///
/// Interactive `SIGINT` is consumable because it cancels only the current
/// prompt or program. `SIGHUP` and `SIGTERM` are process-termination requests:
/// keep their status latched until the next explicit signal reset so an early
/// executor check cannot accidentally turn a later orderly shutdown into exit
/// status 0. A latched termination also takes precedence over a pending
/// interrupt; consuming the interrupt must not hide process shutdown.
pub fn take_pending_status() -> Option<i32> {
    let interrupted = SIGINT_RECEIVED.swap(false, Ordering::SeqCst);
    let signal = TERMINATION_SIGNAL.load(Ordering::SeqCst);
    if signal != 0 {
        Some(128 + signal)
    } else {
        interrupted.then_some(128 + libc::SIGINT)
    }
}

/// Inspect, but do not consume, a pending terminating signal.
pub fn pending_status() -> Option<i32> {
    let signal = TERMINATION_SIGNAL.load(Ordering::SeqCst);
    if signal != 0 {
        Some(128 + signal)
    } else {
        SIGINT_RECEIVED
            .load(Ordering::SeqCst)
            .then_some(128 + libc::SIGINT)
    }
}

pub fn install_shell_signals() {
    install_handlers(SaFlags::SA_RESTART);
}

/// Install shell handlers without `SA_RESTART` for signals that must wake a
/// noninteractive shell blocked while reading its program from stdin.
pub fn install_noninteractive_signals() {
    install_handlers(SaFlags::empty());
}

/// An interactive shell normally restarts interrupted reads. A substitution
/// can block opening a FIFO, reading its pipe, or waiting after EOF, and has
/// no foreground group of its own to wake it. Temporarily make just the
/// shell's cancellation handlers interrupt those calls. Keep user traps,
/// ignored signals and any other dispositions untouched.
#[must_use]
pub(crate) struct SubstitutionSignals([Option<(i32, Disposition)>; 3]);

pub(crate) fn interruptible_substitution() -> SubstitutionSignals {
    interruptible_handlers([
        (libc::SIGINT, sigint_handler as *const ()),
        (libc::SIGHUP, sighup_handler as *const ()),
        (libc::SIGTERM, sigterm_handler as *const ()),
    ])
}

/// A caught cancellation signal may interrupt a redirect's open(2).
/// Restore the trap's usual restart policy before reading the file.
pub(crate) fn interruptible_open_traps() -> SubstitutionSignals {
    let trap = trap_handler as *const ();
    interruptible_handlers([
        (libc::SIGINT, trap),
        (libc::SIGHUP, trap),
        (libc::SIGTERM, trap),
    ])
}

impl SubstitutionSignals {
    pub(crate) fn trap_pending(&self) -> bool {
        self.0
            .iter()
            .flatten()
            .any(|(number, _)| TRAP_PENDING[*number as usize].load(Ordering::SeqCst))
    }
}

fn interruptible_handlers(handlers: [(i32, *const ()); 3]) -> SubstitutionSignals {
    SubstitutionSignals(handlers.map(|(number, handler)| {
        // SAFETY: query the existing action, change only its restart flag
        // and retain the original mask, handler and platform-specific flags.
        unsafe {
            let mut action: Disposition = std::mem::zeroed();
            if libc::sigaction(number, std::ptr::null(), &mut action) != 0
                || action.sa_sigaction != handler as libc::sighandler_t
                || action.sa_flags & libc::SA_RESTART == 0
            {
                return None;
            }
            let previous = action;
            action.sa_flags &= !libc::SA_RESTART;
            (libc::sigaction(number, &action, std::ptr::null_mut()) == 0)
                .then_some((number, previous))
        }
    }))
}

impl Drop for SubstitutionSignals {
    fn drop(&mut self) {
        for (number, previous) in self.0.iter().flatten() {
            // SAFETY: restore the exact disposition returned by sigaction.
            unsafe {
                libc::sigaction(*number, previous, std::ptr::null_mut());
            }
        }
    }
}

fn install_handlers(interrupt_flags: SaFlags) {
    unsafe {
        let sa_ignore = SigAction::new(SigHandler::SigIgn, SaFlags::SA_RESTART, SigSet::empty());

        // Keep the entry actions we replace without extra startup queries.
        let capture = CHECK_REMAINING.load(Ordering::SeqCst);
        let replace = |sig: Signal, action: &SigAction| {
            let previous = signal::sigaction(sig, action);
            if capture && previous.is_ok_and(|old| matches!(old.handler(), SigHandler::SigIgn)) {
                ENTRY_IGNORED.fetch_or(signal_bit(sig as i32), Ordering::SeqCst);
            }
        };
        replace(Signal::SIGTSTP, &sa_ignore);
        replace(Signal::SIGTTIN, &sa_ignore);
        replace(Signal::SIGTTOU, &sa_ignore);
        if capture && !ignored_on_entry(libc::SIGPIPE) {
            // A noninteractive script and its trap resets use the default
            // disposition unless its launcher explicitly ignored PIPE.
            let _ = set_disposition(libc::SIGPIPE, libc::SIG_DFL, 0);
        } else {
            signal::sigaction(Signal::SIGPIPE, &sa_ignore).ok();
        }
        // Handle SIGHUP to trigger graceful shutdown (save session, then exit).
        let sa_hup = SigAction::new(
            SigHandler::Handler(sighup_handler),
            interrupt_flags,
            SigSet::empty(),
        );
        if !ignored_on_entry(libc::SIGHUP) {
            signal::sigaction(Signal::SIGHUP, &sa_hup).ok();
        }

        // Handle SIGTERM (abnormal PTY termination) same as SIGHUP
        let sa_term = SigAction::new(
            SigHandler::Handler(sigterm_handler),
            interrupt_flags,
            SigSet::empty(),
        );
        if !ignored_on_entry(libc::SIGTERM) {
            signal::sigaction(Signal::SIGTERM, &sa_term).ok();
        }

        // Custom handlers
        let sa_chld = SigAction::new(
            SigHandler::Handler(sigchld_handler),
            SaFlags::SA_RESTART | SaFlags::SA_NOCLDSTOP,
            SigSet::empty(),
        );
        replace(Signal::SIGCHLD, &sa_chld);

        let sa_winch = SigAction::new(
            SigHandler::Handler(sigwinch_handler),
            SaFlags::SA_RESTART,
            SigSet::empty(),
        );
        replace(Signal::SIGWINCH, &sa_winch);

        let sa_int = SigAction::new(
            SigHandler::Handler(sigint_handler),
            interrupt_flags,
            SigSet::empty(),
        );
        if !ignored_on_entry(libc::SIGINT) {
            signal::sigaction(Signal::SIGINT, &sa_int).ok();
        }
    }
}

/// Reset signal handlers to default (called in child after fork).
///
/// A signal the user ignored with `trap '' SIG` stays ignored: bash passes
/// SIG_IGN on to every child, which is what lets `trap '' HUP` protect the
/// programs a script starts.
/// The signal mask the shell runs with, captured before the first fork that
/// blocks signals, so children can return to it.
static NORMAL_MASK: std::sync::OnceLock<SigSet> = std::sync::OnceLock::new();

fn normal_mask() -> &'static SigSet {
    NORMAL_MASK.get_or_init(|| SigSet::thread_get_mask().unwrap_or_else(|_| SigSet::empty()))
}

/// `fork()` with every signal blocked across the call, for a child that
/// calls [`reset_child_signals`] before running anything.
///
/// Between fork and that reset the child still has the shell's handlers,
/// which only latch a flag for the executor. A signal sent to the new PID in
/// that window (`sleep 5 & kill $!`) was absorbed by them and then lost when
/// the child exec'd its program. Blocked, the signal stays pending until the
/// reset installs the default disposition and restores the mask, and is then
/// delivered as intended. The parent's mask is restored before this returns.
///
/// # Safety
/// The same as [`nix::unistd::fork`]; the child must call
/// [`reset_child_signals`], which unblocks signals again.
pub unsafe fn fork_for_reset() -> nix::Result<nix::unistd::ForkResult> {
    let normal = normal_mask();
    let _ = signal::pthread_sigmask(SigmaskHow::SIG_BLOCK, Some(&SigSet::all()), None);
    let forked = unsafe { nix::unistd::fork() };
    if !matches!(forked, Ok(nix::unistd::ForkResult::Child)) {
        let _ = signal::pthread_sigmask(SigmaskHow::SIG_SETMASK, Some(normal), None);
    }
    forked
}

/// The shell needs wait statuses even if CHLD was ignored on entry.
/// Pass the ignore through only when replacing the process image.
#[must_use]
pub(crate) struct ExecSignals(Option<Disposition>);

pub(crate) fn prepare_exec() -> ExecSignals {
    ExecSignals(if is_user_ignored(libc::SIGCHLD) {
        set_disposition(libc::SIGCHLD, libc::SIG_IGN, 0).ok()
    } else {
        None
    })
}

impl Drop for ExecSignals {
    fn drop(&mut self) {
        if let Some(previous) = &self.0 {
            let error = nix::errno::Errno::last_raw();
            // SAFETY: restore the exact action returned by sigaction if
            // exec failed and command_not_found_handle can still run.
            unsafe { libc::sigaction(libc::SIGCHLD, previous, std::ptr::null_mut()) };
            nix::errno::Errno::set_raw(error);
        }
    }
}

pub fn reset_child_signals() {
    reset_job_signals(false);
}

/// A foreground command inside an asynchronous list belongs to that job.
/// Only look up the compatibility mode when the job has ignores to pass on.
pub(crate) fn reset_stage_signals(asynchronous: bool, state: &crate::environment::ShellState) {
    let inherited = async_ignores();
    if !asynchronous && inherited != 0 && state.get_var("JSH_EXEC_COMPAT") != Some("5.2") {
        reset_with_async_ignores(inherited);
    } else {
        reset_job_signals(asynchronous);
    }
}

/// Without job control, asynchronous commands ignore INT and QUIT before
/// restoring the signal mask. These are job-local dispositions, not traps
/// inherited on shell entry or explicit ignores set by the script.
pub(crate) fn reset_job_signals(asynchronous: bool) {
    let ignored = if asynchronous {
        signal_bit(libc::SIGINT) | signal_bit(libc::SIGQUIT)
    } else {
        0
    };
    reset_with_async_ignores(ignored);
}

fn reset_with_async_ignores(job_ignores: u64) {
    ASYNC_IGNORED.store(job_ignores, Ordering::Relaxed);
    ASYNC_CAUGHT.store(0, Ordering::Relaxed);
    let mut ignored = USER_IGNORED.load(Ordering::SeqCst) | ENTRY_IGNORED.load(Ordering::SeqCst);
    // A subshell can still wait for children before its final exec.
    ignored &= !signal_bit(libc::SIGCHLD);
    ignored |= job_ignores;
    unsafe {
        let sa_default = SigAction::new(SigHandler::SigDfl, SaFlags::empty(), SigSet::empty());
        let sa_ignore = SigAction::new(SigHandler::SigIgn, SaFlags::empty(), SigSet::empty());
        for sig in [
            Signal::SIGINT,
            Signal::SIGQUIT,
            Signal::SIGHUP,
            Signal::SIGTERM,
            Signal::SIGTSTP,
            Signal::SIGTTIN,
            Signal::SIGTTOU,
            Signal::SIGPIPE,
            Signal::SIGCHLD,
            Signal::SIGWINCH,
        ] {
            let action = if ignored & signal_bit(sig as i32) != 0 {
                &sa_ignore
            } else {
                &sa_default
            };
            signal::sigaction(sig, action).ok();
        }
    }
    // A child forked by fork_for_reset still has every signal blocked;
    // anything that arrived meanwhile is delivered now, by default action.
    let _ = signal::pthread_sigmask(SigmaskHow::SIG_SETMASK, Some(normal_mask()), None);
}
