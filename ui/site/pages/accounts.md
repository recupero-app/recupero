# Accounts

The CalDAV servers Recupero connects to. The password is never saved
here: name the file in the worker's secrets directory that holds it.
**Test connection** lets the worker connect and lists the calendars it
finds. A saved account is tested with its secret file, and only with the
URL and user name saved with it. An account that is new or changed asks
for its password once; it is used for that test only and stored nowhere.

<div data-rc-list="0"></div>

:::form
ID* = ___
CalDAV URL* = ___:url
User name* = ___
Password secret file* = ___
[[ Apply account ]]
:::

<div data-rc-view="caldav-test"></div>
