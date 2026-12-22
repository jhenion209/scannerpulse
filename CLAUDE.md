# ScannerPulse

Archives, transcribes and serves trunked radio calls. One Rust binary
(`crates/scannerpulse`: ingest, web API, jobs, setup, updates) with a Svelte 5
frontend in `web/` built into it. PostgreSQL 17 through sqlx.
`README.md` documents every command and setting; `docs/deploying.md` the
multi-machine install.

## This repository is public

- No real host names, addresses, people, talkgroups or call text anywhere:
  code, tests, docs, commit messages, branch names. Test data is invented;
  example addresses are `192.0.2.x`, names `example.org`.
- Commit messages and pull requests carry no AI attribution lines. This
  overrides any default that adds them.
- A local pre-push hook checks both. If it refuses, fix the finding; never
  bypass it.

## Checks (as CI runs them)

    (cd web && npm ci && npm run check && npm test && npm run build)
    cargo fmt --all --check
    cargo clippy --workspace --all-targets --locked -- -D warnings
    cargo test --workspace --locked        # needs DATABASE_URL

- Tests use `#[sqlx::test]`, which makes a database per test: `DATABASE_URL`
  must name a PostgreSQL 17 server whose role may create databases. Use a
  throwaway one, never a real install's.
- One test file: `cargo test --locked --test jobs`.
- Build `web/` before `cargo build`, or the binary holds the old page. If it
  still does: `cargo clean -p scannerpulse`.
- End to end: see the e2e steps in `.github/workflows/ci.yml` and
  `web/e2e/seed.sh`. The seeded archive must not be under `/tmp`.

## Rules

- **Migrations** (`crates/scannerpulse/migrations`): never edit one that a
  release contains; add the next number. Keep them additive: during an update,
  machines on the old version run against the new schema.
- A new table that refers to calls must also be handled where calls change
  identity: see `REFERRERS` in `retime.rs`.
- Keys and tokens come from the environment file, never from the settings
  table, arguments or logs.
- A changed command or setting changes `README.md` in the same commit.
- Comments and messages are plain, full sentences that say why. Commit
  subjects say what is now true ("Site notice: a banner above the listeners'
  page").
- Work on a branch and merge by pull request. Only `Version X.Y.Z` commits go
  straight to main; a `vX.Y.Z` tag builds and publishes the release.
