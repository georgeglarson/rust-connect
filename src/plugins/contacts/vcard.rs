//! Reading vCards
//!
//! Single Responsibility: the name, numbers, addresses and picture in a
//! vCard, in the forms phones and address books write them.

use base64::Engine as _;
use encoding_rs::Encoding;

/// A vCard's properties: the name and parameters of each in upper case,
/// and its value. Handles line unfolding
/// (continuation lines start with space/tab, RFC 2425 §5.8.1),
/// vCard 2.1 group prefixes ("item1.TEL" -> TEL, RFC 2425 §3.3) and
/// vCard 2.1 quoted-printable values.
///
/// Quoted-printable is what an Android phone sends for any name that is
/// not plain ASCII: kdeconnect-android passes on the vCard the contacts
/// provider writes (helpers/ContactsHelper.kt:111-120), the provider
/// writes vCard 2.1 (ContactsProvider2.outputRawContactsAsVCard,
/// VCardConfig.VCARD_TYPE_DEFAULT = VCARD_TYPE_V21_GENERIC), and
/// VCardBuilder.appendNameProperties encodes such an FN as
/// `FN;CHARSET=UTF-8;ENCODING=QUOTED-PRINTABLE:=C3=89...`, breaking the
/// value every 23 bytes with an unindented `=` soft line break
/// (VCardBuilder.encodeQuotedPrintable).
fn properties(vcard: &str) -> Vec<(String, String)> {
    // Unfold continuation lines. Each logical line carries whether its
    // value is quoted-printable, decided once, when its parameters are
    // complete (the line has its first ':'), so a long run of joined
    // lines never rescans them. And whether they have an encoded label,
    // which its first line says.
    let mut lines: Vec<(String, Option<bool>, bool)> = Vec::new();
    for raw in vcard.lines() {
        let raw = raw.trim_end_matches('\r');
        if let Some((last, quoted_printable, has_label)) = lines.last_mut() {
            // Quoted-printable soft line break (RFC 2045 §6.7 rule 5):
            // the value goes on in the next line, which is not indented.
            // A line that starts a new property is not taken in, so a
            // stray '=' at the end of a value cannot swallow it.
            // Android breaks a label in the parameters in the same way:
            // `TEL;X-CUSTOM(CHARSET=UTF-8,ENCODING=QUOTED-PRINTABLE,=57=`
            // (VCardBuilder.appendTelLine).
            let goes_on = quoted_printable.unwrap_or(*has_label);
            if goes_on && last.ends_with('=') && !starts_property(raw) {
                last.pop();
                last.push_str(raw);
                if quoted_printable.is_none() && raw.contains(':') {
                    *quoted_printable = Some(is_quoted_printable(last));
                }
                continue;
            }
            if raw.starts_with(' ') || raw.starts_with('\t') {
                // Only the first is the fold's (RFC 6350 §3.2).
                let cont = &raw[1..];
                last.push_str(cont);
                if quoted_printable.is_none() && cont.contains(':') {
                    *quoted_printable = Some(is_quoted_printable(last));
                }
                continue;
            }
        }
        let quoted_printable = raw.contains(':').then(|| is_quoted_printable(raw));
        let has_label = quoted_printable.is_none() && has_encoded_label(raw);
        lines.push((raw.to_string(), quoted_printable, has_label));
    }

    lines
        .into_iter()
        .filter_map(|(line, quoted_printable, _)| {
            let (head, value) = line.split_once(':')?;
            let head = head.to_ascii_uppercase();
            // vCard 2.1 group prefix (RFC 2425 §3.3): real phones emit e.g.
            // "item1.TEL;CELL:" — strip "<group>." or the property matches
            // nothing. Only strip when the candidate group has no
            // ';' — a '.' inside the param section (e.g. "TEL;TYPE=WORK.VOICE")
            // is not a group prefix.
            let head = match head.split_once('.') {
                Some((group, rest)) if !group.contains(';') => rest.to_string(),
                _ => head,
            };
            let value = value.trim();
            let value = if quoted_printable == Some(true) {
                decode_quoted_printable(value, charset(&head))
            } else {
                value.to_string()
            };
            (!value.is_empty()).then_some((head, value))
        })
        .collect()
}

/// FN -> name, TEL -> phone numbers, EMAIL -> emails. Without an FN the
/// name is that of the company, as in KDE's address book (KContacts
/// `Addressee::realName`): Android writes no FN for a company.
pub(super) fn fields(vcard: &str) -> (Option<String>, Vec<String>, Vec<String>) {
    let mut name = None;
    let mut company = None;
    let mut phones = Vec::new();
    let mut emails = Vec::new();
    let properties = properties(vcard);
    // Since 3.0 a comma or semicolon in a text has a backslash before it.
    let has_escapes = properties
        .iter()
        .any(|(head, value)| head == "VERSION" && value != "2.1");
    let text = |value: &str| match has_escapes {
        true => unescape(value),
        false => value.to_string(),
    };
    for (head, value) in properties {
        match head.split(';').next() {
            Some("FN") if name.is_none() => name = Some(text(&value)),
            Some("ORG") if company.is_none() => {
                company = Some(text(first_part(&value))).filter(|company| !company.is_empty());
            }
            // 4.0 may write a number as a link.
            Some("TEL") => phones.push(value.strip_prefix("tel:").unwrap_or(&value).to_string()),
            Some("EMAIL") => emails.push(value),
            _ => {}
        }
    }
    (name.or(company), each_once(phones), each_once(emails))
}

