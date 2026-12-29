//! The machine readable side of a run: the JSON result for a single file and the error
//! shapes that go with the exit codes.

use std::io::{self, Write};
use std::path::Path;

use crate::arguments::Arguments;
use crate::single_file::Synchronized;

#[derive(Debug, thiserror::Error)]
#[error("low confidence alignment")]
pub struct LowConfidence(pub serde_json::Value);

#[derive(Debug, thiserror::Error)]
#[error("{error:#}")]
pub struct NewOutputFailure {
    pub error: anyhow::Error,
    pub result: serde_json::Value,
}

pub enum Payload {
    Json(serde_json::Value),
    Text(String),
}

impl Payload {
    pub fn deliver(&self, mut writer: impl Write) -> io::Result<()> {
        match self {
            Self::Json(value) => writeln!(writer, "{value}")?,
            Self::Text(text) => writer.write_all(text.as_bytes())?,
        }
        writer.flush()
    }

    pub fn written(&self) -> bool {
        matches!(self, Self::Json(value) if value["written"] == true)
    }
}

/// The versioned JSON result that `--json` prints for a single file.
pub fn json_result(
    synchronized: &Synchronized,
    args: &Arguments,
    output_file_path: &Path,
    written: bool,
    reference: &str,
) -> serde_json::Value {
    serde_json::json!({
        "schema_version": 1,
        "status": if synchronized.review.is_some() { "low_confidence" } else { "done" },
        "dry_run": args.dry_run,
        "reference": reference,
        "output_path": output_file_path.to_string_lossy(),
        "backup_path": null,
        "written": written,
        "fps_scale": synchronized.fps_scale,
        "offsets_ms": synchronized.offsets_ms,
        "split_count": synchronized.split_count,
        "confidence": if synchronized.review.is_some() { "low" } else { "not_flagged" },
        "warnings": synchronized.warnings,
    })
}

/// The JSON that `--json` prints instead of a human error report.
pub fn json_error(error: &anyhow::Error, code: i32) -> serde_json::Value {
    serde_json::json!({
        "schema_version": 1,
        "status": "error",
        "error": format!("{error:#}"),
        "exit_code": code,
    })
}

pub fn error_code(error: &anyhow::Error) -> i32 {
    if error.is::<rustcue::video_decoder::MissingToolsError>() {
        4
    } else if error.is::<clap::Error>()
        || error.is::<rustcue::errors::InputArgumentsError>()
        || error.is::<rustcue::errors::InputArgumentsErrorKind>()
        || error.is::<crate::batch::InvalidPlan>()
    {
        2
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_delivery_reports_a_failed_flush() {
        struct BrokenFlush;
        impl Write for BrokenFlush {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
        }
        let result = Payload::Json(serde_json::json!({"written": true}));
        assert_eq!(
            result.deliver(BrokenFlush).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
    }
}
