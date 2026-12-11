//! `WebDAV` `multistatus` responses (RFC 4918, 13) and the request bodies.

use quick_xml::NsReader;
use quick_xml::events::{BytesStart, Event};
use quick_xml::name::ResolveResult;

pub const DAV: &str = "DAV:";
pub const CALDAV: &str = "urn:ietf:params:xml:ns:caldav";
pub const CALSERVER: &str = "http://calendarserver.org/ns/";
pub const APPLE_ICAL: &str = "http://apple.com/ns/ical/";

pub const PROPFIND_PRINCIPAL: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:"><d:prop><d:current-user-principal/></d:prop></d:propfind>"#;

pub const PROPFIND_HOME_SET: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><c:calendar-home-set/></d:prop></d:propfind>"#;

/// Asked of calendar collections: what they are, what they hold, their
/// change tokens and color.
pub const PROPFIND_COLLECTION: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:cs="http://calendarserver.org/ns/" xmlns:ic="http://apple.com/ns/ical/"><d:prop><d:resourcetype/><d:displayname/><c:supported-calendar-component-set/><cs:getctag/><d:sync-token/><ic:calendar-color/></d:prop></d:propfind>"#;

/// All to-dos of a collection with their data.
pub const REPORT_VTODOS: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><d:getetag/><c:calendar-data/></d:prop><c:filter><c:comp-filter name="VCALENDAR"><c:comp-filter name="VTODO"/></c:comp-filter></c:filter></c:calendar-query>"#;

/// The events of a collection that overlap `start..end` (UTC, basic
/// format `YYYYMMDDTHHMMSSZ`), recurring ones expanded by the server into
/// their occurrences in that range (RFC 4791, 9.6.5).
pub fn report_vevents(start: &str, end: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><d:getetag/><c:calendar-data><c:expand start="{start}" end="{end}"/></c:calendar-data></d:prop><c:filter><c:comp-filter name="VCALENDAR"><c:comp-filter name="VEVENT"><c:time-range start="{start}" end="{end}"/></c:comp-filter></c:comp-filter></c:filter></c:calendar-query>"#
    )
}

/// Changes of a collection since `token` (`REPORT sync-collection`,
/// RFC 6578): the hrefs and `ETag`s of changed members, removed members as
/// `404` responses, and the new token.
pub fn sync_collection(token: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<d:sync-collection xmlns:d="DAV:"><d:sync-token>{}</d:sync-token><d:sync-level>1</d:sync-level><d:prop><d:getetag/></d:prop></d:sync-collection>"#,
        escape(token)
    )
}

/// The `ETag`s of a collection's to-dos, without their data.
pub const REPORT_VTODO_ETAGS: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><d:getetag/></d:prop><c:filter><c:comp-filter name="VCALENDAR"><c:comp-filter name="VTODO"/></c:comp-filter></c:filter></c:calendar-query>"#;

/// The `ETag`s of the events that overlap `start..end`, without their data.
pub fn report_vevent_etags(start: &str, end: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><d:getetag/></d:prop><c:filter><c:comp-filter name="VCALENDAR"><c:comp-filter name="VEVENT"><c:time-range start="{start}" end="{end}"/></c:comp-filter></c:comp-filter></c:filter></c:calendar-query>"#
    )
}

/// Several calendar objects by href (`REPORT calendar-multiget`, RFC 4791,
/// 7.9). With `expand` (`start`, `end` as in [`report_vevents`]), recurring
/// events come back as their occurrences in that range.
pub fn calendar_multiget(hrefs: &[String], expand: Option<(&str, &str)>) -> String {
    let data = match expand {
        Some((start, end)) => {
            format!(r#"<c:calendar-data><c:expand start="{start}" end="{end}"/></c:calendar-data>"#)
        }
        None => "<c:calendar-data/>".to_owned(),
    };
    let hrefs = hrefs.iter().fold(String::new(), |mut out, h| {
        out.push_str("<d:href>");
        out.push_str(&escape(h));
        out.push_str("</d:href>");
        out
    });
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<c:calendar-multiget xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><d:getetag/>{data}</d:prop>{hrefs}</c:calendar-multiget>"#
    )
}

/// The `ETag` of one resource.
pub const PROPFIND_ETAG: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:"><d:prop><d:getetag/></d:prop></d:propfind>"#;

