# Scalability benchmarking — the runbook for #22 and #237

> How to produce the numbers that decide **#22** (Phase B: redb/SQLite demand-loading),
> and what to hand back for evaluation. They also decided **#237** (reading the rkyv cache
> in place), which is [done](#the-cache-read-in-place-2026-12-22-237). #237 absorbed
> **#155**, so older notes, code comments and `collect` output that say #155 mean the same
> work.
> Runs fully **offline**.

## What each issue needs from a run

Neither issue can be settled by latency alone. #22's premise is a design *too large to
materialize*; #237's payoff was *not making the owned copy*. Both are memory questions,
so every scenario reports **peak RSS** next to wall time, and the memory that is the
process's **own**: the rest is mapped files, which the system can drop and read again.

| Issue | The question | The numbers that answer it |
| --- | --- | --- |
| **#22** | Does the eager, fully-resident load path survive 1M nodes — and if not, is the fix a storage swap or an algorithmic one? | `from_slice`/`cache_hit` wall + **peak RSS** at 100K and 1M; scripted-navigation working set; `cone()` under the high-fan-out clock; matcher wall + RSS vs signal count; cache build time (the Phase-A analogue of "DB build time") |
| **#237** (done) | Is skipping `rkyv::deserialize` worth an `effort: large`? | The split of a warm load into `access_unchecked` → `access_checked` → `cache_hit`: what validation costs, and what the rest does |

ADR 0003 (`docs/decisions/0003-storage-backend-for-parse-scalability.md`) allows a
**third outcome** for #22 — streaming / level-of-detail / fan-out caps instead of a
storage swap. The navigation and `cone()` rows are what make that case if it holds.

## Prerequisites (isolated machine)

- Rust toolchain per `rust-toolchain.toml`; every command below passes
  `--offline`, so nothing is fetched — but the crates (incl. `criterion`) must already
  be in the local cargo registry cache. If `cargo build --offline -p scale-bench` fails,
  the cache is incomplete and the run cannot proceed.
- **~2–3 GB of free RAM** for the optional 1M basis (the measured peak was 1,549 MB, in the
  `prepare` step, before #336 took about the size of the JSON off it). It runs last on purpose.
- Close other heavy applications: peak-RSS and latency numbers are both sensitive to
  background load, and the report records free RAM at start so the reading can be judged.

## One command

```bash
cd core
cargo build --release -p scale-bench --offline
./target/release/collect                        # golden + 665 + 100K
```

Writes `core/target/scale-bench/metrics-<timestamp>.md` and prints the path. That file
is the deliverable — paste its contents back for evaluation.

Full run, including the 1M point and a real-design basis — either from a designlist,
which elaborates it for you (#255), or from a model you already have:

```bash
./target/release/collect --full --filelist design.f --top soc_top --include rtl/inc
./target/release/collect --full --model target/scale-bench/cvt-hierarchy.json
```

Useful flags: `--skip-criterion` (memory axes only, minutes instead of tens of minutes),
`--skip-report`, `--out <path>`, `--bases "golden 665"` to limit the matrix,
`--model-out <path>` to keep the elaborated JSON somewhere durable, and `--online` to
drop `--offline` from the cargo invocations (what CI uses, since a cold registry cache
makes `--offline` fail).

`collect` drives all three layers — the scenario matrix, then criterion, then the
single-shot report bin — into one paste-ready file. The *matrix* itself lives in
`scale_bench::collect`, not in the bin, because a **packaged app** (issue #240 tier 1) has
no PowerShell, no bash and no working `python3` yet must run the same matrix; `collect`
adds only the two layers that inherently need a toolchain. Three properties follow:

- **`golden` is embedded** in the binary rather than resolved through
  `CARGO_MANIFEST_DIR`, so it survives a build whose source tree is gone. It is the only
  basis measured against byte-identical input on every machine, which is what makes it the
  cross-run anchor §Findings compares against.
- **The Criterion section is a table** — `| bench | mean ms | median ms | std dev ms |`,
  parsed from `target/criterion/**/new/estimates.json` and filtered by modification time
  so a stale estimate cannot leak in. That directory keeps prior runs around, and a stale
  estimate silently mixed into the table would be worse than a missing row.
- **The criterion layer deselects the `collect` feature** — `cargo bench -p scale-bench
  --benches --no-default-features --features synth,golden`. Cargo builds a crate's *bin*
  targets for the bench profile too, so a bare `cargo bench` tries to relink `collect.exe`,
  which is the process running right now; Windows refuses to replace a locked executable
  and the layer dies with `failed to remove file collect.exe (os error 5)`. `--benches`
  does **not** help — bins are built regardless of target selection — and the `collect`
  bin's `required-features = ["collect"]` is the only thing that excludes it. Which
  benchmarks execute is unchanged.

**In CI:** the nightly `scale-bench` job builds `collect` and runs it with `--online`,
uploading the result as the `scale-bench-metrics` artifact. It is `continue-on-error`, so
benchmark noise never fails the nightly.

> **History (#246).** Until 2026-07 this matrix also existed as
> `core/scripts/scale-bench-collect.{ps1,sh}` plus `scale_bench_tables.py`. Two
> implementations of one matrix had already drifted — different failure-row fields, two
> different Criterion sections, one re-serializing the raw records and one not, CRLF+BOM
> versus LF — so the shell collectors were retired in favour of the single Rust one, whose
> output format is asserted by `core/crates/scale-bench/tests/collect.rs`. A metrics file
> produced before that change has a log-fence Criterion section and no `build` row.

Also new: a `build` row (`version @ SVX_BUILD_REV`) in the environment table. On the target
machine `rustc`, `cargo` and `git` are all absent, so it is the only provenance a metrics
file from there would otherwise carry. `app.yml` sets `SVX_BUILD_REV` from `github.sha`;
`scale-bench`'s `build.rs` declares it `rerun-if-env-changed`, because `option_env!` is read
at *compile* time and CI restores a cached `target/` — without that a rebuilt bundle would
claim the revision it was **not** built from, which is worse than the honest fallback. The
`Generated` line is UTC and names the collector.

### The packaged app's `--bench` (#240 tier 1)

On the isolated machine there is no `collect` binary, no `cargo`, and no second executable
of any kind — so the app binary *is* the collector:

```bash
hdl-schemview --bench                                   # the default matrix
hdl-schemview --bench -bases "golden 665" -out m.md
hdl-schemview --bench --full -model <hierarchy.json>
hdl-schemview --bench --full -f design.f -top soc_top -I rtl/inc
```

Long flags take one dash (EDA style) or two, interchangeably. Same matrix, same `render`,
same file. Three things differ from `collect`, all inherent:

- **The output goes to the invocation directory** as `metrics-<stamp>.md` (there is no
  `target/` to default into). `-out` overrides, resolved against that same directory.
- **The criterion and report layers are absent** — criterion needs `cargo bench` and a
  toolchain, the report bin is a second executable a bundle does not carry. Both sections
  say so instead of being silently empty, and `collect::packaged_notes` is the single place
  that pairing is decided. The file therefore always carries the ADR 0009 banner:
  *Single-shot run — no criterion layer.* Latency figures are order-of-magnitude; the
  memory axes are unaffected.
- **Each scenario runs as a child of the app re-exec'ing itself** with the hidden
  `--bench-scenario` flag, since peak RSS is only attributable to a process that did exactly
  one thing. The parent marks its children with `SVX_BENCH_CHILD`, so if a platform ever
  strips the flag from the re-exec (an AppImage `AppRun` wrapper rewriting argv is the
  realistic way) the child exits 3 with an explanation rather than opening a window per row.

A build made with `--no-default-features` carries no benchmark code at all — 2.1 MB smaller,
since the `golden` fixture is embedded — and `--bench` then refuses with
*this build was compiled without the benchmark feature*, exit 2.

## The real-design basis (realism anchor)

The synthetic generator owns the 1M point and axis isolation; a real elaborated design
owns realistic adjacency. Write a filelist, then hand it to either entry point (#255):

```bash
# filelist — packages first, then the rest, absolute Windows-style paths
cd <path-to>/claude_verilog_test
{ find rtl -name "*_pkg.sv" | sort; find rtl -name "*.sv" ! -name "*_pkg.sv" | sort; } \
  | sed "s|^|$PWD/|" > <repo>/core/target/scale-bench/cvt.f

# elaborate + measure in one step
./target/release/collect --filelist <repo>/core/target/scale-bench/cvt.f --top soc_top
hdl-schemview --bench -f <repo>/core/target/scale-bench/cvt.f -top soc_top
```

The elaboration goes through the **same argv builder** as the app's own designlist load
(`svxprobe_gui::harness_command`), so `--gate-level --name-refs` cannot be forgotten —
without them you would benchmark a smaller document than the tool actually produces, and
the numbers would still look valid. That is the whole reason this is a flag rather than a
runbook step.

The model lands in a temp scratch dir, and its path is **printed twice** — once when
elaboration starts, once in the closing summary — so a second run can skip elaboration
with `--model <that path>`. `--model-out <path>` keeps it somewhere durable instead;
prefer that if `TEMP` is swept between sessions or is on a small volume.

`design element does not have a time scale defined` warnings are non-fatal — the harness
still elaborates. A `--top` that names no module *is* fatal: the harness exits nonzero
without writing anything, so the run stops before the matrix rather than measuring a blank
model.

**Cross-check the result.** The metrics file's `| elaborated from |` row carries the node
count the harness itself reported; it must equal the `real` row's `nodes` column. A
mismatch means the matrix picked up a different file. This also catches a *partial* model
— a missing include dir elaborates most of a design, exits 0, and otherwise reports
entirely plausible numbers.

**Elaborating separately** is still supported, and is the only route for the bare `report`
and `scenario` binaries, which read `SCALE_BENCH_MODEL` and have no filelist flag:

```bash
<repo>/elaborate/.venv/Scripts/svxprobe-elaborate.exe \
  --top soc_top -f <repo>/core/target/scale-bench/cvt.f \
  --gate-level --name-refs -o <repo>/core/target/scale-bench/cvt-hierarchy.json
```

Then pass the JSON via `-model` / `--model`. Both flags are required by hand here — that
is exactly the drift `--filelist` removes.

### Doing this on an isolated machine

Both prerequisites are *network-dependent to create* and *offline to use*, so prepare
them while the machine still has a network, then verify before disconnecting:

1. **Warm the cargo registry cache** — `cd core && cargo fetch`, then prove it:
   `cargo build --release -p scale-bench --offline`. If that succeeds, the whole
   benchmark runs offline. (`cargo vendor` is the stricter alternative if the cache may
   be pruned.)
2. **Create the Python venv** — `cd elaborate && uv sync`. Elaboration itself is fully
   offline afterwards; point `SVXPROBE_ELABORATE` at
   `elaborate/.venv/Scripts/svxprobe-elaborate.exe` (or `.venv/bin/svxprobe-elaborate`)
   rather than using `uv run`, so uv never tries to re-resolve. Both entry points honour
   that variable, so the harness needs no place on `PATH`.

Then, on the isolated machine:

3. **Copy the design in** — the RTL tree only. Nothing else is fetched.
4. **Write a filelist and run the collector** with `--filelist <design.f> --top <name>`
   (`-f`/`-top` for the packaged `--bench`). Elaboration and measurement are one step,
   and the `--gate-level --name-refs` flags come from the app's own argv builder, so
   they cannot be forgotten.
5. **Budget disk.** The model is copied into a temp dir before measurement, so your design
   directory never grows a `.schemview_data/` cache — but that copy is on top of the
   elaborated JSON itself, so allow roughly 2× the JSON size plus ~0.4× for the rkyv
   archive. `--model-out <path>` puts the original on a volume you choose. (With a
   pre-elaborated `--model` the original is already yours, so it is 1× + ~0.4×.)
6. **Sanity-check the row**: the `| elaborated from |` node count must equal the `real`
   basis's `nodes` column. A mismatch means the collector picked up a different file, or
   the design only partly elaborated.

If elaboration fails on the design (unsupported constructs, missing include dirs), the
synthetic and `golden` bases still run — report which bases completed rather than
dropping the run.

## What the run actually does

Three layers, because no single tool covers all the axes:

1. **Scenarios** — `scale-bench --bin scenario`, **one measured operation per process**,
   which is the only way peak RSS is attributable. Bases: `golden` (committed
   picorv32 fixture), `665`/`100K`/`1M` (uniform synthetic), `realistic` (synthetic
   `--gate-level --name-refs` SoC with dense crossbar, 5K-gate leaf, and 256× reused
   `GenBlock` tile array), `real`, and standalone `wave`. Modes:

   | mode | measures |
   | --- | --- |
   | `prepare` | materializes the model JSON into a scratch dir and times `build_cache` — the one-time cost any Phase-B store must beat. Run first; the others need it. |
   | `from_slice` | what a designlist load does with the harness's output: JSON parse + referential-integrity validation + archive in memory + index build |
   | `cache_hit` | warm path (#21): mmap + validating access + index build |
   | `access_checked` | mmap + bytecheck validation only — no indices |
   | `access_unchecked` | same without validation, to price validation separately |
   | `nav` | load, then walk 32 scopes × 3 iterations (`scope_graph`/`expand`/`nodes_at_path`/`nodes_at_source`) plus one high-fan-out cone on the hottest net — measured **twice**, as the uncapped legacy `cone()` (`cone_ms`/`cone_nodes`, ADR 0003's baseline) and as #244's capped `cone_with()` (`cone_with_ms`/`cone_with_nodes`/`cone_with_truncated`), so the fan-out cliff and the level-of-detail answer to it sit on one row; reports the latency spread **and** the sustained working set |
   | `match` | matcher wall + RSS at 1K / 10K / 100K signals, with the DUT anchor given (`matcher/run_match_auto_anchor` in criterion covers the detection) |
   | `scope_dense` | (#419) `scope_graph_with` (`ProcessLevel` and `GateLevel`) + JSON IPC payload size on the densest structural scope and densest gate-level leaf, plus a `GateLevel` `cone_with` trace |
   | `source_open` | (#419) `Design::name_refs_in_file`, `nodes_at_source`, and `CrossProbe::from_source` (including `alternatives` count) on the most-reused `(file, def_range)` span |
   | `wave_load` | (#419) standalone `LoadedWave::open`, `signal_values`, JSON serialization size/time, and per-process RSS on a deterministic `--toggles N` (default 1M) VCD (or `SCALE_BENCH_TRACE`) |

   The model JSON is **copied into a temp dir** before loading, so `from_path`'s
   `.schemview_data/` cache never appears beside a committed fixture or your own design.

2. **Criterion** — `cargo bench -p scale-bench`, the statistical source of truth for
   latency at 665/100K (`load`/`query`/`matcher` groups). `matcher/run_match` is given the
   DUT anchor; `matcher/run_match_auto_anchor` detects it, as the app does. The collector
   runs criterion with `--sample-size 20 --measurement-time 3` to keep it to minutes, and only harvests
   estimates written by *that* run, so a stale result can't leak into the report.
   **The collector never runs 1M through criterion** — statistical sampling of a 4-second
   load would dominate the run time, and the scenario layer already owns that point. The
   benches themselves *can* do 1M via `SCALE_BENCH_FULL=1` (see below) for a hand-run
   investigation; the collector simply does not set it.

3. **Report bin** — the existing single-shot markdown snapshot
   (`cargo run -p scale-bench --release --bin report`).

## Running pieces by hand

```bash
cd core
cargo build --release -p scale-bench --offline

# a single scenario (JSON on stdout, progress on stderr)
./target/release/scenario --basis 100K --mode prepare
./target/release/scenario --basis 100K --mode cache_hit
# nav defaults are --nav-scopes 32 --nav-iters 3 (what the collector uses); pass
# your own only when investigating, or the row won't compare to a collected one:
./target/release/scenario --basis 100K --mode nav --nav-scopes 64 --nav-iters 5
./target/release/scenario --basis 100K --mode match --signals 100000
SCALE_BENCH_MODEL=<model.json> ./target/release/scenario --basis real --mode from_slice

# criterion
cargo bench -p scale-bench --offline                   # 665 + 100K
SCALE_BENCH_FULL=1 cargo bench -p scale-bench          # adds 1M (slow)
cargo bench -p scale-bench -- load/cache_hit           # filter

# single-shot report
cargo run -p scale-bench --release --bin report [-- --full]

# the same scenario through the packaged app's hidden child flag (#240) — the app
# binary re-execs itself this way because a bundle carries no second executable
hdl-schemview --bench-scenario --basis golden --mode cache_hit

# pre-build the #21 rkyv load cache for a model (what `prepare` times internally)
cargo run --bin svxprobe -- cache <model.json>
```

Peak/end RSS and own memory come from `core/crates/scale-bench/src/mem.rs`, which is **dependency-free by
design** — a hand-declared `K32GetProcessMemoryInfo` on Windows, `/proc/self/status` on Linux,
plus `GlobalMemoryStatusEx` / `/proc/meminfo` for the machine RAM the environment table
reports (#240). The benchmark has to build `--offline` from the existing lockfile, so it
cannot pull in a memory-stats crate to get any of this.

The scenario logic itself lives in `scale_bench::scenario` rather than in the bin, so the
same code backs three entry points — the `scenario` binary, the `collect` driver, and the
packaged app's `--bench-scenario` arm. `cargo check -p scale-bench --no-default-features`
(a PR gate) builds it without the synthetic generator, the embedded fixture or the
collector, which is the shape a lean packaged build can ask for.

## Reading the results

- **A failure is a result.** If the 1M basis is killed by the OS, the collector records
  the row with its exit code and carries on. "1M does not fit in 16 GB" is exactly the
  datapoint #22 is gated on.
- **`cache_hit − access_checked` is the index build.** It was also the deserialize until
  #237. Criterion's `load/index_build` starts from an owned `Document`, so it includes
  archiving that.
- **Read own memory, not only RSS.** After a warm load most of the resident set is the
  mapped cache.
- **Synthetic ≠ real for query cost.** The generator is uniform by construction, so its
  per-scope `scope_graph`/`expand` cost is far lower than a real design's at comparable
  node counts. Compare like with like: use the synthetic bases for *scaling shape*
  across sizes, and `golden`/`real` for *absolute* query latency.
- **Noise.** Wall times on a desktop under load vary by tens of percent. The criterion
  layer exists for that reason; treat single-shot scenario times as order-of-magnitude
  and read the RSS numbers as the sharper signal.

## Findings — first full run (2026-07-26)

Intel i7-9700KF, 8 threads, 15.9 GB RAM, rustc 1.96.1, bases `golden 665 100K real 1M`.
Source: `metrics-20260726-105448.md`. Numbers below are single-shot scenario measurements
unless marked criterion; treat wall times as order-of-magnitude and RSS as the sharper signal.

### The load path holds at 1M

| basis | nodes | cold `from_slice` | warm `cache_hit` | cold peak RSS | warm peak RSS |
|---|--:|--:|--:|--:|--:|
| golden | 2,079 | 11.6 ms | 3.7 ms | 9.1 MB | 9.9 MB |
| real | 7,203 | 44.6 ms | 13.4 ms | 20.1 MB | 22.8 MB |
| 100K | 100,001 | 570 ms | 150 ms | 122 MB | 153 MB |
| 1M | 1,000,001 | 4,123 ms | 1,414 ms | 1,129 MB | 1,432 MB |

**Nothing OOMs.** A 1M-node design materializes fully in ~1.1 GB. This is the headline result
for **#22**: its premise is a design *too large to materialize*, and 1M does not meet it on a
16 GB desktop. The rkyv cache (#21) is worth **3.8×** at 100K and 2.9× at 1M.

### Where warm-load time goes (#237)

This is the run that #237 was decided on, before the cache was read in place. What came of
it is [below](#the-cache-read-in-place-2026-12-22-237).

| basis | `access_unchecked` | `access_checked` | `cache_hit` | ⇒ validate | ⇒ deserialize + index |
|---|--:|--:|--:|--:|--:|
| 100K | 0.28 ms | 20.1 ms | 150 ms | 19.8 ms | 130 ms |
| 1M | 0.29 ms | 294 ms | 1,414 ms | 294 ms | 1,120 ms |

A true zero-copy read-back removes **deserialize** but keeps **validation** and keeps
**index building**. Criterion splits the remainder further: at 100K, `load/index_build` is
76.8 ms of a 175 ms `load/cache_hit` — i.e. roughly *half* the post-validation cost is index
construction that zero-copy does not touch. RSS is the stronger argument: 380 MB archive-only
vs 1,432 MB owned at 1M. A checksum in
place of bytecheck was measured and does not help ([ADR 0011](decisions/0011-rkyv-cache-validation-policy.md)),
so validation is a fixed cost here. **Verdict: the win is real but partial**; #237 should be scoped
against `deserialize` alone, not against the full 1.4 s.

### Query cost tracks edge density, not node count

| basis | nodes | `scope_graph` p50 / p95 | `expand` p50 | `cone()` | cone nodes |
|---|--:|--:|--:|--:|--:|
| 665 | 666 | 6.1 / 18.4 µs | 5.9 µs | 0.3 ms | 125 |
| 100K | 100,001 | 6.5 / 47.1 µs | 5.8 µs | 26.8 ms | 10,000 |
| 1M | 1,000,001 | 7.2 / 53.8 µs | 5.6 µs | **190.8 ms** | 59,049 |
| real | 7,203 | **202.7 / 1,472 µs** | 185.4 µs | 0.04 ms | 1 |
| golden | 2,079 | **928.3 / 1,462.8 µs** | 814.9 µs | 0.05 ms | 1 |

Two things to read here:

1. **`scope_graph` does not scale with node count** — it is flat from 665 to 1M. An earlier
   roadmap claim that the full-edge scan blew up ~300× by 100K predated the scope-graph
   optimization and was stale; it would have sent the #22 decision after the wrong bottleneck.
2. **Real designs cost far more per scope than synthetic ones of any size.** The 7.2K real
   design is ~28× the 100K synthetic at 1/140th the nodes, and the 2,079-node golden is higher
   still. The generator is uniform by construction; real adjacency is not. **Never quote a
   synthetic absolute latency as a user-facing one** — use synthetic for scaling *shape* and
   `golden`/`real` for absolute numbers.

**`cone()` is the one interactive miss.** 190.8 ms on a 59K-load clock is the only operation
in the matrix that misses the sub-second-and-comfortable bar, and it is a *fan-out traversal*
cost — no storage backend makes a 59K-node cone cheap. This is the concrete target for the
level-of-detail work, and it is exactly ADR 0003's "third outcome".

### The level-of-detail answer to that cliff (#244)

Recorded as [ADR 0010](decisions/0010-schematic-trace-mode.md) — trace mode is the
consumer that turned ADR 0003's third outcome into shipped behaviour.

`cone_with` is the capped rebuild. `nav` now walks **both** on the same seed, so the two are
directly comparable within a run. Measured 2026-08-01 on a slower machine than the table above
— compare rows *within* this table, never against the 2026-07-26 absolutes:

| basis | hot fanout | legacy `cone` | boxes | `cone_with` | boxes | truncated |
|---|--:|--:|--:|--:|--:|--:|
| golden | 111 | 0.08 ms | 1 | 5.08 ms | 227 | yes |
| 100K | 10,000 | 40.6 ms | 10,000 | 0.55 ms | 90 | yes |
| 1M | 59,049 | 522.6 ms | 59,049 | **3.12 ms** | 90 | yes |

**The cliff is answered.** At 1M the same seed goes 522.6 ms → **3.12 ms**, inside the one-frame
(16 ms) budget `ConeLimits` was chosen against, with the truncation reported rather than hidden
(`SchPort.more` / `SchematicGraph.truncated`). The defaults are `depth: 4` / `fanout: 32` /
`boxes: 500` — the box budget was corrected from an extrapolated 2000 once `golden` gave a
measured **31 µs/box** (227 boxes in 7.11 ms), roughly 4× the ~8 µs the extrapolation assumed. The capped walk is flat at 90 boxes from 100K to
1M because `fanout: 32` binds at the first hop — which is the behaviour #244 PR1 asserted but,
until this run, had never measured (see the fixture note below).

**#285 changed what this row measures, not what it costs.** Making a module port one signal and
letting the walk descend through an instance box roughly doubles what a trace *draws*, because
it now reaches the logic behind a boundary instead of stopping at it. Measured before/after on
one machine (so comparable to each other, not to the table above):

| | `cone_with` | boxes | µs/box |
|---|--:|--:|--:|
| before #285 | 4.15 ms | 227 | 18.3 |
| after #285 | 14.36 ms | 460 | 31.2 |

Per-box cost lands back on the **31 µs/box** the box budget was sized against, so the extra wall
time is extra *content*, not extra cost per unit — and it stays inside the one-frame budget with
`truncated` still set. Two allocations had to go to get there: the group lookup hands out an
`Rc<[NodeId]>` rather than a fresh `Vec` (it is asked per *candidate edge* in the wall-crossing
arm, not per signal), and group membership is a linear scan of one or two ids rather than a
`HashSet` built per signal. Without those the same row measured 16.7 ms / 36 µs per box — over
the frame bar.

Two caveats worth keeping:

- **`truncated` is set on `golden` too.** #244 PR1's description reasoned that no committed
  fixture net would truncate at the defaults, counting `resetn`'s 11 *box* loads; the flag says
  otherwise at its 111 raw degree. Nothing is lost — truncation is visible by construction — but
  the "no fixture net truncates" claim does not hold.
- Legacy `cone` and `cone_with` answer *different questions* on the same seed (the legacy
  direction filter is side-blind; see below), so the box counts are not two measurements of one
  quantity. The comparison that matters is cost-to-usable-answer.

**#330 made this row slow, and #403 undid that.** From 2026-12-22 to 2026-12-24, v0.3.0 included,
`cone_with` took 42–69 ms at 1M where the commit before took 3.7–5.1 ms (three runs each on a
4-core Linux cloud VM). For every edge of the net, before the fan-out cap applied, the walk built
the list of boxes around it. It now asks the block alone: 4.3–4.6 ms, with the same 199 boxes.
`golden` did not change (2.2–2.5 ms), because its nets are small, so check this row at 1M after a
change to the walk.

#### Fixture note: the synthetic clock edge direction

The generator used to wire every flop as a **driver** of `clk` (`b.edge(ff, clock_net,
Dir::Out)`; `Edge.dir` is relative to `e.port`, the flop). That is backwards — a flop *receives*
its clock — and it only looked right because the legacy filter ignores which end of an edge the
walk stands on. `cone_with`'s corrected filter therefore found nothing downstream and reported
**zero boxes** on every synthetic basis, which is why the cap went unmeasured at scale.

The fixture now emits `Dir::In`. Because the legacy filter is side-blind, `nav`, `benches/query.rs`
and `bin/report.rs` pass `Dir::In` for a synthetic basis to traverse the identical star at the
identical cost — `cone_nodes` is unchanged at every size (59,049 at 1M before and after), which is
the check that keeps ADR 0003's baseline intact. A `golden` or `real` model encodes directions
normally and keeps `Dir::Out` on both walks, so those rows are untouched.

### Matcher

100% hit rate at every basis and every signal count. **With the DUT anchor given**, as in all
rows of this run, wall time scales with **trace signal count**, not design size (~3 ms at 1K →
~360-580 ms at 100K across bases), and peak RSS is dominated by the loaded design rather than
the match.

Two things these rows do not show:

- **The app detects the anchor.** With the code of this run that cost signals times trace scopes,
  tens of seconds at 30K signals; since #332 it is [one pass](#anchor-detection-in-one-pass-2026-12-22-332).
- **It is not a first-launch cost only.** The #153 `wave_index` cache needs a model file, and
  holds for one trace as it is on disk. A new or changed trace is matched afresh, and a design
  opened from a filelist has no cache, so it is matched on every load and every trace swap.

### What this means for #22 and #237

- **#22** — trigger unmet at 1M. Keep open, but re-arm it on a design that actually exceeds
  RAM; the measured bottleneck is algorithmic (`cone()` fan-out), not storage.
- **#237** (absorbed #155) — [done](#the-cache-read-in-place-2026-12-22-237). As expected
  here, the time saved is that of `deserialize` alone, and memory was the stronger argument.

### Index build, attributed (2026-08-16, #238)

Measured on a different machine from the rig above, so read the **proportions**. Attributed
by ablation on `Design::from_document` — strip one input, rebuild, diff — then confirmed by
building each structure directly on identical data.

At 1M (`from_document` ≈ 1222 ms, i.e. **higher** than the ~770 ms this doc's table
extrapolated linearly from the 100K row):

| index | attributed | share |
| --- | --: | --: |
| `path_index` | 727.3 ms | 59.5% |
| `conn_index` | 449.4 ms | 36.8% |
| `src_index` | 58.5 ms | 4.8% |

**What #238 concluded, against its own premise.** The issue set out to *archive* these into
the rkyv cache. Prototyping `conn_index` first showed the win is the **layout, not the
persistence**: flattening `HashMap<NodeId, Vec<u32>>` to CSR took its build from
**251.1 ms → 14.1 ms** at 1M, while archiving the result would have saved only a further
~11 ms (build 14.1 − materialize 3.2), i.e. **0.8% of index build** — in exchange for a
`RKYV_FORMAT_VERSION` bump invalidating every cache, a bigger archive, and a staleness
guard. So the CSR shipped and the archiving did not.

The same logic is what made `path_index` hard: at 59.5% it was the biggest term, but it was
`HashMap<String, …>`, and deserializing an archived one still allocates every key and
rehashes it. Its share also *grows* with scale (44% at 100K → 60% at 1M) as paths lengthen
with depth. Recovering it is a data-structure question, not a serialization one — answered
by #304, below. `src_index` is not worth pursuing at 4.8%.

### `path_index` without strings (2026-12-22, #304)

`path_index` is now a flat hash table over node ids that resolves paths through
`Document.nodes`, so it clones no path and allocates no per-path `Vec`. Before/after on one
4-core Linux cloud VM (compare rows only with each other; two runs each, so ranges):

| at 1M | before | after |
| --- | --: | --: |
| `path_index` term, by ablation | ~476 ms | ~78 ms |
| `Design::from_document` | 533–667 ms | 280–332 ms |
| warm `cache_hit` | 960–967 ms | 663–688 ms |
| `nodes_at_path`, one random lookup | 192–445 ns | 734–854 ns |
| matcher, 100K signals, anchor given | 101–111 ms | 132–192 ms |

**The trade is deliberate:** a lookup now touches a node and its string instead of a key
owned by the map, so it is 2–4x slower. Load saves ~300 ms at 1M; the matcher gives back
30–80 ms of that whenever no cached result applies (see [Matcher](#matcher)). Schematic
traversal also looks paths up per signal, so `nav` was compared too (median of 5): `cone_with` is unchanged (4.69 → 4.73 ms
on `golden`, 4.53 → 4.62 ms at 1M), and `scope_graph` on `golden` moves 0.68 → 0.79 ms at p50
and 1.16 → 1.12 ms at p95.

The options #304 listed were prototyped on the same data. Build at 1M: `HashMap<String>`
567 ms, `HashMap<&str>` 438 ms, sorted ids 299 ms, flat table 128 ms. Sorted ids also made
lookups an order of magnitude slower in that prototype.

### Anchor detection in one pass (2026-12-22, #332)

To find the DUT in the trace, the matcher used to scan all signals again for every candidate
scope. It now walks the signals once and counts each one for every prefix it has. The chosen
anchor is the same. Measured on a 4-core Linux cloud VM shared with other jobs, so compare rows
only with each other. Ranges are over repeated runs.

`detect_anchor` alone, on synthetic designs. Each signal is a variable of the model, and the
trace scopes are the leaf instances that hold them:

| nodes | signals | trace scopes | before | after |
| --: | --: | --: | --: | --: |
| 40K | 10K | 4,096 | 5.1–5.6 s | 5–9 ms |
| 100K | 1K | 1,000 | 90–175 ms | 0.5–1 ms |
| 100K | 3K | 3,000 | 0.8–1.5 s | 2–3 ms |
| 100K | 10K | 10,000 | 8.5–12 s | 6–13 ms |
| 100K | 30K | 10,000 | 34 s (one run) | 20–33 ms |
| 100K | 100K | 10,000 | not run | 61–106 ms |
| 100K | 300K | 10,000 | not run | 193–325 ms |

Both fixture traces (1,682 signals) go from 5–9 ms to 0.7–1.6 ms.

The whole `run_match` in criterion, 100K nodes (means of three runs):

| signals | anchor given | anchor detected |
| --: | --: | --: |
| 1K | 1.1–1.2 ms | 2.1–2.3 ms |
| 10K | 10–14 ms | 19–24 ms |
| 100K | 94–105 ms | 175–271 ms |

**The cost is linear in signals now, but not zero**: detection takes about as long as the match
itself, because it looks up one path per prefix (up to seven) for each signal.

These rows no longer time the drop of the 100K-node design, about 12 ms per iteration here.
Criterion matcher figures from before this change include it.

### Matcher lookups for interface ports and escaped names (2026-12-22, #341, #358)

The matcher now reads every node path once to find escaped names. That is a fixed cost per
match, whatever the trace: about 3 ms at 100K nodes and 40–70 ms at 1M, on the same shared VM as
above. It shows most with few signals (1K signals at 1M nodes: 1 ms before). Signals seen
through an interface port got cheaper, because one lookup replaces a trial of every path
segment: 220K signals below 20,000 ports of one interface went from 0.6 s to 0.3 s. That cost is
linear in the number of signals.

### One trace open, and the JSON freed after parsing (2026-12-22, #336)

Measured on a 4-core Linux cloud VM shared with other jobs (load average 3–9), so read the
memory columns and treat wall times as rough. Before and after ran alternately.

**Cold load at 1M nodes** (376 MB of JSON). The raw JSON used to stay in memory until the load
was finished; it is now freed as soon as it is parsed.

| at 1M, peak RSS | before | after |
| --- | --: | --: |
| `svxprobe ingest`, no cache present: parse, write the cache, build the indices | 1,383 MB | 1,007 MB |
| `svxprobe cache` / scenario `prepare`: parse, write the cache | 1,383 MB | 1,007 MB |
| the ingest step of a designlist load: parse, build the indices | 1,050 MB | 926 MB |

Two or more runs each, agreeing within 20 MB. Wall time did not change beyond the noise: both
versions took 2.9–3.5 s for `svxprobe cache` and for an uncached load, with the same CPU time.
The last row feeds a finished JSON buffer to the ingest step and does not run the harness. The
`from_slice` scenario reported 1,050 MB, because it held the JSON itself until #237. So did
`cache_hit` (1,315 MB here), although a warm load in the app never reads the JSON: a plain
warm `svxprobe ingest` peaked at 939 MB. To repeat the first row, delete the `.schemview_data/`
directory beside the model and read the peak RSS of `svxprobe ingest <model.json>`.

**Trace open.** A load and a trace swap each opened the trace twice, on the assumption that
opening parses only the header. That holds for FST; opening a VCD or GHW reads the whole file.
The trace is now opened once and kept. With the `golden` model, its caches warm, and a
generated 483 MB VCD (three runs each):

| | before | after |
| --- | --: | --: |
| load, wall | 3.2–6.2 s | 1.5–2.3 s |
| swap to the same VCD, wall | 3.0–4.0 s | 2.2–2.5 s |
| load, peak RSS | 651 MB | 573 MB |
| swap, peak RSS | 753 MB | 652 MB |
| load of the 30 KB fixture FST, wall | 10–15 ms | 5–7 ms |

These peaks include the pages of the VCD itself, which is memory-mapped while it is read. GHW
was not timed.

### The cache read in place (2026-12-22, #237)

A design is now read from the rkyv archive itself, with no owned `Document` beside it. On a
warm load the archive is the mapped cache file. For a design elaborated from a designlist it
is in memory. Before and after on one 4-core Linux cloud VM, 1M nodes, two or three runs
each, one process per run. Both versions were measured with the scenarios as they are now.

| at 1M nodes | before | after |
| --- | --: | --: |
| **warm load** (`cache_hit`), wall | 597–623 ms | 332–363 ms |
| own memory after it | 671 MB | **85 MB** |
| resident set after it (rest: the mapped cache) | 674 MB | 517 MB |
| peak RSS | 1,007 MB | 517 MB |
| own memory after scripted navigation | 747 MB | 167 MB |
| **designlist load** (`from_slice`), wall | 2.1–2.2 s | 2.6–2.8 s |
| own memory after it | 684–686 MB | 763 MB |
| peak RSS | 966 MB | 1,251 MB |
| **cache build** (`prepare`), wall | 2.6 s | 2.7 s |
| peak RSS | 1,082 MB | 983 MB |
| cache file | 332 MB | 429 MB |

- **A warm load is the gain.** `scope_graph`, `expand`, lookups, `cone_with` and the matcher
  stay within the noise of before.
- **A designlist load pays for it.** It holds the parsed document and the archive for a
  moment, and keeps the archive. The step it adds is small beside the elaboration, which is
  not part of these rows.
- **The cache file is larger** because its offsets have 64 bits. With the default 32 an
  archive ends at 2 GB, about 6 million nodes, and a design is now nothing but its archive.
  The fields of a node that nothing reads (`symbol_key`, `drivers`, `loads`) are left out in
  turn, which saves 72 MB of the 501 it would have been.
- **On a network drive the cache is read into memory**, for the reason in
  [ADR 0003](decisions/0003-storage-backend-for-parse-scalability.md). An earlier prototype,
  with 32-bit offsets, put that at 391 MiB of own memory and 615–707 ms.

**Older `cache_hit` rows say too much.** The scenario used to read the JSON just for its
size and kept it: 376 MB at 1M, in every peak and end RSS above. It no longer does, and
`from_slice` now frees the JSON as the app does.

### Phase 4 reassessment baseline (2026-12-29, #419)

Measured on a 4-core Linux cloud VM (Intel Xeon @ 2.00 GHz, 16.8 GB RAM, rustc 1.94.1) using
`collect --skip-criterion --skip-report` across `golden`, `665`, `100K`, `realistic`, and
`wave/wave_load --toggles 1000000` before starting Wave 4a (#420–#428):

- **Per-node archive & index density (`realistic` vs `100K`):** `realistic` (35,909 nodes,
  55,924 edges, 128,001 `name_refs`, `--gate-level` primitives) takes **29.70 MB JSON**
  (827 B/node vs 385 B/node at `100K`), **23.44 MB `.rkyv`** (653 B/node vs 441 B/node), and
  **9.26 MB own index RAM** after warm load (**258 B/node vs 92 B/node** — **2.8×** denser).
  Extrapolated to 1M real `--gate-level --name-refs` nodes, warm resident memory is ~910 MB
  and cold `from_slice` peak RSS ~2.35 GB — still fitting comfortably on 16 GB, keeping #22
  parked while confirming Wave 4d compaction (#431) matters before a DB swap.
- **Dense scopes (`scope_dense` — #422, #425):**

  | basis | struct scope | struct ms | boxes / edges | struct KB | leaf proc ms | leaf gate ms | gate boxes / edges | gate KB | gate trace ms |
  |---|---|--:|--:|--:|--:|--:|--:|--:|--:|
  | `golden` | `picorv32_soc` | 1.19 | 21 / 42 | 14.23 | 2.83 | 3.60 | 316 / 727 | 278.32 | 8.55 |
  | `100K` | `top` | 0.06 | 10 / 0 | 1.06 | 0.02 | 0.01 | 3 / 0 | 0.55 | 0.06 |
  | `realistic` | `soc_top.u_xbar` | **9.81** | 329 / 943 | 233.28 | 3.67 | **25.35** | **5,137 / 9,790** | **3,295.02** | 1.83 |

  Uniform `100K` completely masked dense-scope cost: `u_xbar` (200 child instances with internal
  logic) is **163× slower** than `100K`'s top scope, and uncapped `scope_graph_with(GateLevel)`
  on `u_alu` emits **5,137 boxes, 9,790 edges, and 3.30 MB of JSON** on a single click while
  capped `cone_with(GateLevel)` finishes in 1.83 ms.
- **Source open & module reuse (`source_open` — #424, #427):** On `realistic` (128,001 total
  `name_refs`, 256 reused `tile_unit` copies), `nodes_at_source` returns **2,048 overlapping
  intervals** (21.79 µs), `CrossProbe::from_source` takes **1.05 ms** (50× `100K`'s 0.02 ms)
  and emits **1,279 uncapped `alternatives`**, and `name_refs_in_file` linearly scans all
  128,001 records (0.29 ms here, scaling linearly to multi-ms UI-thread blocks at 1M+ refs).
- **High-toggle waveform load (`wave_load` — #420, #423, #426):** On an 18.09 MB VCD with 1M
  clock toggles and 200K 32-bit bus toggles: `open` takes **94.95 ms**, `signal_values(clk)` +
  JSON serialization takes **240.35 + 31.13 = 271.48 ms** (**10.89 MB JSON**),
  `signal_values(bus)` + JSON takes **87.43 + 9.78 = 97.21 ms** (**8.38 MB JSON**), and process
  peak RSS hits **101.23 MB** (5.6× file size) for just two signals — currently executing
  synchronously on Tauri's main UI thread.

### Wave 4a schematic scan fixes (2026-12-29, #422)

Same 4-core Linux cloud VM, release `scenario`, before vs after eliminating super-linear
scans in `svxprobe-schematic` (byte-identical JSON across all golden and `realistic` scopes
and cones):

| metric | before | after | speedup |
| --- | --: | --: | --: |
| `realistic` `scope_dense` `u_xbar` (`struct_ms`, 329 boxes / 943 edges) | 14.23 ms | **2.95 ms** | **4.8×** |
| `realistic` `scope_dense` `u_alu` ProcessLevel (`leaf_proc_ms`, 81 boxes) | 4.71 ms | **1.27 ms** | **3.7×** |
| `realistic` `scope_dense` `u_alu` GateLevel (`leaf_gate_ms`, 5,137 boxes) | 36.93 ms | **26.78 ms** | **1.4×** |
| `realistic` `nav` `scope_graph` max / mean | 3,881 / 147.8 µs | **197 / 53.4 µs** | **19.7× / 2.8×** |
| `realistic` `nav` `cone_with` (502 boxes, truncated) | 7.96 ms | **4.96 ms** | **1.6×** |
| `golden` `nav` `scope_graph` p50 / mean | 1,240 / 1,326 µs | **184 / 348 µs** | **6.7× / 3.8×** |
| `golden` `nav` `cone_with` (102 boxes, truncated) | 14.50 ms | **6.44 ms** | **2.25×** |

### Wave 4b windowed binary waveform queries (2027-01-02, #423)

Same 4-core Linux cloud VM, release `scenario --basis wave --mode wave_load --toggles 1000000`
(18.09 MB VCD, 1M clock toggles + 200K 32-bit bus toggles, 1200 px viewport), comparing
full-history `signal_values` + JSON against pixel-decimated `signal_window` + binary IPC:

| metric | full `signal_values` + JSON | `signal_window(1200px)` + binary | improvement |
| --- | --: | --: | --: |
| 1M-toggle clock (`clk`) query + encode | 306.17 ms (`269.29 + 36.89`) | **5.01 ms** | **61× faster** |
| 1M-toggle clock (`clk`) IPC payload | 10.89 MB | **26.44 KB** (1,201 segs) | **412× smaller** |
| 200K-toggle 32-bit bus (`data_bus`) query + encode | 119.49 ms (`104.74 + 14.75`) | **6.67 ms** | **18× faster** |
| 200K-toggle 32-bit bus (`data_bus`) IPC payload | 8.38 MB | **63.62 KB** (1,200 segs) | **132× smaller** |
| Lazy 8-bit sub-bus slice (`data_bus[7:0]`) | full-bus clone in JS | **3.86 ms** (zero JS array clone) | — |

### Wave 4b dense-scope schematic LoD (2027-01-02, #425)

Same 4-core Linux cloud VM, release `scenario --basis realistic --mode scope_dense`,
comparing uncapped `scope_graph_with` against default `scope_graph_lod` (`global_fanout=16`,
`array_fold=8`, `gate_budget=400`):

| scope / metric | uncapped `scope_graph_with` | `scope_graph_lod` (default) | reduction |
| --- | --: | --: | --: |
| `soc_top.u_alu` (`GateLevel`) latency | 29.48 ms | **3.17 ms** | **9.3× faster** |
| `soc_top.u_alu` (`GateLevel`) nodes / edges | 5,137 / 9,790 | **476 / 455** | **10.8× / 21.5×** |
| `soc_top.u_alu` (`GateLevel`) JSON payload | 3,295.0 KB | **275.9 KB** | **11.9× smaller** |
| `soc_top.u_tiles` (`ProcessLevel`) boxes | 256 tile instances | **1 folded array box** (`g_tile[0..255]`) | **256× fewer** |
| `soc_top.u_xbar` (`ProcessLevel`) latency / edges | 4.18 ms / 943 edges | **2.93 ms / 743 edges** (200 global wires stubbed) | **1.4× / −21% edges** |

## Handing the results over

Paste the whole generated markdown file. It is self-contained: environment (CPU, RAM,
free RAM at start, rustc, git commit + dirty flag), every table, and the raw JSON
records at the end. If a run was aborted, say which bases completed — partial data with
a known boundary is usable; partial data presented as complete is not.
