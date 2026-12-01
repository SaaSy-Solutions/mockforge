//! What a recording holds that a scrub rule would have removed.
//!
//! The recorder scrubs by rule, and a rule set is written by someone who
//! knows what the traffic carries. [`Scan`] says what it carries, in two
//! ways: values of a sensitive class wherever they are, found by their
//! shape, and fields whose name says what they hold. It counts a class and
//! shows one value masked, and never a value as it is. [`Scan::rules`] gives
//! the rules that remove what was found, to record with.
//!
//! No rule can find what is sensitive only by what it means: a person's
//! name, an address, a diagnosis in free text. A scan says so, and a test
//! holds it to removing everything it does find.

use std::collections::{BTreeMap, BTreeSet};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::models::RecordedExchange;
use crate::scrubbing::{ScrubRule, ScrubTarget};

/// A class of value that a rule can find wherever it is, by its shape.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Class {
    /// An email address.
    Email,
    /// A card number: thirteen to nineteen digits whose checksum holds, and
    /// whose first digit is one a card issuer uses.
    CreditCard,
    /// A US social security number, with its dashes.
    Ssn,
    /// A North American phone number: ten digits after an optional `+1`.
    Phone,
    /// An international bank account number whose checksum holds.
    Iban,
    /// A public IPv4 address. One of a private network says nothing about a
    /// person and is not counted.
    IpAddress,
    /// A key of a shape the table of keys knows (`mockforge_contracts::keys`),
    /// wherever it is.
    #[serde(rename = "api-key")]
    Key,
}

impl Class {
    /// Every class, in the order a report lists them.
    pub const ALL: [Class; 7] = [
        Class::Email,
        Class::CreditCard,
        Class::Ssn,
        Class::Phone,
        Class::Iban,
        Class::IpAddress,
        Class::Key,
    ];

    /// The class as a report names it.
    pub fn label(self) -> &'static str {
        match self {
            Class::Email => "email",
            Class::CreditCard => "credit-card",
            Class::Ssn => "ssn",
            Class::Phone => "phone",
            Class::Iban => "iban",
            Class::IpAddress => "ip-address",
            Class::Key => "api-key",
        }
    }
}

/// The pattern of a social security number, as a scrub rule takes it too.
const SSN: &str = r"\b\d{3}-\d{2}-\d{4}\b";
/// The pattern of a phone number, as a scrub rule takes it too.
const PHONE: &str = r"\b(?:\+1[ .-]?)?\(?[2-9]\d{2}\)?[ .-][2-9]\d{2}[ .-]\d{4}\b";
/// The pattern of an IBAN, as a scrub rule takes it too. A report counts
/// one only when its checksum holds; the rule takes every one of the shape.
const IBAN: &str = r"\b[A-Z]{2}\d{2}[A-Z0-9]{11,30}\b";

/// How much of one class a recording holds.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ByShape {
    /// The class.
    pub class: Class,
    /// How many values, the same value counted once in an exchange.
    pub values: usize,
    /// How many exchanges hold one.
    pub exchanges: usize,
    /// One value, masked: enough to see the class is right, never the value.
    pub example: String,
}

/// Where a field whose name says what it holds was found.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Place {
    /// A member of a JSON body, named by its path from the top of the body.
    Body,
    /// A parameter of a query string or of a form body, by its name.
    Parameter,
    /// A header, by its name.
    Header,
}

impl Place {
    /// The place as a report names it.
    pub fn label(self) -> &'static str {
        match self {
            Place::Body => "body",
            Place::Parameter => "parameter",
            Place::Header => "header",
        }
    }
}

/// How much of one field, or header, a recording holds, in the exchanges
/// that hold it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ByName {
    /// The field as the traffic names it: a path into a JSON body from its
    /// top, a parameter's name, or a header's name.
    pub field: String,
    /// Where it was found.
    pub place: Place,
    /// How many exchanges hold it, with something in it.
    pub exchanges: usize,
    /// Up to three of those exchanges, as `METHOD /path`, the ones with the
    /// most of them first, each with how many.
    pub at: Vec<String>,
    /// Whether one was found inside an array, where a rule by path does not
    /// reach: the rule is then one on the body's text, by the field's name.
    #[serde(default)]
    pub in_array: bool,
}