/// The body of a `MKCALENDAR` request for a calendar of events.
pub fn mkcalendar(display_name: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<c:mkcalendar xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:set><d:prop><d:displayname>{}</d:displayname><c:supported-calendar-component-set><c:comp name="VEVENT"/></c:supported-calendar-component-set></d:prop></d:set></c:mkcalendar>"#,
        escape(display_name)
    )
}

/// Text as XML character data.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// One property of a response, reduced to what a client needs.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Prop {
    pub namespace: String,
    pub name: String,
    /// All text inside the property, entity references resolved.
    pub text: String,
    /// Text of `DAV:href` elements inside the property.
    pub hrefs: Vec<String>,
    /// Namespace and name of the direct child elements.
    pub children: Vec<(String, String)>,
    /// `name` attributes of `CALDAV:comp` elements inside the property,
    /// upper case.
    pub components: Vec<String>,
}

impl Prop {
    #[must_use]
    pub fn has_child(&self, namespace: &str, name: &str) -> bool {
        self.children
            .iter()
            .any(|(ns, n)| ns == namespace && n == name)
    }
}

/// One `response` element: a resource and the properties that the server
/// reported with a 2xx status.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Response {
    pub href: String,
    /// Status of the whole response, for responses without properties,
    /// such as a removed member in a `sync-collection` answer (`404`).
    pub status: Option<u16>,
    pub props: Vec<Prop>,
}

impl Response {
    #[must_use]
    pub fn prop(&self, namespace: &str, name: &str) -> Option<&Prop> {
        self.props
            .iter()
            .find(|p| p.namespace == namespace && p.name == name)
    }

    /// Trimmed, non-empty text of a property.
    #[must_use]
    pub fn text(&self, namespace: &str, name: &str) -> Option<&str> {
        self.prop(namespace, name)
            .map(|p| p.text.trim())
            .filter(|t| !t.is_empty())
    }

    /// First `href` inside a property.
    #[must_use]
    pub fn href_in(&self, namespace: &str, name: &str) -> Option<&str> {
        self.prop(namespace, name)
            .and_then(|p| p.hrefs.first())
            .map(String::as_str)
            .filter(|h| !h.is_empty())
    }
}

#[derive(Default)]
struct Parser {
    /// Element names on the way from the root to the current element.
    path: Vec<(String, String)>,
    responses: Vec<Response>,
    response: Option<Response>,
    /// `DAV:sync-token` directly inside `multistatus` (RFC 6578).
    sync_token: Option<String>,
    propstat: Vec<Prop>,
    propstat_ok: bool,
    prop: Option<Prop>,
    /// Text of the innermost element so far.
    text: String,
}

impl Parser {
    fn is(&self, at: usize, namespace: &str, name: &str) -> bool {
        self.path
            .get(at)
            .is_some_and(|(ns, n)| ns == namespace && n == name)
    }

    /// Whether the path is multistatus/response/propstat/prop.
    fn in_prop_list(&self) -> bool {
        self.is(0, DAV, "multistatus")
            && self.is(1, DAV, "response")
            && self.is(2, DAV, "propstat")
            && self.is(3, DAV, "prop")
    }

    fn open(&mut self, namespace: String, name: String, comp_name: Option<String>) {
        self.text.clear();
        match self.path.len() {
            1 if self.is(0, DAV, "multistatus") && namespace == DAV && name == "response" => {
                self.response = Some(Response::default());
            }
            2 if self.response.is_some() && namespace == DAV && name == "propstat" => {
                self.propstat.clear();
                self.propstat_ok = true;
            }
            4 if self.in_prop_list() => {
                self.prop = Some(Prop {
                    namespace: namespace.clone(),
                    name: name.clone(),
                    ..Prop::default()
                });
            }
            5 if self.in_prop_list() => {
                if let Some(p) = self.prop.as_mut() {
                    p.children.push((namespace.clone(), name.clone()));
                }
            }
            _ => {}
        }
        if namespace == CALDAV
            && name == "comp"
            && let (Some(p), Some(comp)) = (self.prop.as_mut(), comp_name)
        {
            p.components.push(comp.to_ascii_uppercase());
        }
        self.path.push((namespace, name));
    }