/// A card that a phone made of several accounts has the same number for each.
fn each_once(mut all: Vec<String>) -> Vec<String> {
    let mut had = std::collections::HashSet::new();
    all.retain(|one| had.insert(one.clone()));
    all
}

/// What comes before the first semicolon that parts.
fn first_part(value: &str) -> &str {
    let mut is_escaped = false;
    let end = value.find(|c| {
        let parts = c == ';' && !is_escaped;
        is_escaped = c == '\\' && !is_escaped;
        parts
    });
    &value[..end.unwrap_or(value.len())]
}

/// RFC 6350 §3.4.
fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('n' | 'N') => out.push(' '),
                Some(escaped) => out.push(escaped),
                None => out.push(c),
            },
            _ => out.push(c),
        }
    }
    out
}

/// Whether a vCard has a picture in it, and not only where to find one.
pub(super) fn has_photo(vcard: &str) -> bool {
    encoded_photo(vcard).is_some()
}

/// The picture in a vCard, and what kind its first bytes say it is.
pub(super) fn photo(vcard: &str) -> Option<(&'static str, Vec<u8>)> {
    let encoded = encoded_photo(vcard)?;
    let engine = base64::engine::general_purpose::STANDARD_NO_PAD;
    let encoded: String = encoded.split_whitespace().collect();
    let photo = engine.decode(encoded.trim_end_matches('=')).ok()?;
    let kind = match photo.as_slice() {
        [0xff, 0xd8, 0xff, ..] => "image/jpeg",
        [0x89, b'P', b'N', b'G', ..] => "image/png",
        [b'G', b'I', b'F', b'8', ..] => "image/gif",
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => "image/webp",
        _ => return None,
    };
    Some((kind, photo))
}

/// 2.1 and 3.0 say how it is encoded; 4.0 has a `data:` link.
fn encoded_photo(vcard: &str) -> Option<String> {
    // Most have none: spare them the parsing.
    let mut heads = vcard.as_bytes().windows(5);
    if !heads.any(|head| head.eq_ignore_ascii_case(b"PHOTO")) {
        return None;
    }
    properties(vcard).into_iter().find_map(|(head, value)| {
        let mut parts = head.split(';');
        if parts.next() != Some("PHOTO") {
            return None;
        }
        if let Some(data) = value.strip_prefix("data:") {
            return Some(data.split_once(";base64,")?.1.to_string());
        }
        let is_base64 = |part: &str| matches!(part, "ENCODING=BASE64" | "ENCODING=B" | "BASE64");
        parts.any(is_base64).then_some(value)
    })
}

/// Whether a vCard line's parameters mark its value quoted-printable:
/// `ENCODING=QUOTED-PRINTABLE`, or the bare vCard 2.1 form
/// `;QUOTED-PRINTABLE`.
fn is_quoted_printable(line: &str) -> bool {
    let Some((head, _)) = line.split_once(':') else {
        return false;
    };
    head.split(';').skip(1).any(|param| {
        let param = param.trim();
        let value = param
            .split_once('=')
            .filter(|(key, _)| key.trim().eq_ignore_ascii_case("ENCODING"))
            .map_or(param, |(_, value)| value.trim());
        value.eq_ignore_ascii_case("QUOTED-PRINTABLE")
    })
}

/// Whether a line that ends within its parameters has a label there that is
/// quoted-printable.
fn has_encoded_label(line: &str) -> bool {
    line.to_ascii_uppercase()
        .contains("ENCODING=QUOTED-PRINTABLE,")
}

/// Whether a physical line opens a new property: a name (with an
/// optional `group.` prefix) of letters, digits and '-', then ';' or
/// ':'. A quoted-printable continuation line from Android starts with
/// '=' or is empty, so it never matches.
fn starts_property(line: &str) -> bool {
    let is_name = |c: char| c.is_ascii_alphanumeric() || c == '-';
    let rest = line.trim_start_matches(is_name);
    if rest.len() == line.len() {
        return false;
    }
    let rest = match rest.strip_prefix('.') {
        Some(after_group) => {
            let name_rest = after_group.trim_start_matches(is_name);
            if name_rest.len() == after_group.len() {
                return false;
            }
            name_rest
        }
        None => rest,
    };
    rest.starts_with(';') || rest.starts_with(':')
}

