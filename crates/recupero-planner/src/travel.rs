//! Travel time: where an appointment is, how long it takes to get there,
//! and the trips around a day's appointments.
//!
//! How long a trip takes comes from a [`TravelTimes`] source. This crate
//! has one, [`FixedTimes`]: a default with values per place. A routing
//! service (self-hosted) can be another source later; the planner only sees
//! the trips.

use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};

use crate::Travel;

/// Where travel times come from.
///
/// A place is a [normalised](place) location. `None` stands for wherever
/// the user is between appointments (home, say), which Recupero does not
/// know.
pub trait TravelTimes {
    /// How long it takes from `from` to `to`. Zero or less: no trip.
    fn duration(&self, from: Option<&str>, to: Option<&str>) -> SignedDuration;
}

/// Travel times without routing: the same time to every place, unless a
/// rule for the place says otherwise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixedTimes {
    default: SignedDuration,
    /// Normalised part of a location, and the time to and from there.
    places: Vec<(String, SignedDuration)>,
}

impl FixedTimes {
    /// `default` to every place; `places` holds parts of a location, or
    /// coordinates, with their own time. The first rule that matches
    /// ([`Self::of`]) wins; a rule that is [no place](place) is left out.
    #[must_use]
    pub fn new(default: SignedDuration, places: &[(&str, SignedDuration)]) -> Self {
        Self {
            default,
            places: places
                .iter()
                .filter_map(|&(text, d)| Some((place(text)?, d)))
                .collect(),
        }
    }

    /// The time to and from a [normalised](place) place: that of the first
    /// rule whose text is part of it, or for coordinates, of the first rule
    /// with coordinates within [`NEAR_METRES`] of them. Text never matches
    /// coordinates, nor the other way round.
    #[must_use]
    pub fn of(&self, place: &str) -> SignedDuration {
        let point = coordinates(place);
        self.places
            .iter()
            .find(|(rule, _)| match (point, coordinates(rule)) {
                (Some(a), Some(b)) => near(a, b),
                (None, None) => place.contains(rule.as_str()),
                _ => false,
            })
            .map_or(self.default, |&(_, d)| d)
    }
}

impl TravelTimes for FixedTimes {
    /// To or from a place: its time. From one place to another: the longer
    /// of the two, as nothing is known about the way between them.
    fn duration(&self, from: Option<&str>, to: Option<&str>) -> SignedDuration {
        [from, to]
            .into_iter()
            .flatten()
            .map(|p| self.of(p))
            .max()
            .unwrap_or(SignedDuration::ZERO)
    }
}

/// How close two coordinates are to be the same place: 100 m.
pub const NEAR_METRES: f64 = 100.0;

/// A location as a place to travel to, normalised, or `None` if it is none.
///
/// A place is text or coordinates, never a link: links (`https://…`,
/// `www.…`, `mailto:`, `tel:`, `sip:`) are taken out first, so that
/// `Room 4, https://meet.example.org/abc` is the place `room 4` and a
/// location of nothing but links (an online meeting) is none. What is left
/// is either [coordinates](coordinates), written as `lat,lon` with six
/// decimals, or text: lower case, white space collapsed, without separators
/// at either end.
#[must_use]
pub fn place(location: &str) -> Option<String> {
    let text = label(location)?;
    Some(match parse_coordinates(&text) {
        Some((lat, lon)) => format_coordinates(lat, lon),
        None => text.to_lowercase(),
    })
}

/// A location as people read it: links taken out, white space collapsed,
/// case kept; coordinates as they were written. `None` if nothing is left.
#[must_use]
pub fn label(location: &str) -> Option<String> {
    let mut kept: Vec<&str> = Vec::new();
    for word in location.split_whitespace() {
        let core = word.trim_matches(|c: char| {
            matches!(
                c,
                '<' | '>' | '(' | ')' | '[' | ']' | '"' | '\'' | ',' | ';'
            )
        });
        if is_link(core) {
            continue;
        }
        // A lone separator after another one (or at the start) is what is
        // left around a link that was taken out.
        let separator = word.chars().all(is_separator);
        if separator && kept.last().is_none_or(|w| w.ends_with(is_separator)) {
            continue;
        }
        kept.push(word);
    }
    let text = kept.join(" ");
    // Not `-` at the start: that may be a negative coordinate.
    let text = text
        .trim_start_matches(|c: char| {
            c.is_whitespace() || matches!(c, ',' | ';' | ':' | '|' | '/' | ')' | ']' | '>')
        })
        .trim_end_matches(|c: char| {
            c.is_whitespace()
                || matches!(c, ',' | ';' | ':' | '|' | '/' | '-' | '–' | '(' | '[' | '<')
        });
    (!text.is_empty()).then(|| text.to_owned())
}

