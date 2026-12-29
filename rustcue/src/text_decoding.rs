//! Turns the bytes of a text subtitle file into a string.

use std::ops::Range;

use anyhow::{Result, ensure};
use encoding_rs::{DecoderResult, Encoding, ISO_2022_JP, UTF_8, UTF_16BE, UTF_16LE, WINDOWS_1251, X_MAC_CYRILLIC};
use subparse::errors::{Error as SubparseError, ErrorKind};

#[derive(Debug, PartialEq, Eq)]
pub struct Decoded {
    pub text: String,
    /// The name of the encoding if it is only a guess that could have changed the text.
    pub guessed_encoding: Option<&'static str>,
    encoding: &'static Encoding,
    bom: &'static [u8],
    legacy: Option<Vec<u8>>,
}

impl Decoded {
    fn encode(&self, text: &str) -> Result<Vec<u8>> {
        let mut bytes = self.bom.to_vec();
        if self.encoding == UTF_16LE {
            bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        } else if self.encoding == UTF_16BE {
            bytes.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
        } else {
            let (encoded, _, errors) = self.encoding.encode(text);
            anyhow::ensure!(!errors, "cannot write subtitles in {}", self.encoding.name());
            bytes.extend_from_slice(&encoded);
        }
        Ok(bytes)
    }

    pub fn use_repaired_text(&mut self, repaired: String) -> Result<()> {
        if let Some(original) = self.legacy.take() {
            ensure!(
                self.encode(&self.text)? == original,
                "cannot repair the SRT separators without changing bytes in {}",
                self.encoding.name()
            );
        }
        self.text = repaired;
        Ok(())
    }

    pub fn replace_times(self, edits: &[(Range<usize>, String)]) -> Result<Vec<u8>> {
        if let Some(raw) = &self.legacy {
            return self.replace_legacy_times(raw, edits);
        }
        if self.encoding == UTF_8 && edits.is_empty() && self.bom.is_empty() {
            return Ok(self.text.into_bytes());
        }
        let mut output = String::with_capacity(self.text.len() + self.bom.len());
        if self.encoding == UTF_8 && !self.bom.is_empty() {
            output.push('\u{feff}');
        }
        let mut end = 0;
        for (range, replacement) in edits {
            output.push_str(&self.text[end..range.start]);
            output.push_str(replacement);
            end = range.end;
        }
        output.push_str(&self.text[end..]);
        if self.encoding == UTF_8 {
            Ok(output.into_bytes())
        } else {
            self.encode(&output)
        }
    }

    // Some encodings have several byte sequences for the same character, and ISO-2022-JP
    // can switch state without emitting text. Map the ASCII timing tokens back to the original
    // bytes so that everything outside those tokens is copied without re-encoding.
    fn replace_legacy_times(&self, raw: &[u8], edits: &[(Range<usize>, String)]) -> Result<Vec<u8>> {
        let mut decoder = self.encoding.new_decoder_without_bom_handling();
        let mut decoded = [0; 16];
        let (mut utf8_pos, mut raw_pos, mut copied_to) = (0, 0, 0);
        let mut output = Vec::with_capacity(raw.len());
        for (range, replacement) in edits {
            while utf8_pos <= range.start {
                ensure!(raw_pos < raw.len(), "could not locate the original subtitle timing");
                let (status, read, written) =
                    decoder.decode_to_utf8_without_replacement(&raw[raw_pos..raw_pos + 1], &mut decoded, false);
                ensure!(
                    status == DecoderResult::InputEmpty && read == 1,
                    "could not map subtitle bytes in {}",
                    self.encoding.name()
                );
                raw_pos += read;
                utf8_pos += written;
            }
            let token = self.text[range.clone()].as_bytes();
            let start = raw_pos - 1;
            let end = start + token.len();
            ensure!(
                utf8_pos == range.start + 1 && raw.get(start..end) == Some(token),
                "cannot rewrite a non-ASCII byte sequence inside a subtitle timing"
            );
            output.extend_from_slice(&raw[copied_to..start]);
            output.extend_from_slice(replacement.as_bytes());
            copied_to = end;
        }
        output.extend_from_slice(&raw[copied_to..]);
        Ok(output)
    }
}

