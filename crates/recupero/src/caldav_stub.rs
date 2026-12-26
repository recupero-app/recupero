//! A `CalDAV` server in memory for tests: collections that can be read,
//! written and taken away, with `sync-collection` if asked for. Only what
//! the worker's own requests need: every report answers with all objects,
//! whatever range it asks for, and writes ignore their conditions.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use recupero_caldav::test_server::{Reply, Seen, TestServer};

/// Looks at each request first and may answer it instead.
type Fault = dyn Fn(&Seen) -> Option<Reply> + Send;

/// The objects by href, each with the number its `ETag` is made of.
pub type Objects = BTreeMap<String, (u64, String)>;

#[derive(Default)]
struct State {
    /// Collections by path, with the component they hold.
    collections: BTreeMap<String, (&'static str, Objects)>,
    /// Counts writes: the change token of every collection, and the next
    /// `ETag`.
    writes: u64,
    fault: Option<Box<Fault>>,
    /// Whether collections have a `sync-token`.
    sync: bool,
    /// When each deleted object went, by href.
    removed: BTreeMap<String, u64>,
}

struct Shared {
    state: Mutex<State>,
    /// Signalled after every request.
    changed: Condvar,
}

pub struct Stub {
    server: TestServer,
    shared: Arc<Shared>,
}

impl Stub {
    /// A server with the empty collections `(path, component)`.
    pub fn start(collections: &[(&str, &'static str)]) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                collections: collections
                    .iter()
                    .map(|&(path, component)| (path.to_owned(), (component, Objects::new())))
                    .collect(),
                ..State::default()
            }),
            changed: Condvar::new(),
        });
        let served = Arc::clone(&shared);
        Self {
            server: TestServer::start(move |seen| {
                let reply = lock(&served.state).answer(seen);
                served.changed.notify_all();
                reply
            }),
            shared,
        }
    }

    pub fn url(&self) -> String {
        self.server.url()
    }

    /// Collections have a `sync-token` from now on.
    pub fn enable_sync(&self) {
        lock(&self.shared.state).sync = true;
    }

    /// The requests so far.
    pub fn seen(&self) -> Vec<Seen> {
        self.server.seen()
    }

    /// Writes the object `name` into the collection at `path`.
    pub fn put(&self, path: &str, name: &str, ics: &str) {
        assert!(lock(&self.shared.state).put(&format!("{path}{name}"), ics));
    }

    /// Removes the object `name` from the collection at `path`.
    pub fn remove(&self, path: &str, name: &str) {
        assert!(lock(&self.shared.state).remove(&format!("{path}{name}")));
    }

    /// From now on, `fault` may answer a request instead of the server.
    pub fn fail(&self, fault: impl Fn(&Seen) -> Option<Reply> + Send + 'static) {
        lock(&self.shared.state).fault = Some(Box::new(fault));
    }

    /// Every request is answered as it should be again.
    pub fn recover(&self) {
        lock(&self.shared.state).fault = None;
    }

    /// How many requests the server got so far.
    pub fn requests(&self) -> usize {
        self.server.seen().len()
    }

    /// The objects of the collection at `path`, by href.
    pub fn objects(&self, path: &str) -> Objects {
        lock(&self.shared.state).collections[path].1.clone()
    }

    /// The paths of the collections.
    pub fn collections(&self) -> Vec<String> {
        lock(&self.shared.state)
            .collections
            .keys()
            .cloned()
            .collect()
    }

    /// Waits until the objects of the collection at `path` satisfy `done`,
    /// looking again after each request; `false` after `timeout`.
    pub fn wait_for(&self, path: &str, timeout: Duration, done: impl Fn(&Objects) -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = lock(&self.shared.state);
        while !done(&state.collections[path].1) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            state = self
                .shared
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        true
    }

    /// Moves a collection with its objects; the old path is
    /// then not found (404).
    pub fn rename(&self, from: &str, to: &str) {
        let mut state = lock(&self.shared.state);
        let (component, objects) = state.collections.remove(from).expect("a collection");
        let objects = objects
            .into_iter()
            .map(|(href, object)| (href.replacen(from, to, 1), object))
            .collect();
        state
            .collections
            .insert(to.to_owned(), (component, objects));
    }
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl State {
    /// The objects of the collection the object at `href` belongs to.
    fn siblings(&mut self, href: &str) -> Option<&mut Objects> {
        let end = href.rfind('/')? + 1;
        self.collections.get_mut(&href[..end]).map(|c| &mut c.1)
    }

    fn put(&mut self, href: &str, ics: &str) -> bool {
        self.writes += 1;
        let etag = self.writes;
        let Some(objects) = self.siblings(href) else {
            return false;
        };
        objects.insert(href.to_owned(), (etag, ics.to_owned()));
        self.removed.remove(href);
        true
    }

    fn remove(&mut self, href: &str) -> bool {
        self.writes += 1;
        let at = self.writes;
        let found = self.siblings(href).and_then(|o| o.remove(href)).is_some();
        if found {
            self.removed.insert(href.to_owned(), at);
        }
        found
    }

    fn get(&mut self, href: &str) -> Reply {
        match self.siblings(href).and_then(|o| o.get(href)) {
            Some((etag, ics)) => Reply {
                status: 200,
                headers: vec![("ETag".to_owned(), format!("\"{etag}\""))],
                body: ics.clone(),
            },
            None => Reply::status(404),
        }
    }

    /// The answer to `sync-collection`: what changed and went since the
    /// token of the request.
    fn changes(&self, path: &str, objects: &Objects, body: &str) -> Reply {
        let since = body
            .split_once("sync-token>sync-")
            .and_then(|(_, rest)| rest.split_once('<'))
            .and_then(|(token, _)| token.parse::<u64>().ok());
        let Some(since) = since.filter(|_| self.sync) else {
            return Reply::status(403);
        };
        let mut out = String::new();
        for (href, (etag, _)) in objects {
            if *etag > since {
                out.push_str(&response(
                    href,
                    &format!("<d:getetag>\"{etag}\"</d:getetag>"),
                ));
            }
        }
        for (href, at) in &self.removed {
            if *at > since && href.starts_with(path) {
                let _ = write!(
                    out,
                    "<d:response><d:href>{href}</d:href><d:status>HTTP/1.1 404 Not Found</d:status></d:response>"
                );
            }
        }
        let _ = write!(out, "<d:sync-token>sync-{}</d:sync-token>", self.writes);
        Reply::multistatus(&out)
    }

    fn collection(&self, path: &str) -> Option<String> {
        let (component, _) = self.collections.get(path)?;
        let writes = self.writes;
        let sync = if self.sync {
            format!("<d:sync-token>sync-{writes}</d:sync-token>")
        } else {
            String::new()
        };
        Some(response(
            path,
            &format!(
                r#"<d:resourcetype><d:collection/><c:calendar/></d:resourcetype><c:supported-calendar-component-set><c:comp name="{component}"/></c:supported-calendar-component-set><cs:getctag xmlns:cs="http://calendarserver.org/ns/">{writes}</cs:getctag>{sync}"#
            ),
        ))
    }

    fn answer(&mut self, seen: &Seen) -> Reply {
        if let Some(reply) = self.fault.as_ref().and_then(|fault| fault(seen)) {
            return reply;
        }
        let path = seen.path.as_str();
        match seen.method.as_str() {
            "PUT" if self.put(path, &seen.body) => Reply {
                status: 201,
                headers: vec![("ETag".to_owned(), format!("\"{}\"", self.writes))],
                body: String::new(),
            },
            "DELETE" if self.collections.remove(path).is_some() => Reply::status(204),
            "DELETE" if self.remove(path) => Reply::status(204),
            "MKCALENDAR" => {
                self.collections
                    .insert(path.to_owned(), ("VEVENT", Objects::new()));
                Reply::status(201)
            }
            "GET" => self.get(path),
            // The root is the account's principal and home at once.
            "PROPFIND" if path == "/" => {
                let mut out = response(
                    "/",
                    "<d:current-user-principal><d:href>/</d:href></d:current-user-principal><c:calendar-home-set><d:href>/</d:href></c:calendar-home-set>",
                );
                out.extend(self.collections.keys().filter_map(|p| self.collection(p)));
                Reply::multistatus(&out)
            }
            "PROPFIND" => match self.collection(path) {
                Some(collection) => Reply::multistatus(&collection),
                None => Reply::status(404),
            },
            "REPORT" => match self.collections.get(path) {
                Some((_, objects)) => {
                    if seen.body.contains("sync-collection") {
                        return self.changes(path, objects, &seen.body);
                    }
                    let by_href = seen.body.contains("calendar-multiget");
                    let mut out = String::new();
                    for (href, (etag, ics)) in objects {
                        if !by_href || seen.body.contains(href.as_str()) {
                            let _ = write!(
                                out,
                                "{}",
                                response(
                                    href,
                                    &format!(
                                        "<d:getetag>\"{etag}\"</d:getetag><c:calendar-data>{}</c:calendar-data>",
                                        ics.replace('&', "&amp;").replace('<', "&lt;")
                                    )
                                )
                            );
                        }
                    }
                    Reply::multistatus(&out)
                }
                None => Reply::status(404),
            },
            _ => Reply::status(404),
        }
    }
}

fn response(href: &str, props: &str) -> String {
    format!(
        "<d:response><d:href>{href}</d:href><d:propstat><d:prop>{props}</d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
    )
}
