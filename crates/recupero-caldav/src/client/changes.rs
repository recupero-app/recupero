//! Following the changes of a collection, and fetching members by href.

use std::collections::BTreeMap;

use crate::ical::ParseError;
use crate::xml::{
    CALDAV, DAV, PROPFIND_ETAG, REPORT_VTODO_ETAGS, Response, calendar_multiget,
    report_vevent_etags, sync_collection,
};

use super::{
    CalendarObject, Client, Content, Delta, EXPAND_PROBES, Error, Events, Fallback, MAX_SYNC_PARTS,
    MULTIGET_CHUNK, Member, SKIPPED, UNEXPANDED, expansion_broken, range_of, status_of, utc_basic,
};

impl Client<'_> {
    /// The members of a collection that changed since `token`, with their
    /// `ETag`s, and those that are gone, by href, and the token to ask with
    /// next time (`sync-collection`, RFC 6578). An answer the server cuts
    /// short (HTTP 507 for the collection itself, 3.6) is read on from the
    /// token it came with.
    pub(super) fn changes_since(
        &self,
        path: &str,
        token: &str,
    ) -> Result<(BTreeMap<String, Member>, Option<String>), Error> {
        let mut token = token.to_owned();
        let mut members = BTreeMap::new();
        for _ in 0..MAX_SYNC_PARTS {
            let (responses, next) =
                self.multistatus_with_token("REPORT", path, "0", &sync_collection(&token))?;
            let truncated = responses.iter().any(|r| r.status == Some(507));
            for response in responses {
                let Ok(href) = self.resolve(&response.href) else {
                    continue;
                };
                if href == path || response.status == Some(507) {
                    continue;
                }
                let member = if response.status == Some(404) {
                    Member::Gone
                } else {
                    Member::Changed(response.text(DAV, "getetag").map(str::to_owned))
                };
                members.insert(href, member);
            }
            if !truncated {
                return Ok((members, next));
            }
            match next {
                Some(next) if next != token => token = next,
                _ => break,
            }
        }
        Err(Error::Protocol(format!(
            "REPORT {path}: the server cuts its list of changes short (HTTP 507) and cannot continue it"
        )))
    }

    /// What changed in a collection since the last read.
    ///
    /// `known` holds the members read so far with their `ETag`s. With a
    /// `sync_token`, the server is asked for the changes since then
    /// (`sync-collection`, RFC 6578). Without one, or if the server refuses
    /// it (an expired token, no support) or fails, which
    /// [`Delta::sync_error`] then tells, the `ETag`s of all members are
    /// listed and compared, which finds removed members too. Changed
    /// members are then fetched with `calendar-multiget`; members whose
    /// `ETag` is the known one are not.
    pub fn delta(
        &self,
        path: &str,
        content: Content,
        sync_token: Option<&str>,
        known: &BTreeMap<String, Option<String>>,
    ) -> Result<Delta, Error> {
        let mut delta = Delta::default();
        let mut listed: Vec<(String, Option<String>)> = Vec::new();
        let synced = sync_token.and_then(|token| {
            self.changes_since(path, token)
                .map_err(|error| delta.sync_error = Some(error))
                .ok()
        });
        if let Some((members, token)) = synced {
            delta.incremental = true;
            delta.sync_token = token;
            for (href, member) in members {
                match member {
                    Member::Changed(etag) => listed.push((href, etag)),
                    Member::Gone if known.contains_key(&href) => delta.removed.push(href),
                    Member::Gone => {}
                }
            }
        } else {
            let body = match content {
                Content::Todos => REPORT_VTODO_ETAGS.to_owned(),
                Content::Events { start, end } => {
                    report_vevent_etags(&utc_basic(start), &utc_basic(end))
                }
            };
            let responses = match self.multistatus("REPORT", path, "1", &body) {
                Err(error) if error.is_server_error() => {
                    delta.fallbacks.push(Fallback {
                        request: "REPORT calendar-query",
                        status: status_of(&error),
                        object: None,
                        instead: "listed by PROPFIND instead",
                    });
                    self.multistatus("PROPFIND", path, "1", PROPFIND_ETAG)?
                }
                other => other?,
            };
            for response in responses {
                let Ok(href) = self.resolve(&response.href) else {
                    continue;
                };
                if href != path {
                    listed.push((href, response.text(DAV, "getetag").map(str::to_owned)));
                }
            }
            let present: std::collections::BTreeSet<&str> =
                listed.iter().map(|(h, _)| h.as_str()).collect();
            delta.removed = known
                .keys()
                .filter(|h| !present.contains(h.as_str()))
                .cloned()
                .collect();
        }
        let changed: Vec<String> = listed
            .into_iter()
            .filter(|(href, etag)| etag.is_none() || known.get(href) != Some(etag))
            .map(|(href, _)| href)
            .collect();
        let range = if self.expand { range_of(content) } else { None };
        delta.changed = self.multiget_split(
            path,
            &changed,
            range.as_ref().map(|(s, e)| (s.as_str(), e.as_str())),
            &mut delta.failed,
            &mut delta.fallbacks,
        )?;
        // Listed but gone by the time of the multiget: removed after all.
        for href in &changed {
            if !delta.changed.iter().any(|o| &o.href == href)
                && !delta.failed.iter().any(|(h, _)| h == href)
                && known.contains_key(href)
            {
                delta.removed.push(href.clone());
            }
        }
        delta.removed.sort();
        delta.removed.dedup();
        Ok(delta)
    }

    /// Fetches calendar objects by href (`calendar-multiget`), recurring
    /// events expanded into `start..end` for [`Content::Events`]. Objects
    /// the server does not have are left out.
    pub fn multiget(
        &self,
        path: &str,
        hrefs: &[String],
        content: Content,
    ) -> Result<Vec<CalendarObject>, Error> {
        let range = range_of(content);
        let mut out = Vec::new();
        for chunk in hrefs.chunks(MULTIGET_CHUNK) {
            let body =
                calendar_multiget(chunk, range.as_ref().map(|(s, e)| (s.as_str(), e.as_str())));
            out.extend(self.objects(&self.multistatus("REPORT", path, "1", &body)?));
        }
        Ok(out)
    }

    /// [`Client::multiget`] that survives objects the server fails on
    /// (HTTP 5xx): a failing request is split in halves until the objects
    /// are found; one of those is fetched again without expansion, and if
    /// the server fails on that too, it goes to `failed` with the reason.
    /// `fallbacks` gets an entry per such object, with its href in
    /// [`Fallback::object`].
    ///
    /// If the server fails on the expansion of the first objects found and
    /// has expanded none, it is taken to fail on the expansion of all of
    /// them, as it does when the calendar itself is the problem (Baïkal's
    /// administration page, for one, gives the calendars it creates a time
    /// zone `sabre/dav` cannot read). The rest is then fetched without
    /// expansion, and a single entry without an object says so.
    pub(super) fn multiget_split(
        &self,
        path: &str,
        hrefs: &[String],
        expand: Option<(&str, &str)>,
        failed: &mut Vec<(String, String)>,
        fallbacks: &mut Vec<Fallback>,
    ) -> Result<Vec<CalendarObject>, Error> {
        let mut expand = expand;
        let mut out = Vec::new();
        let mut pending: Vec<&[String]> = hrefs.chunks(MULTIGET_CHUNK).rev().collect();
        // Objects read without expansion while none was read with it.
        let mut unexpandable = 0;
        let mut expanded_any = false;
        let first = fallbacks.len();
        while let Some(part) = pending.pop() {
            if expand.is_some() && !expanded_any && unexpandable >= EXPAND_PROBES {
                expand = None;
                expansion_broken(fallbacks, first);
            }
            match self.multistatus("REPORT", path, "1", &calendar_multiget(part, expand)) {
                Ok(responses) => {
                    expanded_any |= expand.is_some();
                    out.extend(self.objects(&responses));
                }
                Err(error) if error.is_server_error() && part.len() > 1 => {
                    let (a, b) = part.split_at(part.len() / 2);
                    pending.push(b);
                    pending.push(a);
                }
                Err(error) if error.is_server_error() => {
                    let href = &part[0];
                    let unexpanded = if expand.is_some() {
                        self.multistatus("REPORT", path, "1", &calendar_multiget(part, None))
                    } else {
                        Err(error.clone())
                    };
                    match unexpanded {
                        Ok(responses) => {
                            unexpandable += 1;
                            fallbacks.push(Fallback {
                                request: "REPORT calendar-multiget with expand",
                                status: status_of(&error),
                                object: Some(href.clone()),
                                instead: UNEXPANDED,
                            });
                            out.extend(self.objects(&responses));
                        }
                        Err(again) if again.is_server_error() => {
                            fallbacks.push(Fallback {
                                request: "REPORT calendar-multiget",
                                status: status_of(&again),
                                object: Some(href.clone()),
                                instead: SKIPPED,
                            });
                            failed.push((
                                href.clone(),
                                format!("the server fails on it (HTTP {})", status_of(&again)),
                            ));
                        }
                        Err(again) => return Err(again),
                    }
                }
                Err(error) => return Err(error),
            }
        }
        // All there were, and none could be expanded.
        if expand.is_some() && !expanded_any && unexpandable >= EXPAND_PROBES {
            expansion_broken(fallbacks, first);
        }
        Ok(out)
    }

    /// The events in `from..to` listed without their data, then fetched by
    /// `calendar-multiget`, expanded by the server if `expand` is given.
    /// Objects the server fails on go to `out.skipped`.
    pub(super) fn list_and_fetch(
        &self,
        path: &str,
        from: &str,
        to: &str,
        expand: Option<(&str, &str)>,
        out: &mut Events,
    ) -> Result<Vec<CalendarObject>, Error> {
        let hrefs = self.event_hrefs(path, from, to, &mut out.fallbacks)?;
        let mut failed = Vec::new();
        let objects = self.multiget_split(path, &hrefs, expand, &mut failed, &mut out.fallbacks)?;
        out.skipped.extend(
            failed
                .into_iter()
                .map(|(href, reason)| (href, ParseError::new(reason))),
        );
        Ok(objects)
    }

    /// The hrefs of the events that overlap `from..to`, listed without
    /// their data; if the server fails on that too, every member of the
    /// collection (`PROPFIND`), whose to-dos then simply hold no event.
    pub(super) fn event_hrefs(
        &self,
        path: &str,
        from: &str,
        to: &str,
        fallbacks: &mut Vec<Fallback>,
    ) -> Result<Vec<String>, Error> {
        let responses = match self.multistatus("REPORT", path, "1", &report_vevent_etags(from, to))
        {
            Err(error) if error.is_server_error() => {
                fallbacks.push(Fallback {
                    request: "REPORT calendar-query",
                    status: status_of(&error),
                    object: None,
                    instead: "listed by PROPFIND instead",
                });
                self.multistatus("PROPFIND", path, "1", PROPFIND_ETAG)?
            }
            other => other?,
        };
        Ok(responses
            .iter()
            .filter_map(|r| self.resolve(&r.href).ok())
            .filter(|href| href != path)
            .collect())
    }

    /// The calendar objects in a `multistatus` answer that carry data.
    pub(super) fn objects(&self, responses: &[Response]) -> Vec<CalendarObject> {
        responses
            .iter()
            .filter_map(|response| {
                let data = response.text(CALDAV, "calendar-data")?;
                Some(CalendarObject {
                    href: self
                        .resolve(&response.href)
                        .unwrap_or_else(|_| response.href.clone()),
                    etag: response.text(DAV, "getetag").map(str::to_owned),
                    data: data.to_owned(),
                })
            })
            .collect()
    }
}
