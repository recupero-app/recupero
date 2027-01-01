# Recupero

[![OpenSSF Scorecard](https://api.scorecard.dev/projects/github.com/recupero-app/recupero/badge)](https://scorecard.dev/viewer/?uri=github.com/recupero-app/recupero)

**Smart scheduling. No cloud. No AI. No subscription.**

Recupero is a self-hosted, resource-efficient calendar assistant. It reads
your tasks, finds time for them in your calendar and reschedules when plans
change. It runs on your own hardware, down to a small single-board computer.

> [!NOTE]
> Recupero is at an early stage; 0.1.0 is its first release. Before 1.0, a
> minor version may change the configuration in an incompatible way; the
> release notes say so. This repository holds the code, the configuration
> UI, the configuration schema and the deployment files.

## Design

- **A standalone worker** written in Rust. It reads tasks (CalDAV to-dos
  first), schedules them and writes the resulting events to your calendar. It
  publishes no port; a health check and an internal API for the UI stay
  inside.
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
  reports its state in `status.json`. Its health check serves
  `GET /healthz`; its internal API for the configuration UI listens on
  loopback only by default (see [Ports](#ports)).
  An internal error (a panic) is not caught: the process ends, the cause is
  in the container's log, and `restart: unless-stopped` (as in the example
  Compose file) starts the container again. The same applies to
  `recupero-web`.
  Stopping it (`docker stop`, SIGTERM) takes at most eight seconds, also
  while a server does not answer.
- It reads to-dos (`VTODO`) from CalDAV task lists: a configured list, or
  every list the account has (discovery), and reports the last read, the
  number of to-dos and any error in `status.json`.
- **Watching for changes:** every `sync.interval_seconds` (default 30) it
  asks each task list and calendar for its change token, one small request
  each. Of what changed it fetches only the changed objects: the server
  lists them (`sync-collection`, RFC 6578), or else the `ETag`s are
  compared, which finds deletions too. Where a task source has no configured
  list, one request lists all of them, so a new list is found at the next
  check. The calendar home holding the lists is looked up again every hour,
  after an error and after a configuration change. While it is quiet (outside the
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
    If the server fails on that report (HTTP 5xx), as servers do when they
    cannot expand one of the objects, the events are fetched object by
    object instead; an object the server still fails on is read without
    expansion or skipped. Recurring events the server sent unexpanded are
    expanded by Recupero itself, in the event's own time zone: `RRULE`
    (daily to yearly, with `INTERVAL`, `COUNT`, `UNTIL`, `BYDAY`,
    `BYMONTHDAY`, `BYMONTH`, `BYSETPOS`, `WKST`), `RDATE`, `EXDATE` and
    moved occurrences (`RECURRENCE-ID`); other rules keep their first
    occurrence and `status.json` says so. If the server fails on expansion
    as such, as Baïkal does with the calendars its administration page
    creates (their time zone is a bare name, which sabre/dav cannot read),
    Recupero stops asking it to for that calendar and asks again after a
    day, after a restart or when the calendar's configuration changes;
    the log says so once. The log names each failed request and object, by
    hash and the start of its name, and `status.json` reports it for the
    calendar.
  - **Contexts** (`planning.contexts`) give each kind of work its own hours
    per weekday and an optional daily budget (`max_minutes`). Busy time of
    the context's `calendars` or `event_categories` counts toward the budget
    in full, also outside the working hours (past midnight, on the day it
    falls on), and so do the planned blocks. A to-do goes to the context whose
    `task_categories` match its `CATEGORIES`, else whose `task_sources`
    hold it, else to the default context. Without contexts, Monday to
    Friday 09:00 to 17:00.
  - **Estimate:** `X-RECUPERO-ESTIMATE` (set in the task area), else
    `X-ESTIMATED-DURATION`, else `DURATION` of the to-do. Recupero never
    writes the last two.
  - **Defaults** fill what a to-do leaves open: duration from a
    `planning.categories` rule or `default_duration_minutes`, less
    `PERCENT-COMPLETE` or the time of its past blocks, whichever is more.
    All-day due dates mean the end of that day.
  - **Subtasks** (to-dos with `RELATED-TO` a parent) are planned as to-dos
    of their own, with their own dates. The parent only gets the time its
    own estimate leaves after its subtasks' estimates (a subtask without
    an estimate takes the sum of its own subtasks, if it has any); without an
    estimate of its own it gets no blocks.
  - **Checklists:** Markdown checklist items in a to-do's `DESCRIPTION`
    (`- [ ] text`, `- [x] text`, also with `*`, without a bullet or with
    `[X]`, as `OpenTasks` writes them) each get blocks of their own, an
    equal share of the estimate (estimate / number of items). Ticked-off
    items get none; the others keep their share. If the share is shorter
    than `planning.min_block_minutes`, the to-do is planned as a whole.
    Item blocks may be shorter than `split.min_part_minutes`.
  - **Always split:** a to-do with `X-RECUPERO-SPLIT:ALWAYS` is cut into
    blocks as long as its shortest part (`X-RECUPERO-MIN-PART`, else
    `split.min_part_minutes`). A shorter rest joins the last block, and a
    to-do shorter than two such parts stays one block. The blocks may lie
    on the same day, the buffer between them. `X-RECUPERO-MAX-PART` still
    caps every block: a rest that would make the last one longer is a
    block of its own. Like all splitting, it does nothing for checklist
    items, for to-dos with a rhythm and for those with travel time.
  - **Rhythms** (`planning.rhythms`, such as the Pomodoro technique: 25
    minutes of work, 5 of break, 15 after four units) apply to the tasks of
    a context or category rule that names one with `rhythm`; a rule's wins
    over its context's. Each unit of work is a block of its own; the
    breaks stay free and count neither toward the task nor toward the
    budget. Between units of the same task the rhythm's break applies
    instead of `buffer_minutes`.
  - **Travel time** (`planning.travel`, off by default) is written as
    blocks of its own, always busy (`TRANSP:OPAQUE`), titled "Travel: …"
    or "Travel back: …" with where from and to in the description:
    - It goes before (`outbound`) and after (`return`) every event at a
      place that blocks time, and around every block of a to-do at a place
      (an errand). Either way can be switched off.
    - A place is text or coordinates, never a link. Links (`https://…`,
      `www.…`, `tel:`, `sip:`, `mailto:`) are taken out of `LOCATION`:
      `Room 4, https://…` is the place "Room 4", and a location of nothing
      but links is an online meeting. If no text is left, the coordinates
      of `GEO` count. Coordinates in `LOCATION` count too: two decimal
      numbers within ±90 and ±180 (`48.1372, 11.5755`), or a `geo:` URI.
    - All-day events, events marked free and Recupero's own blocks get
      none.
    - How long: `default_minutes` (default 15), or the `minutes` of the
      first entry in `places` that matches: its `location` is part of the
      place's text (case-insensitive), or, given as coordinates, lies
      within 100 m of the place's coordinates. `minutes: 0` means no travel
      there (a home office, or an online meeting written as text such as
      "Video call"). Between two places the longer of the two counts.
      The source of these times is replaceable, so that self-hosted
      routing can be added later.
    - Events the same day are chained: at the same place there is no trip
      between them; at another place one trip from the first to the
      second, right before the second, instead of a way back and a way
      there. If events overlap, the next trip and the way back start from
      the one that ends last: a meeting inside a day at a customer's does
      not send you home early.
    - Errands at the same place in the same context (checklist items of a
      to-do, subtasks, different to-dos) that lie back to back are one
      visit: one way there before the first, one way back after the last,
      none between them; the travel blocks are then titled by the place.
      An errand goes right before or after a visit to its place if that
      keeps its due date, even if there is free time earlier. A subtask
      without `LOCATION` or `GEO` is where its parent is. Errands are not
      yet chained with events at the same place.
    - Travel counts toward the daily budget of the side its event or
      to-do belongs to (`calendars` and `event_categories`, or the to-do's
      context). It is no break.
    - Events are never moved. Recupero's blocks move out of the way of
      travel time, which is always written in full. Blocks that stay
      (running, changed by hand or within `freeze_minutes`) stay even in
      travel time; `status.json` then reports a `travel_overlap` conflict
      for their to-do. An errand is planned in one block, without its
      rhythm, and its visit with its travel must fit into one window of
      the working hours.
    - `X-RECUPERO-TRAVEL` (`to` or `back`) marks travel blocks;
      `X-RECUPERO-RELATED-TO` holds the UID of the event or to-do. They
      follow their event when it moves and go when it is deleted. A travel
      block you edit stays as you left it while its event exists; one you
      delete is not written again while its event stays at that time.
  - **Order:** overdue first, then by priority, then by due date. A higher
    priority goes first only if no due date breaks because of it. This
    order holds on every planning run: a to-do planned again (a block
    deleted, *Reschedule* or *Reset* in the PWA) or a new one takes the
    time of blocks of to-dos with a lower priority, which then move.
    To-dos that cannot meet their due date are planned late and counted
    as conflicts, never dropped.
  - **Stability:** blocks already in the calendar stay where they are as
    long as they still fit and no to-do of a higher priority (or an overdue
    one) needs their time; a change moves only the blocks it affects.
    Between to-dos of the same priority, blocks stay where they are. A
    block is not pulled forward when earlier time becomes free or is
    planned for a lower priority: a to-do keeps the blocks it has. No new
    block starts within `planning.freeze_minutes`
    (default 30), and blocks starting that soon stay unless an event now
    covers them. Running blocks, blocks starting within
    `freeze_minutes` and blocks you changed by hand never give way to a
    higher priority; travel blocks follow their event or to-do. If keeping
    blocks makes to-dos miss their due date, Recupero also plans anew and
    compares the to-dos in conflict: the plan in which less important ones
    are late wins, at equal priorities the one in which less urgent ones
    are (by due date). On a tie the blocks stay.
  - The plan goes to `plan.json` in the data directory; `status.json` gets
    a summary (planned, conflicts with their reason, next block by UID).
    Its counters count to-dos, each once, however many checklist items
    they have.
- **Writing to the calendar:** the calendar with `role: target` (at most
  one) gets one event per block, titled like the to-do (a checklist
  item's block: to-do and item), with the to-do's description, category
  `Recupero` and the markers `X-RECUPERO-RELATED-TO` (the to-do's UID),
  `X-RECUPERO-ITEM` (for a checklist item, a hash of its text) and
  `X-RECUPERO-HASH`. `blocks.json` in the data directory remembers every
  block. Recupero only ever changes or deletes its own blocks, and only
  conditionally (`If-None-Match`/`If-Match`): a block changed on the server
  meanwhile is read again, never overwritten.
  - If `blocks.json` cannot be read, or a newer version of Recupero wrote
    it, it is renamed to `blocks.json.unreadable-<time>`, and Recupero
    writes nothing to the target calendar; the log and `status.json` say
    so. Repair it and rename it to `blocks.json`, or delete it to start
    anew: Recupero then finds its blocks in the calendar again, but no
    longer knows the time spent on blocks that have ended.
  - A block that is in the calendar but cannot be read (broken data, or the
    server fails on it) is not taken for deleted: it stays as it is until it
    can be read, and `status.json` names it.
  - A block gets a `COLOR` (RFC 7986): the to-do's own `COLOR`, else its
    task list's `calendar-color` (Apple's iCal namespace), else none.
    `COLOR` takes a CSS3 color name, so a hex value becomes the nearest of
    the 138 colors they name. A travel block to or from an errand takes the
    errand's color. Not every app shows the color of a single event:
    Nextcloud Calendar and DAVx⁵ do, Thunderbird and Apple Calendar
    largely don't.
  - `X-RECUPERO-HASH` is a hash over the block's UID, the to-do's UID,
    start, end, title, description, `LOCATION`, `STATUS` and, if it has
    one, `COLOR`, normalised (times in UTC, text unescaped and unfolded,
    color in lower case, fixed order), so that a server or app that only
    reformats the event changes nothing. Alarms and `TRANSP` are not part
    of it. When the color of a to-do or its list changes, Recupero writes
    its blocks anew.
  - When Recupero moves or changes a block, it writes the whole event anew:
    a reminder you added to it is lost then, and a free/busy setting you
    changed is set back to busy.
  - While a task source has not been read successfully since the worker
    started or its settings changed (a wrong path, a server that is down),
    the blocks of its to-dos stay as they are and count as busy time; the
    other sources are planned as usual. The log and `status.json` name the
    source and the error. The same goes for a single task list, and for a
    single to-do, the server fails on: one that was read before keeps its
    last known state, and while something has never been read, the blocks
    that may belong to it stay. Each is asked for again at every check.
    The Status page says how many blocks are kept this way, or cannot be
    read, and which task list or calendar they belong to; Recupero deletes
    none of them by itself.
  - A block you **move or edit** (time, title, a note, location, status,
    color) stays as you left it, for good. Only deleting it lets Recupero plan
    that time anew. A block that has the marker but no hash counts as
    edited.
    - That includes a block that has already ended and is moved to a later
      time: it is to be done then and no longer counts as time spent.
    - Times without a time zone, as some calendar apps save them, are read
      in the `timezone` of `instance.json`.
    - A block made an all-day event takes the working hours of its context
      on that day, from the first to the last, or on the first of several
      days that has any. On a day without working hours it keeps its length,
      from the start of the day, and the log warns.
  - A block you **lengthen** gives the task that much more time: its other
    blocks keep their length, and the blocks after it move later, those
    starting within `planning.freeze_minutes` too.
  - A block you **delete or cancel** (`STATUS:CANCELLED`): the to-do is
    planned again at once, but not into that time.
  - **Deleting is rescheduling, past blocks included.** A past block counts
    as time spent on its to-do. Delete it (in any calendar app) and it no
    longer does: the to-do gets that time again in a new slot, for example
    when you entered an event over blocks afterwards because you were busy
    then. To see this, the worker reads the calendars from the earliest
    past block it keeps, at most 7 days back; older past blocks go by resetting
    the to-do through recupero-web (see below).
  - With `planning.rebook_unfinished` (default on) this happens by itself: if
    a to-do, subtask or checklist item is still open when the day of its last
    block is over (midnight in `timezone`), the time of that day is planned
    again, and so on every day until it is done. The past block stays as a
    record. A to-do with time still to be planned is left alone until its last
    block has passed; what `PERCENT-COMPLETE` says is done is not planned
    again.
  - A block whose marker you remove becomes an ordinary event.
  - **Done** is set in the task app only: when a to-do, subtask or
    checklist item is done (or a to-do deleted), its future blocks are
    deleted. Past blocks stay as a record; with
    `writing.delete_past_blocks` (default off) the past blocks of what is
    done are deleted too.
  - `writing.dry_run` plans and reports what would be written, but writes
    nothing. `status.json` reports what was written under `plan.writes`.
- **Push notifications** (`notifications.ntfy`, off unless `enabled`): the
  worker publishes to an [ntfy](https://ntfy.sh) server, as JSON to its
  root URL with `topic`, and with `Authorization: Bearer` if `token` names
  a secret file. Events, each with a switch in `events`: a to-do with no
  time before its due date (`no_time`, on), one planned to end late
  (`late`, on), one without a due date put off past the horizon
  (`deferred`, off), the other conflicts (`other_conflicts`, off), errors
  reading the task lists or calendars (twice in a row) or writing the
  blocks, and when they are over (`errors`, on), and a block starting
  within `block_soon_minutes` (`block_soon`, off, default 5). Each is told
  once when it starts, not on every planning run; new ones of a kind are
  sent as one message. What was told is kept in `notifications.json` in
  the data directory, so a restart repeats nothing. With
  `include_titles: false` a message names no task. Messages are sent in
  the background and never hold up planning; one that fails is logged and
  dropped. Only the worker talks to ntfy.
- `recupero schema instance` and `recupero schema status` print the JSON
  Schemas, which are also checked in under [`schema/`](schema/).
- [`deploy/`](deploy/) holds an example configuration and an example Compose
  file with the worker and the configuration UI.

## Configuration UI

`recupero-web` (image `ghcr.io/recupero-app/recupero-web`) is Recupero's
web interface. Its configuration pages edit `instance.json` in the browser
and show what the worker is doing. It runs next to the worker, in a
container of its own; Recupero works without it.

It has two areas behind one login: the configuration pages described
below, and the task area under `/pwa/` (from `ui/site/pwa/`) for
fine-tuning single to-dos. After the login a visit starts in the task area,
or on the Status page, which lists the setup steps, until an account, a
task list and a target calendar are saved.
*Tasks* in the sidebar and *Settings* in the task area switch between the
two.

- **Task area:** lists the open to-dos as the worker last read them (in the
  order of their next planned block, then the soonest due first; with a
  filter) and shows and changes Recupero's
  controls of each (`X-RECUPERO-*`: not planned, estimate, context, splitting,
  shortest part, longest block, rhythm, travel time, only on one day, time
  of day). A control that is not set says what applies instead. Durations
  are shown as `1 h 30 min` and typed as that, `90`, `1:30` or the
  iCalendar form the worker stores (`PT1H30M`). A to-do changes only when
  its *Save* is pressed: the browser sends only the changed controls with
  the to-do's `ETag` as `If-Match` to recupero-web, which passes them on
  to the worker (`PUT /api/tasks/<uid>/controls`, read with
  `GET /api/tasks`). The worker reads the to-do fresh, changes only those
  properties and `LAST-MODIFIED`, and refuses with 409 if it was changed
  meanwhile; the page then offers to read the list again. The task list
  also holds the blocks of each to-do (`blocks`). Rescheduling a block
  deletes it (`DELETE /api/blocks/<uid>`), so its time is planned anew;
  resetting a to-do deletes all its blocks that have begun
  (`POST /api/tasks/<uid>/reset`), so none of it counts as done any more,
  for when a planned block was not used for the task. The worker deletes
  only on such a request, only blocks that still have the `ETag` it knows
  (else 409) and nothing in a dry run. In the task area, an open to-do lists
  these blocks (done, now, planned) with *Reschedule* on each and *Reset
  progress* for those that have begun; both ask first. The browser never
  talks to CalDAV and never sees a password. The task area is a PWA: a
  service worker (`ui/site/pwa/sw.js`) keeps the app shell, so it opens
  without a network and says it is offline there; it never keeps an answer
  of `/api` and never writes later.
- **Pages:** status, accounts (with a connection test), task lists and
  calendars, contexts and working hours, planning (with rhythms), travel
  time, category rules, notifications, sync and writing, a JSON page for the whole file, a
  history of backups, a preview, and the login. Changes on several pages
  are kept as a draft in the browser until they are saved.
- **Task lists and calendars** are chosen from a list: the connection test
  of the account finds its calendars, and the page offers those that can
  hold to-dos or events. A path typed by hand still works; a whole URL on
  the account's server is turned into its path.
- **Saving:** the browser checks input as it is typed; the UI checks the
  whole file with the worker's own rules (`recupero_config::parse`) before
  it writes it, atomically. The worker picks it up by itself. If the file
  was changed meanwhile, for example by hand, the UI shows the difference
  and saves only on *Overwrite anyway*. Before every save that changes the
  file, it keeps the file as it was as `instance.json.<UTC time>.backup`; the
  history page lists, compares, restores and deletes them.
- **Backup retention:** by default all backups are kept. `RECUPERO_WEB_BACKUPS`
  (`--backups`) limits them: `30` keeps the newest 30, `30d` those of the last
  30 days, `0` all of them. Older ones are removed at the next save. An
  unknown value stops the UI at start.
- **Secrets:** the UI only names secret files; it never shows or stores a
  password. The worker reports secret files that are missing
  (`config.missing_secrets` in `status.json`). See
  [Connection test and preview](#connection-test-and-preview) for how the
  worker uses them on the UI's behalf.
- **Preview:** the worker plans with the edited configuration, saved or
  not, and writes nothing; its accounts must be saved as they are. The UI
  draws the result as a calendar with the blocks' titles, a week at a
  time or as a list. The first week starts today, the others on the first
  day of the week of the browser's language; a week wider than the page
  scrolls sideways and can be enlarged over the whole window. Optionally (off
  by default) the worker also writes the
  blocks to a temporary calendar on the server (`MKCALENDAR`), deleted
  after 30 minutes or when discarded; servers that cannot create calendars
  are reported as such.
- **Login:** a token and a TOTP code (authenticator app), then a session
  cookie (`HttpOnly`, `SameSite=Strict`, `Secure` over HTTPS; see
  *Secure cookie* below). Give them as files
  (`RECUPERO_WEB_TOKEN_FILE`, `RECUPERO_WEB_TOTP_FILE`, the TOTP secret in
  base32; a token of at least 16 characters and a secret of at least
  128 bits, that is 26 base32 characters, or the UI does not start), or the UI makes them at its first start, prints them once to its
  log and keeps them in its state volume (`/state/login.json`; delete it to
  start over). Each code works once, also across restarts: the last one
  used is kept in `/state/totp-step`, and if it cannot be saved, the login
  is refused. Failed logins, replayed codes too, count per client (IP address, IPv6 /64):
  after five, that client waits a minute, twice as long after each further
  failure, up to an hour. All clients together may fail 100 times, then
  once per 36 seconds. So one client guessing cannot lock you out.
  `RECUPERO_WEB_AUTH=none` turns the login off, only for a UI behind
  something that already checks access.
- **Security:** a strict Content Security Policy (everything from the UI
  itself, nothing inline, no frames), CSRF token and origin check on every
  change, no external assets: [markdown-pages.js](https://github.com/schreibtischhelden/markdown-pages.js)
  and its libraries are installed from `ui/package-lock.json` (updated by
  Dependabot) into the image. The pages are Markdown with `:::form` blocks
  in `ui/site/`; `ui/site/assets/configui-specs.js` maps the form fields to keys
  of `instance.json`. Texts of the scripts are in
  `ui/site/assets/i18n/en.json`, ready for translations.
- **Caching and compression:** every file of the site has an `ETag` and
  `Cache-Control: no-cache`, so the browser asks each time and an unchanged
  file costs only headers. Text files go out as brotli or gzip, whichever
  the request's `Accept-Encoding` allows, from copies made at image build;
  browsers ask for brotli only over HTTPS or from `localhost`.
- **Allowed hosts:** the UI answers only to the hosts on its list (by
  default `localhost`, `127.0.0.1` and `[::1]` with its port), against DNS
  rebinding; see [below](#allowed-hosts-of-the-configuration-ui).
- **Behind a reverse proxy:** put the public name on the list of allowed
  hosts (`RECUPERO_WEB_ALLOWED_HOSTS`). The UI accepts a change only if the
  `Origin` of the request is an allowed host, and refuses everything else
  with 403. Set `RECUPERO_WEB_TRUSTED_PROXIES` (`--trusted-proxy`) to the
  proxy's address or network, such as `172.16.0.0/12`, so that failed
  logins count per client: only then does the UI read the client from
  `X-Forwarded-For`, and only from requests the proxy sends. Without it,
  every client behind the proxy shares one count.
- **Secure cookie:** the UI itself serves plain HTTP only. By default
  (`RECUPERO_WEB_SECURE_COOKIE` unset or `auto`) it marks the session
  cookie `Secure` on a request that a trusted proxy marks with
  `X-Forwarded-Proto: https` (of a list, the first entry), and leaves it
  off on any other, such as a request straight to its port. The header
  counts only from the trusted proxies. So one UI serves HTTPS through the
  proxy and plain HTTP on its own port. `true` (or `--secure-cookie`
  alone) marks the cookie always, `false` never; `yes`/`no`, `on`/`off`
  and `1`/`0` work as well.
- **Task titles and category names** reach the UI only from the worker's
  memory, through its internal API; neither writes them to disk or to the
  log.

### Supported browsers

The UI targets [Baseline widely available](https://web.dev/baseline): Chrome,
Edge, Firefox and Safari (desktop and mobile) as they were released in the
last two and a half years. Older browsers are not supported.

### The worker's internal API

The UI talks to the worker over a small HTTP API (JSON, under `/v1`):
status, the current plan with titles, the categories in use on the server,
the connection test, the preview and its temporary calendar, and the open
to-dos with their controls and blocks (`/v1/tasks`, changed with
`PUT /v1/tasks/<uid>/controls` and `If-Match`), rescheduling a block
(`DELETE /v1/blocks/<uid>`) and resetting a to-do
(`POST /v1/tasks/<uid>/reset`). The
documents are described in
`crates/recupero-config/src/api.rs`. It listens on `127.0.0.1:8081` by
default (`RECUPERO_API_ADDR`, `off` to turn it off); in Compose it listens
on a network of its own (`internal`, no route out) that only the UI joins,
and is never published.

**Every request needs the worker's key** as `Authorization: Bearer <key>`,
compared in constant time; a request without it gets 401. At its first start the worker
makes a random 256-bit key in `RECUPERO_API_KEY_FILE` (default
`/api-key/key`, a volume of its own, readable by UID 65532 only); the UI
mounts that volume read-only and reads the same variable. The key is
never logged. To change it, delete the file and restart the worker: the
UI reads the file again when the worker refuses the old key. The health
check (8080) needs no key.

### Connection test and preview

Only the worker reads the secrets directory, so it runs the connection
test and the preview for the UI. The browser never talks to a CalDAV
server. So that a session in the UI cannot send a secret to a server of
its choosing:

- **Secrets stay with their accounts.** A test names an account of the
  saved `instance.json` by id; the worker then uses that account's secret
  file only with the URL and user name saved with it. An account that is
  not saved yet, or is changed, is tested with a password typed once in
  the UI: it goes with that one request, is never stored or logged, and
  the password field is write-only. A preview refuses accounts that differ
  from the saved ones. A request cannot pair a URL with a secret file.
- **Redirects** are followed only on the same scheme, host and port, at
  most five times per request, and the credentials are sent only there.
  Writes (`PUT`, `DELETE`, `MKCALENDAR`) follow no redirect at all.
- **TLS** is always verified, against the Mozilla root certificates built
  into the image; there is no switch to turn that off. Servers in the LAN
  with a certificate of their own need a certificate from a public CA, a
  reverse proxy that has one, or plain `http://` inside a trusted network.
  An explicit per-account option for a custom CA may come later; a global
  "insecure" switch will not.
- **The answer is a summary:** whether the server answered, whether it
  accepted the credentials, the calendars found with their paths, display
  names and kinds, and an error category. No body or header of the
  server's answers reaches the UI, and the log names only whether a saved
  or a new account was tested and the outcome.
- **Rate limit:** at most five connection tests a minute (then 429); one
  preview at a time (409).

What this does not cover: whoever can save the configuration can still
point an account to another URL, and the worker then uses its secret
there. Saving is limited to logged-in users and leaves a backup of every
earlier version (see the history page).

**Later, with more than one tenant:** the internal API has one key and
trusts every request that carries it. Before one worker serves several
users, each UI instance will need a key of its own, and each request will
carry the tenant whose accounts and secrets it may use. This is planned,
not built.

### Ports

| Port | Service | Variable | Default bind | Published |
| --- | --- | --- | --- | --- |
| 8080 | Worker health check (`GET /healthz`) | `RECUPERO_HEALTH_ADDR` | `0.0.0.0:8080` | no, used inside the container |
| 8081 | Worker internal API for the UI | `RECUPERO_API_ADDR` | `127.0.0.1:8081` | never |
| 8082 | Configuration UI | `RECUPERO_WEB_ADDR` | `127.0.0.1:8082` (image: `0.0.0.0:8082`) | on the host's loopback in the example; behind a reverse proxy with HTTPS otherwise |

Each port can be changed and mapped freely; these defaults keep them apart.

### Allowed hosts of the configuration UI

The configuration UI answers only requests whose `Host` header is on its
list of allowed hosts. Any other host gets `421 Misdirected Request`; only
`GET /healthz` answers to every host. This applies with every login mode
and guards against DNS rebinding: a foreign web page whose name resolves
to the UI's address must not drive the UI, for example to point an account
at its own server so that the worker sends the credentials there. With
`--auth none` this check is the only thing that stops such a page.

- **Default:** `localhost`, `127.0.0.1` and `[::1]`, each with the port of
  `--addr` (8082 by default). Open the UI as `http://localhost:8082`.
- **Your own list:** `--allowed-hosts` or `RECUPERO_WEB_ALLOWED_HOSTS`, a
  comma-separated list that replaces the default. An entry is a name or IP
  address, with or without a port: `ui.example` allows it on any port,
  `192.0.2.20:8082` only on that port. List the names you type in the
  browser's address bar. When a container maps the port to another one
  (`9000:8082`), list the port the browser uses (`localhost:9000`).
- **Changes** need the same: their `Origin` must be an allowed host too,
  besides the session's CSRF token.
- **Behind a reverse proxy**, list the public name the browser uses, for
  example `RECUPERO_WEB_ALLOWED_HOSTS=ui.example`. If the proxy passes
  that name on as `Host` (nginx: `proxy_set_header Host $host;`, Caddy and
  Traefik do so by default), that is all. If it rewrites `Host` to the
  upstream address, list that address too, such as
  `ui.example,recupero-web:8082`.

### Dashboard widget

`GET /api/widget` of the configuration UI gives a short, read-only summary
for dashboards such as [Homepage](https://gethomepage.dev): the next block,
today's blocks and hours, the open, deferred and overdue tasks, conflicts,
and whether the worker needs attention.

- **Off by default.** Turn it on with a token file of its own:
  `--widget-token-file` or `RECUPERO_WEB_WIDGET_TOKEN_FILE`. The file holds
  32 to 256 visible ASCII characters, for example from
  `openssl rand -hex 32`. It is read for every request, so a new token
  works at once.
- **Only this route.** A request needs `Authorization: Bearer <token>`.
  The token opens nothing else, and a login session does not open this
  route. Wrong tokens are throttled per client like logins, on a count of
  their own, so a dashboard with an old token does not lock you out.
- **Task titles** are part of the summary. Leave them out with
  `--widget-titles off` (`RECUPERO_WEB_WIDGET_TITLES=off`) when others can
  see the dashboard.
- **Host:** the dashboard must call the UI by an allowed host (see above).
  In Compose, join Homepage to the `web` network and add `web:8082` to
  `RECUPERO_WEB_ALLOWED_HOSTS`, or call the UI through your reverse proxy.

The answer (times in RFC 3339, UTC; durations in seconds; `null` while
unknown):

```json
{
  "state": "ok",
  "version": "0.1.0",
  "updated_at": "2026-12-15T09:59:00Z",
  "planned_at": "2026-12-15T09:58:00Z",
  "last_sync_at": "2026-12-15T09:58:00Z",
  "next_block": { "title": "Write report", "start": "2026-12-15T10:30:00Z", "end": "2026-12-15T11:30:00Z" },
  "today": {
    "block_count": 3,
    "planned_seconds": 9000,
    "remaining_seconds": 3600,
    "blocks": [
      { "title": "Write report", "start": "2026-12-15T10:30:00Z", "end": "2026-12-15T11:30:00Z" }
    ]
  },
  "open_tasks": 12,
  "scheduled_tasks": 9,
  "deferred_tasks": 2,
  "overdue_tasks": 0,
  "conflicts": 1
}
```

`state` is `ok`, `attention` (a problem with the configuration, a secret,
reading or writing; the status page tells which) or `starting` (the worker
has not reported yet). `today` counts the blocks of the current day in the
configuration's time zone; travel blocks are listed in `today.blocks` with
`"travel": "to"` or `"back"`, but not counted. If the worker cannot be
reached, the answer is `502`.

A Homepage `services.yaml` entry with the `customapi` widget, the token in
the environment variable `HOMEPAGE_VAR_RECUPERO_TOKEN` of the Homepage
container:

```yaml
- Planning:
    - Recupero:
        href: https://ui.example
        siteMonitor: http://web:8082/healthz
        widget:
          type: customapi
          url: http://web:8082/api/widget
          refreshInterval: 60000
          headers:
            Authorization: Bearer {{HOMEPAGE_VAR_RECUPERO_TOKEN}}
          mappings:
            - field: next_block.start
              label: Next block
              format: relativeDate
            - field: today.planned_seconds
              label: Today
              format: duration
            - field: deferred_tasks
              label: Deferred
              format: number
            - field: conflicts
              label: Conflicts
              format: number
```

Today's blocks as a list instead:

```yaml
        widget:
          type: customapi
          url: http://web:8082/api/widget
          refreshInterval: 60000
          headers:
            Authorization: Bearer {{HOMEPAGE_VAR_RECUPERO_TOKEN}}
          display: dynamic-list
          mappings:
            items: today.blocks
            name: title
            label: start
            format: date
            timeStyle: short
            limit: 5
```

## Development

You need either a Rust toolchain (the version is pinned in
`rust-toolchain.toml`) or Docker.

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
docker build --tag recupero .
```

How long the planner takes for 50, 200 and 500 to-dos over four weeks, as a
first plan and planned again around its own blocks (not part of the normal
test run, about a minute with the build):

```sh
cargo test --release --locked -p recupero-planner --test speed -- --ignored --nocapture
```

The parsers of server data (calendar objects, `multistatus` answers,
recurrence rules, durations) are fuzzed with
[cargo-fuzz](https://rust-fuzz.github.io/book/cargo-fuzz.html); the targets
are in [`fuzz/`](fuzz/). `cargo test` replays the stored inputs in
`fuzz/seeds/`, and a weekly workflow fuzzes every target. To run one
locally (Linux or macOS, with rustup; the nightly toolchain of
`fuzz/rust-toolchain.toml` is used inside `fuzz/`):

```sh
cargo install --locked cargo-fuzz
cd fuzz
mkdir -p corpus/ical
cargo fuzz run --fuzz-dir . ical corpus/ical seeds/ical -- -max_total_time=300
```

The other targets are `xml`, `recurrence` and `duration`. A finding is
written to `fuzz/artifacts/`; fix it and add the input to
`fuzz/seeds/<target>/`, so that it stays fixed.

Both binaries carry the version of their build: `RECUPERO_VERSION` at
compile time, which the image workflows pass as a build argument (`0.1.0` for
a release, `edge (<short commit>)` for an edge build). Without it, a build
reports the crate's version with `-dev`. The worker writes it to
`worker.version` in `status.json`; the UI shows its own and the worker's
below its menu, after login.

```sh
docker build --build-arg RECUPERO_VERSION=0.1.0 --tag recupero .
```

The schema files are generated from the types in `crates/recupero-config`. A
test fails if they differ. After a deliberate change, regenerate them:

```sh
UPDATE_SCHEMA=1 cargo test -p recupero-config --test schema
```

Released versions are frozen: [`schema/released/`](schema/released/) keeps
the schema of every released version (`instance-v3`, `status-v2` since
0.1.0), and a test fails if the schema changes while `SCHEMA_VERSION` or
`STATUS_SCHEMA_VERSION` still names a released version. Both schemas reject
unknown keys, so any change, even a new optional key, needs the next
version. Copy the new schema into `schema/released/` when it is released.

For CalDAV work, use the
[sandbox](https://github.com/schreibtischhelden/caldav-sandbox-baikal):
mock servers with test data (Baïkal with a test account and sample
to-dos), for development and tests only. Clone it next to this repository
and start it (Docker Engine 25 or later):

```sh
git clone https://github.com/schreibtischhelden/caldav-sandbox-baikal.git
cd caldav-sandbox-baikal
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
set -a; . ../caldav-sandbox-baikal/sandbox.env; set +a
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

### Words in the interface

One word for one thing, in the texts of `ui/site/`:

| Term | Meaning | Not |
| ---- | ------- | --- |
| to-do | What there is to do, a `VTODO` | task |
| task list | The list on the server that holds to-dos | collection |
| calendar | The collection on the server that holds events | collection |
| block | The time Recupero books for a to-do | slot |
| event | An appointment in a calendar | appointment |

A button names a verb and its object, and its confirmation uses the same verb.

### Adding a language

English is the only language so far. The page takes the stored choice, then the
browser's languages, then English, and sets it on the document, the texts and
the dates.

1. Add the tag to `window.RecuperoLanguages` in `ui/site/assets/setup.js`, after
   `en`.
2. Add `ui/site/assets/i18n/<tag>.json` with the keys of `en.json`. A missing key
   shows in English. A text that counts has one form for each plural category of
   the language, such as `{ "one": "{count} day", "other": "{count} days" }`.
3. Add the Markdown pages and menus you translate beside the English ones, with
   the tag before the extension: `pages/accounts-<tag>.md`, `header-<tag>.md`,
   `menu-<tag>.json`, `README-<tag>.md`. A file that is missing shows in English.
4. Add the new files of the task area to the shell list in `ui/site/pwa/sw.js`,
   so that it opens in that language without a network.

### Working on the configuration UI

The UI's pages and scripts are in `ui/site/`; markdown-pages.js and its
libraries come from npm (`ui/package.json`, a pinned Git tag). The image
build assembles them; for a local run, assemble them yourself (Node 26):

```sh
(cd ui && npm ci --ignore-scripts)
sh ui/scripts/assemble.sh /tmp/recupero-site
cargo run -p recupero -- worker &
RECUPERO_WEB_SITE_DIR=/tmp/recupero-site RECUPERO_CONFIG_DIR=config \
  RECUPERO_WEB_STATE_DIR=/tmp/recupero-web-state cargo run -p recupero-web -- serve
docker build --target web --tag recupero-web .
```

`cargo test -p recupero-web` tests the UI's HTTP layer with a temporary
configuration. `scripts/ci-web-sandbox.sh` starts a worker and the UI
against the sandbox (with `writing.dry_run`) and runs
`cargo test -p recupero-web --features sandbox-tests --test sandbox`
against them: login, connection test, preview, saving, conflicts and
backups. It needs the variables above and `RECUPERO_WEB_SITE_DIR`.

Before a commit, the scripts pass Biome (lint and format, `ui/biome.jsonc`) and
the type check of `tsc` (`ui/tsconfig.json`, not `strict`), as the `lint`
workflow runs them:

```sh
(cd ui && npm ci --ignore-scripts && npx biome ci --error-on-warnings . && npx tsc --noEmit)
```

`npx biome check --write .` in `ui/` formats the files and applies the safe fixes.

The scripts have unit tests that need Node only (`npm test` in `ui/`). The
layout test drives the configuration and the task area in Chromium, Firefox
and WebKit against a running recupero-web without a login; it makes up the
answers of the worker it needs:

```sh
(cd ui && npm test)
docker run -d -p 127.0.0.1:8082:8082 -e RECUPERO_WEB_AUTH=none recupero-web
(cd ui && npx playwright install chromium firefox webkit && RC_WEB_URL=http://127.0.0.1:8082/ npm run test:layout)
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
