# Jsh startup and pipeline measurements, 19 December 2026

The [final retest](#final-ndjson-and-startup-retest) compared `cefdc1d` with
`de65c37` on two CPUs. For the Linux installer’s default target, static
musl, simple launch P95 fell 11.1% with the original timed wait and
22.4% with a blocking wait. GNU launch P95 fell 1.6% and 2.8% in the
pooled data. The GNU results varied across CPUs and the intervals for
both estimates include zero.

The main study below covers `934c7d7`. Its NDJSON results prompted a
follow-up change. The final section repeats NDJSON and startup tests on
that change, with separate links to the raw samples.

## Builds and controls

We compared [de65c37](https://github.com/beamiter/jsh/commit/de65c374a83eb13798c4f4845e6e3db96f764815)
with [934c7d7](https://github.com/beamiter/jsh/commit/934c7d76a553a4f105e9579ab90a0430b2357d9e).
For startup we also included [ed3867b](https://github.com/beamiter/jsh/commit/ed3867bd1a21b94e6bb9668c76d3c06f5a1f6613),
the baseline from the [previous report](PERFORMANCE_FOLLOWUP_2026-12-19.md).
That report recorded 3.1956 ms and 3.4842 ms for P95 over 300 simple
launches of `ed3867b` and `d15dc2e`, respectively. The subsequent
`de65c37` build also included a CSV fix.

All builds used Rust 1.100.1, the locked release profile and all features.
The Linux x86-64 host reported an AMD EPYC 9V74 with a four-CPU quota.
Builds and correctness checks finished before timing. Measurements use
the GNU binaries unless marked musl. The raw files include executable
digests and every timed sample.

## Startup latency

The shell ran `--norc -c true` with a temporary home and a minimal
environment. Each launch used a fresh process. Measurements include
Python 3.12.14 starting the process, collecting output and waiting for exit.
The runner rotates order and checks status, stdout and stderr. Each mode
uses six warmups per binary followed by 1,800 measurements on each of
[CPU 3](performance/latency_simple_3_2026-12-19.json) and [CPU 4](performance/latency_simple_4_2026-12-19.json).
Times are in milliseconds. P95 and P99 use nearest rank. The pooled
percentiles use all 3,600 samples per binary per mode.

| CPU | Wait | ed3867b P95 | de65c37 P95 | New P95 | Change vs de65c37 | New P50 | New P99 |
|---|---|---:|---:|---:|---:|---:|---:|
| 3 | timed | 2.6334 | 2.6032 | 2.6700 | +2.6% | 1.2161 | 4.0849 |
| 4 | timed | 2.8032 | 2.9577 | 2.8497 | -3.7% | 1.2540 | 4.2034 |
| Pooled | timed | 2.7352 | 2.7639 | 2.7632 | −0.03% | 1.2337 | 4.1666 |
| 3 | blocking | 2.3365 | 2.4062 | 2.2845 | -5.1% | 1.2445 | 3.6563 |
| 4 | blocking | 2.2873 | 2.1818 | 2.3702 | +8.6% | 1.2073 | 3.8814 |
| Pooled | blocking | 2.3056 | 2.3176 | 2.2986 | -0.8% | 1.2266 | 3.8606 |

Relative to `de65c37`, the pooled P95 difference was −0.0007 ms for the
timed wait and −0.0190 ms for the blocking wait. An approximate paired
95% bootstrap interval was [−0.1232, +0.1013] ms for timed waits and
[−0.2092, +0.1906] ms for blocking waits. For each mode, we resampled
blocks of 30 successive launch rounds with replacement within each CPU,
keeping all three binaries together. We initialized Python's
`random.Random(811934)` separately for each mode. In each draw we called
`choices` first for CPU 3, then CPU 4, drawing 60 of the 60 nonoverlapping
blocks per CPU with replacement. We pooled the two CPUs for each of
2,000 draws and used the 50th and 1,950th ordered differences. The
intervals reflect variation on this host.

The timed method preserves the previous ten-second subprocess timeout.
On this Python version, when output pipes close just before a child exits,
a timed wait can sleep between polls. The blocking method uses the same
pipes and a single timeout for the batch. It removes that per-child polling
delay. Each case ran the timed batch first, followed by the blocking
batch. Machine load can change between batches, so the difference between
methods cannot be attributed solely to polling.

### Other launches

[Short scripts and large argument lists](performance/latency_scripts_2026-12-19.json),
[script files](performance/latency_files_2026-12-19.json) and [static builds](performance/latency_musl_2026-12-19.json)
ran on CPU 4. `short_script` assigns, doubles and checks an integer.
`arguments` checks the count of 8,192 positional arguments of 24 bytes.
The same file with 10,000 arithmetic statements and a final check was used
for `check_file` (`-n`) and `run_file`. File percentiles have fewer samples.

| Case | Wait | Trials | Old P50 | New P50 | Old P95 | New P95 | P95 change |
|---|---|---:|---:|---:|---:|---:|---:|
| `short_script` | timed | 300 | 1.2620 | 1.2335 | 2.5023 | 2.5265 | +1.0% |
| `short_script` | blocking | 300 | 1.2582 | 1.2270 | 2.2224 | 2.3666 | +6.5% |
| `arguments` | timed | 300 | 4.3148 | 4.2560 | 5.7739 | 6.3787 | +10.5% |
| `arguments` | blocking | 300 | 3.1716 | 3.1147 | 5.8327 | 6.4087 | +9.9% |
| `check_file` | timed | 60 | 8.3918 | 4.2243 | 11.5075 | 5.5494 | -51.8% |
| `check_file` | blocking | 60 | 8.0631 | 3.9482 | 13.3537 | 6.8237 | -48.9% |
| `run_file` | timed | 60 | 9.3742 | 6.3210 | 11.6851 | 9.0486 | -22.6% |
| `run_file` | blocking | 60 | 9.0730 | 6.2358 | 14.1095 | 12.4519 | -11.7% |
| `musl simple` | timed | 1200 | 0.7853 | 0.5903 | 2.0824 | 1.8608 | -10.6% |
| `musl simple` | blocking | 1200 | 0.7467 | 0.5581 | 1.1956 | 0.8818 | -26.2% |

The static musl build for the Linux installer’s default target reduced
simple launch P95
from 2.0824 to 1.8608 ms with the original timer and from 1.1956 to
0.8818 ms with a blocking wait. These are reductions of 10.6% and 26.2%.
The corresponding Bash 5.2.37 readings were 2.8834 and 2.2179 ms.

The GNU build reduced the median time to launch a simple command.
Its pooled P95 was essentially unchanged from `de65c37`. Against the
older `ed3867b` control, the new P95 was 0.0280 ms higher with the timed
wait and 0.0070 ms lower with the blocking wait. The earlier slowdown
was much smaller in this run. The data do not establish a consistent
GNU tail-latency improvement.

### Startup system calls

A [separate trace](performance/latency_traces_2026-12-19.json) set `PWD`
to the actual working directory. In five runs per build, `strace -qq`
reported 102 calls for the old GNU binary and 92 for the new one.
The static builds went from 66 to 41. The new builds avoided reading
`/etc/hostname`, probing `/dev/tty` and checking the same directory twice.
Timing runs did not use tracing or set `PWD`.

### Larger launch samples

The 300-sample run showed a higher P95 with 8,192 arguments. We ran an
independent 1,200 samples per mode on [CPU 3 for GNU](performance/latency_arguments_2026-12-19.json)
and [CPU 4 for musl](performance/latency_musl_args_2026-12-19.json).
All comparisons below use `de65c37` as the old build. The GNU results
changed direction across the two runs, so they do not establish a
repeatable increase or decrease for large argument lists.

| Build and case | Old timed P95 | New timed P95 | Old blocking P95 | New blocking P95 |
|---|---:|---:|---:|---:|
| GNU short script | 2.8330 | 2.7268 | 1.7354 | 1.6773 |
| GNU arguments | 6.4655 | 6.3159 | 5.3261 | 5.2538 |
| musl arguments | 5.8031 | 5.6096 | 4.5554 | 4.2760 |

We also used the original runner with the [exact GNU executable from the
previous report](performance/latency_historical_2026-12-19.json), checking
its SHA-256 digest before the test. CPU 4 ran 1,500 samples per executable
with a timed wait. Simple launch P95 was 1.5% higher than `d15dc2e` while
its median was 3.1% lower. With 8,192 arguments, P95 fell by 5.7%.

| Case | d15dc2e P50 | New P50 | Bash P50 | d15dc2e P95 | New P95 | Bash P95 |
|---|---:|---:|---:|---:|---:|---:|
| Simple | 1.4281 | 1.3844 | 1.4280 | 3.0998 | 3.1467 | 3.1372 |
| Arguments | 4.5159 | 4.4511 | 6.5629 | 8.4514 | 7.9680 | 11.9405 |

## What changed

- Builtins run without initializing the help and completion catalog.
  Each router uses one list for dispatch and discovery. The pipeline-only
  behavior of `ls` and `ps` stays intact.
- Noninteractive launches skip terminal probing and redundant environment
  copies. They query the kernel for the host name, falling back to
  `/etc/hostname`. This affects `\h` and `\H` when the names differ.
  Interactive prompts and inherited `HOSTNAME` keep their previous behavior.
- Script execution and syntax checks skip the interactive AST cache.
  The lexer retains one bit of context and the parser reuses literal tokens.
  The executor avoids formatting disabled traces and reuses variable storage.
- CSV readers borrow complete records and copy split records. Short rows
  use a byte loop. Long rows can count unselected separators in bulk.
- Small JSON summaries project up to four fields, reusing string buffers.
  Noncompact rows resume the general decoder at a record boundary. Streaming
  summaries verify names before reusing field positions.
- An ordered top-k window reuses its allocation until the order changes.
  It then returns to a stable heap. Pure integer comparisons avoid conversion.

## Scripts and pipelines

The [main run](performance/latency_pipelines_2026-12-19.json) used CPU 3. The
[repeat](performance/latency_repeat_2026-12-19.json) used CPU 4 and covered the first 20 workloads.
Each binary received one warmup and ten measured runs per case. Times
include GNU time. The first two numeric columns give median wall time on
CPU 3. Percentages show the change in time relative to the old build.
Memory is the median of peak RSS readings on CPU 3. A dash means the case
was only measured on CPU 3. Each run checked the exit status, stderr and
an independently computed output digest.

Inputs have 300,000 rows except for wide fixtures, which use 30,000 rows
with 1 KiB of padding. Arithmetic, function and assignment loops use 50,000
iterations. Function dispatch uses 20,000 calls plus one display call.

| Workload | Old ms | New ms | CPU 3 | CPU 4 | Old MiB | New MiB |
|---|---:|---:|---:|---:|---:|---:|
| `arithmetic_loop` | 39.21 | 27.62 | -29.5% | -29.2% | 6.77 | 6.52 |
| `function_loop` | 101.46 | 82.10 | -19.1% | -3.3% | 6.93 | 6.81 |
| `function_dispatch` | 48.36 | 39.69 | -17.9% | -14.3% | 7.24 | 6.76 |
| `assignment_loop` | 62.11 | 33.35 | -46.3% | -54.6% | 6.89 | 6.59 |
| `json_grouped_summary` | 66.63 | 50.99 | -23.5% | -28.2% | 15.78 | 15.26 |
| `grouped_summary` | 136.19 | 116.86 | -14.2% | -11.9% | 7.91 | 7.48 |
| `json_file_count` | 16.82 | 15.40 | -8.4% | -6.5% | 16.73 | 16.12 |
| `json_document_sum` | 18.78 | 18.70 | -0.4% | -10.3% | 16.71 | 16.33 |
| `json_filtered_sum` | 24.24 | 24.77 | +2.2% | -10.1% | 16.97 | 16.70 |
| `json_late_fallback` | 20.55 | 20.71 | +0.8% | -5.7% | 17.07 | 16.69 |
| `json_stream_wide` | 13.27 | 13.42 | +1.1% | -5.0% | 7.40 | 7.31 |
| `ndjson_filtered_sum` | 38.36 | 39.39 | +2.7% | +8.6% | 7.77 | 7.56 |
| `csv_count` | 19.07 | 13.38 | -29.9% | -27.6% | 7.08 | 6.81 |
| `csv_sum` | 25.95 | 22.71 | -12.5% | -12.8% | 7.24 | 7.19 |
| `csv_named_sum` | 25.72 | 21.32 | -17.1% | -14.8% | 7.14 | 7.06 |
| `csv_filtered_sum` | 27.88 | 27.24 | -2.3% | -2.6% | 7.53 | 7.42 |
| `csv_tail_count` | 20.42 | 13.38 | -34.5% | -31.5% | 6.94 | 6.77 |
| `csv_quoted_sum` | 37.88 | 33.34 | -12.0% | -9.7% | 7.18 | 7.14 |
| `csv_wide_sum` | 32.36 | 13.94 | -56.9% | -55.1% | 7.27 | 7.04 |
| `csv_wide_count` | 42.78 | 14.39 | -66.4% | -64.3% | 7.22 | 6.74 |
| `ndjson_top_five` | 130.60 | 120.99 | -7.4% | — | 7.91 | 7.67 |
| `projected_top_five` | 129.99 | 122.55 | -5.7% | — | 7.87 | 7.73 |
| `stable_top_five` | 49.29 | 46.65 | -5.4% | — | 7.71 | 7.63 |
| `full_sort` | 17.27 | 16.14 | -6.5% | — | 27.58 | 27.54 |
| `sort_shuffled_records` | 374.23 | 377.03 | +0.7% | — | 153.63 | 153.68 |

Across both runs, arithmetic loop time fell about 29%, grouped JSON
summary time fell 24–28% and wide CSV count time fell 64–66%.
Filtered NDJSON sums took 2.7–8.6% longer in this build. That result
prompted the [final NDJSON and startup retest](#final-ndjson-and-startup-retest).
Several JSON workloads changed direction across CPUs. Shuffled record
sorting was 0.7% slower in the single measurement series.

## Local tool comparisons

[Bash 5.2.37 and jq 1.7](performance/latency_bash_jq_2026-12-19.json) used CPU 4.
[Nushell 0.117.0](performance/latency_nu_2026-12-19.json) used CPUs 0–3. These runs used six samples
and one warmup per executable with a fixture size parameter of 100,000.
A ratio above one means Jsh had a lower median. The raw data records the
actual commands and input source. These results only apply to these
queries, tool versions and inputs. For example, Jsh can stop after a short
array prefix while Nu parses the complete document in the listed command.

| Tool | Workload | Tool ms | Jsh ms | Tool / Jsh |
|---|---|---:|---:|---:|
| bash | `arithmetic_loop` | 81.18 | 32.52 | 2.50× |
| bash | `function_loop` | 190.22 | 91.94 | 2.07× |
| bash | `function_dispatch` | 107.65 | 43.23 | 2.49× |
| jq | `json_filtered_sum` | 163.36 | 9.77 | 16.73× |
| jq | `ndjson_filtered_sum` | 134.25 | 14.94 | 8.99× |
| jq | `grouped_summary` | 1542.09 | 47.87 | 32.21× |
| jq | `json_document_sum` | 138.56 | 9.46 | 14.64× |
| jq | `ndjson_top_five` | 406.35 | 45.21 | 8.99× |
| nu | `each_sum` | 473.26 | 21.69 | 21.82× |
| nu | `parallel_sum` | 965.88 | 22.09 | 43.72× |
| nu | `parallel_prefix` | 52.01 | 2.61 | 19.96× |
| nu | `unique_prefix` | 107.06 | 2.77 | 38.64× |
| nu | `stable_top_five` | 189.58 | 17.41 | 10.89× |
| nu | `full_sort` | 22.93 | 7.14 | 3.21× |
| nu | `regex_replace` | 29.57 | 10.10 | 2.93× |
| nu | `ndjson_filtered_sum` | 238.18 | 15.32 | 15.55× |
| nu | `json_filtered_sum` | 329.06 | 10.45 | 31.49× |
| nu | `csv_filtered_sum` | 181.33 | 11.82 | 15.35× |
| nu | `ndjson_top_five` | 157.62 | 47.16 | 3.34× |
| nu | `ndjson_to_csv` | 205.59 | 57.03 | 3.60× |
| nu | `json_document_sum` | 205.65 | 7.34 | 28.02× |
| nu | `json_array_prefix` | 157.73 | 3.00 | 52.55× |
| nu | `csv_sum` | 66.18 | 9.72 | 6.81× |
| nu | `csv_file_sum` | 58.74 | 8.15 | 7.21× |
| nu | `grouped_summary` | 146.17 | 39.75 | 3.68× |

## Correctness and memory

- The all-feature test run passed 2,235 tests with 8 ignored. With default
  features disabled, 2,124 passed with 4 ignored. Rustfmt, Clippy for both
  configurations and rustdoc passed with warnings denied where applicable.
- The two Linux builds each passed 34,752 list splitting comparisons, 26
  Bash gate cases, 3,500 randomized pipeline checks, 16,500 group means
  and 350 mixed averages and medians.
- A separate Bash corpus matched 1,195 of 1,197 probes. Jsh keeps its typed
  `let` and JSON object syntax.
- GNU output, diagnostics and exit codes matched the baseline in 1,100
  syntax checks, 360 scripts, 750 CSV comparisons and 1,408 ordering and
  summary comparisons. The positional parameter fix has separate tests.

Both builds completed 1,100,000 rows per input format under a 96 MiB
address-space limit. These are single-run peak RSS readings for filtered
sums. Stream filters select `n > 366666` and the compact document uses
`n >= 0` within the document size limit.

| Input | GNU KiB | musl KiB |
|---|---:|---:|
| Strict NDJSON | 7,852 | 6,980 |
| Streaming JSON | 8,060 | 6,712 |
| CSV | 7,504 | 5,444 |
| JSON document | 27,312 | 26,748 |

## Final NDJSON and startup retest

[The final change](https://github.com/beamiter/jsh/commit/cefdc1d2e515854dfe40fcc76cf224e22fa128dc)
uses the compact JSON scanner to validate complete ASCII records while
reading projected fields. A record that fails the scan or has a suffix
still goes through the full UTF-8 and JSON checks. We compared this build
with `de65c37` on 300,000 rows per query, with one warmup and 16 measured
runs per executable. Streaming JSON serves as a control.

| CPU | Workload | Old median ms | Final median ms | Change |
|---|---|---:|---:|---:|
| [3](performance/latency_final_ndjson_3_2026-12-19.json) | `ndjson_filtered_sum` | 36.71 | 36.45 | -0.7% |
| [3](performance/latency_final_ndjson_3_2026-12-19.json) | `ndjson_stream_sum` | 28.00 | 24.86 | -11.2% |
| [3](performance/latency_final_ndjson_3_2026-12-19.json) | `ndjson_file_count` | 24.96 | 25.51 | +2.2% |
| [3](performance/latency_final_ndjson_3_2026-12-19.json) | `json_stream_filtered_sum` | 40.27 | 41.85 | +3.9% |
| [4](performance/latency_final_ndjson_4_2026-12-19.json) | `ndjson_filtered_sum` | 35.38 | 36.10 | +2.0% |
| [4](performance/latency_final_ndjson_4_2026-12-19.json) | `ndjson_stream_sum` | 28.00 | 25.43 | -9.2% |
| [4](performance/latency_final_ndjson_4_2026-12-19.json) | `ndjson_file_count` | 26.13 | 26.00 | -0.5% |
| [4](performance/latency_final_ndjson_4_2026-12-19.json) | `json_stream_filtered_sum` | 39.30 | 41.60 | +5.9% |

NDJSON sum time fell 9.2–11.2%. Filtered NDJSON sums and counts each
changed direction across CPUs. The filtered streaming JSON control took
3.9–5.9% longer than on `de65c37`. This comparison includes all changes
since the baseline and does not isolate the cause of that slowdown.

We repeated simple launches in both wait modes on both CPUs. Each CPU
ran 1,800 samples per GNU binary and 1,200 per musl binary in each mode.
Pooled rows combine individual samples from the two CPUs. All times are
milliseconds. The linked files include the extra `ed3867b` control for GNU
and Bash for musl.

| Build | CPU | Wait | Old P50 | Final P50 | Old P95 | Final P95 | P95 change | Final P99 |
|---|---|---|---:|---:|---:|---:|---:|---:|
| GNU | [3](performance/latency_final_gnu_3_2026-12-19.json) | timed | 1.3115 | 1.2925 | 2.6763 | 2.6464 | -1.1% | 3.5449 |
| GNU | [4](performance/latency_final_gnu_2026-12-19.json) | timed | 1.2041 | 1.1994 | 2.9276 | 2.9407 | +0.4% | 5.1160 |
| GNU | Pooled | timed | 1.2573 | 1.2458 | 2.7718 | 2.7285 | -1.6% | 4.1220 |
| GNU | [3](performance/latency_final_gnu_3_2026-12-19.json) | blocking | 1.1980 | 1.1795 | 1.5986 | 1.6032 | +0.3% | 3.2116 |
| GNU | [4](performance/latency_final_gnu_2026-12-19.json) | blocking | 1.1842 | 1.1627 | 2.2086 | 2.1851 | -1.1% | 3.3063 |
| GNU | Pooled | blocking | 1.1911 | 1.1713 | 1.8771 | 1.8246 | -2.8% | 3.2634 |
| musl | [3](performance/latency_final_musl_3_2026-12-19.json) | timed | 0.6845 | 0.5210 | 1.9489 | 1.7369 | -10.9% | 2.5535 |
| musl | [4](performance/latency_final_musl_2026-12-19.json) | timed | 0.6760 | 0.5123 | 2.0076 | 1.7683 | -11.9% | 2.6036 |
| musl | Pooled | timed | 0.6807 | 0.5176 | 1.9703 | 1.7507 | -11.1% | 2.6036 |
| musl | [3](performance/latency_final_musl_3_2026-12-19.json) | blocking | 0.6428 | 0.4832 | 0.9819 | 0.7473 | -23.9% | 1.0824 |
| musl | [4](performance/latency_final_musl_2026-12-19.json) | blocking | 0.6277 | 0.4738 | 0.9526 | 0.7328 | -23.1% | 1.3479 |
| musl | Pooled | blocking | 0.6352 | 0.4782 | 0.9618 | 0.7459 | -22.4% | 1.2880 |

The static build reduced simple launch P95 on both CPUs with both
methods. GNU results varied by CPU. The pooled GNU P95 also fell below
the older `ed3867b` control, which measured 2.7494 ms with timed waits
and 1.9214 ms with blocking waits. The GNU intervals below include zero,
so the size and direction of the GNU effect remain uncertain.

The table gives approximate 95% intervals for the change in pooled P95
using the paired block procedure above. Each draw used 60 blocks per CPU
for GNU and 40 per CPU for musl. Each sample includes a new process launch.

| Build | Wait | Final minus de65c37 (ms) | 95% interval (ms) |
|---|---|---:|---:|
| GNU | timed | −0.0433 | [−0.1557, +0.0557] |
| GNU | blocking | −0.0525 | [−0.1463, +0.0910] |
| musl | timed | −0.2196 | [−0.3261, −0.1542] |
| musl | blocking | −0.2159 | [−0.3718, −0.1794] |

The final build passed 2,236 tests with all features (8 ignored)
and 2,125 without default features (4 ignored). The Bash corpus
matched 1,195 of 1,197 probes. Both targets passed the list splitting,
Bash gate, randomized pipeline, precision and 96 MiB checks again.
The new regression test covers files and standard input, CRLF, invalid
UTF-8, malformed suffixes, escaped duplicate names, Unicode, nested fields
and a final record without a newline. Each target also matched the
old GNU binary on 160 additional NDJSON commands, comparing output,
diagnostics and exit status.

## Reproduce

Build the GNU binaries for the revisions below in separate checkouts using
`cargo build --locked --release --all-features`. For musl add
`--target x86_64-unknown-linux-musl`. Set the paths below and run from
the `934c7d7` checkout on Linux, adjusting CPU IDs for the host. The pipeline
runner uses GNU time and honors `GNU_TIME`. Install Bash, jq and Nu on
`PATH` for the reference runs.

```sh
pre=../ed3867b/target/release/jsh
historical=../d15dc2e/target/release/jsh
old=../de65c37/target/release/jsh
new=target/release/jsh
old_static=../de65c37/target/x86_64-unknown-linux-musl/release/jsh
new_static=target/x86_64-unknown-linux-musl/release/jsh

for cpu in 3 4; do
  taskset -c "$cpu" python3 scripts/bench_startup.py --binary pre "$pre" --binary old "$old" \
    --binary candidate "$new" --samples 1800 --case simple --output "simple-$cpu.json"
done
taskset -c 4 python3 scripts/bench_startup.py --binary old "$old" --binary candidate "$new" \
  --samples 300 --case short_script --case arguments --output "scripts.json"

taskset -c 4 python3 scripts/bench_startup.py --binary old "$old" --binary candidate "$new" \
  --samples 60 --case check_file --case run_file --output "files.json"

taskset -c 4 python3 scripts/bench_startup.py --binary old "$old_static" --binary candidate \
  "$new_static" --binary bash /usr/bin/bash --samples 1200 --case simple --output \
  "musl.json"

taskset -c 3 python3 scripts/bench_value_pipelines.py --candidate "$new" --baseline "$old" \
  --baseline-ref de65c374a83eb13798c4f4845e6e3db96f764815 --samples 10 --warmups 1 --rows \
  300000 --case arithmetic_loop --case function_loop --case function_dispatch --case \
  assignment_loop --case json_grouped_summary --case grouped_summary --case json_file_count \
  --case json_document_sum --case json_filtered_sum --case json_late_fallback --case \
  json_stream_wide --case ndjson_filtered_sum --case csv_count --case csv_sum --case \
  csv_named_sum --case csv_filtered_sum --case csv_tail_count --case csv_quoted_sum --case \
  csv_wide_sum --case csv_wide_count --case ndjson_top_five --case projected_top_five --case \
  stable_top_five --case full_sort --case sort_shuffled_records --output "pipelines.json"

taskset -c 4 python3 scripts/bench_value_pipelines.py --candidate "$new" --baseline "$old" \
  --baseline-ref de65c374a83eb13798c4f4845e6e3db96f764815 --samples 10 --warmups 1 --rows \
  300000 --case arithmetic_loop --case function_loop --case function_dispatch --case \
  assignment_loop --case json_grouped_summary --case grouped_summary --case json_file_count \
  --case json_document_sum --case json_filtered_sum --case json_late_fallback --case \
  json_stream_wide --case ndjson_filtered_sum --case csv_count --case csv_sum --case \
  csv_named_sum --case csv_filtered_sum --case csv_tail_count --case csv_quoted_sum --case \
  csv_wide_sum --case csv_wide_count --output "repeat.json"

taskset -c 4 python3 scripts/bench_value_pipelines.py --candidate "$new" --baseline "$old" \
  --baseline-ref de65c374a83eb13798c4f4845e6e3db96f764815 --references --samples 6 --warmups \
  1 --rows 100000 --case arithmetic_loop --case function_loop --case function_dispatch \
  --case json_filtered_sum --case ndjson_filtered_sum --case grouped_summary --case \
  json_document_sum --case ndjson_top_five --output "bash-jq.json"

taskset -c 0-3 python3 scripts/bench_value_pipelines.py --candidate "$new" --nushell \
  --samples 6 --warmups 1 --rows 100000 --output "nu.json"

taskset -c 4 python3 scripts/bench_value_pipelines.py --candidate "$new" --baseline \
  "$historical" --baseline-ref d15dc2e7a1e3487b22de7dfb52ed7f95b4decf95 --references \
  --samples 6 --warmups 1 --rows 100000 --case startup --startup-samples 1500 --startup-args \
  8192 --output "historical.json"

taskset -c 3 python3 scripts/bench_startup.py --binary old "$old" --binary candidate "$new" \
  --case short_script --case arguments --samples 1200 --output "arguments.json"

taskset -c 4 python3 scripts/bench_startup.py --binary old "$old_static" --binary candidate \
  "$new_static" --case arguments --samples 1200 --output "musl-args.json"

python3 scripts/check_value_pipelines.py --jsh "$new" --precision --large
python3 scripts/check_list_splitting.py --jsh "$new"
python3 scripts/bash_compat_gate.py --jsh "$new"
```

For the final comparison, keep the same working directory and the old
binary paths above. Build both targets at `cefdc1d` in another checkout.

```sh
final=../cefdc1d/target/release/jsh
final_static=../cefdc1d/target/x86_64-unknown-linux-musl/release/jsh
for cpu in 3 4; do
  taskset -c "$cpu" python3 scripts/bench_value_pipelines.py --candidate "$final" \
    --baseline "$old" --baseline-ref de65c374a83eb13798c4f4845e6e3db96f764815 \
    --samples 16 --warmups 1 --rows 300000 --case ndjson_filtered_sum \
    --case ndjson_stream_sum --case ndjson_file_count --case json_stream_filtered_sum \
    --output "ndjson-$cpu.json"
done
for cpu in 4 3; do
  taskset -c "$cpu" python3 scripts/bench_startup.py --binary pre "$pre" \
    --binary old "$old" --binary candidate "$final" --case simple --samples 1800 \
    --output "final-gnu-$cpu.json"
  taskset -c "$cpu" python3 scripts/bench_startup.py --binary old "$old_static" \
    --binary candidate "$final_static" --binary bash /usr/bin/bash --case simple \
    --samples 1200 --output "final-musl-$cpu.json"
done
```