/// What a recording holds.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Scan {
    /// How many exchanges were read.
    pub exchanges: usize,
    /// What was found by shape, the class with the most exchanges first.
    pub by_shape: Vec<ByShape>,
    /// What was found by name, the field with the most exchanges first.
    pub by_name: Vec<ByName>,
}

/// What a field is called when its name says what it holds. A name is one of
/// these once it is read in lower case and without `_` and `-`, or when it
/// ends with one of them: `user_password` and `X-Api-Key` are, `token_count`
/// and `protein` are not.
const NAMED: [&str; 33] = [
    "password",
    "passwd",
    "pwd",
    "secret",
    "token",
    "apikey",
    "authorization",
    "cookie",
    "sessionid",
    "ssn",
    "socialsecuritynumber",
    "nationalid",
    "taxid",
    "dob",
    "dateofbirth",
    "birthdate",
    "mrn",
    "medicalrecordnumber",
    "diagnosis",
    "passportnumber",
    "passport",
    "driverslicense",
    "licensenumber",
    "routingnumber",
    "accountnumber",
    "cvv",
    "cvc",
    "cardnumber",
    "creditcard",
    "iban",
    "salary",
    "policynumber",
    "phonenumber",
];

/// Whether a field's name says what it holds.
fn is_sensitive(name: &str) -> bool {
    let plain: String = name
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(|character| character.to_lowercase())
        .collect();
    NAMED.iter().any(|base| plain == *base || plain.ends_with(base))
}

/// The patterns a value of a class is found by. Those a scrub rule has of
/// its own are up there, as the rule takes them.
struct Shapes {
    email: Regex,
    card: Regex,
    ssn: Regex,
    phone: Regex,
    iban: Regex,
    ipv4: Regex,
}

impl Shapes {
    fn new() -> Self {
        fn compiled(source: &str) -> Regex {
            Regex::new(source).expect("a reviewed regular expression compiles")
        }
        Shapes {
            email: compiled(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}"),
            card: compiled(r"\b[2-6]\d(?:[- ]?\d){11,17}\b"),
            ssn: compiled(SSN),
            phone: compiled(PHONE),
            iban: compiled(IBAN),
            ipv4: compiled(r"\b(?:\d{1,3}\.){3}\d{1,3}\b"),
        }
    }
}

/// Whether the digits hold the checksum a card number carries (Luhn).
fn luhn_holds(digits: &str) -> bool {
    let mut sum = 0u32;
    for (position, digit) in digits.bytes().rev().enumerate() {
        let mut value = u32::from(digit - b'0');
        if position % 2 == 1 {
            value *= 2;
            if value > 9 {
                value -= 9;
            }
        }
        sum += value;
    }
    sum % 10 == 0
}

/// Whether a social security number could be one: no part of it is the one
/// that was never given.
fn ssn_may_be_one(number: &str) -> bool {
    match number.split('-').collect::<Vec<&str>>().as_slice() {
        [area, group, serial] => {
            !matches!(*area, "000" | "666")
                && !area.starts_with('9')
                && *group != "00"
                && *serial != "0000"
        }
        _ => false,
    }
}

/// Whether an IBAN's checksum holds: the number it spells, country code
/// first moved to the end, leaves 1 when divided by 97.
fn iban_holds(number: &str) -> bool {
    let moved: String = format!("{}{}", &number[4..], &number[..4]);
    let mut remainder = 0u32;
    for character in moved.chars() {
        let value = match character {
            digit @ '0'..='9' => u32::from(digit as u32 - u32::from('0')),
            letter @ 'A'..='Z' => u32::from(letter as u32 - u32::from('A')) + 10,
            _ => return false,
        };
        // A letter spells two digits.
        remainder = if character.is_ascii_digit() {
            (remainder * 10 + value) % 97
        } else {
            (remainder * 100 + value) % 97
        };
    }
    remainder == 1
}

