//! Helpers shared by the tests that use `fixtures/`: copies of the to-dos of
//! the sandbox's default scenario
//! (github.com/schreibtischhelden/caldav-sandbox-baikal,
//! `scenarios/default/tasks/`). The `sandbox` test checks that the copies
//! still match the sandbox.

// Each test crate uses only some of these helpers.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use jiff::civil;

/// Replaces `{{DAY+n}}` and `{{DAY-n}}` with the date `n` days after or
/// before `seed_date` as `YYYYMMDD` and makes line ends CRLF, as the
/// sandbox's seed script does.
pub fn expand(template: &str, seed_date: civil::Date) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(start) = rest.find("{{DAY") {
        out.push_str(&rest[..start]);
        let end = rest[start..]
            .find("}}")
            .map(|i| i + start)
            .expect("unterminated {{DAY placeholder");
        let offset: i32 = rest[start + 5..end]
            .parse()
            .expect("placeholder offset must be like +3 or -2");
        let day = seed_date
            .checked_add(jiff::Span::new().days(offset))
            .unwrap();
        out.push_str(&day.strftime("%Y%m%d").to_string());
        rest = &rest[end + 2..];
    }
    out.push_str(rest);
    out.replace("\r\n", "\n").replace('\n', "\r\n")
}

/// All fixture files as (file name, template), sorted by name.
pub fn fixtures() -> Vec<(String, String)> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut files: Vec<(String, String)> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "ics"))
        .map(|path| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            (name, fs::read_to_string(&path).unwrap())
        })
        .collect();
    files.sort();
    files
}

/// The properties of each `VTODO` in an iCalendar text, by `UID`, in a
/// normalised form for comparing meaning rather than bytes: lines
/// unfolded, names and parameter names upper case, parameters sorted,
/// properties sorted. Nested components such as `VALARM` are left out.
pub fn vtodo_properties(ics: &str) -> BTreeMap<String, Vec<String>> {
    let mut lines: Vec<String> = Vec::new();
    for raw in ics.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        match (raw.strip_prefix([' ', '\t']), lines.last_mut()) {
            (Some(rest), Some(last)) => last.push_str(rest),
            _ => lines.push(raw.to_owned()),
        }
    }

    let mut out = BTreeMap::new();
    let mut stack: Vec<String> = Vec::new();
    let mut props: Vec<String> = Vec::new();
    for line in lines.iter().filter(|l| !l.trim().is_empty()) {
        let (name, rest) = normalise(line);
        match name.as_str() {
            "BEGIN" => {
                if rest.eq_ignore_ascii_case(":VTODO") {
                    props.clear();
                }
                stack.push(rest.to_ascii_uppercase());
            }
            "END" => {
                if stack.pop().as_deref() == Some(":VTODO") {
                    props.sort();
                    let todo = props
                        .iter()
                        .find_map(|p| p.strip_prefix("UID:"))
                        .expect("VTODO without UID")
                        .to_owned();
                    out.insert(todo, std::mem::take(&mut props));
                }
            }
            _ if stack.last().is_some_and(|c| c == ":VTODO") => {
                props.push(format!("{name}{rest}"));
            }
            _ => {}
        }
    }
    out
}

/// Splits a content line into its upper-case name and the rest
/// (`;PARAM=value...:value`) with parameter names upper case and
/// parameters sorted.
fn normalise(line: &str) -> (String, String) {
    let mut in_quotes = false;
    let colon = line
        .char_indices()
        .find(|&(_, c)| {
            if c == '"' {
                in_quotes = !in_quotes;
            }
            c == ':' && !in_quotes
        })
        .map_or(line.len(), |(i, _)| i);
    let (head, value) = line.split_at(colon);
    let mut parts = head.split(';');
    let name = parts.next().unwrap_or_default().trim().to_ascii_uppercase();
    let mut params: Vec<String> = parts
        .map(|p| match p.split_once('=') {
            Some((k, v)) => format!("{}={v}", k.trim().to_ascii_uppercase()),
            None => p.to_ascii_uppercase(),
        })
        .collect();
    params.sort();
    let mut rest = String::new();
    for p in &params {
        rest.push(';');
        rest.push_str(p);
    }
    rest.push_str(value);
    (name, rest)
}

/// A readable list of the differences between the to-dos of the fixtures
/// and those of the sandbox, empty if they mean the same.
pub fn diff(
    fixtures: &BTreeMap<String, Vec<String>>,
    sandbox: &BTreeMap<String, Vec<String>>,
) -> String {
    use std::fmt::Write;

    let mut out = String::new();
    let todos: std::collections::BTreeSet<&String> =
        fixtures.keys().chain(sandbox.keys()).collect();
    for todo in todos {
        match (fixtures.get(todo), sandbox.get(todo)) {
            (Some(_), None) => writeln!(out, "UID {todo}: only in the fixtures").unwrap(),
            (None, Some(_)) => writeln!(out, "UID {todo}: only in the sandbox").unwrap(),
            (Some(ours), Some(theirs)) if ours != theirs => {
                writeln!(out, "UID {todo}:").unwrap();
                for p in ours.iter().filter(|p| !theirs.contains(p)) {
                    writeln!(out, "  - fixture: {p}").unwrap();
                }
                for p in theirs.iter().filter(|p| !ours.contains(p)) {
                    writeln!(out, "  + sandbox: {p}").unwrap();
                }
                if ours.iter().all(|p| theirs.contains(p))
                    && theirs.iter().all(|p| ours.contains(p))
                {
                    writeln!(out, "  a property appears a different number of times").unwrap();
                }
            }
            _ => {}
        }
    }
    out
}
