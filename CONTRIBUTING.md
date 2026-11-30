# Contributing

The full guide is in Japanese: **[CONTRIBUTING.ja.md](CONTRIBUTING.ja.md)**.
The codebase, its comments and its commit messages are all written in Japanese.

This page is a summary. Where the two disagree, the Japanese one is authoritative.

## Setup, once

```bash
# keep formatting-only commits out of git blame
git config blame.ignoreRevsFile .git-blame-ignore-revs
```

Tests, builds, formatting and mutation tests run on GitHub Actions (`docs/CI.ja.md`, Japanese). The
Python that is left (CI tools and their tests) needs only the standard library; the linter and the
formatter are pinned in `tools/requirements.txt` (`pip install -r tools/requirements.txt`). The Python
apps and their dependencies (`requirements.txt` and friends) were removed on 2026-11-30.

## Workflow

Branch, commit, push, and open a pull request. CI runs on GitHub (nothing is run locally), and
`main` only accepts pull requests whose `Merge gate` check has passed (the owner can bypass this
in an emergency). Merge with a merge commit, never a squash
(`gh pr merge <n> --auto --merge --delete-branch`), so that history keeps the commits a piece of
work was made of. Commit messages are written in Japanese and follow one order: **what was
happening → why it happened → how it was fixed → how that was verified.** Do not skip the
"why" — it is the part that stops the same mistake from coming back.

## Tests

`pytest` is not installed. Use `unittest`:

```bash
python -m unittest discover -s tests -t .
```

Every test's docstring explains, in Japanese, *why the test exists* — what breaks in
the product if this stops holding.

**Verify a new test by breaking what it guards.** A coverage number proves nothing:
code that is called but never asserted on still counts as covered. Take a copy of the
production file, change exactly one thing (invert a condition, shift a bound by one,
delete a guard), confirm that only the intended tests fail, then restore it and check
`git status`. A test that keeps passing guards nothing — rewrite it or delete it.

**Before splitting a long function, write the invariant test first — and make it
pass on the *unsplit* code.** The order is the whole point: a test written after the
split is shaped by the split, so it cannot say whether behaviour stayed the same.
Fix what the test pins to the kind of function it is: for assembly (`create_app`, the
`register` family) pin what got registered and in what order; for computation, pin
golden values for fixed inputs; for procedures, pin the sequence of outward effects.
Then break the unsplit code once and confirm the test fails — a test that does not
catch that has not captured the invariant, and carrying it into a refactor is worse
than carrying nothing. When 787 docstrings were added, stripping docstrings from the
AST and diffing proved nothing else had moved; **splitting a function has no such
tool**, so you build one before you start. Three earlier splits, done without one,
left the over-100-line count at 26 → 26: the length only moved.

Tests must not reach the network or a real database. Everything in `tests/` passes without
Postgres. Rust tests that need Postgres are marked `#[ignore]`, and CI always runs them against a
real Postgres 16 (never SQLite as a stand-in).

## Lint, format, types

```bash
python -m ruff check .
python -m black .
```

CI runs both and fails on either. mypy and pip-audit were dropped with the Python apps on 2026-11-30;
the rules below come from accidents of that time.

**Never remove a runtime guard to satisfy the type checker.** This has actually
happened here: `int(result.rowcount or 0)` lost its `or 0` while keeping the
`# type: ignore`, which silenced the checker and dropped the protection at the same
time. When you need to satisfy mypy, you may only: add an annotation, add
`# type: ignore[code]` *with a one-line reason*, bind to a narrowed local, or `cast`.
Never change a condition, a statement order, an exception handler, a default, or a
signature. When in doubt, choose `# type: ignore` — nothing changes at runtime.

Before reaching for `# type: ignore`, look for an equivalent spelling that is not
flagged at all. **Error codes differ between environments** — a `[call-arg]` under one Python or
mypy release can surface as `[misc]` under another, and that has already broken a
build here (it happened when local was 3.13 and CI was 3.11; the Python versions
are unified at 3.13 now, but mypy's own releases still shift codes). A local `Success` from mypy is not proof that CI will pass.

## Thresholds are ceilings, not targets

`max-complexity` in `pyproject.toml` exists to stop things getting worse. Tighten it whenever
you split a function. (It is 10 now — ruff's default, and the maximum of the Python that is left;
it was 23 while the Python apps existed. The coverage floor, the mypy package list and the
docstring floor went away with the apps.)

## Handing work to an agent

An agent is filled up by what it reads: one 1,600-line file plus its tests is most of
a sitting. Decide the target before handing it over, rather than asking it to survey
and then decide.

One piece of work per sitting, carried through to the merge — stopping halfway can
leave production code that was edited for a mutation test still edited, which has
happened here. Keep the files it must read closed to that one target. Start from a
clean `git status`. And say the procedure, not just the goal: *write the invariant
test first, make it pass before the split, break it once to prove it bites, then
split and keep it passing.* Handing over only "split this" makes the agent re-derive
the procedure every time.

## Rust (`rust/`)

All four applications (the bot, the admin UI, the web API and the DJAudio CDN) live in the
cargo workspace under `rust/` (the move from discord.py to serenity started on 2026-11-25, and
the Python apps were removed on 2026-11-30). It has its own workflow file,
`.github/workflows/rust.yml` (called from `ci.yml`, like the checks of the remaining Python
tools in `tests.yml`):
`cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`,
every `cargo test --locked` test (run in parallel by `tools/ci/rust_tests.py`), and
`sh -n` on `rust/tools/*/*.sh`. The whole pipeline is described in `docs/CI.ja.md`
(Japanese). Every version is pinned: the toolchain in `rust/rust-toolchain.toml`, direct
dependencies with `=` in `Cargo.toml`, the rest in `Cargo.lock`.

When upgrading serenity, songbird or davey, run `rust/tools/voice-check` and listen
in a real voice channel before shipping. Tests cannot tell whether audio reached the
other side (see its README.ja.md).

## Production CPU (Sandy Bridge)

The production VM's CPU is fixed to Sandy Bridge: AVX, but no AVX2, FMA or BMI. CI
runners and local machines are newer, so code built for a newer CPU passes every
test and still dies with "Illegal instruction" in production. Rust builds use
`target-cpu=sandybridge` (`rust/.cargo/config.toml`) and run their tests under QEMU
pretending to be Sandy Bridge. Never use `target-cpu=native`. Right before the tests, the same
CI job runs a control experiment with the same `qemu-user` in the same container (`rust.yml`,
"Check that this QEMU refuses AVX2"): it proves that QEMU really rejects AVX2 in that mode, and
fails if it does not. (It used to be the first half of `tools/check_cpu_baseline.py`, which ran
under a different QEMU and also exercised the Python dependencies; that went away with the Python
apps.) These run inside
Debian-based containers, not on the runner: the runner (Ubuntu 26.04) ships a glibc that itself
requires x86-64-v3 and cannot even start under Sandy Bridge emulation. For the same reason, never
base a production image on Ubuntu 26.04.

## CI must never pass vacuously

A check that is present but silently skips is worse than no check at all. That is why the
browser-driven admin check (playwright) was never put in CI: without playwright installed it
failed to import, skipped, and exited 0 — proving nothing while looking green.