/// The octets of an IPv4 address, when each of them is one.
fn octets(address: &str) -> Option<[u8; 4]> {
    let mut found = [0u8; 4];
    for (slot, part) in found.iter_mut().zip(address.split('.')) {
        *slot = part.parse().ok()?;
    }
    Some(found)
}

/// Whether an address is one of a public network: not a private one, not
/// loopback, not link-local, and not reserved.
fn is_public(address: &str) -> bool {
    let Some([first, second, ..]) = octets(address) else {
        return false;
    };
    match first {
        0 | 10 | 127 => false,
        172 => !(16..=31).contains(&second),
        192 => second != 168,
        169 => second != 254,
        first => first < 224,
    }
}

/// The value as a report shows it: enough to see the class is right, and
/// not the value. A key is known by what it is and not shown at all.
fn masked(class: Class, value: &str) -> String {
    let digits: String = value.chars().filter(char::is_ascii_digit).collect();
    let last = |count: usize| {
        digits.get(digits.len().saturating_sub(count)..).unwrap_or_default().to_string()
    };
    match class {
        Class::Email => {
            let (local, domain) = value.split_once('@').unwrap_or((value, ""));
            let first = local.chars().next().map(String::from).unwrap_or_default();
            let ending = domain
                .rsplit_once('.')
                .map_or(String::new(), |(_, ending)| format!(".{ending}"));
            format!("{first}***@***{ending}")
        }
        Class::CreditCard => format!("**** **** **** {}", last(4)),
        Class::Ssn => format!("***-**-{}", last(4)),
        Class::Phone => format!("***-***-{}", last(4)),
        Class::Iban => format!(
            "{}…{}",
            &value[..2],
            value.get(value.len().saturating_sub(4)..).unwrap_or_default()
        ),
        Class::IpAddress => format!("{}.x.x.x", value.split('.').next().unwrap_or_default()),
        Class::Key => match mockforge_contracts::keys::format_of(value) {
            Some(shape) => format!("a {} key ({})", shape.provider, shape.name),
            None => "a key".to_string(),
        },
    }
}

/// The values of each class in `text`, by class.
fn find_shapes(shapes: &Shapes, text: &str, found: &mut BTreeMap<Class, BTreeSet<String>>) {
    let mut keep = |class: Class, value: &str| {
        found.entry(class).or_default().insert(value.to_string());
    };
    for email in shapes.email.find_iter(text) {
        keep(Class::Email, email.as_str());
    }
    for candidate in shapes.card.find_iter(text) {
        let digits: String = candidate.as_str().chars().filter(char::is_ascii_digit).collect();
        if (13..=19).contains(&digits.len()) && luhn_holds(&digits) {
            keep(Class::CreditCard, &digits);
        }
    }
    for number in shapes.ssn.find_iter(text) {
        if ssn_may_be_one(number.as_str()) {
            keep(Class::Ssn, number.as_str());
        }
    }
    for number in shapes.phone.find_iter(text) {
        keep(Class::Phone, number.as_str());
    }
    for number in shapes.iban.find_iter(text) {
        if iban_holds(number.as_str()) {
            keep(Class::Iban, number.as_str());
        }
    }
    for address in shapes.ipv4.find_iter(text) {
        let value = address.as_str();
        let before = text[..address.start()].chars().next_back();
        let after = &text[address.end()..];
        // A version is written like an address, after a slash or a `v`, and
        // a longer dotted number is not one either.
        let version = before.is_some_and(|character| matches!(character, '/' | 'v' | 'V' | '.'))
            || after.starts_with('.');
        if !version && is_public(value) {
            keep(Class::IpAddress, value);
        }
    }
    // The walk of the key shapes calls back with `Fn`, so what it finds is
    // gathered and kept after it.
    let keys = std::cell::RefCell::new(Vec::new());
    mockforge_contracts::keys::replace_runs(text, |run| {
        if mockforge_contracts::keys::format_of(run).is_some() {
            keys.borrow_mut().push(run.to_string());
        }
        None
    });
    for run in keys.into_inner() {
        keep(Class::Key, &run);
    }
}