/// The charset a property's parameters name, in upper case as they are here.
/// Without one that is known it is UTF-8, the one Android writes
/// (VCardConfig.DEFAULT_EXPORT_CHARSET).
fn charset(head: &str) -> &'static Encoding {
    let name = head
        .split(';')
        .find_map(|param| param.trim().strip_prefix("CHARSET="));
    name.and_then(|name| Encoding::for_label(name.trim_matches('"').as_bytes()))
        .unwrap_or(encoding_rs::UTF_8)
}

/// Decode a quoted-printable value (`=XX` is one byte). An `=` not followed
/// by two hex digits is kept as it is.
fn decode_quoted_printable(value: &str, charset: &'static Encoding) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'=' {
            let hex = bytes
                .get(i + 1..i + 3)
                .filter(|pair| pair.iter().all(u8::is_ascii_hexdigit))
                .and_then(|pair| std::str::from_utf8(pair).ok())
                .and_then(|pair| u8::from_str_radix(pair, 16).ok());
            if let Some(byte) = hex {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    let (text, _) = charset.decode_with_bom_removal(&out);
    text.into_owned()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn texts_are_unescaped_from_version_3_on() {
        let card = |version: &str| format!("VERSION:{version}\nFN:Doe\\, Jo\\\\hn\nTEL:tel:+1555");
        let (name, numbers, _) = fields(&card("3.0"));
        assert_eq!(name.as_deref(), Some("Doe, Jo\\hn"));
        assert_eq!(numbers, ["+1555"]);
        assert_eq!(fields(&card("2.1")).0.as_deref(), Some("Doe\\, Jo\\\\hn"));
    }

    /// Android writes a label of one's own encoded, and breaks it like a
    /// value, in the middle of the parameters.
    #[test]
    fn a_number_whose_label_is_broken_over_lines_is_read() {
        let label =
            "TEL;X-CUSTOM(CHARSET=UTF-8,ENCODING=QUOTED-PRINTABLE,=57=6F=\r\n=72=6B=\r\n=29)";
        let card = format!("FN:A\r\n{label}:5550100\r\nEMAIL:a@example.com\r\n");
        let (_, numbers, emails) = fields(&card);
        assert_eq!(numbers, ["5550100"]);
        assert_eq!(emails, ["a@example.com"]);
    }

    #[test]
    fn a_line_without_a_value_does_not_swallow_the_next() {
        let (name, numbers, _) = fields("X-ODD;ENCODING=QUOTED-PRINTABLE,=\nFN:A\nTEL:1=\nTEL:2");
        assert_eq!(name.as_deref(), Some("A"));
        assert_eq!(numbers, ["1=", "2"]);
    }

    #[test]
    fn a_company_without_a_person_goes_by_its_name() {
        let name = |card: &str| fields(card).0;
        assert_eq!(name("ORG:Acme;Sales\nTEL:1").as_deref(), Some("Acme"));
        assert_eq!(name("ORG:Acme\nFN:Jo").as_deref(), Some("Jo"));
        let escaped = "VERSION:3.0\nORG:A\\;B\\, C;Sales";
        assert_eq!(name(escaped).as_deref(), Some("A;B, C"));
        assert_eq!(name("ORG:;Sales"), None);
    }

    /// A phone puts the same person of two accounts together in one card.
    #[test]
    fn what_is_there_twice_is_read_once() {
        let card = "TEL;CELL:1\nTEL;HOME:2\nTEL;VOICE:1\nEMAIL:a@b.c\nEMAIL;HOME:a@b.c";
        let (_, numbers, emails) = fields(card);
        assert_eq!(numbers, ["1", "2"]);
        assert_eq!(emails, ["a@b.c"]);
    }

    #[test]
    fn the_picture_is_found_in_every_version() {
        let jpeg = [0xff, 0xd8, 0xff, 1, 2];
        let png = [0x89, b'P', b'N', b'G', 1, 2, 3];
        for (card, wanted) in [
            // As Android folds it, with an empty line at the end.
            (
                "PHOTO;ENCODING=BASE64;JPEG:/9j/\n AQI=\n\nFN:A",
                Some(("image/jpeg", &jpeg[..])),
            ),
            (
                "photo;encoding=b;type=png:iVBORwECAw==",
                Some(("image/png", &png[..])),
            ),
            (
                "Photo:data:image/png;base64,iVBORwECAw",
                Some(("image/png", &png[..])),
            ),
            ("PHOTO;VALUE=uri:http://example.com/a.jpg", None),
            ("PHOTO;ENCODING=b:aHRtbA==", None),
            ("NOTE:PHOTO;ENCODING=b", None),
        ] {
            let found = photo(card);
            assert_eq!(
                found.as_ref().map(|(k, p)| (*k, p.as_slice())),
                wanted,
                "{card}"
            );
        }
        assert!(has_photo("PHOTO;ENCODING=b:aHRtbA=="));
        assert!(!has_photo("PHOTO;VALUE=uri:http://example.com/a.jpg"));
    }
}
