//! The Windows clipboard's HTML format (`HTML Format`, known as CF_HTML).
//!
//! A CF_HTML payload is UTF-8: a header of `Key:value` lines, then an HTML document whose fragment
//! sits between `<!--StartFragment-->` and `<!--EndFragment-->`. The header gives the byte offsets,
//! counted from the start of the payload, of the document (`StartHTML`, `EndHTML`) and of the
//! fragment (`StartFragment`, `EndFragment`). An app that pastes HTML reads the fragment by those
//! offsets, so they must count UTF-8 bytes, not characters: "’" is three bytes and "👋" four.
//!
//! Each offset is written with ten digits, so the header's length doesn't depend on the numbers in
//! it. The payload ends in a NUL, which no offset counts.

const DOCUMENT_START: &str = "<html><head><meta charset=\"utf-8\"></head><body><!--StartFragment-->";
const DOCUMENT_END: &str = "<!--EndFragment--></body></html>";
/// What [`crate::rich::html`] starts its HTML with; the document's head says it instead.
const CHARSET: &str = "<meta charset=\"utf-8\">";

fn header(start_html: usize, end_html: usize, start_fragment: usize, end_fragment: usize) -> String {
    format!(
        "Version:0.9\r\nStartHTML:{start_html:010}\r\nEndHTML:{end_html:010}\r\nStartFragment:{start_fragment:010}\r\nEndFragment:{end_fragment:010}\r\n"
    )
}

/// `fragment` as a CF_HTML payload, ready for the clipboard. A `<meta charset="utf-8">` at its
/// start goes in the document's head, where it belongs, rather than in the fragment.
pub fn encode(fragment: &str) -> Vec<u8> {
    let fragment = fragment.strip_prefix(CHARSET).unwrap_or(fragment);
    let start_html = header(0, 0, 0, 0).len();
    let start_fragment = start_html + DOCUMENT_START.len();
    let end_fragment = start_fragment + fragment.len();
    let end_html = end_fragment + DOCUMENT_END.len();
    let mut out = header(start_html, end_html, start_fragment, end_fragment).into_bytes();
    out.reserve(end_html + 1 - out.len());
    out.extend_from_slice(DOCUMENT_START.as_bytes());
    out.extend_from_slice(fragment.as_bytes());
    out.extend_from_slice(DOCUMENT_END.as_bytes());
    out.push(0);
    out
}

/// The offsets a CF_HTML payload's header gives: `StartHTML`, `EndHTML`, `StartFragment` and
/// `EndFragment`, in bytes. None when one is missing or isn't a number.
pub fn offsets(payload: &[u8]) -> Option<[usize; 4]> {
    let fragment_start = payload.iter().position(|&b| b == b'<').unwrap_or(payload.len());
    let header = std::str::from_utf8(&payload[..fragment_start]).ok()?;
    let value = |key: &str| {
        header.lines().find_map(|line| line.strip_prefix(key)?.strip_prefix(':')?.trim().parse::<usize>().ok())
    };
    Some([value("StartHTML")?, value("EndHTML")?, value("StartFragment")?, value("EndFragment")?])
}

/// The fragment of a CF_HTML payload, found by its header's offsets, as an app that pastes it
/// reads it. None when the offsets don't point at UTF-8 text inside the payload.
pub fn fragment(payload: &[u8]) -> Option<&str> {
    let [_, _, start, end] = offsets(payload)?;
    std::str::from_utf8(payload.get(start..end)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(payload: &[u8]) -> &str {
        std::str::from_utf8(payload.strip_suffix(&[0]).expect("ends in a NUL")).unwrap()
    }

    #[test]
    fn the_offsets_point_at_the_document_and_the_fragment() {
        let payload = encode("Kyndal’s <b>notes</b>");
        let [start_html, end_html, start_fragment, end_fragment] = offsets(&payload).unwrap();
        let all = text(&payload);
        assert!(all.starts_with("Version:0.9\r\nStartHTML:"));
        assert!(all[start_html..].starts_with("<html>"));
        assert_eq!(end_html, all.len(), "the document runs to the NUL, which isn't counted");
        assert!(all[..end_html].ends_with("</html>"));
        assert!(all[..start_fragment].ends_with("<!--StartFragment-->"));
        assert!(all[end_fragment..].starts_with("<!--EndFragment-->"));
        assert_eq!(fragment(&payload), Some("Kyndal’s <b>notes</b>"));
    }

    #[test]
    fn offsets_count_utf8_bytes_past_text_that_isnt_ascii() {
        // Two, three and four bytes a character: é, ’ and the CJK, and an emoji with a modifier.
        let html = "<p>Brynlee’s café, 東京 👋🏽</p><ul><li>Rhyan &amp; Kyndal</li></ul>";
        let payload = encode(html);
        let [start_html, end_html, start_fragment, end_fragment] = offsets(&payload).unwrap();
        assert_eq!(end_fragment - start_fragment, html.len(), "bytes, not the {} characters", html.chars().count());
        assert_eq!(&payload[start_fragment..end_fragment], html.as_bytes());
        assert_eq!(payload[start_html..end_html].len(), end_html - start_html);
        assert_eq!(payload.len(), end_html + 1);
        assert_eq!(fragment(&payload), Some(html));
    }

    #[test]
    fn the_header_has_the_same_length_whatever_its_numbers() {
        let short = encode("a");
        let long = encode(&"Teh notes. ".repeat(100_000));
        let header = |payload: &[u8]| payload.iter().position(|&b| b == b'<').unwrap();
        assert_eq!(header(&short), header(&long));
        assert_eq!(offsets(&short).unwrap()[0], header(&short));
        assert_eq!(fragment(&long).map(str::len), Some(1_100_000));
    }

    #[test]
    fn a_charset_at_the_start_goes_in_the_head() {
        let payload = encode("<meta charset=\"utf-8\"><p><strong>today</strong></p>");
        assert_eq!(fragment(&payload), Some("<p><strong>today</strong></p>"));
        let [start_html, ..] = offsets(&payload).unwrap();
        assert!(text(&payload)[start_html..].starts_with("<html><head><meta charset=\"utf-8\"></head><body>"));
    }

    #[test]
    fn an_empty_fragment_is_still_a_whole_document() {
        let payload = encode("");
        let [_, _, start, end] = offsets(&payload).unwrap();
        assert_eq!(start, end);
        assert_eq!(fragment(&payload), Some(""));
    }

    #[test]
    fn a_payload_without_offsets_has_no_fragment() {
        assert_eq!(fragment(b"Version:0.9\r\n<html></html>"), None);
        assert_eq!(fragment(b"Version:0.9\r\nStartHTML:x\r\n"), None);
        let mut payload = encode("<b>today</b>");
        payload.truncate(payload.len() - 40);
        assert_eq!(fragment(&payload), None, "offsets past the end");
    }
}