/// The place at the coordinates of an iCalendar `GEO` value (`lat;lon`),
/// or `None` if they are not [plausible](coordinates).
#[must_use]
pub fn geo(value: &str) -> Option<String> {
    let (lat, lon) = value.trim().split_once(';')?;
    let (lat, lon) = (number(lat)?, number(lon)?);
    plausible(lat, lon).then(|| format_coordinates(lat, lon))
}

/// The coordinates (latitude, longitude, in degrees) of a place, if it is
/// coordinates.
///
/// Coordinates are two decimal numbers with a decimal point, separated by
/// a comma, a semicolon or white space (`48.1372, 11.5755`), or a `geo:`
/// URI (`geo:48.1372,11.5755`). They are plausible if the latitude is
/// within ±90 and the longitude within ±180, and not both are zero.
#[must_use]
pub fn coordinates(place: &str) -> Option<(f64, f64)> {
    parse_coordinates(place)
}

/// Whether two normalised places are the same: the same text, or
/// coordinates within [`NEAR_METRES`] of each other.
#[must_use]
pub fn same_place(a: &str, b: &str) -> bool {
    match (coordinates(a), coordinates(b)) {
        (Some(a), Some(b)) => near(a, b),
        (None, None) => a == b,
        _ => false,
    }
}

fn is_link(word: &str) -> bool {
    let word = word.to_ascii_lowercase();
    word.contains("://")
        || word.starts_with("www.")
        || ["mailto:", "tel:", "sip:", "sips:"]
            .iter()
            .any(|scheme| word.starts_with(scheme))
}

fn is_separator(c: char) -> bool {
    matches!(
        c,
        ',' | ';' | ':' | '-' | '–' | '|' | '/' | '(' | ')' | '[' | ']' | '<' | '>'
    )
}

fn parse_coordinates(text: &str) -> Option<(f64, f64)> {
    let text = text.trim();
    let (lat, lon) = if let Some(uri) = text
        .get(..4)
        .filter(|s| s.eq_ignore_ascii_case("geo:"))
        .and(text.get(4..))
    {
        // RFC 5870: `geo:lat,lon[,alt][;params]`.
        let point = uri.split(';').next()?;
        let mut parts = point.split(',');
        let (lat, lon) = (parts.next()?, parts.next()?);
        if parts.count() > 1 {
            return None;
        }
        (number(lat)?, number(lon)?)
    } else {
        let mut parts = text
            .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';'))
            .filter(|p| !p.is_empty());
        let (lat, lon) = (parts.next()?, parts.next()?);
        if parts.next().is_some() || !lat.contains('.') || !lon.contains('.') {
            return None;
        }
        (number(lat)?, number(lon)?)
    };
    plausible(lat, lon).then_some((lat, lon))
}

fn number(text: &str) -> Option<f64> {
    let text = text.trim();
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    let valid = !digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_digit() || c == '.')
        && digits.chars().any(|c| c.is_ascii_digit());
    valid.then(|| text.parse().ok()).flatten()
}

fn plausible(lat: f64, lon: f64) -> bool {
    lat.is_finite()
        && lon.is_finite()
        && (-90.0..=90.0).contains(&lat)
        && (-180.0..=180.0).contains(&lon)
        && (lat != 0.0 || lon != 0.0)
}

fn format_coordinates(lat: f64, lon: f64) -> String {
    // Without `-0.000000`.
    let tidy = |x: f64| if x == 0.0 { 0.0 } else { x };
    format!("{:.6},{:.6}", tidy(lat), tidy(lon))
}

/// Whether two coordinates are within [`NEAR_METRES`] of each other
/// (haversine distance on a sphere of the earth's mean radius).
fn near((lat1, lon1): (f64, f64), (lat2, lon2): (f64, f64)) -> bool {
    const EARTH_RADIUS_METRES: f64 = 6_371_008.8;
    let (p1, p2) = (lat1.to_radians(), lat2.to_radians());
    let dp = p2 - p1;
    let dl = (lon2 - lon1).to_radians();
    let h = (dp / 2.0).sin().powi(2) + p1.cos() * p2.cos() * (dl / 2.0).sin().powi(2);
    let distance = 2.0 * EARTH_RADIUS_METRES * h.sqrt().min(1.0).asin();
    distance <= NEAR_METRES
}

/// Which trips are wanted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Legs {
    /// The way to an appointment.
    pub to: bool,
    /// The way back from it.
    pub back: bool,
}

/// The travel a block of an errand at `place` needs around it: there and
/// back, as far as `legs` want them. Its [`Travel::place`] is `None`: set
/// it to let blocks at the same place share their travel.
#[must_use]
pub fn errand(place: &str, times: &dyn TravelTimes, legs: Legs) -> Travel {
    let positive = |d: SignedDuration| d.max(SignedDuration::ZERO);
    Travel {
        before: if legs.to {
            positive(times.duration(None, Some(place)))
        } else {
            SignedDuration::ZERO
        },
        after: if legs.back {
            positive(times.duration(Some(place), None))
        } else {
            SignedDuration::ZERO
        },
        place: None,
    }
}