    fn close(&mut self) {
        let Some((namespace, name)) = self.path.pop() else {
            return;
        };
        let text = std::mem::take(&mut self.text);
        let depth = self.path.len();
        if namespace == DAV && name == "href" {
            if depth == 2 && self.is(1, DAV, "response") {
                if let Some(r) = self.response.as_mut() {
                    text.trim().clone_into(&mut r.href);
                }
            } else if let Some(p) = self.prop.as_mut() {
                p.hrefs.push(text.trim().to_owned());
            }
        } else if namespace == DAV && name == "status" && depth == 3 && self.is(2, DAV, "propstat")
        {
            // "HTTP/1.1 200 OK"
            self.propstat_ok = text
                .split_whitespace()
                .nth(1)
                .is_some_and(|code| code.starts_with('2'));
        } else if namespace == DAV && name == "status" && depth == 2 && self.is(1, DAV, "response")
        {
            if let Some(r) = self.response.as_mut() {
                r.status = text.split_whitespace().nth(1).and_then(|c| c.parse().ok());
            }
        } else if namespace == DAV
            && name == "sync-token"
            && depth == 1
            && self.is(0, DAV, "multistatus")
        {
            self.sync_token = Some(text.trim().to_owned()).filter(|t| !t.is_empty());
        } else if depth == 4 && self.in_prop_list() {
            if let Some(p) = self.prop.take() {
                self.propstat.push(p);
            }
        } else if depth == 2 && namespace == DAV && name == "propstat" {
            let props = std::mem::take(&mut self.propstat);
            if self.propstat_ok
                && let Some(r) = self.response.as_mut()
            {
                r.props.extend(props);
            }
        } else if depth == 1
            && namespace == DAV
            && name == "response"
            && let Some(r) = self.response.take()
        {
            self.responses.push(r);
        }
    }

    fn text(&mut self, content: &str) {
        self.text.push_str(content);
        if let Some(p) = self.prop.as_mut() {
            p.text.push_str(content);
        }
    }
}

fn start(e: &BytesStart<'_>) -> (String, Option<String>) {
    let name = e.local_name().as_ref().to_owned();
    let comp_name = e.try_get_attribute("name").ok().flatten().and_then(|a| {
        a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
            .ok()
            .map(std::borrow::Cow::into_owned)
    });
    (name, comp_name)
}

