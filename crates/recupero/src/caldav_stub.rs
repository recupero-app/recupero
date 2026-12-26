//! A `CalDAV` server in memory for tests: collections that can be read,
//! written and taken away. Only what the worker's own requests need: every
//! report answers with all objects, whatever range it asks for, and writes
//! ignore their conditions.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use recupero_caldav::test_server::{Reply, Seen, TestServer};

/// Looks at each request first and may answer it instead.
type Fault = dyn Fn(&Seen) -> Option<Reply> + Send;

/// The objects by href, each with the number its `ETag` is made of.
type Objects = BTreeMap<String, (u64, String)>;

#[derive(Default)]
struct State {
    /// Collections by path, with the component they hold.
    collections: BTreeMap<String, (&'static str, Objects)>,
    /// Counts writes: the change token of every collection, and the next
    /// `ETag`.
    writes: u64,
    fault: Option<Box<Fault>>,
}

pub struct Stub {
    server: TestServer,
    state: Arc<Mutex<State>>,
}

impl Stub {
    /// A server with the empty collections `(path, component)`.
    pub fn start(collections: &[(&str, &'static str)]) -> Self {
        let state = Arc::new(Mutex::new(State {
            collections: collections
                .iter()
                .map(|&(path, component)| (path.to_owned(), (component, Objects::new())))
                .collect(),
            writes: 0,
            fault: None,
        }));
        let shared = Arc::clone(&state);
        Self {
            server: TestServer::start(move |seen| lock(&shared).answer(seen)),
            state,
        }
    }

    pub fn url(&self) -> String {
        self.server.url()
    }

    /// Writes the object `name` into the collection at `path`.
    pub fn put(&self, path: &str, name: &str, ics: &str) {
        assert!(lock(&self.state).put(&format!("{path}{name}"), ics));
    }

    /// Removes the object `name` from the collection at `path`.
    pub fn remove(&self, path: &str, name: &str) {
        assert!(lock(&self.state).remove(&format!("{path}{name}")));
    }

    /// From now on, `fault` may answer a request instead of the server.
    pub fn fail(&self, fault: impl Fn(&Seen) -> Option<Reply> + Send + 'static) {
        lock(&self.state).fault = Some(Box::new(fault));
    }

    /// Every request is answered as it should be again.
    pub fn recover(&self) {
        lock(&self.state).fault = None;
    }

    /// How many requests the server got so far.
    pub fn requests(&self) -> usize {
        self.server.seen().len()
    }

    /// The objects of the collection at `path`, by href.
    pub fn objects(&self, path: &str) -> Objects {
        lock(&self.state).collections[path].1.clone()
    }

    /// Moves a collection with its objects; the old path is
    /// then not found (404).
    pub fn rename(&self, from: &str, to: &str) {
        let mut state = lock(&self.state);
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
        true
    }

    fn remove(&mut self, href: &str) -> bool {
        self.writes += 1;
        self.siblings(href).and_then(|o| o.remove(href)).is_some()
    }

    fn collection(&self, path: &str) -> Option<String> {
        let (component, _) = self.collections.get(path)?;
        Some(response(
            path,
            &format!(
                r#"<d:resourcetype><d:collection/><c:calendar/></d:resourcetype><c:supported-calendar-component-set><c:comp name="{component}"/></c:supported-calendar-component-set><cs:getctag xmlns:cs="http://calendarserver.org/ns/">{}</cs:getctag>"#,
                self.writes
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
            "DELETE" if self.remove(path) => Reply::status(204),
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
