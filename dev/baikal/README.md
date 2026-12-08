# Baïkal mock calendar

A local CalDAV server for development and integration tests. It runs
[Baïkal](https://github.com/sabre-io/Baikal) (built on sabre/dav) with SQLite
in a container and comes up preconfigured: no web installer, a test account
and sample to-dos.

This is a development and test tool only. It is not part of Recupero and is
never included in the Recupero image.

## Start, check, stop, reset

You need Docker Engine 25 or later (the healthcheck uses `start_interval`)
with Compose v2, for example a current Docker Desktop. From the repository
root:

```sh
docker compose -f dev/baikal/compose.yaml up -d --wait   # start, wait until healthy
sh dev/baikal/check.sh                                   # PROPFIND and REPORT with curl
docker compose -f dev/baikal/compose.yaml down           # stop, keep data
sh dev/baikal/reset.sh                                   # drop all data, reseed, start
```

On Windows, run the `.sh` scripts in Git Bash or WSL.

The first start runs the one-shot `seed` service, which writes the Baïkal
configuration and the SQLite database into two named volumes. Later starts
keep the existing data, including anything a client changed. `reset.sh`
removes the volumes and seeds again.

## Endpoints and test account

| What | Value |
| --- | --- |
| CalDAV base URL | `http://127.0.0.1:8800/dav.php/` |
| Calendar home | `/dav.php/calendars/alex/` |
| To-do collection | `/dav.php/calendars/alex/tasks/` (VTODO only) |
| Event collection | `/dav.php/calendars/alex/personal/` (VEVENT only) |
| CalDAV user | `alex`, password `recupero-dev` (HTTP Basic) |
| Web admin | `http://127.0.0.1:8800/admin/`, user `admin`, password `recupero-dev` |

These credentials are public test values, not secrets. The port is bound to
`127.0.0.1` only; set `BAIKAL_PORT` to use another host port. `check.sh`
reads `BAIKAL_URL`, `BAIKAL_PORT`, `BAIKAL_USER` and `BAIKAL_PASSWORD`.

## Sample data

The `tasks` calendar holds seven to-dos from [`seed/tasks/`](seed/tasks/).
Dates are relative to the seed date (day 0, UTC):

| File | Due | Priority | Estimate | Status |
| --- | --- | --- | --- | --- |
| `01-quarterly-report.ics` | `DUE` day +3, 17:00Z | 1 | `X-ESTIMATED-DURATION:PT2H` | needs action |
| `02-call-plumber.ics` | none | 5 | none | needs action |
| `03-tax-return.ics` | none (`DTSTART` day +1, 09:00Z) | 3 | `DURATION:PT3H` | in process |
| `04-buy-groceries.ics` | none | none | none | none |
| `05-renew-passport.ics` | `DUE;VALUE=DATE` day +7 | 2 | `X-ESTIMATED-DURATION:PT45M` | needs action |
| `06-book-flights.ics` | `DUE` day −5 | 4 | `X-ESTIMATED-DURATION:PT30M` | completed day −4 |
| `07-return-library-books.ics` | `DUE` day −2 (overdue) | 6 | `X-ESTIMATED-DURATION:PT20M` | needs action |

RFC 5545 allows `DURATION` in a VTODO only together with `DTSTART` and never
with `DUE`, so the estimate for to-dos with a due date is in an `X-` property.
Recupero has not settled on a convention yet; these samples cover both forms.

The `personal` calendar holds one event (`seed/personal/`) as busy time on
day +1, 13:00–14:00Z.

In the `.ics` files, `{{DAY+3}}` stands for the date three days after the
seed date (`YYYYMMDD`); `seed.php` fills it in. The seed date is the day of
seeding, so the sample dates stay current after every `reset.sh`. For fixed
test data, set it explicitly:

```sh
BAIKAL_SEED_DATE=2027-01-04 sh dev/baikal/reset.sh
```

Data that is already seeded keeps its dates until the next reset.

To change the samples, edit or add `.ics` files and run `reset.sh`. The
account, collections and installer lock are set in
[`seed/seed.php`](seed/seed.php), the Baïkal settings in
[`seed/baikal.yaml`](seed/baikal.yaml).

## Use in tests

Integration tests can start the same Compose file, wait for it with
`up --wait` and talk to `http://127.0.0.1:8800/dav.php/`. Call `reset.sh`
before a test run that needs the pristine sample data. The
[`CalDAV mock` workflow](../../.github/workflows/caldav-mock.yml) does this in
CI whenever `dev/baikal/` changes; it is not a required check.

## Image and licence

- Image: [`ckulka/baikal`](https://github.com/ckulka/baikal-docker), nginx
  variant, tag `0.10.1-nginx`, pinned by the digest of its multi-platform
  index in [`compose.yaml`](compose.yaml). The Docker packaging is MIT
  licensed.
- Baïkal itself is licensed under the GPL-3.0. That is fine here: Recupero
  (MIT) only talks to it over the network as an external test container and
  never distributes or links it.
- The community image lags behind upstream Baïkal: its newest versioned tag
  is 0.10.1, while Baïkal has released up to 0.13.1. For a mock server this
  does not matter. If a newer image appears, update tag and digest together
  and check that the database schema in the image still matches what
  `seed.php` expects.
