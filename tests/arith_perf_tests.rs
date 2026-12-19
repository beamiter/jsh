//! Reused arithmetic syntax must still observe each iteration's shell state.
use std::process::{Command, Output};

fn run(script: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-c", script])
        .env_remove("PS4")
        .output()
        .expect("run jsh")
}

fn check(script: &str, expected: &str) {
    let result = run(script);
    assert!(result.status.success(), "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
    assert_eq!(String::from_utf8_lossy(&result.stdout), expected);
}

#[test]
fn nested_loops_read_current_bounds_and_continue_runs_the_update() {
    check(
        "limit=8; total=0
         for ((i=0; i<limit; i++)); do
             ((limit--))
             for ((j=0; j<=i; ++j)); do
                 ((j==1)) && continue
                 ((total+=i*10+j))
             done
         done
         echo $i $j $total",
        "4 4 147\n",
    );
}

#[test]
fn header_substitutions_and_subscripts_are_evaluated_on_every_visit() {
    check(
        "limit=9; step=1
         for ((i=0; i<$limit; i+=$step)); do echo $i; ((step++, limit--)); done
         echo end=$i",
        "0\n2\n5\nend=9\n",
    );
    check(
        "a=(1 2 3 0); n=0; total=0
         for ((i=0; a[n++]; total+=a[i++])); do :; done
         echo $n $i $total",
        "4 3 6\n",
    );
}

#[test]
fn update_errors_are_lazy_and_unset_bounds_still_fail() {
    check("for ((i=0;i<3;08)); do break; done; echo $i", "0\n");
    let result =
        run("set -u; bound=3; for ((i=0; i<bound; i++)); do unset bound; done; echo missed");
    assert_eq!(result.status.code(), Some(127));
    assert!(result.stdout.is_empty());
    assert!(String::from_utf8_lossy(&result.stderr).contains("bound: unbound variable"));
}

#[test]
fn decimal_reads_preserve_wrapping_and_radices() {
    check(
        "for val in 9223372036854775807 18446744073709551615 023 16#e 0xff 64#_ 012
         do ((val+=1)); echo $val; done",
        "-9223372036854775808\n0\n20\n15\n256\n64\n11\n",
    );
}

#[test]
fn xtrace_includes_repeated_loop_headers() {
    let result = run("set -x; for ((i=0;i<2;i++)); do :; done");
    assert!(result.status.success());
    assert_eq!(
        String::from_utf8_lossy(&result.stderr),
        "+ (( i=0 ))\n+ (( i<2 ))\n+ :\n+ (( i++ ))\n+ (( i<2 ))\n+ :\n+ (( i++ ))\n+ (( i<2 ))\n"
    );
}

#[test]
fn numeric_writes_respect_scope_attributes_and_export_changes() {
    check(
        "n=90; f() { local n=1; for ((; n<5; n++)); do :; done; echo $n; }; f; echo $n",
        "5\n90\n",
    );
    check(
        "v=4; declare -n ref=v; ((ref+=6)); a=(3 5); ((a++)); echo $v $ref ${a[@]}",
        "10 10 4 5\n",
    );
    check(
        r#"n=1; set -a; ((n+=2)); set +a; ((n+=3)); /bin/sh -c 'echo "$n"'"#,
        "6\n",
    );
}