/// Something at a place that needs travel: an event, say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Appointment {
    pub start: Timestamp,
    pub end: Timestamp,
    /// A [normalised](place) location.
    pub place: String,
    /// Contexts whose daily budget its travel counts toward.
    pub budget_of: Vec<usize>,
}

/// Which way a trip goes, seen from its appointment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Leg {
    /// To the appointment, right before it.
    To,
    /// Back from the appointment, right after it.
    Back,
}

/// One trip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trip {
    /// Index of the appointment the trip belongs to.
    pub appointment: usize,
    pub leg: Leg,
    /// Indexes of the appointments it goes from and to; `None` for
    /// elsewhere.
    pub from: Option<usize>,
    pub to: Option<usize>,
    pub start: Timestamp,
    pub end: Timestamp,
    /// The contexts of its appointment.
    pub budget_of: Vec<usize>,
}

/// The trips around `appointments`, sorted by start.
///
/// Appointments are taken in order of their start. One that follows
/// another on the same local day (in `tz`) is reached from there: at the
/// same place without a trip, at another place with one trip from there
/// to it. That trip goes right before the second appointment and belongs
/// to it ([`Leg::To`]); if only the way back is wanted, it goes right after
/// the first one and belongs to that ([`Leg::Back`]). Otherwise the user
/// comes from elsewhere before an appointment and goes back after it, as
/// far as `legs` want those trips.
///
/// Of appointments that overlap, the one that ends last counts for what
/// comes after: the next trip starts there, and so does the way back. One
/// inside another is reached from the outer one with a trip there if its
/// place is another one, but gets no way back of its own.
///
/// Appointments at a place without travel time (zero both ways) are left
/// out. Trips are never shortened: one may
/// overlap an appointment that is too close.
#[must_use]
pub fn trips(
    appointments: &[Appointment],
    times: &dyn TravelTimes,
    legs: Legs,
    tz: &TimeZone,
) -> Vec<Trip> {
    let mut order: Vec<usize> = (0..appointments.len())
        .filter(|&i| {
            let a = &appointments[i];
            a.end > a.start
                && (times.duration(None, Some(&a.place)).is_positive()
                    || times.duration(Some(&a.place), None).is_positive())
        })
        .collect();
    order.sort_by_key(|&i| (appointments[i].start, appointments[i].end, i));

    let mut out = Vec::new();
    let mut push = |appointment: usize,
                    leg: Leg,
                    (from, to): (Option<usize>, Option<usize>),
                    d: SignedDuration| {
        if !d.is_positive() {
            return;
        }
        let a = &appointments[appointment];
        let (start, end) = match leg {
            Leg::To => (a.start.checked_sub(d).unwrap_or(Timestamp::MIN), a.start),
            Leg::Back => (a.end, a.end.checked_add(d).unwrap_or(Timestamp::MAX)),
        };
        out.push(Trip {
            appointment,
            leg,
            from,
            to,
            start,
            end,
            budget_of: a.budget_of.clone(),
        });
    };
    let place = |i: usize| Some(appointments[i].place.as_str());
    let day = |t: Timestamp| tz.to_datetime(t).date();
    let within = |p: usize, i: usize| appointments[i].end <= appointments[p].end;
    let follows = |p: usize, i: usize| {
        let (p, i) = (&appointments[p], &appointments[i]);
        i.start < p.end || day(p.end) == day(i.start)
    };

    let mut previous: Option<usize> = None;
    for &i in &order {
        match previous {
            Some(p) if follows(p, i) => {
                if !same_place(&appointments[p].place, &appointments[i].place) {
                    let d = times.duration(place(p), place(i));
                    if legs.to {
                        push(i, Leg::To, (Some(p), Some(i)), d);
                    } else if legs.back && !within(p, i) {
                        push(p, Leg::Back, (Some(p), Some(i)), d);
                    }
                }
            }
            Some(p) => {
                if legs.back {
                    push(
                        p,
                        Leg::Back,
                        (Some(p), None),
                        times.duration(place(p), None),
                    );
                }
                if legs.to {
                    push(i, Leg::To, (None, Some(i)), times.duration(None, place(i)));
                }
            }
            None => {
                if legs.to {
                    push(i, Leg::To, (None, Some(i)), times.duration(None, place(i)));
                }
            }
        }
        // The user is where the appointment that ends last is, not the one
        // that starts last: a shorter one inside it ends no visit.
        previous = previous
            .filter(|&p| appointments[p].end > appointments[i].end)
            .or(Some(i));
    }
    if let Some(p) = previous
        && legs.back
    {
        push(
            p,
            Leg::Back,
            (Some(p), None),
            times.duration(place(p), None),
        );
    }
    out.sort_by_key(|t| (t.start, t.end, t.appointment));
    out
}
