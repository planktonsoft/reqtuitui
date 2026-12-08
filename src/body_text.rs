//! A response body's text, decoded from its bytes as its `Content-Type` says.

use encoding_rs::{Encoding, UTF_8};

/// The body as text, in the charset `content_type` names (UTF-8 when it names none or one
/// that is unknown), with the bytes kept beside it when the text does not hold them
/// exactly: a binary body, or one in another charset. Saving a response writes those bytes.
pub fn decode(bytes: Vec<u8>, content_type: Option<&str>) -> (String, Option<Vec<u8>>) {
    let encoding = content_type
        .and_then(charset)
        .and_then(|label| Encoding::for_label(label.as_bytes()))
        .unwrap_or(UTF_8);
    let (text, _, _) = encoding.decode(&bytes);
    let text = text.into_owned();
    let raw = (text.as_bytes() != bytes.as_slice()).then_some(bytes);
    (text, raw)
}

/// The value of the `charset` parameter in a `Content-Type`, without quotes.
fn charset(content_type: &str) -> Option<&str> {
    content_type.split(';').skip(1).find_map(|param| {
        let (name, value) = param.split_once('=')?;
        name.trim()
            .eq_ignore_ascii_case("charset")
            .then(|| value.trim().trim_matches('"'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn utf8_text_keeps_no_second_copy() {
        assert_eq!(
            decode("héllo".into(), Some("application/json")),
            ("héllo".into(), None)
        );
        assert_eq!(decode(vec![], None), (String::new(), None));
    }

    #[test]
    fn the_charset_parameter_decodes_the_text_and_the_bytes_are_kept() {
        let latin1 = vec![b'c', 0xE9];
        assert_eq!(
            decode(latin1.clone(), Some("text/plain; Charset=\"ISO-8859-1\"")),
            ("cé".into(), Some(latin1))
        );
        assert_eq!(charset("text/plain;charset=utf-8"), Some("utf-8"));
        assert_eq!(charset("text/plain; format=flowed"), None);
        assert_eq!(
            charset("charset=utf-8"),
            None,
            "a parameter follows the type"
        );
    }

    #[test]
    fn binary_bytes_are_kept_whole() {
        let png = vec![0x89, b'P', b'N', b'G', 0x00, 0xFF];
        let (text, raw) = decode(png.clone(), Some("image/png"));
        assert!(text.contains('\u{FFFD}'));
        assert_eq!(raw, Some(png));
        assert_eq!(
            decode(vec![0xFF], Some("text/plain; charset=nonsense")).1,
            Some(vec![0xFF]),
            "an unknown charset reads as UTF-8"
        );
    }

    proptest! {
        /// Whatever arrives, the bytes a save writes are the bytes received.
        #[test]
        fn the_bytes_received_are_always_recoverable(
            bytes in prop::collection::vec(any::<u8>(), 0..64),
            content_type in prop::sample::select(vec![
                None,
                Some("application/json"),
                Some("text/plain; charset=windows-1252"),
                Some("text/html; charset=utf-16le"),
            ]),
        ) {
            let (text, raw) = decode(bytes.clone(), content_type);
            prop_assert_eq!(raw.as_deref().unwrap_or(text.as_bytes()), &bytes[..]);
        }
    }
}
