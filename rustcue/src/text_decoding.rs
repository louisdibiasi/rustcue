//! Turns the bytes of a text subtitle file into a string.

use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE, WINDOWS_1251, X_MAC_CYRILLIC};
use subparse::errors::{Error as SubparseError, ErrorKind};

#[derive(Debug, PartialEq, Eq)]
pub struct Decoded {
    pub text: String,
    /// The name of the encoding if it is only a guess that could have changed the text.
    pub guessed_encoding: Option<&'static str>,
}

/// Decodes a subtitle file. Without an explicit `encoding`, the charset is detected the same way
/// `subparse` does it, except where the detector is known to be wrong:
///
/// * valid non-ASCII UTF-8 is mistaken for Latin-1 when there are only a few such characters
/// * UTF-16 is not recognized without a byte order mark
/// * short Windows-1251 texts are mistaken for Mac Cyrillic
pub fn decode(data: &[u8], encoding: Option<&'static Encoding>) -> Result<Decoded, SubparseError> {
    let certain_encoding = encoding
        .or_else(|| is_certainly_utf8(data).then_some(UTF_8))
        .or_else(|| Encoding::for_bom(data).map(|(encoding, _)| encoding))
        .or_else(|| utf16_without_mark(data));
    let encoding = match certain_encoding {
        Some(encoding) => encoding,
        None => guess_encoding(data)?,
    };

    let (decoded, _, had_errors) = encoding.decode(data);
    if had_errors {
        return Err(SubparseError::from(ErrorKind::DecodingError));
    }
    // Plain ASCII reads the same in whichever encoding was guessed.
    let is_guess = certain_encoding.is_none() && decoded.as_bytes() != data;
    Ok(Decoded {
        text: decoded.into_owned(),
        guessed_encoding: is_guess.then(|| encoding.name()),
    })
}

fn guess_encoding(data: &[u8]) -> Result<&'static Encoding, SubparseError> {
    let (charset, _, _) = chardet::detect(data);
    let guess = Encoding::for_label_no_replacement(chardet::charset2encoding(&charset).as_bytes())
        .ok_or_else(|| SubparseError::from(ErrorKind::EncodingDetectionError))?;
    Ok(if guess == X_MAC_CYRILLIC && has_windows_1251_capitals(data) {
        WINDOWS_1251
    } else {
        guess
    })
}

/// Windows-1251 and Mac Cyrillic share nearly all small letters, but the capitals are elsewhere.
fn has_windows_1251_capitals(data: &[u8]) -> bool {
    let count = |range: std::ops::RangeInclusive<u8>| data.iter().filter(|byte| range.contains(byte)).count();
    let (windows_capitals, mac_capitals) = (count(0xC0..=0xDE), count(0x80..=0x9F));
    windows_capitals >= mac_capitals
}

/// The numbers, spaces and line breaks of a subtitle file have a zero as one of their two bytes.
fn utf16_without_mark(data: &[u8]) -> Option<&'static Encoding> {
    let zeros = |offset: usize| data.iter().skip(offset).step_by(2).filter(|&&byte| byte == 0).count();
    let (even, odd) = (zeros(0), zeros(1));
    let is_common = |zeros: usize| zeros > data.len() / 8;
    match (is_common(even), is_common(odd)) {
        (false, true) => Some(UTF_16LE),
        (true, false) => Some(UTF_16BE),
        _ => None,
    }
}

/// Pure ASCII is left to the detector (ISO-2022 uses only ASCII bytes), and so is anything with
/// NUL bytes (UTF-16).
fn is_certainly_utf8(data: &[u8]) -> bool {
    !data.is_ascii() && !data.contains(&0) && std::str::from_utf8(data).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use encoding_rs::{SHIFT_JIS, WINDOWS_1252};

    const RUSSIAN: &str = "Привет, это проверка; наша речь хорошо слышна.";

    fn cue(text: &str) -> String {
        format!("1\n00:00:01,000 --> 00:00:02,000\n{text}\n\n")
    }

    fn encode(text: &str, encoding: &'static Encoding) -> Vec<u8> {
        let (data, _, had_errors) = encoding.encode(text);
        assert!(!had_errors);
        data.into_owned()
    }

    fn utf16le(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    fn utf16be(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_be_bytes).collect()
    }

    #[test]
    fn names_the_encoding_it_had_to_guess() {
        for (text, encoding) in [
            (RUSSIAN, WINDOWS_1251),
            ("Café déjà vu. Ça coûte 25 € — et alors ?", WINDOWS_1252),
            ("日本語の字幕がここにあります。", SHIFT_JIS),
        ] {
            let text = cue(text);
            let decoded = decode(&encode(&text, encoding), None).unwrap();
            assert_eq!(decoded.text, text);
            assert_eq!(decoded.guessed_encoding, Some(encoding.name()));
        }
    }

    #[test]
    fn still_reads_mac_cyrillic() {
        // The detector needs more than one sentence to recognize it.
        let text = cue(
            "Привет, это проверка.\nЯ знаю, Иван. Где Мария?\nОна ушла домой. Почему Вы молчите?\nНе знаю. Давай пойдём в кино, Саша!\nХорошо, только быстро. Завтра рано вставать.",
        );
        let decoded = decode(&encode(&text, X_MAC_CYRILLIC), None).unwrap();
        assert_eq!(decoded.text, text);
    }

    #[test]
    fn reads_utf16_without_a_byte_order_mark() {
        let text = cue("Café déjà vu.");
        assert_eq!(decode(&utf16le(&text), None).unwrap().text, text);
        assert_eq!(decode(&utf16be(&text), None).unwrap().text, text);
    }

    #[test]
    fn does_not_call_a_certain_encoding_a_guess() {
        let text = cue(RUSSIAN);
        for data in [
            cue("plain ASCII").into_bytes(),
            text.clone().into_bytes(),
            format!("\u{feff}{text}").into_bytes(),
            utf16le(&format!("\u{feff}{text}")),
        ] {
            assert_eq!(decode(&data, None).unwrap().guessed_encoding, None);
        }
        let explicit = decode(&encode(&text, WINDOWS_1251), Some(WINDOWS_1251)).unwrap();
        assert_eq!(explicit.guessed_encoding, None);
    }
}
