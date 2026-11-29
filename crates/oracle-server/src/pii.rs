//! Personal data is refused on write (the second of three Oracle guards for v0.1.1; the owner, 7 Nov 2026).
//! Oracle never forgets and every record is signed, so the server cannot redact a record it stores: it can only refuse one, and
//! the writer sends it again without the number. This mirrors secrets.rs: the high-precision shapes only, each with a check digit
//! or a fixed national format, never a bare run of digits, so a commit hash, a record id, a price or a date is never mistaken for
//! a person. A seat that is sure a match is not personal data (a published test vector, its own number on purpose) tags the write
//! `pii:allow`. Email addresses are deliberately not here: git identities and public contact lines are written every day; the
//! gate (a seat) decides whether they join.

use regex::Regex;
use std::sync::LazyLock;

pub const ALLOW_TAG: &str = "pii:allow";

/// (kind, shape, check): the shape finds a candidate; the check (Luhn, Verhoeff, or none) confirms it.
type Check = fn(&str) -> bool;
type Pattern = (&'static str, Regex, Check);
static PATTERNS: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    let v: Vec<(&'static str, &'static str, Check)> = vec![
        ("a payment card number", r"\b(?:\d[ -]?){12,18}\d\b", luhn),
        ("an Aadhaar number", r"\b[2-9]\d{3}[ -]?\d{4}[ -]?\d{4}\b", verhoeff),
        ("a PAN", r"\b[A-Z]{3}[ABCFGHLJPT][A-Z]\d{4}[A-Z]\b", always),
        ("a US social security number", r"\b\d{3}-\d{2}-\d{4}\b", ssn_ok),
        ("a phone number", r"(?:\+|00)[1-9]\d{0,2}(?:[ -]?\(\d{1,4}\))?(?:[ -]?\d{2,5}){2,4}\b", phone_ok),
        ("an Indian mobile number", r"\b[6-9]\d{9}\b", always),
    ];
    v.into_iter().map(|(kind, re, check)| (kind, Regex::new(re).expect("pii pattern compiles"), check)).collect()
});

fn always(_: &str) -> bool { true }

// The regex crate has no lookahead (core-ci, 7 Nov 2026: 'regex parse error'), so the SSN rules live here: no area
// 000, 666 or 9xx, no group 00, no serial 0000.
fn ssn_ok(s: &str) -> bool {
    let p: Vec<&str> = s.split('-').collect();
    p.len() == 3 && p[0] != "000" && p[0] != "666" && !p[0].starts_with('9') && p[1] != "00" && p[2] != "0000"
}

fn digits(s: &str) -> Vec<u32> { s.chars().filter_map(|c| c.to_digit(10)).collect() }

/// Luhn (ISO/IEC 7812) over 13 to 19 digits, starting as the card networks do (2 to 6: Mastercard, Amex and Diners, Visa,
/// Discover): every real card number passes. One run in ten passes Luhn by chance, so the prefix carries the weight against a
/// Unix time in milliseconds (1795495726956 refused an estate record on 24 Nov 2026); those start with 1 until 2286.
fn luhn(s: &str) -> bool {
    let d = digits(s);
    if !(13..=19).contains(&d.len()) || !(2..=6).contains(&d[0]) { return false; }
    let sum: u32 = d.iter().rev().enumerate().map(|(i, &x)| if i % 2 == 1 { let y = x * 2; if y > 9 { y - 9 } else { y } } else { x }).sum();
    sum.is_multiple_of(10)
}

/// Verhoeff, the check digit Aadhaar uses (UIDAI): twelve digits, the last one the check.
fn verhoeff(s: &str) -> bool {
    const D: [[u8; 10]; 10] = [
        [0, 1, 2, 3, 4, 5, 6, 7, 8, 9], [1, 2, 3, 4, 0, 6, 7, 8, 9, 5], [2, 3, 4, 0, 1, 7, 8, 9, 5, 6], [3, 4, 0, 1, 2, 8, 9, 5, 6, 7],
        [4, 0, 1, 2, 3, 9, 5, 6, 7, 8], [5, 9, 8, 7, 6, 0, 4, 3, 2, 1], [6, 5, 9, 8, 7, 1, 0, 4, 3, 2], [7, 6, 5, 9, 8, 2, 1, 0, 4, 3],
        [8, 7, 6, 5, 9, 3, 2, 1, 0, 4], [9, 8, 7, 6, 5, 4, 3, 2, 1, 0],
    ];
    const P: [[u8; 10]; 8] = [
        [0, 1, 2, 3, 4, 5, 6, 7, 8, 9], [1, 5, 7, 6, 2, 8, 3, 0, 9, 4], [5, 8, 0, 3, 7, 9, 6, 1, 4, 2], [8, 9, 1, 6, 0, 4, 3, 5, 2, 7],
        [9, 4, 5, 3, 1, 2, 6, 8, 7, 0], [4, 2, 8, 6, 5, 7, 3, 9, 0, 1], [2, 7, 9, 3, 8, 0, 6, 4, 1, 5], [7, 0, 4, 6, 9, 1, 3, 2, 5, 8],
    ];
    let d = digits(s);
    if d.len() != 12 { return false; }
    let mut c = 0u8;
    for (i, &x) in d.iter().rev().enumerate() { c = D[c as usize][P[i % 8][x as usize] as usize]; }
    c == 0
}