/// Parses a `multistatus` body, and the `sync-token` of a
/// `sync-collection` answer. Properties in a `propstat` with a status other
/// than 2xx are left out.
pub fn parse_multistatus_with_token(body: &str) -> Result<(Vec<Response>, Option<String>), String> {
    let mut reader = NsReader::from_str(body);
    let mut parser = Parser::default();
    loop {
        let (ns, event) = reader.read_resolved_event().map_err(|e| e.to_string())?;
        let namespace = match ns {
            ResolveResult::Bound(ns) => ns.as_ref().to_owned(),
            _ => String::new(),
        };
        match event {
            Event::Start(e) => {
                let (name, comp) = start(&e);
                parser.open(namespace, name, comp);
            }
            Event::Empty(e) => {
                let (name, comp) = start(&e);
                parser.open(namespace, name, comp);
                parser.close();
            }
            Event::End(_) => parser.close(),
            Event::Text(t) => parser.text(&t.xml10_content()),
            Event::CData(c) => parser.text(&c),
            Event::GeneralRef(r) => {
                let resolved = match r.resolve_char_ref().map_err(|e| e.to_string())? {
                    Some(c) => c.to_string(),
                    None => match &*r {
                        "amp" => "&".to_owned(),
                        "lt" => "<".to_owned(),
                        "gt" => ">".to_owned(),
                        "quot" => "\"".to_owned(),
                        "apos" => "'".to_owned(),
                        _ => return Err("unknown entity reference".to_owned()),
                    },
                };
                parser.text(&resolved);
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !parser.path.is_empty() {
        return Err("unexpected end of document".to_owned());
    }
    Ok((parser.responses, parser.sync_token))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_props_and_skips_failed_propstats() {
        let body = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:" xmlns:cal="urn:ietf:params:xml:ns:caldav" xmlns:cs="http://calendarserver.org/ns/">
 <d:response>
  <d:href>/dav.php/calendars/alex/tasks/</d:href>
  <d:propstat>
   <d:prop>
    <d:resourcetype><d:collection/><cal:calendar/></d:resourcetype>
    <d:displayname>Tasks &amp; more</d:displayname>
    <cal:supported-calendar-component-set><cal:comp name="VTODO"/></cal:supported-calendar-component-set>
    <cs:getctag>http://sabre.io/ns/sync/7</cs:getctag>
   </d:prop>
   <d:status>HTTP/1.1 200 OK</d:status>
  </d:propstat>
  <d:propstat>
   <d:prop><d:sync-token/></d:prop>
   <d:status>HTTP/1.1 404 Not Found</d:status>
  </d:propstat>
 </d:response>
 <d:response>
  <d:href>/dav.php/principals/alex/</d:href>
  <d:propstat>
   <d:prop><cal:calendar-home-set><d:href>/dav.php/calendars/alex/</d:href></cal:calendar-home-set></d:prop>
   <d:status>HTTP/1.1 200 OK</d:status>
  </d:propstat>
 </d:response>
</d:multistatus>"#;
        let responses = parse_multistatus_with_token(body).unwrap().0;
        assert_eq!(responses.len(), 2);
        let tasks = &responses[0];
        assert_eq!(tasks.href, "/dav.php/calendars/alex/tasks/");
        assert!(
            tasks
                .prop(DAV, "resourcetype")
                .unwrap()
                .has_child(CALDAV, "calendar")
        );
        assert_eq!(tasks.text(DAV, "displayname"), Some("Tasks & more"));
        assert_eq!(
            tasks
                .prop(CALDAV, "supported-calendar-component-set")
                .unwrap()
                .components,
            ["VTODO"]
        );
        assert_eq!(
            tasks.text(CALSERVER, "getctag"),
            Some("http://sabre.io/ns/sync/7")
        );
        assert!(tasks.prop(DAV, "sync-token").is_none());
        assert_eq!(
            responses[1].href_in(CALDAV, "calendar-home-set"),
            Some("/dav.php/calendars/alex/")
        );
    }

    #[test]
    fn resolves_character_references_in_calendar_data() {
        let body = "<multistatus xmlns=\"DAV:\"><response><href>/a.ics</href><propstat><prop>\
            <C:calendar-data xmlns:C=\"urn:ietf:params:xml:ns:caldav\">BEGIN:VCALENDAR&#13;\nX:a&lt;b&#13;\n</C:calendar-data>\
            <getetag>&quot;e1&quot;</getetag></prop><status>HTTP/1.1 200 OK</status></propstat></response></multistatus>";
        let responses = parse_multistatus_with_token(body).unwrap().0;
        assert_eq!(
            responses[0].text(CALDAV, "calendar-data"),
            Some("BEGIN:VCALENDAR\r\nX:a<b")
        );
        assert_eq!(responses[0].text(DAV, "getetag"), Some("\"e1\""));
    }

    #[test]
    fn reads_sync_collection_answers() {
        let body = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:">
 <d:response>
  <d:href>/cal/a.ics</d:href>
  <d:propstat><d:prop><d:getetag>"2"</d:getetag></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>
 </d:response>
 <d:response><d:href>/cal/b.ics</d:href><d:status>HTTP/1.1 404 Not Found</d:status></d:response>
 <d:sync-token>http://sabre.io/ns/sync/9</d:sync-token>
</d:multistatus>"#;
        let (responses, token) = parse_multistatus_with_token(body).unwrap();
        assert_eq!(token.as_deref(), Some("http://sabre.io/ns/sync/9"));
        assert_eq!(responses[0].status, None);
        assert_eq!(responses[0].text(DAV, "getetag"), Some("\"2\""));
        assert_eq!(responses[1].href, "/cal/b.ics");
        assert_eq!(responses[1].status, Some(404));
    }

    #[test]
    fn escapes_request_values() {
        let body = calendar_multiget(&["/c/a&b.ics".to_owned()], Some(("1", "2")));
        assert!(body.contains("<d:href>/c/a&amp;b.ics</d:href>"), "{body}");
        assert!(body.contains(r#"<c:expand start="1" end="2"/>"#), "{body}");
        assert!(sync_collection("<t>").contains("&lt;t&gt;"));
    }

    #[test]
    fn rejects_broken_xml() {
        assert!(
            parse_multistatus_with_token("<d:multistatus xmlns:d=\"DAV:\"><d:response>").is_err()
        );
        assert!(parse_multistatus_with_token("<a><b></a>").is_err());
    }
}
