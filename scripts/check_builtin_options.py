#!/usr/bin/env python3
"""Check source, compgen and redirected read against Bash 5.2 or 5.3.

Run with --jsh <candidate> [--bash <reference>]. Each case compares the
exit status and both byte streams. Version-specific options run only when
the reference supports them. Use JSH_EXEC_COMPAT=5.2 for Bash 5.2 glob
ordering. Shell-specific diagnostics are redirected.
"""
import argparse
from itertools import product
from pathlib import Path
import subprocess
import sys
import tempfile


def cases(modern):
    for flag in ("-r", "-e", "-ri seed", "-n3", "-N4", "-d,", "-a items"):
        for data in (b"word one,tail\nnext\n", b"x\\ y abc,def", b""):
            for editor in (("", "-E") if modern else ("",)):
                read = f"read {editor} {flag} left right"
                yield (read + '; st=$?; echo "$st:$left:$right:${items[*]}"; '
                       'read -r rest; echo "$?:$rest"'), data

    for name in ("source", "."):
        for options in ("", "shopt -u sourcepath; ", "set -o posix; "):
            for arg in ("part", "./part", "lib/part", "-- -part", "missing"):
                yield f'{options}{name} {arg} "one two" three 2>/dev/null; echo status=$?', b""
            if modern:
                for arg in (
                    "-p alt part", "-p alt:lib part", "-p missing:lib/ part",
                    "-p missing part", "-p '' part", "-p :lib part", "-p missing: part",
                    "-p alt ./part", "-p alt lib/part", "-p alt -- -part",
                    "-palt part", "-p lib -p alt part", "-p '~' part",
                    "-p 'space dir' part", "-p alt part -p lib",
                ):
                    yield f'{options}{name} {arg} "one two" three 2>/dev/null; echo status=$?', b""
        if modern:
            for args in ("-p", "-p lib", "-p lib --", "-p alt -part"):
                yield f"{name} {args} 2>/dev/null; echo status=$?", b""

    for args in (
        "-W 'red blue red' r", "-W 'red blue' z", "-W 'a b' a extra",
        "-W 'a b' -P pre -S suf", "-W 'a b' -X a", "-W 'aa ab z' -X '!&?' a",
        r"""-W '"a b" c\ d'""", "-W '-one -two' -- -o", "-W'abc def' def",
        "-G 'glob*' other", "-f glob", "-d glob", "-f lib/pa",
        "-k f", "-A keyword fo", "-A function probe", "-A variable probe",
        "-A bad", "-W", "-z", "-W 'red blue' -X 'r*' -P start -S end",
    ):
        setup = "probe() { :; }; probe_a=yes; probe_b=no; "
        yield setup + f"compgen {args} 2>/dev/null; echo status=$?", b""
        if modern:
            yield (setup + f"hits=(old); compgen -V hits {args} 2>/dev/null; "
                   'echo status=$?; declare -p hits'), b""
    for redirect in (">&-", ">/dev/full 2>&1") if Path("/dev/full").exists() else (">&-",):
        yield f"compgen -W 'one two' {redirect}; echo status=$?", b""
    # A reference to an array is still a scalar. A declared, unassigned
    # array is hidden, unlike an explicitly assigned empty array.
    variables = (
        "probe_scalar=yes; probe_arr=(one); declare -A probe_map=([x]=1); "
        "declare -n probe_ref=probe_arr; declare -a probe_unset; "
        "declare -A probe_empty=(); probe_empty2=(); "
    )
    options = ["bashdefault", "default", "dirnames", "filenames",
               "noquote", "nosort", "nospace", "plusdirs"]
    if modern:
        options.append("fullquote")
    for output in (("", "-V hits") if modern else ("",)):
        # Compare plain output and array order, including appended duplicates.
        # A filter can remove the final match before fallback is considered.
        for option, source, word in product(
            ("dirnames", "plusdirs", "default", "dirnames -o plusdirs",
             "plusdirs -o default", "default -o dirnames", "plusdirs -o dirnames -o default"),
            ("-W glob", "-W miss", "-W glob -X '*' -P x -S y", "-W glob -P x -S y", "-d", "-f"),
            ("gl", "'glob f'", "GL", "./", "'glob\\'", "''"),
        ):
            yield (f"compgen {output} -o {option} {source} {word}; "
                   'echo status=$?; printf "<%s>\\n" "${hits[@]}"'), b""
        # Compare the actual enumeration order, including . and .., on
        # the same filesystem. Bash emits directories after files for -df.
        for action, word in product(
            ("-d", "-f", "-df", "-fd", "-o dirnames", "-o default",
             "-f -o plusdirs", "-d -P pre -S post -o plusdirs", "-d -X '*' -o dirnames"),
            ("dots/", "dots/.", "dots/..", "dots/...", "dots/.n", "missing/."),
        ):
            yield (f"compgen {output} {action} {word}; "
                   'echo status=$?; printf "<%s>\\n" "${hits[@]}"'), b""
        for action in ("arrayvar", "variable"):
            yield (variables + f"compgen {output} -A {action} probe_; "
                   'echo "$?:${hits[*]}"'), b""
        # The two shells provide different builtins. For shared prefixes
        # compare the entire result, including duplicates across actions.
        for action, word in product(
            ("-b", "-A builtin", "-A enabled", "-A disabled",
             "-A enabled -b -A disabled -A enabled", "-b -k -P pre -S post"),
            ("read", "READ", "'['", "'[['"),
        ):
            yield (f"enable -n read readonly '['; compgen {output} {action} -- {word}; "
                   'echo status=$?; printf "<%s>\\n" "${hits[@]}"'), b""
        for action in ("enabled", "disabled"):
            command = (f"compgen {output} -A {action} read; "
                       'echo status=$?; printf "<%s>\\n" "${hits[@]}"')
            yield f"{command}; enable -n read; {command}; enable read; {command}", b""
        for setup, pattern in (
            ("", "./read*"), ("", "read*/"), ("", "dots/*"), ("", "dots/.*"),
            ("shopt -u globskipdots; ", "./dots/.*"), ("shopt -s dotglob; ", "dots/*"),
            ("shopt -s nocaseglob; ", "READ-*"), ("", "missing/*"),
            ("", ""), ("", "tree/a/["), ("", "tree/a/one.txt\\"),
            ("", "./tree/*/*.txt"), ("", "tree/?/child/"),
            ("", "tree/./a/one.txt"), ("", "tree/*/none/"),
            ("", r"tree/star\*/*.txt"), ("", "tree/*/.hide*"),
            ("shopt -s extglob; ", "tree/@(a|b)/child/*"),
            ("shopt -s dotglob; ", "tree/*/*.txt"),
            ("shopt -s nocaseglob; ", "tree/[AB]/*.TXT"),
            # Set globstar explicitly because jsh enables it by default.
            ("shopt -u globstar; ", "tree/**/*.txt"),
            ("shopt -s globstar; ", "tree/**"),
            ("shopt -s globstar; ", "tree/**/"),
            ("shopt -s globstar; ", "./tree/*/**"),
            ("shopt -s globstar; ", "tree/*//**"),
            ("shopt -s globstar; ", "tree/**/*.txt"),
            ("shopt -s globstar; ", "tree/**/**/deep.txt"),
            ("shopt -s globstar dotglob; ", "tree/**/"),
        ):
            yield (setup + f"compgen {output} -G '{pattern}' -- unrelated; "
                   'echo status=$?; printf "<%s>\\n" "${hits[@]}"'), b""
        for pattern in ("!&b*", "!@(VERB|VERBOSE)", "vers*"):
            yield (f"shopt -s extglob nocasematch; compgen {output} "
                   f"-W 'verb verbose version' -X '{pattern}' ver; "
                   'echo status=$?; printf "<%s>\\n" "${hits[@]}"'), b""
        # Exercise action order and fallback with both directory and builtin
        # matches. The glob and word list contribute their own duplicates.
        for action, modifier in product(
            ("-d -A builtin", "-d -A enabled -A disabled",
             "-df -A function -A variable -A arrayvar -A export -A alias -b"),
            ("", "-o plusdirs", "-o dirnames", "-o default",
             "-X '*' -o dirnames", "-X '*' -o default",
             "-X '*' -o plusdirs -o default", "-X '!read*' -o dirnames -P pre -S post",
             "-o nosort -P pre -S post", "-o plusdirs -W 'read reader' -G 'read*'"),
        ):
            yield ("read_arr=(abc); read_fn() { :; }; alias read_alias=true; "
                   "export read_env=1; enable -n read; "
                   f"compgen {output} {action} {modifier} -- read; "
                   'echo status=$?; printf "<%s>\\n" "${hits[@]}"'), b""
        for option in options:
            yield (f"compgen {output} -W 'red blue' -o {option} r; "
                   'echo "$?:${hits[*]}"'), b""
        # Parse failures must not clear or replace the destination, even
        # when an earlier option would have generated successful matches.
        for invalid in ("-o invalid", "-oinvalid", "-o ''", "-o", "-A filename", "-A"):
            yield (f"hits=(old state); compgen {output} -W 'a b' {invalid} 2>/dev/null; "
                   'echo status=$?; declare -p hits'), b""
    if modern:
        for before in (
            ":", "hits=scalar", "hits=(old older)", "readonly hits=old",
            "declare -A hits=([key]=old)", "declare -n hits=dest",
            "declare -u hits", "declare -i hits",
        ):
            for prefix in ("a", "no"):
                yield (before + f"; compgen -Vhits -W 'a ab a' {prefix} 2>/dev/null; "
                       'echo "$?:${#hits[@]}:${hits[*]}:${dest[*]}"'), b""
        # Verify an invalid nameref leaves the binding alone. Inspect the
        # binding itself, not the length of a missing array element.
        for prefix in ("a", "no"):
            yield ("declare -n hits='dest[1]'; compgen -Vhits -W 'a ab a' "
                   + prefix + ' 2>/dev/null; echo "$?:${dest[*]}"; declare -p hits'), b""
        for args in ("-V", "-V bad-name", "-V ''", "-V 'hits[2]'", "-V a -V hits -k f", "-kVhits f"):
            yield f"hits=old; compgen {args} 2>/dev/null; echo status=$?; declare -p hits", b""