/// Whether a value holds something: not null, not empty.
fn holds_something(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
        _ => true,
    }
}

/// The members of a JSON body whose names say what they hold, by their
/// paths, and whether one was inside an array.
fn walk(value: &Value, path: &mut Vec<String>, in_array: bool, found: &mut BTreeMap<String, bool>) {
    match value {
        Value::Object(map) => {
            for (key, inner) in map {
                path.push(key.clone());
                if is_sensitive(key) && holds_something(inner) {
                    *found.entry(path.join(".")).or_insert(false) |= in_array;
                }
                walk(inner, path, in_array, found);
                path.pop();
            }
        }
        Value::Array(items) => {
            for item in items {
                walk(item, path, true, found);
            }
        }
        _ => {}
    }
}

/// The parameters of a query string or of a form body whose names say what
/// they hold.
fn parameters(text: &str, found: &mut BTreeSet<String>) {
    for pair in text.split(['&', ';']) {
        if let Some((name, value)) = pair.split_once('=') {
            let name = name.trim_start_matches('?');
            if is_sensitive(name) && !value.is_empty() && !value.contains('{') {
                found.insert(name.to_string());
            }
        }
    }
}

/// The texts of an exchange that a value can be in: its headers, its query
/// string, its body when it is text, and the answer's.
fn texts(exchange: &RecordedExchange) -> Vec<(&'static str, String)> {
    let request = &exchange.request;
    let body = |text: &Option<String>, encoding: &str| -> String {
        (encoding == "utf8")
            .then(|| text.as_deref().unwrap_or_default().to_string())
            .unwrap_or_default()
    };
    let mut texts = vec![
        ("headers", request.headers.clone()),
        ("body", body(&request.body, &request.body_encoding)),
    ];
    if let Some(query) = &request.query_params {
        texts.push(("query", query.clone()));
    }
    if let Some(response) = &exchange.response {
        texts.push(("headers", response.headers.clone()));
        texts.push(("body", body(&response.body, &response.body_encoding)));
    }
    texts
}

/// The exchanges that hold the most of a field, with how many, three at the
/// most.
fn busiest(counts: &BTreeMap<String, usize>) -> Vec<String> {
    let mut counted: Vec<(usize, &String)> =
        counts.iter().map(|(at, count)| (*count, at)).collect();
    counted.sort_by(|one, other| other.0.cmp(&one.0).then_with(|| one.1.cmp(other.1)));
    counted
        .into_iter()
        .take(3)
        .map(|(count, at)| format!("{at} ({count})"))
        .collect()
}