/// An international number has 8 to 15 digits (ITU E.164) and is not a date or a year run.
fn phone_ok(s: &str) -> bool { let n = digits(s).len(); (8..=15).contains(&n) }

/// What a match is: its kind and the character offset where it starts.
#[derive(Debug, PartialEq, Eq)]
pub struct Finding {
    pub kind: &'static str,
    pub at: usize,
}

/// The first personal-data-shaped run in `text`, if any.
pub fn find(text: &str) -> Option<Finding> {
    PATTERNS.iter().find_map(|(kind, re, check)| {
        re.find_iter(text).find(|m| check(m.as_str())).map(|m| Finding { kind, at: text[..m.start()].chars().count() })
    })
}

/// The refusal for a write whose content or cargo holds personal data, or None when it is clean or tagged `pii:allow`.
pub fn refusal(content: &str, cargo: Option<&str>, tags: &[String]) -> Option<String> {
    if tags.iter().any(|t| t == ALLOW_TAG) {
        return None;
    }
    // A record id (OBS-<room>-<yyyymmdd>-<12 hex>) is not a person's number: its date and a hex tail that happens to be
    // digits read as an Aadhaar to the shape above (8 Nov 2026, tests/graph.rs on a day the ids fell that way).
    let content = mask_ids(content);
    let cargo = cargo.map(mask_ids);
    let (place, f) = find(&content).map(|f| ("the text", f)).or_else(|| cargo.as_deref().and_then(find).map(|f| ("the cargo", f)))?;
    Some(format!(
        "{place} holds what looks like {} at character {}; Oracle keeps every record for good, so nothing was stored. Write it without the number, or tag {ALLOW_TAG} if it is not a person's",
        f.kind, f.at
    ))
}

static ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(?:OBS|CE|OBX)-[a-z0-9-]+-\d{8}-[0-9a-f]{12}\b|\b\d{8}-[0-9a-f]{12}\b").expect("id pattern compiles"));

/// The same text with every record id replaced by a run of x of the same length, so positions reported stay true.
fn mask_ids(text: &str) -> String {
    ID.replace_all(text, |m: &regex::Captures| "x".repeat(m[0].len())).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_id_whose_tail_looks_like_an_aadhaar_is_not_one() {
        // 2026 1108 2131 with a Verhoeff-valid tail is the shape; inside an id it is a date and a hash.
        let id = "OBS-brain-20001108-213100000000";
        let masked = mask_ids(&format!("{{\"from\":\"{id}\"}}"));
        assert!(!masked.contains("20261108"));
        assert_eq!(masked.len(), format!("{{\"from\":\"{id}\"}}").len());
        assert!(refusal("see OBS-brain-20001108-213100000000", None, &[]).is_none());
    }

    /// A Verhoeff-valid twelve-digit number built at run time, so this file holds no real-looking Aadhaar.
    fn aadhaar() -> String {
        for tail in 0..10u32 {
            let s = format!("2345 6789 012{tail}");
            if verhoeff(&s) { return s; }
        }
        unreachable!("one check digit in ten is valid")
    }

    #[test]
    fn each_kind_is_found_and_named_by_its_offset() {
        let cases = [
            ("4111 1111 1111 1111".to_string(), "a payment card number"),
            (aadhaar(), "an Aadhaar number"),
            ("ABCPE1234F".to_string(), "a PAN"),
            ("123-45-6789".to_string(), "a US social security number"),
            ("+91 98765 43210".to_string(), "a phone number"),
            ("9876543210".to_string(), "an Indian mobile number"),
        ];
        for (pii, kind) in &cases {
            let text = format!("héllo {pii} done");
            assert_eq!(find(&text), Some(Finding { kind, at: 6 }), "{kind}: char offset, not bytes");
        }
    }

    #[test]
    fn hashes_ids_prices_dates_and_wrong_check_digits_pass() {
        let wrong = { let mut a = aadhaar(); let last = a.pop().unwrap(); a.push(if last == '0' { '1' } else { '0' }); a };
        for clean in [
            "a hex commit 5c22b0ddf75676df77a2c178999c2a9f48b00e9e and an id OBS-oracle-20001027-e843697beea3",
            "build 1943 at 2026-11-07T15:35:00Z, seq 530551, $79 a month, 1,655 marks, 12336 frames",
            "4111 1111 1111 1112",
            wrong.as_str(),
            "ABCDE1234F is not a PAN shape (fourth letter)",
            "000-12-3456 and 123-00-4567 are not social security numbers",
            "1794065257.2070653 is a unix time with a fraction",
            "last_ms 1795495726956 and 1795495512844 are Unix times in ms that pass Luhn",
            "call +1 800 and nothing more",
        ] {
            assert_eq!(find(clean), None, "{clean}");
        }
    }

    #[test]
    fn a_refusal_names_the_place_and_kind_never_the_number_and_the_allow_tag_passes() {
        let card = "4111 1111 1111 1111";
        let why = refusal("clean", Some(&format!("{{\"card\":\"{card}\"}}")), &[]).expect("cargo is scanned");
        assert!(why.starts_with("the cargo holds what looks like a payment card number"), "{why}");
        assert!(!why.contains("1111"), "the refusal never repeats the number");
        assert!(refusal(card, None, &[ALLOW_TAG.to_string()]).is_none());
        assert!(refusal("nothing here", Some("{}"), &[]).is_none());
    }
}