/// Decodes a subtitle file. Without an explicit `encoding`, the charset is detected the same way
/// `subparse` does it, except where the detector is known to be wrong:
///
/// * valid non-ASCII UTF-8 is mistaken for Latin-1 when there are only a few such characters
/// * UTF-16 is not recognized without a byte order mark
/// * short Windows-1251 texts are mistaken for Mac Cyrillic
pub fn decode(data: &[u8], encoding: Option<&'static Encoding>) -> Result<Decoded, SubparseError> {
    let certain_encoding = encoding
        .or_else(|| Encoding::for_bom(data).map(|(encoding, _)| encoding))
        .or_else(|| utf16_without_mark(data))
        .or_else(|| {
            // The legacy detector panics on unrecognized escapes in otherwise ASCII input.
            // The strict decoder can distinguish valid ISO-2022-JP from stray escape bytes.
            if data.contains(&0x1b) && data.iter().all(|byte| byte.is_ascii() || *byte == 0xa0) {
                Some(ISO_2022_JP)
            } else {
                is_certainly_utf8(data).then_some(UTF_8)
            }
        });
    let encoding = match certain_encoding {
        Some(encoding) => encoding,
        None => guess_encoding(data)?,
    };

    let (decoded, had_errors) = encoding.decode_with_bom_removal(data);
    if had_errors {
        return Err(SubparseError::from(ErrorKind::DecodingError));
    }
    // Plain ASCII reads the same in whichever encoding was guessed.
    let is_guess = certain_encoding.is_none() && decoded.as_bytes() != data;
    let bom: &'static [u8] = match Encoding::for_bom(data) {
        Some((bom_encoding, _)) if bom_encoding == encoding && encoding == UTF_8 => b"\xef\xbb\xbf",
        Some((bom_encoding, _)) if bom_encoding == encoding && encoding == UTF_16LE => b"\xff\xfe",
        Some((bom_encoding, _)) if bom_encoding == encoding && encoding == UTF_16BE => b"\xfe\xff",
        _ => b"",
    };
    Ok(Decoded {
        text: decoded.into_owned(),
        guessed_encoding: is_guess.then(|| encoding.name()),
        encoding,
        legacy: (![UTF_8, UTF_16LE, UTF_16BE].contains(&encoding)).then(|| data.to_vec()),
        bom,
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
    if data.len() < 2 || data.len() & 1 != 0 {
        return None;
    }
    let zeros = |offset: usize| data.iter().skip(offset).step_by(2).filter(|&&byte| byte == 0).count();
    let (even, odd) = (zeros(0), zeros(1));
    let is_common = |zeros: usize| zeros > data.len() / 8;
    match (is_common(even), is_common(odd)) {
        (false, true) => Some(UTF_16LE),
        (true, false) => Some(UTF_16BE),
        _ => None,
    }
}

fn is_certainly_utf8(data: &[u8]) -> bool {
    !data.contains(&0) && std::str::from_utf8(data).is_ok()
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

    #[test]
    fn honors_explicit_encoding_when_bytes_start_with_another_bom() {
        let mut win1252 = b"\xef\xbb\xbf".to_vec();
        win1252.extend_from_slice(&encode(&cue("Caf\u{e9}"), WINDOWS_1252));
        let decoded = decode(&win1252, Some(WINDOWS_1252)).unwrap();
        assert_eq!(decoded.encoding, WINDOWS_1252);
        assert!(decoded.bom.is_empty());
        assert_eq!(decoded.text, format!("\u{ef}\u{bb}\u{bf}{}", cue("Caf\u{e9}")));

        let body = utf16be(&cue("Hi"));
        let utf16 = [b"\xff\xfe".as_slice(), body.as_slice()].concat();
        let decoded = decode(&utf16, Some(UTF_16BE)).unwrap();
        assert_eq!(decoded.encoding, UTF_16BE);
        assert!(decoded.bom.is_empty());
        assert_eq!(decoded.text, format!("\u{fffe}{}", cue("Hi")));
    }

    #[test]
    fn does_not_guess_utf16_for_odd_length_data() {
        assert_eq!(utf16_without_mark(b"\x00"), None);
        assert_eq!(utf16_without_mark(b"A\x00B"), None);
    }
}
