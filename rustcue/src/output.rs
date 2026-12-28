//! The machine readable side of a run: the JSON result for a single file and the error
//! shapes that go with the exit codes.

use std::path::Path;

use crate::arguments::Arguments;
use crate::single_file::Synchronized;

#[derive(Debug, thiserror::Error)]
#[error("low confidence alignment")]
pub struct LowConfidence(pub serde_json::Value);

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
