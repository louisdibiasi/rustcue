//! Turns the bytes of a text subtitle file into a string.

use encoding_rs::{Encoding, UTF_8};
use subparse::errors::{Error as SubparseError, ErrorKind};

/// Decodes a subtitle file. Without an explicit `encoding`, the charset is detected the same way
/// `subparse` does it, except that valid non-ASCII UTF-8 is always read as UTF-8: the detector
/// mistakes it for Latin-1 when there are only a few such characters.
pub fn decode(data: &[u8], encoding: Option<&'static Encoding>) -> Result<String, SubparseError> {
    let encoding = match encoding {
        Some(encoding) => encoding,
        None if is_certainly_utf8(data) => UTF_8,
        None => {
            let (charset, _, _) = chardet::detect(data);
            Encoding::for_label_no_replacement(chardet::charset2encoding(&charset).as_bytes())
                .ok_or_else(|| SubparseError::from(ErrorKind::EncodingDetectionError))?
        }
    };

    let (decoded, _, had_errors) = encoding.decode(data);
    if had_errors {
        Err(SubparseError::from(ErrorKind::DecodingError))
    } else {
        Ok(decoded.into_owned())
    }
}

/// Pure ASCII is left to the detector (ISO-2022 uses only ASCII bytes), and so is anything with
/// NUL bytes (UTF-16).
fn is_certainly_utf8(data: &[u8]) -> bool {
    !data.is_ascii() && !data.contains(&0) && std::str::from_utf8(data).is_ok()
}
