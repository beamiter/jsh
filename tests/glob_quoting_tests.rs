//! Quoting must suppress pathname expansion, and quote characters that arrive as
//! *data* must not suppress it.
//!
//! Both directions were broken because glob eligibility was re-derived from the
//! already-expanded text: `contains_glob` scanned for `'`, `"` and `\` to guess
//! what had been quoted. By that point the parser has consumed the real quotes,
//! so the scan saw only data. The consequences:
//!
//!   * `echo '*'` expanded to the directory listing — quoting a metacharacter,
//!     the documented way to pass one through, did nothing. `"*"` and `\*` too.
//!   * `x="it's"; echo $x*` stopped globbing, because the apostrophe in the
//!     *filename* looked like an opening quote.
//!
//! The first is the load-bearing one: it means a quoted argument can silently
//! turn into many arguments, which is the failure mode
//! `jterm_core::process::shell_quote_argv_for` refuses to risk when it declines
//! to replay a command into an unrecognised shell.
//!
//! Eligibility is now tracked per byte, from the parse tree, through word
//! splitting, into the matcher. These tests pin both directions.

use std::path::Path;
use std::process::{Command, Stdio};

/// Fixture set shared by every case. Deliberately includes names containing a
/// literal `*`, an apostrophe and a double quote.
const FIXTURES: &[&str] = &["aa", "ab", "a b", ".hidden", "it's-f", "q\"f", "star*lit"];

/// Run `script` under jsh in a throwaway directory holding `FIXTURES`, with
/// byte-order collation so the expected orderings are locale-independent.
fn run_in_sandbox(script: &str) -> String {
    let dir = tempfile::tempdir().expect("tempdir");
    for name in FIXTURES {
        std::fs::write(dir.path().join(name), b"x").expect("fixture");
    }
    std::fs::create_dir(dir.path().join("sub")).expect("subdir");
    std::fs::write(dir.path().join("sub").join("x"), b"x").expect("fixture");
    run_in(dir.path(), script)
}

