# Recupero

[![OpenSSF Scorecard](https://api.scorecard.dev/projects/github.com/recupero-app/recupero/badge)](https://scorecard.dev/viewer/?uri=github.com/recupero-app/recupero)

**Smart scheduling. No cloud. No AI. No subscription.**

Recupero is a self-hosted, resource-efficient calendar assistant. It reads
your tasks, finds time for them in your calendar and reschedules when plans
change. It runs on your own hardware, down to a small single-board computer.

> [!NOTE]
> Recupero is at an early stage. There is no release yet and nothing to
> install. This repository will hold the code, the configuration UI, the
> configuration schema and the deployment files.

## Planned design

- **A standalone worker** written in Rust. It reads tasks (CalDAV to-dos
  first), schedules them and writes the resulting events to your calendar. It
  opens no port apart from a health check.
- **Configuration as a single JSON file**, described by a versioned JSON
  Schema. The worker picks up changes while running and keeps the last valid
  configuration if a new one is invalid.
- **An optional configuration UI** that runs as a separate container and
  writes that file. You can run Recupero without it.
- **Secrets stay out of the configuration**: it only refers to secret files.

## Current state

The worker reads tasks, plans them into free time and writes the plan as
events into your calendar. It replans when something changes. What works:

- `recupero worker` loads `instance.json`, reloads it when it changes (file
  events plus periodic polling), keeps the last valid configuration and
  reports its state in `status.json`. Its only port serves `GET /healthz`.
- It reads to-dos (`VTODO`) from CalDAV task lists: a configured list, or
  every list the account has (discovery), and reports the last read, the
  number of to-dos and any error in `status.json`.
- **Watching for changes:** every `sync.interval_seconds` (default 30) it
  asks each task list and calendar for its change token, one small request
  each. Of what changed it fetches only the changed objects: the server
  lists them (`sync-collection`, RFC 6578), or else the `ETag`s are
  compared, which finds deletions too. While it is quiet (outside the
  working hours of every context, or after an hour without changes) it
  checks every `sync.quiet_interval_seconds` (default 300). After a change
  it waits until nothing more changed for `sync.debounce_seconds` (default
  10, at most a minute) and then replans once. Its own writes do not count
  as changes. Without changes it replans every quarter of an hour.
- It plans the open to-dos into free time:
  - **Busy time** comes from all configured `calendars` (`REPORT
    calendar-query`, the server expands recurring events). Per calendar,
    `busy` decides: `auto` (default) honours `TRANSP`, `always` blocks every
    event (holidays), `never` none (birthdays). Cancelled events never block.
  - **Contexts** (`planning.contexts`) give each kind of work its own hours
    per weekday and an optional daily budget (`max_minutes`). Busy time of
    the context's `calendars` or `event_categories` counts toward the budget,
    and so do the planned blocks. A to-do goes to the context whose
    `task_categories` match its `CATEGORIES`, else whose `task_sources`
    hold it, else to the default context. Without contexts, Monday to
    Friday 09:00 to 17:00.
  - **Defaults** fill what a to-do leaves open: duration from a
    `planning.categories` rule or `default_duration_minutes`, less
    `PERCENT-COMPLETE` or the time of its past blocks, whichever is more.
    All-day due dates mean the end of that day.
  - **Order:** overdue first, then by priority, then by due date. A higher
    priority goes first only if no due date breaks because of it.
    To-dos that cannot meet their due date are planned late and counted as
    conflicts, never dropped.
  - **Stability:** blocks already in the calendar stay where they are as
    long as they still fit; a change moves only the blocks it affects. No
    new block starts within `planning.freeze_minutes` (default 30), and
    blocks starting that soon stay unless an event now covers them. If
    keeping blocks would make a due date fail that planning anew would
    meet, the due date wins.
  - The plan goes to `plan.json` in the data directory; `status.json` gets
    a summary (planned, conflicts with their reason, next block by UID).
- **Writing to the calendar:** the calendar with `role: target` (at most
  one) gets one event per block, titled like the to-do, with category
  `Recupero` and the markers `X-RECUPERO-RELATED-TO` (the to-do's UID) and
  `X-RECUPERO-SLOT` (the time written). `blocks.json` in the data directory
  remembers every block. Recupero only ever changes or deletes its own
  blocks, and only conditionally (`If-None-Match`/`If-Match`): a block
  changed on the server meanwhile is read again, never overwritten.
  - A block you **move or edit** stays as you left it.
  - A block you **delete or cancel**: the to-do is planned again at once,
    but not into that time.
  - A block whose marker you remove becomes an ordinary event.
  - **Completed or deleted to-dos** lose their future blocks; past blocks
    stay.
  - `writing.dry_run` plans and reports what would be written, but writes
    nothing. `status.json` reports what was written under `plan.writes`.
- `recupero schema instance` and `recupero schema status` print the JSON
  Schemas, which are also checked in under [`schema/`](schema/).
- [`deploy/`](deploy/) holds an example configuration and an example Compose
  file.

## Development

You need either a Rust toolchain (the version is pinned in
`rust-toolchain.toml`) or Docker.

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
docker build --tag recupero .
```

The schema files are generated from the types in `crates/recupero-config`. A
test fails if they differ. After a deliberate change, regenerate them:

```sh
UPDATE_SCHEMA=1 cargo test -p recupero-config --test schema
```

For CalDAV work, use the
[sandbox](https://github.com/recupero-app/sandbox): mock servers with test
data (Baïkal with a test account and sample to-dos), for development and
tests only. Clone it next to this repository and start it (Docker Engine 25
or later):

```sh
git clone https://github.com/recupero-app/sandbox.git
cd sandbox
docker compose up -d --wait
```

CalDAV is then at `http://127.0.0.1:8800/dav.php/`, with the test account
described in the sandbox's README. The integration tests run against it;
plain `cargo test` does not need it. They take the test account from
environment variables and stop with an error if one is missing; in CI the
sandbox action provides them:

| Variable | Meaning |
| --- | --- |
| `RECUPERO_SANDBOX_USER` | User name of the sandbox's test account (required) |
| `RECUPERO_SANDBOX_PASSWORD` | Its password (required) |
| `RECUPERO_SANDBOX_URL` | CalDAV URL (default `http://127.0.0.1:8800/dav.php/`) |
| `RECUPERO_SANDBOX_SEED_DATE` | The sandbox's seed date; if set, exact dates are checked too (required by the fixture check) |
| `RECUPERO_SANDBOX_SCENARIO` | The sandbox's scenario (default `default`); tests for other scenarios are skipped |

The sandbox ships the account as `sandbox.env`; source it from the sandbox
clone (here next to this repository):

```sh
set -a; . ../sandbox/sandbox.env; set +a
cargo test -p recupero-caldav --features sandbox-tests --test sandbox
cargo test -p recupero --features sandbox-tests -- sync:: schedule::tests::writes
```

The writing test changes the sandbox's data; reset it afterwards with
`sh reset.sh` in the sandbox clone.

To check the exact dates, start the sandbox with
`SANDBOX_SEED_DATE=2027-01-04` and set `RECUPERO_SANDBOX_SEED_DATE` to the
same day. The test `fixtures_match_the_sandbox` needs it: it compares the
to-dos in `crates/recupero-caldav/tests/fixtures/`, which the unit tests
use, property by property with what the sandbox serves, and fails with a
diff when the sandbox's default scenario has changed.

The planning tests use the scenario `full-week` on the day the clocks
change: start the sandbox with `SANDBOX_SCENARIO=full-week
SANDBOX_SEED_DATE=2027-03-28` (after `sh reset.sh` if it ran before) and
run

```sh
export RECUPERO_SANDBOX_SCENARIO=full-week RECUPERO_SANDBOX_SEED_DATE=2027-03-28
cargo test -p recupero-caldav --features sandbox-tests --test sandbox
cargo test -p recupero --features sandbox-tests -- schedule::
```

## Contributing and support

- Questions and ideas: [Discussions](https://github.com/recupero-app/recupero/discussions)
- Bugs and feature requests: [Issues](https://github.com/recupero-app/recupero/issues)
- [Contributing guidelines](https://github.com/recupero-app/.github/blob/main/CONTRIBUTING.md)
  and [code of conduct](https://github.com/recupero-app/.github/blob/main/CODE_OF_CONDUCT.md)
- Security issues: please follow the
  [security policy](https://github.com/recupero-app/.github/blob/main/SECURITY.md)
  and do not open a public issue.

## Licence

Recupero is licensed under the [MIT Licence](LICENSE).
