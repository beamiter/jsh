#!/usr/bin/env python3
"""Compare background signal handling with Bash 5.2 or 5.3 on Unix.

Compare process status, stdout and stderr byte for byte. Exit 1 on any
difference or 2 if the audit cannot run. Only the standard library is used.
"""

import argparse
import resource
import shutil
import signal
import subprocess
import sys
import tempfile
from pathlib import Path


# Every launch probe runs twice, with Bash and then Jsh starting Jsh.
# Both runs use Bash starting Bash as the reference.
LAUNCH = {
    "entry": "trap -p INT QUIT; echo OK",
    "reset": "trap - INT QUIT; kill -INT $$; kill -QUIT $$; echo OK",
    "catch": "trap 'echo BAD' INT QUIT; trap -p INT QUIT; kill -INT $$; kill -QUIT $$; echo OK",
    "child": "trap - INT QUIT; /bin/sh -c 'kill -INT $$; kill -QUIT $$; echo OK'; echo parent-$?",
    "exec": "trap - INT QUIT; exec /bin/sh -c 'kill -INT $$; kill -QUIT $$; echo OK'",
    "subshell": (
        "trap - INT QUIT; (trap -p INT QUIT; "
        "/bin/sh -c 'kill -INT $$; kill -QUIT $$; echo OK'); echo parent-$?"
    ),
    "pipeline": (
        "trap - INT QUIT; /bin/sh -c 'kill -INT $$; kill -QUIT $$; echo OK' | cat; echo parent-$?"
    ),
    "term": "trap 'echo TERM' TERM; kill -TERM $$; echo OK",
    "hup": "trap 'echo HUP' HUP; kill -HUP $$; echo OK",
    "ignored": "trap - TERM HUP; trap -p TERM HUP; kill -TERM $$; kill -HUP $$; echo OK",
}

# A background group shares $$ with its parent. Signal its own BASHPID
# after the reset instead of racing with the parent's first kill of $!.
GROUPS = {
    "int-reset": 'trap - INT; kill -INT "$BASHPID"; echo unexpected',
    "caught-reset": 'trap "echo caught" INT; trap - INT; kill -INT "$BASHPID"',
    "ignored-reset": 'trap "" INT; trap - INT; kill -INT "$BASHPID"',
    "catch-after-reset": 'trap - INT; trap "echo hit" INT; kill -INT "$BASHPID"; echo ok',
    "quit-reset": 'trap - QUIT; kill -QUIT "$BASHPID"; echo ok',
    "both-reset": 'trap - INT QUIT; kill -QUIT "$BASHPID"; echo ok; kill -INT "$BASHPID"',
}

WAIT = r'''p=$!; wait "$p"; printf "wait=%s\n" "$?"'''


def reset_signals():
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    for sig in (
        signal.SIGINT, signal.SIGQUIT, signal.SIGHUP, signal.SIGTERM,
        signal.SIGCHLD, signal.SIGPIPE, signal.SIGXFSZ, signal.SIGUSR1,
    ):
        signal.signal(sig, signal.SIG_DFL)
    signal.pthread_sigmask(signal.SIG_SETMASK, [])


