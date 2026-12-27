# Notifications

Push notifications to your phone or desktop through an
[ntfy](https://ntfy.sh) server, your own or a public one. Nothing is sent
unless **Send notifications** is on; then **Server URL** and **Topic** are
needed.

The switches below the priority choose which events notify. Each event is
told once, when it starts, not on every planning run.

:::form
Send notifications = [] yes
Server URL = ___
Topic = ___
Token secret file = ___
Priority = {min -> min, low -> low, default -> default, high -> high, urgent -> urgent}
To-do titles in messages = [x] yes
No time = [x] yes
Late = [x] yes
Put off = [] yes
Other conflicts = [] yes
Errors = [x] yes
Block starts soon = [] yes
Minutes before a block = ___:number
:::
