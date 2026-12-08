#!/bin/sh
# Checks the running Baïkal mock over CalDAV with curl: discovers the
# calendars with PROPFIND and fetches the sample to-dos with REPORT.
# Exits non-zero if anything is missing. Needs curl and grep.
set -eu

base="${BAIKAL_URL:-http://127.0.0.1:${BAIKAL_PORT:-8800}/dav.php}"
user="${BAIKAL_USER:-alex}"
pass="${BAIKAL_PASSWORD:-recupero-dev}"
home="$base/calendars/$user"

fail() {
  echo "check: FAIL: $*" >&2
  exit 1
}

dav() {
  method="$1" depth="$2" url="$3" body="$4"
  curl -fsS -u "$user:$pass" -X "$method" -H "Depth: $depth" \
    -H 'Content-Type: application/xml; charset=utf-8' --data "$body" "$url"
}

count() {
  printf '%s' "$1" | grep -c "$2" || true
}

# 1. Calendar home: both collections, tasks supports VTODO.
home_xml=$(dav PROPFIND 1 "$home/" '<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:prop>
    <d:displayname/>
    <d:resourcetype/>
    <c:supported-calendar-component-set/>
  </d:prop>
</d:propfind>')
printf '%s' "$home_xml" | grep -q "/calendars/$user/tasks/" || fail "no tasks calendar"
printf '%s' "$home_xml" | grep -q "/calendars/$user/personal/" || fail "no personal calendar"
printf '%s' "$home_xml" | grep -q 'name="VTODO"' || fail "no calendar supports VTODO"
echo "check: PROPFIND $home/ ok (tasks, personal; VTODO supported)"

# 2. All to-dos in the tasks calendar.
all=$(dav REPORT 1 "$home/tasks/" '<?xml version="1.0" encoding="utf-8"?>
<c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:prop><d:getetag/><c:calendar-data/></d:prop>
  <c:filter>
    <c:comp-filter name="VCALENDAR"><c:comp-filter name="VTODO"/></c:comp-filter>
  </c:filter>
</c:calendar-query>')
n_all=$(count "$all" 'BEGIN:VTODO')
[ "$n_all" -eq 7 ] || fail "expected 7 VTODOs, got $n_all"
for field in 'DUE:' 'DUE;VALUE=DATE:' 'PRIORITY:' 'X-ESTIMATED-DURATION:' 'DURATION:' 'STATUS:COMPLETED'; do
  printf '%s' "$all" | grep -q "$field" || fail "no VTODO with $field"
done
if printf '%s' "$all" | grep -q '{{'; then fail "unexpanded date placeholder"; fi
echo "check: REPORT calendar-query VTODO ok ($n_all to-dos)"

# 3. Only open to-dos (no COMPLETED property).
open=$(dav REPORT 1 "$home/tasks/" '<?xml version="1.0" encoding="utf-8"?>
<c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:prop><d:getetag/><c:calendar-data/></d:prop>
  <c:filter>
    <c:comp-filter name="VCALENDAR">
      <c:comp-filter name="VTODO">
        <c:prop-filter name="COMPLETED"><c:is-not-defined/></c:prop-filter>
      </c:comp-filter>
    </c:comp-filter>
  </c:filter>
</c:calendar-query>')
n_open=$(count "$open" 'BEGIN:VTODO')
[ "$n_open" -eq 6 ] || fail "expected 6 open VTODOs, got $n_open"
echo "check: REPORT open VTODOs ok ($n_open to-dos)"

echo "check: all good"