impl Scan {
    /// What `exchanges` hold.
    pub fn of(exchanges: &[RecordedExchange]) -> Scan {
        let shapes = Shapes::new();
        let mut by_shape: BTreeMap<Class, (usize, usize, Option<String>)> = BTreeMap::new();
        let mut by_name: BTreeMap<(String, Place), (usize, BTreeMap<String, usize>, bool)> =
            BTreeMap::new();
        for exchange in exchanges {
            let request = &exchange.request;
            let at = request.path.split('?').next().unwrap_or(&request.path).to_string();
            let at = format!("{} {at}", request.method);

            let mut found: BTreeMap<Class, BTreeSet<String>> = BTreeMap::new();
            let mut members: BTreeMap<String, bool> = BTreeMap::new();
            let mut names: BTreeSet<String> = BTreeSet::new();
            for (what, text) in texts(exchange) {
                find_shapes(&shapes, &text, &mut found);
                if what == "body" {
                    if let Ok(json) = serde_json::from_str::<Value>(&text) {
                        walk(&json, &mut Vec::new(), false, &mut members);
                    } else if text.contains('=') {
                        parameters(&text, &mut names);
                    }
                } else if what == "query" {
                    parameters(&text, &mut names);
                } else if let Ok(headers) = serde_json::from_str::<Value>(&text) {
                    if let Some(map) = headers.as_object() {
                        for name in map.keys().filter(|name| is_sensitive(name)) {
                            members.entry(format!("@{name}")).or_insert(false);
                        }
                    }
                }
            }
            for (class, values) in found {
                let (count, exchanges, example) = by_shape.entry(class).or_default();
                *count += values.len();
                *exchanges += 1;
                if example.is_none() {
                    if let Some(first) = values.first() {
                        *example = Some(masked(class, first));
                    }
                }
            }
            let mut named: Vec<(String, Place, bool)> = members
                .into_iter()
                .map(|(field, in_array)| {
                    if let Some(header) = field.strip_prefix('@') {
                        (header.to_string(), Place::Header, false)
                    } else {
                        (field, Place::Body, in_array)
                    }
                })
                .collect();
            named.extend(names.into_iter().map(|name| (name, Place::Parameter, false)));
            for (field, place, in_array) in named {
                let (exchanges, counts, arrays) = by_name.entry((field, place)).or_default();
                *exchanges += 1;
                *counts.entry(at.clone()).or_default() += 1;
                *arrays |= in_array;
            }
        }
        let mut by_shape: Vec<ByShape> = by_shape
            .into_iter()
            .map(|(class, (values, exchanges, example))| ByShape {
                class,
                values,
                exchanges,
                example: example.unwrap_or_default(),
            })
            .collect();
        by_shape.sort_by(|one, other| {
            other.exchanges.cmp(&one.exchanges).then_with(|| one.class.cmp(&other.class))
        });
        let mut by_name: Vec<ByName> = by_name
            .into_iter()
            .map(|((field, place), (exchanges, counts, in_array))| ByName {
                field,
                place,
                exchanges,
                at: busiest(&counts),
                in_array,
            })
            .collect();
        by_name.sort_by(|one, other| {
            other
                .exchanges
                .cmp(&one.exchanges)
                .then_with(|| one.place.cmp(&other.place))
                .then_with(|| one.field.cmp(&other.field))
        });
        Scan {
            exchanges: exchanges.len(),
            by_shape,
            by_name,
        }
    }

    /// The classes nothing was found of, in the order a report lists them.
    pub fn absent(&self) -> Vec<Class> {
        Class::ALL
            .into_iter()
            .filter(|class| !self.by_shape.iter().any(|found| found.class == *class))
            .collect()
    }

    /// Whether anything was found.
    pub fn is_empty(&self) -> bool {
        self.by_shape.is_empty() && self.by_name.is_empty()
    }

    /// The rules that remove what was found, for `MOCKFORGE_CAPTURE_SCRUB`.
    /// A value found by its shape is removed by the rule of that shape; a
    /// field by a rule for its path, its name or its header. A test holds
    /// that, scrubbed with them, the same exchanges hold none of it.
    pub fn rules(&self) -> Vec<ScrubRule> {
        let redacted = || "[redacted]".to_string();
        let by_shape = |class: Class| {
            let pattern = |source: &str| ScrubRule::Regex {
                pattern: source.to_string(),
                replacement: redacted(),
                target: ScrubTarget::All,
            };
            match class {
                Class::Email => ScrubRule::Email {
                    replacement: "user@example.com".to_string(),
                },
                Class::CreditCard => ScrubRule::CreditCard {
                    replacement: "XXXX-XXXX-XXXX-XXXX".to_string(),
                },
                Class::IpAddress => ScrubRule::IpAddress {
                    replacement: "127.0.0.1".to_string(),
                },
                Class::Key => ScrubRule::Key,
                Class::Ssn => pattern(SSN),
                Class::Phone => pattern(PHONE),
                Class::Iban => pattern(IBAN),
            }
        };
        let by_name = |named: &ByName| match named.place {
            Place::Header => ScrubRule::Header {
                name: named.field.clone(),
                replacement: redacted(),
            },
            Place::Parameter => ScrubRule::Regex {
                pattern: format!("({}=)[^&#]*", regex::escape(&named.field)),
                replacement: "${1}[redacted]".to_string(),
                target: ScrubTarget::All,
            },
            // A rule by path reaches a member of an object and no further;
            // inside an array the body's text is what a rule can read.
            Place::Body if !named.in_array => ScrubRule::Field {
                field: named.field.clone(),
                replacement: redacted(),
                target: ScrubTarget::All,
            },
            Place::Body => {
                let name = named.field.rsplit('.').next().unwrap_or(&named.field);
                ScrubRule::Regex {
                    pattern: format!(
                        "(\"{}\"\\s*:\\s*)(?:\"(?:[^\"\\\\]|\\\\.)*\"|-?\\d+(?:\\.\\d+)?|true|false|null)",
                        regex::escape(name)
                    ),
                    replacement: "${1}\"[redacted]\"".to_string(),
                    target: ScrubTarget::Body,
                }
            }
        };
        self.by_shape
            .iter()
            .map(|found| by_shape(found.class))
            .chain(self.by_name.iter().map(by_name))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Protocol, RecordedRequest, RecordedResponse};
    use crate::scrubbing::{ScrubConfig, Scrubber};
    use chrono::Utc;
    use serde_json::json;

