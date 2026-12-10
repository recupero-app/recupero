# Task lists & calendars

Each entry names a calendar of one of your [accounts](?page=accounts) on
the CalDAV server. **Path** is where that calendar lives on the server:
the part of its address after the server name, starting with `/`, such as
`/dav.php/calendars/alex/default/`. You rarely need to type it: choose the
account, click **Find the calendars of account …**, and pick the calendar
from the list. If you paste the calendar's whole address, the part after
the server name is kept.

## Task lists

Where the to-dos come from. Without a path, every task list of the
account is read.

<div data-rc-list="0"></div>

:::form
ID* = ___
Account* = ___
Path = ___
[[ Apply task list ]]
:::

## Calendars

Calendars whose events are busy time. The **target** calendar is where
Recupero writes its blocks; there can be only one. It may be the same
calendar as a task list, if the server keeps events and to-dos together.

<div data-rc-list="1"></div>

:::form
ID* = ___
Account* = ___
Path* = ___
Role = (x) busy () target
Busy = {auto -> auto: free events do not block, always -> always: every event blocks, never -> never: no event blocks}
[[ Apply calendar ]]
:::

<div data-rc-view="collections"></div>
