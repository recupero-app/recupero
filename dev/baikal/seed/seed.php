<?php
// Seeds the Baïkal mock: configuration, SQLite schema, test user and sample
// data. It runs in the one-shot `seed` service of compose.yaml, inside the
// Baïkal image, and uses sabre/dav's own PDO backend so the stored objects
// look exactly like ones written over CalDAV.
//
// Idempotent: if the database already exists, nothing is changed. To start
// over, remove the volumes (see reset.sh).

declare(strict_types=1);

const SEED_DIR    = '/seed';
const BAIKAL_ROOT = '/var/www/baikal';
const CONFIG_FILE = BAIKAL_ROOT . '/config/baikal.yaml';
const DB_FILE     = BAIKAL_ROOT . '/Specific/db/db.sqlite';
const INSTALL_LOCK = BAIKAL_ROOT . '/Specific/INSTALL_DISABLED';
const REALM       = 'BaikalDAV';

// Test account. Public test values, documented in README.md.
const USERNAME = 'alex';
const PASSWORD = 'recupero-dev';

// Collections: URI => [display name, components, seed folder].
const CALENDARS = [
    'tasks'    => ['Tasks', ['VTODO'], 'tasks'],
    'personal' => ['Personal', ['VEVENT'], 'personal'],
];

require BAIKAL_ROOT . '/vendor/autoload.php';

function say(string $msg): void
{
    fwrite(STDOUT, "seed: $msg\n");
}

// Sample dates are relative to the seed date, so the data never goes stale:
// `{{DAY+3}}` becomes the date three days after it as YYYYMMDD (UTC). The
// seed date is today unless SEED_DATE (YYYY-MM-DD) is set.
function seedDate(): DateTimeImmutable
{
    $utc = new DateTimeZone('UTC');
    $env = getenv('SEED_DATE');
    if ($env === false || $env === '') {
        return new DateTimeImmutable('today', $utc);
    }
    $date = DateTimeImmutable::createFromFormat('!Y-m-d', $env, $utc);
    if ($date === false || $date->format('Y-m-d') !== $env) {
        fwrite(STDERR, "seed: SEED_DATE must be YYYY-MM-DD, got '$env'\n");
        exit(1);
    }
    return $date;
}

function expandDates(string $data, DateTimeImmutable $base): string
{
    return preg_replace_callback(
        '/\{\{DAY([+-]\d+)\}\}/',
        fn (array $m) => $base->modify($m[1] . ' days')->format('Ymd'),
        $data
    );
}

if (!is_file(CONFIG_FILE)) {
    copy(SEED_DIR . '/baikal.yaml', CONFIG_FILE) or exit(1);
    say('wrote ' . CONFIG_FILE);
}

// Lock the web installer, as Baïkal does after a manual installation.
if (!is_file(INSTALL_LOCK)) {
    touch(INSTALL_LOCK) or exit(1);
}

if (is_file(DB_FILE)) {
    say('database exists, nothing to do (run reset.sh to start over)');
    exit(0);
}

$base = seedDate();
say('seed date ' . $base->format('Y-m-d'));

// Build into a temporary file and move it into place at the end, so an
// interrupted run never leaves a half-seeded database behind.
@mkdir(dirname(DB_FILE), 0755, true);
$tmp = DB_FILE . '.tmp';
@unlink($tmp);
$pdo = new PDO('sqlite:' . $tmp, null, null, [PDO::ATTR_ERRMODE => PDO::ERRMODE_EXCEPTION]);
$pdo->exec(file_get_contents(BAIKAL_ROOT . '/Core/Resources/Db/SQLite/db.sql'));

$principal = 'principals/' . USERNAME;
$pdo->prepare('INSERT INTO users (username, digesta1) VALUES (?, ?)')
    ->execute([USERNAME, md5(USERNAME . ':' . REALM . ':' . PASSWORD)]);
$pdo->prepare('INSERT INTO principals (uri, email, displayname) VALUES (?, ?, ?)')
    ->execute([$principal, null, 'Alex (test user)']);
say('created user ' . USERNAME);


$backend = new Sabre\CalDAV\Backend\PDO($pdo);
foreach (CALENDARS as $uri => [$name, $components, $folder]) {
    [$calendarId] = $backend->createCalendar($principal, $uri, [
        '{DAV:}displayname' => $name,
        '{urn:ietf:params:xml:ns:caldav}supported-calendar-component-set'
            => new Sabre\CalDAV\Xml\Property\SupportedCalendarComponentSet($components),
    ]);
    $files = glob(SEED_DIR . "/$folder/*.ics");
    sort($files);
    foreach ($files as $file) {
        // iCalendar wants CRLF line endings; the repository stores LF.
        $data = expandDates(file_get_contents($file), $base);
        $data = str_replace("\n", "\r\n", str_replace("\r\n", "\n", $data));
        Sabre\VObject\Reader::read($data); // fail early on a broken sample
        $backend->createCalendarObject([$calendarId, 0], basename($file), $data);
    }
    say(sprintf('created calendar %s (%s) with %d objects', $uri, implode(',', $components), count($files)));
}

$pdo = null;
rename($tmp, DB_FILE) or exit(1);
say('wrote ' . DB_FILE);