fn run_in(dir: &Path, script: &str) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .arg("-c")
        .arg(script)
        .current_dir(dir)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .stdin(Stdio::null())
        .output()
        .expect("spawn jsh");
    assert!(
        out.stderr.is_empty(),
        "unexpected stderr for {script:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Every field, bracketed, so a one-field result is distinguishable from a
/// many-field one. That distinction *is* the bug: quoting failing here does not
/// merely mangle a string, it changes the argument count.
const SHOW: &str = r#"printf "[%s]" "#;

fn fields(argument: &str) -> String {
    run_in_sandbox(&format!("{SHOW}{argument}; echo"))
}

// ---------------------------------------------------------------------------
// Quoting suppresses globbing
// ---------------------------------------------------------------------------

#[test]
fn single_quotes_suppress_every_metacharacter() {
    assert_eq!(fields("'*'"), "[*]\n");
    assert_eq!(fields("'a?'"), "[a?]\n");
    assert_eq!(fields("'a[ab]'"), "[a[ab]]\n");
    // A name that really exists and really contains a star: quoting it must
    // match that one file, not re-expand the star.
    assert_eq!(fields("'star*lit'"), "[star*lit]\n");
}

#[test]
fn double_quotes_suppress_globbing() {
    assert_eq!(fields("\"*\""), "[*]\n");
    assert_eq!(fields("\"a?\""), "[a?]\n");
}

/// The parser folds `\*` into a `Literal`, so this shares its protection with
/// quoted text rather than being a separate rule.
#[test]
fn backslash_escapes_suppress_globbing() {
    assert_eq!(fields("\\*"), "[*]\n");
    assert_eq!(fields("a\\*b"), "[a*b]\n");
}

#[test]
fn quoting_an_expansion_suppresses_globbing() {
    assert_eq!(
        run_in_sandbox("x='*'; printf \"[%s]\" \"$x\"; echo"),
        "[*]\n"
    );
    assert_eq!(
        run_in_sandbox("printf \"[%s]\" \"$(echo '*')\"; echo"),
        "[*]\n"
    );
}

/// `"$@"` and `"${arr[@]}"` take a different code path from ordinary words —
/// they produce fields directly instead of being split — so they need their own
/// coverage. A quoted `*` here previously became the whole directory listing,
/// which silently changed the argument count of every forwarded command
/// (`cmd "$@"`).
#[test]
fn quoted_positional_and_array_fields_are_literal() {
    assert_eq!(
        run_in_sandbox("set -- '*' b; printf \"[%s]\" \"$@\"; echo"),
        "[*][b]\n"
    );
    assert_eq!(
        run_in_sandbox("arr=('*' b); printf \"[%s]\" \"${arr[@]}\"; echo"),
        "[*][b]\n"
    );
    assert_eq!(
        run_in_sandbox("set -- '*'; printf \"[%s]\" \"$*\"; echo"),
        "[*]\n"
    );
}

/// Assignment is where the old bug did the most damage: `arr=('*')` stored the
/// expanded listing, so every later use was already wrong no matter how
/// carefully it was quoted.
#[test]
fn assignment_does_not_glob_a_quoted_value() {
    assert_eq!(
        run_in_sandbox("arr=('*'); printf \"%s\" \"${#arr[@]}\"; echo"),
        "1\n"
    );
    assert_eq!(
        run_in_sandbox("set -- '*'; printf \"%s\" \"$#\"; echo"),
        "1\n"
    );
}

// ---------------------------------------------------------------------------
// Globbing still happens where it must
// ---------------------------------------------------------------------------

#[test]
fn unquoted_metacharacters_still_glob() {
    assert_eq!(fields("a*"), "[a b][aa][ab]\n");
    assert_eq!(fields("a?"), "[aa][ab]\n");
    assert_eq!(fields("a[ab]"), "[aa][ab]\n");
    assert_eq!(fields("sub/*"), "[sub/x]\n");
}

#[test]
fn globbed_paths_keep_explicit_current_directory_prefixes() {
    assert_eq!(fields("./a*"), "[./a b][./aa][./ab]\n");
    assert_eq!(fields(".//./a*"), "[.//./a b][.//./aa][.//./ab]\n");
    assert_eq!(fields(r#""./sub/"*"#), "[./sub/x]\n");
}

#[test]
fn globstar_only_recurses_for_an_enabled_double_star_component() {
    let dir = tempfile::tempdir().expect("tempdir");
    for path in ["one/two", "same", ".hidden"] {
        std::fs::create_dir_all(dir.path().join(path)).expect("fixture directory");
    }
    for path in [
        "top.ext",
        "one/near.ext",
        "one/two/deep.ext",
        "same/yes.ext",
        ".hidden/h.ext",
        "prefix-X-suffix",
        "prefix-suffix",
        "stars*end",
        "stars*longend",
    ] {
        std::fs::write(dir.path().join(path), b"").expect("fixture file");
    }
    assert_eq!(
        run_in(dir.path(), r#"
            shopt -u globstar
            printf '[%s]' **/*.ext ***/*.ext prefix**suffix; echo
            printf '[%s]' stars"*"**end stars[é**]**end; echo
            shopt -s globstar
            printf '[%s]' **/*.ext ***/*.ext ****/*.ext prefix**suffix; echo
        "#),
        concat!(
            "[one/near.ext][same/yes.ext][one/near.ext][same/yes.ext][prefix-X-suffix][prefix-suffix]\n",
            "[stars*end][stars*longend][stars*end][stars*longend]\n",
            "[one/near.ext][one/two/deep.ext][same/yes.ext][top.ext]",
            "[one/near.ext][same/yes.ext][one/near.ext][same/yes.ext][prefix-X-suffix][prefix-suffix]\n"
        )
    );
}

#[test]
fn terminal_globstar_matches_files_and_directory_spellings() {
    let dir = tempfile::tempdir().expect("tempdir");
    for path in ["sub/deep", ".cache", "empty"] {
        std::fs::create_dir_all(dir.path().join(path)).expect("fixture directory");
    }
    for path in [
        "root.txt",
        ".secret",
        "sub/near",
        "sub/deep/far",
        ".cache/cache",
    ] {
        std::fs::write(dir.path().join(path), b"").expect("fixture file");
    }
    for (name, target) in [
        ("link", "sub"),
        ("broken", "missing"),
        ("filelink", "root.txt"),
        ("sub/sibling", "../empty"),
    ] {
        std::os::unix::fs::symlink(target, dir.path().join(name)).expect("fixture symlink");
    }
    assert_eq!(
        run_in(dir.path(), r#"
            shopt -s globstar
            printf '[%s]' **; echo
            printf '[%s]' **/; echo
            printf '[%s]' sub/** sub/**/ empty/** missing/**; echo
            printf '[%s]' ./**/ ./**/**; echo
            printf '[%s]' link/** **/deep/** */**; echo
            printf '[%s]' sub///**//; echo
            (cd empty; printf '[%s]' ** **/ ./**; echo)
            shopt -s dotglob
            printf '[%s]' **; echo
            shopt -s nullglob
            set -- missing/**
            printf '[%s]' "$#"; echo
        "#),
        concat!(
            "[broken][empty][filelink][link][root.txt][sub][sub/deep][sub/deep/far][sub/near][sub/sibling]\n",
            "[empty/][link/][sub/][sub/deep/][sub/sibling/]\n",
            "[sub/][sub/deep][sub/deep/far][sub/near][sub/sibling][sub/][sub/deep/][sub/sibling/][empty/][missing/**]\n",
            "[./][./empty/][./link/][./sub/][./sub/deep/][./sub/sibling/][.][./broken][./empty][./filelink]",
            "[./link][./root.txt][./sub][./sub/deep][./sub/deep/far][./sub/near][./sub/sibling]\n",
            "[link/][link/deep][link/deep/far][link/near][link/sibling][sub/deep][sub/deep/far]",
            "[empty][link][link/deep][link/deep/far][link/near][link/sibling][sub][sub/deep][sub/deep/far][sub/near][sub/sibling]\n",
            "[sub///][sub///deep/][sub///sibling/]\n[**][**/][./]\n",
            "[.cache][.cache/cache][.secret][broken][empty][filelink][link][root.txt]",
            "[sub][sub/deep][sub/deep/far][sub/near][sub/sibling]\n[0]\n"
        )
    );

    let overlap = dir.path().join("overlap");
    for path in ["a/a", "a/empty", "b/a"] {
        std::fs::create_dir_all(overlap.join(path)).expect("fixture directory");
    }
    for path in ["a/a/two", "a/one", "b/a/three"] {
        std::fs::write(overlap.join(path), b"").expect("fixture file");
    }
    let matches = "[a][a/a][a/a][a/a/two][a/a/two][a/empty][a/one][b/a][b/a/three]\n";
    assert_eq!(
        run_in(&overlap, r#"
            shopt -s globstar
            printf '[%s]' **/a/**; echo
            printf '[%s]' **/a/**/; echo
            printf '[%s]' **/**/a/**; echo
            printf '[%s]' a///**/**; echo
            printf '[%s]' a///**/**/; echo
        "#),
        format!(
            "{matches}[a/][a/a/][a/a/][a/empty/][b/a/]\n{matches}[a//][a//a][a//a/two][a//empty][a//one]\n[a///][a///a/][a///empty/]\n"
        )
    );
}

#[test]
fn terminal_globstar_resolves_extended_directory_components() {
    let dir = tempfile::tempdir().expect("tempdir");
    for path in [
        "a/deep",
        "b/x",
        ".selected",
        ".other",
        "sub/a",
        "sub/b",
        "star*dir",
    ] {
        std::fs::create_dir_all(dir.path().join(path)).expect("fixture directory");
    }
    for path in [
        "a/near",
        "a/deep/far",
        "b/near",
        "b/x/file",
        ".selected/private",
        ".other/not-selected",
        "sub/a/inside",
        "sub/b/inside",
        "star*dir/file",
    ] {
        std::fs::write(dir.path().join(path), b"").expect("fixture file");
    }
    std::os::unix::fs::symlink("a", dir.path().join("link")).expect("fixture symlink");
    std::os::unix::fs::symlink("../b", dir.path().join("a/link")).expect("fixture symlink");
    assert_eq!(
        run_in(dir.path(), r#"
            shopt -s globstar extglob
            printf '[%s]' @(a|b)/**; echo
            printf '[%s]' @(a|b)/**/; echo
            printf '[%s]' ./@(a|b)/@(deep|x)/** @(a|b)/**/**; echo
            printf '[%s]' **/@(a|b)/**; echo
            printf '[%s]' @(.selected|a)/** @('missing/path'|a)/** @('star*dir'|b)/**; echo
            printf '[%s]' @(link|a)/**; echo
            printf '[%s]' @(a)///**/**; echo
            shopt -s nullglob
            set -- @(missing|also)/**
            printf '[%s]' "$#"; echo
        "#),
        concat!(
            "[a][a/deep][a/deep/far][a/link][a/near][b][b/near][b/x][b/x/file]\n",
            "[a/][a/deep/][a/link/][b/][b/x/]\n",
            "[./a/deep][./a/deep/far][./b/x][./b/x/file]",
            "[a][a/deep][a/deep/far][a/link][a/near][b][b/near][b/x][b/x/file]\n",
            "[a][a/deep][a/deep/far][a/link][a/near][b][b/near][b/x][b/x/file]",
            "[sub/a][sub/a/inside][sub/b][sub/b/inside]\n",
            "[.selected][.selected/private][a][a/deep][a/deep/far][a/link][a/near]",
            "[a][a/deep][a/deep/far][a/link][a/near][b][b/near][b/x][b/x/file][star*dir][star*dir/file]\n",
            "[a][a/deep][a/deep/far][a/link][a/near][link][link/deep][link/deep/far][link/link][link/near]\n",
            "[a/][a/deep][a/deep/far][a/link][a/near]\n[0]\n"
        )
    );
}

#[test]
fn extglob_resolves_directory_components_before_matching_the_leaf() {
    let dir = tempfile::tempdir().expect("tempdir");
    for path in [
        "a/sub",
        "b/sub",
        "deep/a/sub",
        ".closed",
        ".other",
        "star*dir",
        "d space",
    ] {
        std::fs::create_dir_all(dir.path().join(path)).expect("fixture directory");
    }
    for path in [
        "a/one.txt",
        "a/keep",
        "a/sub/hit",
        "b/two.txt",
        "b/keep",
        "b/sub/hit",
        "deep/a/one.txt",
        ".closed/one.txt",
        ".other/two.txt",
        "star*dir/one.txt",
        "d space/two.txt",
        "fake",
    ] {
        std::fs::write(dir.path().join(path), b"").expect("fixture file");
    }
    for (name, target) in [("a/link", "../b"), ("link", "a"), ("a/broken", "missing")] {
        std::os::unix::fs::symlink(target, dir.path().join(name)).expect("fixture symlink");
    }
    assert_eq!(
        run_in(dir.path(), r#"
            shopt -s globstar extglob
            printf '[%s]' @(a|b)/*; echo
            printf '[%s]' @(a|b)/@(one|two).txt *//@(one|two).txt; echo
            printf '[%s]' @(a|b)/keep @(a|b)/*/hit; echo
            printf '[%s]' ./@(a|b)/sub/* .//@(a|b)/@(one|two).txt; echo
            printf '[%s]' @(a|fake)/ @(a|b)///; echo
            printf '[%s]' @(a|b)/sub//hit a//sub/@(hit); echo
            printf '[%s]' @('missing/path'|a)/@(one|two).txt @('star*dir'|'d space')/@(one|two).txt; echo
            printf '[%s]' @(*|.closed)/@(one|two).txt @(link|a)/@(broken|one.txt); echo
            printf '[%s]' **/@(one|two).txt @(a|b)/**/hit; echo
            shopt -u globstar
            printf '[%s]' **/@(one|two).txt; echo
            shopt -s nullglob
            set -- @(missing|also)/@(missing)
            printf '[%s]' "$#"; echo
        "#),
        concat!(
            "[a/broken][a/keep][a/link][a/one.txt][a/sub][b/keep][b/sub][b/two.txt]\n",
            "[a/one.txt][b/two.txt][a/one.txt][b/two.txt][d space/two.txt][link/one.txt][star*dir/one.txt]\n",
            "[a/keep][b/keep][a/sub/hit][b/sub/hit]\n",
            "[./a/sub/hit][./b/sub/hit][.//a/one.txt][.//b/two.txt]\n[a/][a/][b/]\n",
            "[a/sub/hit][b/sub/hit][a//sub/hit]\n",
            "[a/one.txt][d space/two.txt][star*dir/one.txt]\n",
            "[.closed/one.txt][a/one.txt][b/two.txt][d space/two.txt][link/one.txt][star*dir/one.txt]",
            "[a/broken][a/one.txt][link/broken][link/one.txt]\n",
            "[a/one.txt][b/two.txt][d space/two.txt][deep/a/one.txt][star*dir/one.txt][a/sub/hit][b/sub/hit]\n",
            "[a/one.txt][b/two.txt][d space/two.txt][link/one.txt][star*dir/one.txt]\n[0]\n"
        )
    );
}

#[test]
fn pathname_globs_apply_leading_dot_rules_per_component() {
    let dir = tempfile::tempdir().expect("tempdir");
    for path in ["open/.nested", ".closed/.nested"] {
        std::fs::create_dir_all(dir.path().join(path)).expect("fixture directory");
    }
    for path in [
        "visible.txt",
        ".hidden.txt",
        "open/inside.txt",
        "open/.inside.txt",
        "open/.nested/seen.txt",
        ".closed/inside.txt",
        ".closed/.inside.txt",
        ".closed/.nested/seen.txt",
    ] {
        std::fs::write(dir.path().join(path), b"").expect("fixture file");
    }
    assert_eq!(
        run_in(dir.path(), r#"
            printf '[%s]' *.txt ./*.txt */*.txt .closed/*.txt [.]hidden.txt "."*.txt; echo
            printf '[%s]' .* */. */..; echo
            printf '[%s]' .*/visible.txt; echo
            shopt -s globstar
            printf '[%s]' **/*.txt **/.*.txt **/.nested/*.txt **/.*/visible.txt; echo
            shopt -s dotglob
            printf '[%s]' *.txt */*.txt .*; echo
            shopt -u globskipdots
            printf '[%s]' .*; echo
        "#),
        concat!(
            "[visible.txt][./visible.txt][open/inside.txt][.closed/inside.txt][[.]hidden.txt][.hidden.txt]\n",
            "[.closed][.hidden.txt][open/.][open/..]\n",
            "[.*/visible.txt]\n",
            "[open/inside.txt][visible.txt][.hidden.txt][open/.inside.txt][open/.nested/seen.txt][**/.*/visible.txt]\n",
            "[.hidden.txt][visible.txt][.closed/.inside.txt][.closed/inside.txt]",
            "[open/.inside.txt][open/inside.txt][.closed][.hidden.txt]\n",
            "[.][..][.closed][.hidden.txt]\n"
        )
    );
}

/// Bash globs the *result* of an unquoted expansion, so this must keep working;
/// it is the case that makes "just don't glob expansion output" wrong as a fix.
#[test]
fn unquoted_expansions_are_still_glob_eligible() {
    assert_eq!(
        run_in_sandbox("x='a*'; printf \"[%s]\" $x; echo"),
        "[a b][aa][ab]\n"
    );
    assert_eq!(
        run_in_sandbox("printf \"[%s]\" $(echo 'a*'); echo"),
        "[a b][aa][ab]\n"
    );
    assert_eq!(
        run_in_sandbox("set -- 'a*'; printf \"[%s]\" $@; echo"),
        "[a b][aa][ab]\n"
    );
    assert_eq!(
        run_in_sandbox("arr=('a*'); printf \"[%s]\" ${arr[@]}; echo"),
        "[a b][aa][ab]\n"
    );
}

/// A quoted prefix concatenated with an unquoted metacharacter: the protection
/// is per byte, not per word, so only the `*` may act as a pattern.
#[test]
fn protection_is_per_byte_not_per_word() {
    assert_eq!(fields("'a'*"), "[a b][aa][ab]\n");
    assert_eq!(fields("\"a\"*"), "[a b][aa][ab]\n");
}

#[test]
fn quoting_extglob_keeps_it_literal_even_with_failglob() {
    assert_eq!(
        run_in_sandbox(
            r#"shopt -s extglob failglob
pattern='@(aa|ab)'
printf '[%s]' '@(aa|ab)' "$pattern" "$(printf '%s' "$pattern")" \@\(aa\|ab\)
printf '\n'
printf '[%s]' '@(missing)'
printf '\n'"#,
        ),
        "[@(aa|ab)][@(aa|ab)][@(aa|ab)][@(aa|ab)]\n[@(missing)]\n"
    );
}

#[test]
fn extglob_expands_legacy_saved_function_words() {
    use jsh::environment::ShellState;
    use jsh::expand::expand_word;
    use jsh::parser::ast::Word;
    use serde_json::json;

    let dir = tempfile::tempdir().unwrap();
    let matching_paths: Vec<_> = ["aa", "ab"]
        .into_iter()
        .map(|name| {
            let path = dir.path().join(name);
            std::fs::write(&path, b"").unwrap();
            path.to_string_lossy().into_owned()
        })
        .collect();
    let mut state = ShellState::new(false);
    state.shell_opts.extglob = true;
    let prefix = format!("{}/", dir.path().display());
    // Serialized AST forms from an older session contain no quoting metadata
    // for the group delimiters in their Literal parts.
    for saved in [
        json!([{"Literal": format!("{prefix}@(aa|ab)")}]),
        json!([{"Literal": prefix}, {"Glob": "?"}, {"Literal": "(aa|ab)"}]),
    ] {
        let word: Word = serde_json::from_value(saved).unwrap();
        assert_eq!(expand_word(&word, &mut state), matching_paths);
    }
}

#[test]
fn extglob_preserves_quoted_alternatives_and_wildcards() {
    assert_eq!(
        run_in_sandbox(
            r#"shopt -s extglob
printf '[%s]' @('a*'|ab) @('aa|ab'|sub) @(aa\|ab|sub) @(@(aa|ab)|sub)
printf '\n'
printf '[%s]' sub/@('missing/|other)'|x)
printf '\n'"#,
        ),
        "[ab][sub][sub][aa][ab][sub]\n[sub/x]\n"
    );
}

#[test]
fn extglob_requires_a_literal_leading_dot_in_the_matching_branch() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".folder")).expect("fixture directory");
    for name in [
        ".folder/.hidden",
        ".hidden",
        ".other",
        ".foo",
        ".foofoo",
        ".suffix",
        "shown",
        "foo",
        "foofoo",
        "prefix.suffix",
    ] {
        std::fs::write(dir.path().join(name), b"").expect("fixture file");
    }
    assert_eq!(
        run_in(dir.path(), r#"
            shopt -s extglob
            printf '[%s]' "."@(hidden|foo) @(.hidden|shown) ./.folder/@(.hidden|shown); echo
            printf '[%s]' @(*|.hidden) @([.]hidden|shown) @(@(.foo|.hidden)|shown); echo
            printf '[%s]' ?(prefix).suffix *(prefix).suffix @(prefix|).suffix +(.foo|foo); echo
            printf '[%s]' !(.hidden|shown); echo
            case .other in @(*)) printf 'case\n';; esac
            [[ .other == @(*) ]] && printf 'test\n'
            shopt -s dotglob
            printf '[%s]' @(?hidden|shown); echo
        "#),
        concat!(
            "[.foo][.hidden][.hidden][shown][./.folder/.hidden]\n",
            "[.hidden][foo][foofoo][prefix.suffix][shown][shown][.foo][.hidden][shown]\n",
            "[.suffix][prefix.suffix][.suffix][prefix.suffix][prefix.suffix][.foo][.foofoo][foo][foofoo]\n",
            "[foo][foofoo][prefix.suffix]\ncase\ntest\n[.hidden][shown]\n"
        )
    );
}

#[test]
fn printing_a_function_preserves_extglob_escapes() {
    assert_eq!(
        run_in_sandbox(
            r#"shopt -s extglob
show() { printf '[%s]' @(aa\|ab|sub) @('a*'|ab); }
eval "$(declare -f show)"
show
printf '\n'"#,
        ),
        "[sub][ab]\n"
    );
}

#[test]
fn noglob_disables_extended_pathname_expansion() {
    assert_eq!(
        run_in_sandbox(
            r#"shopt -s extglob failglob
set -f
pattern='@(aa|ab)'
printf '[%s]' @(aa|ab) $pattern @(missing)
printf '\n'
set +f
printf '[%s]' @(aa|ab) $pattern
printf '\n'"#,
        ),
        "[@(aa|ab)][@(aa|ab)][@(missing)]\n[aa][ab][aa][ab]\n"
    );
}

// ---------------------------------------------------------------------------
// Quote characters arriving as data must not fake quoting
// ---------------------------------------------------------------------------

#[test]
fn an_apostrophe_in_data_does_not_disable_globbing() {
    // `it's` looked like an unterminated single quote to the old scanner, which
    // then treated the following `*` as quoted and refused to glob.
    assert_eq!(
        run_in_sandbox("x=\"it's\"; printf \"[%s]\" $x*; echo"),
        "[it's-f]\n"
    );
}

#[test]
fn a_double_quote_in_data_does_not_disable_globbing() {
    assert_eq!(
        run_in_sandbox("x='q\"'; printf \"[%s]\" $x*; echo"),
        "[q\"f]\n"
    );
}

// ---------------------------------------------------------------------------
// Interactions
// ---------------------------------------------------------------------------

/// Brace expansion runs before pathname expansion and each alternative keeps its
/// own quoting. This is why alternatives are spliced back as parse-tree parts
/// rather than as expanded text — flattening made `'*'` and `*` indistinguishable.
#[test]
fn brace_alternatives_keep_their_own_quoting() {
    assert_eq!(fields("{a,z}*"), "[a b][aa][ab][z*]\n");
    assert_eq!(fields("{'*',zz}"), "[*][zz]\n");
    assert_eq!(fields("{1..3}"), "[1][2][3]\n");
}

/// No match leaves the word as written *with quotes removed* — the unescaped
/// text, not the internal pattern the matcher was handed.
#[test]
fn an_unmatched_pattern_falls_back_to_unescaped_text() {
    assert_eq!(fields("zz*"), "[zz*]\n");
    assert_eq!(fields("'zz'*"), "[zz*]\n");
    assert_eq!(fields("zz\\*"), "[zz*]\n");
}

#[test]
fn noglob_disables_globbing_entirely() {
    assert_eq!(run_in_sandbox("set -f; printf \"[%s]\" *; echo"), "[*]\n");
}

/// Hidden files stay hidden unless the pattern says otherwise, and that decision
/// must not be confused by protected metacharacters elsewhere in the word.
#[test]
fn dotfiles_are_excluded_unless_named() {
    assert_eq!(fields("*"), "[a b][aa][ab][it's-f][q\"f][star*lit][sub]\n");
    assert_eq!(fields("'.hidden'"), "[.hidden]\n");
}

// ---------------------------------------------------------------------------
// Twin test: the terminals' replay contract
// ---------------------------------------------------------------------------

/// The terminals restore a session by replaying a saved argv as shell text,
/// quoted by `jterm_core::process::shell_quote_argv_for`. That function only
/// quotes for shells whose grammar it has been checked against, and it now lists
/// `jsh` — which is only sound while the string below parses back to exactly the
/// arguments it was built from.
///
/// This is the twin of `jsh_quoting_round_trips` in
/// `jterm_core/src/process.rs`: the literal is that test's expected output,
/// copied verbatim. jsh has no dependency on jterm_core (the two reach jagent
/// through different Cargo sources and would compile incompatible copies), so
/// this pair of tests *is* the seam — change the quoting on either side and both
/// go red.
///
/// Every argument here is hostile in a different way: a space (field splitting),
/// an apostrophe (the close/quote/reopen idiom), `*` `?` `[ab]` (pathname
/// expansion), `$(id)` (command substitution), `~` (tilde expansion) and `;`
/// (command separation).
#[test]
fn a_quoted_argv_from_jterm_core_parses_back_to_the_same_arguments() {
    let quoted = r#"'printf' '[%s]' 'a b' 'it'"'"'s' '*' '$(id)' '~' 'a;b' 'a?' 'x[ab]'"#;
    assert_eq!(
        run_in_sandbox(&format!("{quoted}; echo")),
        "[a b][it's][*][$(id)][~][a;b][a?][x[ab]]\n"
    );
}
