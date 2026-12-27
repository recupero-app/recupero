//! Finding the calendars of a user, and making and deleting them.

use crate::color::css_color;
use crate::xml::{
    APPLE_ICAL, CALDAV, CALSERVER, DAV, PROPFIND_COLLECTION, PROPFIND_HOME_SET, PROPFIND_PRINCIPAL,
    Response,
};

use super::{Client, Collection, Error};

impl Client<'_> {
    /// Finds the user's calendars that can hold to-dos: principal, then
    /// calendar home, then its calendars (RFC 4791, 6.2.1; RFC 5397).
    pub fn task_lists(&self) -> Result<Vec<Collection>, Error> {
        self.task_lists_in(&self.home()?)
    }

    /// [`Client::task_lists`] in the calendar home `home`, as
    /// [`Client::home`] found it: one request.
    pub fn task_lists_in(&self, home: &str) -> Result<Vec<Collection>, Error> {
        let mut lists = self.calendars_in(home)?;
        lists.retain(|c| c.supports_vtodo);
        Ok(lists)
    }

    /// Finds all of the user's calendars, whatever they hold, sorted by
    /// path.
    pub fn calendars(&self) -> Result<Vec<Collection>, Error> {
        self.calendars_in(&self.home()?)
    }

    pub(super) fn calendars_in(&self, home: &str) -> Result<Vec<Collection>, Error> {
        let responses = self.multistatus("PROPFIND", home, "1", PROPFIND_COLLECTION)?;
        let mut lists: Vec<Collection> =
            responses.iter().filter_map(|r| self.calendar(r)).collect();
        lists.sort_by(|a, b| a.href.cmp(&b.href));
        Ok(lists)
    }

    /// The path of the user's calendar home (`calendar-home-set`).
    pub fn home(&self) -> Result<String, Error> {
        let principal = self.principal()?;
        self.home_set(&principal)
    }

    /// Creates a calendar for events at `path` (`MKCALENDAR`, RFC 4791,
    /// 5.3.1). Fails with [`Error::Status`] if the server refuses, for
    /// example with 403, 405 or 501 where it does not support it.
    pub fn make_calendar(&self, path: &str, display_name: &str) -> Result<(), Error> {
        let response = self.send(
            "MKCALENDAR",
            path,
            &[("Content-Type", "application/xml; charset=utf-8")],
            &crate::xml::mkcalendar(display_name),
        )?;
        match response.status().as_u16() {
            200 | 201 => Ok(()),
            status => Err(Error::Status {
                method: "MKCALENDAR".to_owned(),
                path: path.to_owned(),
                status,
            }),
        }
    }

    /// Deletes a whole collection with everything in it. A collection that
    /// is already gone counts as deleted.
    pub fn delete_collection(&self, path: &str) -> Result<(), Error> {
        let response = self.send("DELETE", path, &[], "")?;
        match response.status().as_u16() {
            200 | 202 | 204 | 404 | 410 => Ok(()),
            status => Err(Error::Status {
                method: "DELETE".to_owned(),
                path: path.to_owned(),
                status,
            }),
        }
    }

    /// Reads one collection's properties. Fails if it is not a calendar.
    pub fn collection(&self, path: &str) -> Result<Collection, Error> {
        let responses = self.multistatus("PROPFIND", path, "0", PROPFIND_COLLECTION)?;
        responses
            .iter()
            .find_map(|r| self.calendar(r))
            .ok_or_else(|| Error::Protocol(format!("{path} is not a calendar collection")))
    }

    pub(super) fn principal(&self) -> Result<String, Error> {
        // The error to report: the first one, unless a later one says more
        // than "no WebDAV here" (404/405), e.g. a refused redirect.
        let mut error: Option<Error> = None;
        for path in [self.base_path.as_str(), "/.well-known/caldav"] {
            match self.multistatus("PROPFIND", path, "0", PROPFIND_PRINCIPAL) {
                Ok(responses) => {
                    if let Some(href) = responses
                        .iter()
                        .find_map(|r| r.href_in(DAV, "current-user-principal"))
                    {
                        return self.resolve(href);
                    }
                }
                // Wrong credentials will not get better elsewhere.
                Err(e @ Error::Status { status: 401, .. }) => return Err(e),
                Err(e) => {
                    let uninformative = |e: &Error| {
                        matches!(
                            e,
                            Error::Status {
                                status: 404 | 405,
                                ..
                            }
                        )
                    };
                    if error.as_ref().is_none_or(uninformative) && !uninformative(&e) {
                        error = Some(e);
                    } else {
                        error.get_or_insert(e);
                    }
                }
            }
        }
        Err(error.unwrap_or_else(|| {
            Error::Protocol(format!(
                "no current-user-principal at {} or /.well-known/caldav",
                self.base_path
            ))
        }))
    }

    pub(super) fn home_set(&self, principal: &str) -> Result<String, Error> {
        let responses = self.multistatus("PROPFIND", principal, "0", PROPFIND_HOME_SET)?;
        let href = responses
            .iter()
            .find_map(|r| r.href_in(CALDAV, "calendar-home-set"))
            .ok_or_else(|| Error::Protocol(format!("no calendar-home-set for {principal}")))?;
        self.resolve(href)
    }

    pub(super) fn calendar(&self, response: &Response) -> Option<Collection> {
        if !response
            .prop(DAV, "resourcetype")
            .is_some_and(|p| p.has_child(CALDAV, "calendar"))
        {
            return None;
        }
        let components = response
            .prop(CALDAV, "supported-calendar-component-set")
            .map_or_default(|p| p.components.as_slice());
        Some(Collection {
            href: self.resolve(&response.href).ok()?,
            display_name: response.text(DAV, "displayname").map(str::to_owned),
            supports_vtodo: components.is_empty() || components.iter().any(|c| c == "VTODO"),
            supports_vevent: components.is_empty() || components.iter().any(|c| c == "VEVENT"),
            change_token: response
                .text(DAV, "sync-token")
                .or_else(|| response.text(CALSERVER, "getctag"))
                .map(str::to_owned),
            sync_token: response.text(DAV, "sync-token").map(str::to_owned),
            color: response
                .text(APPLE_ICAL, "calendar-color")
                .and_then(css_color),
        })
    }
}