def audit(work: Path, bash: Path, jsh: Path, exec_compat: str = "auto") -> int:
    shell_env = {"HOME": str(work), "PATH": "/usr/bin:/bin", "LC_ALL": "C.UTF-8"}
    kill = shutil.which("kill", path=shell_env["PATH"])
    if kill is None:
        raise OSError("signal probes need an external kill in /usr/bin or /bin")
    jsh_env = shell_env.copy()

    def run(driver, script, *args):
        result = subprocess.run(
            [driver, "--norc", "-c", script, "probe", *args],
            cwd=work, env=jsh_env if driver == jsh else shell_env,
            stdin=subprocess.DEVNULL, capture_output=True, start_new_session=True,
            preexec_fn=reset_signals, timeout=5,
        )
        return result.returncode, result.stdout, result.stderr

    version = run(bash, 'echo "$BASH_VERSION"')[1].decode().strip()
    if exec_compat == "auto":
        exec_compat = "5.2" if version.startswith("5.2.") else "default"
    if exec_compat != "default":
        jsh_env["JSH_EXEC_COMPAT"] = exec_compat
    print(f"reference=Bash {version} jsh_exec_compat={exec_compat}")

    for shell in (bash, jsh):
        if run(shell, "echo ready; exit 23") != (23, b"ready\n", b""):
            raise OSError(f"{shell} failed the shell startup check")

    total = failures = 0

    def compare(name, expected, actual):
        nonlocal total, failures
        total += 1
        if expected != actual:
            failures += 1
            print(f"{name}\n  Bash {expected!r}\n  Jsh  {actual!r}", file=sys.stderr)

    for name, child in LAUNCH.items():
        prefix = "trap '' HUP TERM; " if name == "ignored" else ""
        script = prefix + '"$1" --norc -c "$2" & ' + WAIT
        expected = run(bash, script, bash, child)
        for label, driver in (("bash", bash), ("jsh", jsh)):
            compare(f"{label}/launch/{name}", expected, run(driver, script, jsh, child))

    # Use a real shell parent to cover both sides of the exec boundary.
    for name, child in {
        "entry": "trap -p PIPE; kill -PIPE $$; echo OK",
        "catch": "trap 'echo BAD' PIPE; trap -p PIPE; kill -PIPE $$; echo OK",
        "reset": "trap - PIPE; trap -p PIPE; kill -PIPE $$; echo OK",
        "subshell": "(trap -p PIPE); echo parent",
        "child": "/bin/sh -c 'kill -PIPE $$; echo OK'; echo child=$?",
        "exec": "exec /bin/sh -c 'kill -PIPE $$; echo OK'",
        "async": "/bin/sh -c 'kill -PIPE $$; echo OK' & " + WAIT,
        "pipeline": "/bin/sh -c 'kill -PIPE $$; echo OK' | cat; echo parent",
    }.items():
        script = """trap '' PIPE; exec "$1" --norc -c "$2" """
        expected = run(bash, script, bash, child)
        for label, driver in (("bash", bash), ("jsh", jsh)):
            compare(f"{label}/pipe/{name}", expected, run(driver, script, jsh, child))

    for name, script in {
        "default": "kill -PIPE $$; echo BAD",
        "reset": "trap '' PIPE; trap - PIPE; kill -PIPE $$; echo BAD",
        "caught": "trap 'echo hit' PIPE; kill -PIPE $$; trap - PIPE; kill -PIPE $$",
    }.items():
        compare(f"pipe/{name}", run(bash, script), run(jsh, script))

    for name, body in GROUPS.items():
        prefix = "trap '' INT QUIT; " if name == "both-reset" else ""
        script = prefix + "{ " + body + "; } & " + WAIT + "; trap -p INT QUIT"
        compare(f"group/{name}", run(bash, script), run(jsh, script))

    child = '''"$1" --norc -c 'trap -p INT QUIT' '''
    for name, script in {
        "monitor": "set -m; " + child + "& " + WAIT,
        "pipeline": child + "| cat & " + WAIT,
        "lastpipe": "shopt -s lastpipe; : | " + child + "& " + WAIT,
        "foreground": child + "& " + WAIT + "; " + child,
        "other-ignores": """trap '' XFSZ USR1; "$1" --norc -c 'trap -p XFSZ USR1' & """ + WAIT,
        "chld": "trap '' CHLD; /bin/sh -c 'exit 7' & " + WAIT,
        "pipe": "trap -p PIPE; trap 'echo caught' PIPE; kill -PIPE $$; trap - PIPE; trap -p PIPE",
        "execfail": "shopt -s execfail; { exec ./missing 2>/dev/null; echo unexpected; } & " + WAIT,
    }.items():
        compare(name, run(bash, script, bash), run(jsh, script, jsh))

    # Bash 5.3 passes the job's temporary ignores to explicit exec and
    # foreground descendants. Run the selected Bash for every reference.
    child = '''"$1" --norc -c 'trap -p INT QUIT; echo child' '''
    for launch, prefix in (("exec", "exec "), ("program", "")):
        for name, template in {
            "direct": "@",
            "and": "true && @",
            "or": "false || @",
            "pipeline": ": | @",
            "and-pipeline": "true && : | @",
            "group": "{ :; @; }",
            "subshell": "(:; @)",
            "process-sub": "{ cat <(@); }",
            "command-sub": '''{ echo "$(@)"; }''',
            "monitor": "set -m; @",
            "caught": "trap 'echo caught' QUIT; @",
            "ignored": "trap '' QUIT; @",
            "group-catch": "{ trap 'echo caught' INT; @; }",
            "group-ignore": "{ trap '' QUIT; @; }",
            "group-reset-int": "{ trap - INT; @; }",
            "group-reset-quit": "{ trap - QUIT; @; }",
            "group-reset-both": "{ trap - INT QUIT; @; }",
            "group-restore": "{ trap 'echo caught' INT QUIT; trap - INT QUIT; @; }",
            "group-reset-pipeline": "{ trap - INT; : | @; }",
        }.items():
            script = template.replace("@", prefix + child) + " & " + WAIT
            compare(f"{launch}/{name}", run(bash, script, bash), run(jsh, script, jsh))

    # Listing traps in a Bash 5.2 background group can turn its temporary
    # INT ignore into an inherited one, even for a query about another trap.
    for name, template in {
        "query": "{ trap -p INT QUIT; exec @; }",
        "all": "{ trap; @; }",
        "unrelated": "{ trap -p TERM; @; }",
        "reset": "{ trap -p INT; trap - INT; trap -p INT; exec @; }",
        "reset-first": "{ trap - INT; trap -p INT; exec @; }",
        "ignored-first": "{ trap '' INT; trap -p INT; trap - INT; @; }",
        "caught-first": "{ trap 'echo hit' INT; trap -p INT; @; }",
        "parent-catch": "trap 'echo parent' INT; { trap -p INT; exec @; }",
        "parent-ignore": "trap '' INT; { trap -p INT; trap - INT; exec @; }",
        "pipeline": ": | { trap -p INT; @; }",
        "subshell": "(trap -p INT; @)",
        "nested": "{ (trap -p INT; @); }",
        "and": "trap -p INT && @",
        "simple": "trap -p INT",
        "simple-pipeline": ": | trap -p INT",
        "monitor": "set -m; { trap -p INT; exec @; }",
        "catch": '''{ trap -p QUIT; trap 'echo hit' INT; kill -INT "$BASHPID"; echo ok; }''',
    }.items():
        script = template.replace("@", child) + " & " + WAIT + "; trap -p INT QUIT"
        compare(f"listing/{name}", run(bash, script, bash), run(jsh, script, bash))

    if not version.startswith("5.2."):
        for name, script in {
            "order": """trap 'echo "hi"' INT; trap '' QUIT; trap -P QUIT TERM 2 SIGINT""",
            "multiline": "trap 'echo one\necho two' EXIT; trap -P -- 0; trap - EXIT",
            "special": "trap 'echo special' ERR RETURN; trap -P RETURN ERR",
            "subshell": "trap 'echo parent' INT; (trap -P INT; trap '' QUIT; trap -P INT QUIT)",
            "substitution": """trap "echo saved" TERM; echo "$(trap -P TERM)" """,
            "background": "{ trap -P INT QUIT; trap -p INT QUIT; } & " + WAIT,
            "mixed": "trap 'echo ok' INT; trap -P BAD INT 2>/dev/null; echo status=$?",
            "missing": "trap -P 2>/dev/null; echo status=$?",
            "conflict": "trap -pP INT 2>/dev/null; echo status=$?",
            "dash": "trap - 2>/dev/null; echo status=$?",
        }.items():
            compare(f"action/{name}", run(bash, script), run(jsh, script))

    # A failed write must not resume on the caller's restored stdout.
    destinations = [" >&- 2>/dev/null"]
    if Path("/dev/full").exists():
        destinations.extend([" >/dev/full 2>/dev/null", " >/dev/full 2>&1"])
    for action in ("-l", "-p TERM", "-P TERM"):
        if action.startswith("-P") and version.startswith("5.2."):
            continue
        for redirect in destinations:
            script = f"trap 'echo hi' TERM; trap {action}{redirect}; echo result=$?"
            compare(f"write/{action}{redirect}", run(bash, script), run(jsh, script))

    # Signal the external program itself since /bin/sh may ignore QUIT.
    # Suppress the PID-dependent wait diagnostic, keeping the exit status.
    for sig in ("INT", "QUIT"):
        script = (
            f"true && exec /bin/sh -c 'exec {kill} -{sig} $$' & "
            'wait "$!" 2>/dev/null; echo wait=$?; trap -p INT QUIT'
        )
        compare(f"exec/{sig}", run(bash, script), run(jsh, script))

    print(f"total={total} matched={total - failures} differences={failures}")
    return int(bool(failures))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jsh", required=True, type=Path)
    parser.add_argument("--bash", type=Path, default=Path("/bin/bash"))
    parser.add_argument(
        "--exec-compat", choices=("auto", "default", "5.2", "5.3"), default="auto",
        help="auto sets JSH_EXEC_COMPAT=5.2 only for a Bash 5.2 reference; default leaves it unset",
    )
    args = parser.parse_args()
    try:
        with tempfile.TemporaryDirectory(prefix="jsh-signals-") as root:
            return audit(Path(root), args.bash.resolve(strict=True), args.jsh.resolve(strict=True),
                         args.exec_compat)
    except (OSError, subprocess.SubprocessError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    sys.exit(main())