    /// An exchange as the recorder writes one: headers as JSON, a text
    /// body, a query string when it has one, and an answer.
    fn exchange(
        id: &str,
        method: &str,
        path: &str,
        headers: Value,
        body: &str,
        query: Option<&str>,
        answer: &str,
    ) -> RecordedExchange {
        RecordedExchange {
            request: RecordedRequest {
                id: id.to_string(),
                protocol: Protocol::Http,
                timestamp: Utc::now(),
                method: method.to_string(),
                path: path.to_string(),
                query_params: query.map(str::to_string),
                headers: headers.to_string(),
                body: Some(body.to_string()),
                body_encoding: "utf8".to_string(),
                client_ip: None,
                trace_id: None,
                span_id: None,
                duration_ms: None,
                status_code: None,
                tags: None,
            },
            response: Some(RecordedResponse {
                request_id: id.to_string(),
                status_code: 200,
                headers: "{}".to_string(),
                body: Some(answer.to_string()),
                body_encoding: "utf8".to_string(),
                size_bytes: 0,
                timestamp: Utc::now(),
            }),
        }
    }

    /// Three exchanges of a clinic's API, holding one of everything a scan
    /// can find, and a few things that only look like them.
    fn clinic() -> Vec<RecordedExchange> {
        let patient = json!({
            "patient": {
                "name": "Ada Lovelace",
                "date_of_birth": "1985-04-12",
                "ssn": "545-12-3456",
                "mrn": "MRN-77120",
                "email": "ada@example.com",
                "phone": "(415) 555-2671"
            },
            "insurance": { "policy_number": "PLC-9", "iban": "GB29NWBK60161331926819" },
            "visits": [{ "diagnosis": "asthma" }],
            "card": "4111 1111 1111 1111"
        });
        let answer = json!({
            "id": 7,
            "client_ip": "203.0.113.7",
            "note": "token_count 3, protein 4.2, Chrome/120.0.0.0, at 10.0.0.5"
        });
        vec![
            exchange(
                "1",
                "POST",
                "/patients",
                json!({
                    "Authorization": "Bearer sk_live_4f2a9c81e7b3d6a04f2a9c81",
                    "Content-Type": "application/json"
                }),
                &patient.to_string(),
                None,
                &answer.to_string(),
            ),
            exchange(
                "2",
                "GET",
                "/search",
                json!({}),
                "",
                Some("q=ada@example.com&password=hunter2"),
                "{}",
            ),
            exchange(
                "3",
                "POST",
                "/login",
                json!({ "Content-Type": "application/x-www-form-urlencoded" }),
                "grant_type=client_credentials&client_secret=s3cr3t&password=hunter2",
                None,
                "{}",
            ),
        ]
    }

