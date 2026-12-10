# Task lists & calendars

## Task lists

Where the to-dos come from. Without a collection, every task list of the
account is read.

<div data-rc-list="0"></div>

:::form
ID* = ___
Account* = ___
Collection = ___
[[ Save task list ]]
:::

## Calendars

Calendars whose events are busy time. The **target** calendar is where
Recupero writes its blocks; there can be only one.

<div data-rc-list="1"></div>

:::form
ID* = ___
Account* = ___
Collection* = ___
Role = (x) busy () target
Busy = {auto -> auto: free events do not block, always -> always: every event blocks, never -> never: no event blocks}
[[ Save calendar ]]
:::

<div data-rc-view="collections"></div>