def audit(root, bash, jsh):
    for directory in ("", "lib", "alt", "space dir"):
        path = root / directory
        path.mkdir(exist_ok=True)
        for filename in ("part", "-part"):
            (path / filename).write_text('echo "${BASH_SOURCE[0]}:$#:$1:$2"; return 7\n')
    (root / "glob dir").mkdir()
    (root / "glob file").touch()
    (root / "read-dir").mkdir()
    (root / "read-file").touch()
    dots = root / "dots"
    dots.mkdir()
    (dots / ".name").touch()
    (dots / "..nested").mkdir()
    (dots / ".navigate").symlink_to("..nested", target_is_directory=True)
    (dots / ".missing").symlink_to("absent")
    tree = root / "tree"
    for name in ("a", "b", ".hidden", "star*"):
        path = tree / name
        (path / "child").mkdir(parents=True)
        for filename in ("one.txt", ".hide.txt", "child/deep.txt"):
            (path / filename).touch()
    (tree / "a" / "[").touch()
    (tree / "link").symlink_to("a", target_is_directory=True)
    (tree / "broken").symlink_to("missing")
    env = {"HOME": str(root / "alt"), "PATH": "lib:/usr/bin:/bin", "LC_ALL": "C"}

    def run(shell, code, data=b""):
        r = subprocess.run([shell, "--norc", "-c", code, "probe"], cwd=root,
                           env=jsh_env if shell == jsh else env,
                           capture_output=True, input=data, timeout=5)
        return r.returncode, r.stdout, r.stderr

    jsh_env = env.copy()
    version = run(bash, 'echo "$BASH_VERSION"')[1].decode().strip()
    if not version.startswith(("5.2.", "5.3.")):
        raise ValueError("expected a Bash 5.2 or 5.3 reference")
    if version.startswith("5.2."):
        jsh_env["JSH_EXEC_COMPAT"] = "5.2"
    total = differences = 0
    for code, data in cases(version.startswith("5.3.")):
        total += 1
        a = run(bash, code, data)
        b = run(jsh, code, data)
        if a != b:
            differences += 1
            if differences <= 12:
                print(f"{code!r} {data!r}\n  Bash {a!r}\n  Jsh  {b!r}", file=sys.stderr)
    print(f"Bash {version} total={total} matched={total - differences} differences={differences}")
    return int(bool(differences))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jsh", type=Path, required=True)
    parser.add_argument("--bash", type=Path, default=Path("/bin/bash"))
    args = parser.parse_args()
    try:
        with tempfile.TemporaryDirectory(prefix="jsh-builtin-options-") as root:
            return audit(Path(root), args.bash.resolve(strict=True), args.jsh.resolve(strict=True))
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    sys.exit(main())