    #[test]
    fn values_are_found_by_their_shape_wherever_they_are_and_shown_masked() {
        let scan = Scan::of(&clinic());
        assert_eq!(scan.exchanges, 3);
        let shown: Vec<(&str, usize, usize, &str)> = scan
            .by_shape
            .iter()
            .take(6)
            .map(|found| {
                (found.class.label(), found.values, found.exchanges, found.example.as_str())
            })
            .collect();
        assert_eq!(
            shown,
            vec![
                ("email", 2, 2, "a***@***.com"),
                ("credit-card", 1, 1, "**** **** **** 1111"),
                ("ssn", 1, 1, "***-**-3456"),
                ("phone", 1, 1, "***-***-2671"),
                ("iban", 1, 1, "GB…6819"),
                ("ip-address", 1, 1, "203.x.x.x"),
            ]
        );
        // A key is named by what it is, and never shown.
        let key = &scan.by_shape[6];
        assert_eq!((key.class.label(), key.values, key.exchanges), ("api-key", 1, 1));
        assert!(key.example.starts_with("a ") && key.example.contains("key"), "{}", key.example);
        assert!(scan.absent().is_empty());
    }

    #[test]
    fn fields_are_found_by_their_names_whatever_holds_them() {
        let scan = Scan::of(&clinic());
        let named: Vec<(&str, &str, usize, bool)> = scan
            .by_name
            .iter()
            .map(|found| {
                (found.place.label(), found.field.as_str(), found.exchanges, found.in_array)
            })
            .collect();
        assert_eq!(
            named,
            vec![
                ("parameter", "password", 2, false),
                ("body", "insurance.iban", 1, false),
                ("body", "insurance.policy_number", 1, false),
                ("body", "patient.date_of_birth", 1, false),
                ("body", "patient.mrn", 1, false),
                ("body", "patient.ssn", 1, false),
                ("body", "visits.diagnosis", 1, true),
                ("parameter", "client_secret", 1, false),
                ("header", "Authorization", 1, false),
            ]
        );
        assert_eq!(scan.by_name[0].at, vec!["GET /search (1)", "POST /login (1)"]);
    }

    #[test]
    fn what_only_looks_like_a_class_is_not_found() {
        let text = json!({
            "text": concat!(
                "10.0.0.5, 192.168.1.10, 127.0.0.1, 169.254.1.1, 172.16.0.1, 224.0.0.1; ",
                "Chrome/120.0.0.0 v1.2.3.4 1.2.3.4.5; ",
                "4111 1111 1111 1112; 1732987200000; ",
                "000-12-3456, 666-12-3456, 912-34-5678, 545-00-3456, 545-12-0000; ",
                "GB29NWBK60161331926818"
            ),
            "token_count": 3,
            "protein": 4.2,
            "password_hint": "none"
        });
        let scan = Scan::of(&[exchange(
            "x",
            "GET",
            "/x",
            json!({}),
            &text.to_string(),
            None,
            "{}",
        )]);
        assert!(scan.is_empty(), "{scan:#?}");
    }

    #[test]
    fn the_rules_remove_every_value_the_scan_found() {
        let exchanges = clinic();
        let scan = Scan::of(&exchanges);
        let config = ScrubConfig {
            rules: scan.rules(),
            ..ScrubConfig::default()
        };
        // Written as `MOCKFORGE_CAPTURE_SCRUB` takes them, and read back.
        let written = serde_json::to_string(&config).unwrap();
        let scrubber = Scrubber::new(serde_json::from_str(&written).unwrap()).unwrap();
        let mut scrubbed = exchanges.clone();
        for exchange in &mut scrubbed {
            scrubber.scrub_request(&mut exchange.request);
            if let Some(response) = &mut exchange.response {
                scrubber.scrub_response(response);
            }
        }
        let held: Vec<String> = scrubbed.iter().flat_map(texts).map(|(_, text)| text).collect();
        for value in [
            "ada@example.com",
            "545-12-3456",
            "(415) 555-2671",
            "GB29NWBK60161331926819",
            "4111 1111 1111 1111",
            "203.0.113.7",
            "sk_live_4f2a9c81e7b3d6a04f2a9c81",
            "1985-04-12",
            "MRN-77120",
            "PLC-9",
            "asthma",
            "hunter2",
            "s3cr3t",
        ] {
            assert!(!held.iter().any(|text| text.contains(value)), "{value}: {held:?}");
        }
        // The names stay. So does the one shape whose replacement is a shape
        // of its own, an email address: the rule puts an address in place of
        // an address. The key is gone with its header, whose rule took the
        // whole value.
        let again = Scan::of(&scrubbed);
        let classes: Vec<&str> = again.by_shape.iter().map(|found| found.class.label()).collect();
        assert_eq!(classes, vec!["email"]);
        assert_eq!(again.by_name.len(), scan.by_name.len());
    }

    #[test]
    fn a_report_shows_no_value_as_it_is() {
        let report = serde_json::to_string(&Scan::of(&clinic())).unwrap();
        for value in [
            "ada@example.com",
            "545-12-3456",
            "555-2671",
            "GB29NWBK",
            "4111",
            "203.0.113",
            "sk_live",
            "1985-04-12",
            "MRN-77120",
            "PLC-9",
            "asthma",
            "hunter2",
            "s3cr3t",
            "Lovelace",
        ] {
            assert!(!report.contains(value), "{value}: {report}");
        }
    }

    #[test]
    fn the_rules_are_written_as_the_recorder_reads_them() {
        let scan = Scan::of(&clinic());
        let config = ScrubConfig {
            rules: scan.rules(),
            ..ScrubConfig::default()
        };
        let written = serde_json::to_value(&config).unwrap();
        let types: Vec<&str> = written["rules"]
            .as_array()
            .unwrap()
            .iter()
            .map(|rule| rule["type"].as_str().unwrap())
            .collect();
        assert_eq!(
            types,
            vec![
                "email",
                "creditcard",
                "regex",
                "regex",
                "regex",
                "ipaddress",
                "key",
                "regex",
                "field",
                "field",
                "field",
                "field",
                "field",
                "regex",
                "regex",
                "header",
            ]
        );
        // A field inside an array is removed by its name on the body's text,
        // and a parameter by its name before an `=`.
        assert!(written["rules"][13]["pattern"]
            .as_str()
            .unwrap()
            .starts_with("(\"diagnosis\"\\s*:\\s*)"));
        assert_eq!(written["rules"][14]["pattern"], json!("(client_secret=)[^&#]*"));
        assert_eq!(written["rules"][14]["replacement"], json!("${1}[redacted]"));
        assert_eq!(written["rules"][15]["name"], json!("Authorization"));
    }

    #[test]
    fn a_name_is_read_in_lower_case_and_without_its_marks() {
        for name in [
            "password",
            "user_password",
            "X-Api-Key",
            "date_of_birth",
            "ssn",
            "Set-Cookie",
            "csrf_token",
            "credit_card_number",
            "PASSWORD",
        ] {
            assert!(is_sensitive(name), "{name}");
        }
        for name in [
            "token_count",
            "protein",
            "password_hint",
            "card",
            "email",
            "cards",
        ] {
            assert!(!is_sensitive(name), "{name}");
        }
    }

    #[test]
    fn the_checks_that_cut_what_only_looks_like_a_class() {
        assert!(luhn_holds("4111111111111111"));
        assert!(!luhn_holds("4111111111111112"));
        assert!(luhn_holds("79927398713"));
        assert!(iban_holds("GB29NWBK60161331926819"));
        assert!(iban_holds("DE89370400440532013000"));
        assert!(!iban_holds("GB29NWBK60161331926818"));
        for address in ["203.0.113.7", "8.8.8.8", "172.32.0.1", "192.169.0.1"] {
            assert!(is_public(address), "{address}");
        }
        for address in [
            "10.0.0.5",
            "192.168.1.10",
            "127.0.0.1",
            "169.254.1.1",
            "172.16.0.1",
            "172.31.255.255",
            "224.0.0.1",
            "0.0.0.0",
            "256.1.1.1",
        ] {
            assert!(!is_public(address), "{address}");
        }
    }
}
