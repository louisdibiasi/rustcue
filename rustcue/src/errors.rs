// This file is part of the Rust library and binary `alass`.
//
// Copyright (C) 2017 kaegi
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU General Public License for more details.
//
// You should have received a copy of the GNU General Public License
// along with this program.  If not, see <http://www.gnu.org/licenses/>.

use std::fmt;
use std::path::PathBuf;
use subparse::SubtitleFormat;

#[macro_export]
macro_rules! define_error {
    ($error:ident, $errorKind:ident) => {
        #[derive(Debug, thiserror::Error)]
        #[error("{kind}")]
        pub struct $error {
            kind: $errorKind,
            #[source]
            source: Option<anyhow::Error>,
        }

        #[allow(dead_code)]
        impl $error {
            pub fn kind(&self) -> &$errorKind {
                &self.kind
            }
        }

        #[allow(dead_code)]
        impl $errorKind {
            pub fn into_error(self) -> $error {
                self.into()
            }

            pub fn with_source(self, source: impl Into<anyhow::Error>) -> $error {
                $error {
                    kind: self,
                    source: Some(source.into()),
                }
            }
        }

        impl From<$errorKind> for $error {
            fn from(kind: $errorKind) -> $error {
                $error { kind, source: None }
            }
        }
    };
}

define_error!(InputFileError, InputFileErrorKind);

#[derive(Clone, Eq, PartialEq, Debug)]
pub enum InputFileErrorKind {
    VideoFile(PathBuf),
    SubtitleFile(PathBuf),
}

impl fmt::Display for InputFileErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            InputFileErrorKind::VideoFile(p) => write!(f, "processing video file '{}' failed", p.display()),
            InputFileErrorKind::SubtitleFile(p) => write!(f, "processing subtitle file '{}' failed", p.display()),
        }
    }
}

define_error!(FileOperationError, FileOperationErrorKind);

#[derive(Clone, Eq, PartialEq, Debug)]
pub enum FileOperationErrorKind {
    FileOpen { path: PathBuf },
    FileRead { path: PathBuf },
    FileWrite { path: PathBuf },
}

impl fmt::Display for FileOperationErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            FileOperationErrorKind::FileOpen { path } => write!(f, "failed to open file '{}'", path.display()),
            FileOperationErrorKind::FileRead { path } => write!(f, "failed to read file '{}'", path.display()),
            FileOperationErrorKind::FileWrite { path } => write!(f, "failed to write file '{}'", path.display()),
        }
    }
}

define_error!(InputVideoError, InputVideoErrorKind);

#[derive(Clone, Eq, PartialEq, Debug)]
pub enum InputVideoErrorKind {
    FailedToDecode { path: PathBuf },
    VadAnalysisFailed,
}

impl fmt::Display for InputVideoErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            InputVideoErrorKind::FailedToDecode { path } => {
                write!(f, "failed to extract voice segments from file '{}'", path.display())
            }
            InputVideoErrorKind::VadAnalysisFailed => write!(f, "failed to analyse audio segment for voice activity"),
        }
    }
}

define_error!(InputSubtitleError, InputSubtitleErrorKind);

#[derive(Clone, Eq, PartialEq, Debug)]
pub enum InputSubtitleErrorKind {
    ReadingSubtitleFileFailed(PathBuf),
    UnknownSubtitleFormat(PathBuf),
    ParsingSubtitleFailed(PathBuf),
    RetreivingSubtitleLinesFailed(PathBuf),
}

impl fmt::Display for InputSubtitleErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            InputSubtitleErrorKind::ReadingSubtitleFileFailed(path) => {
                write!(f, "reading subtitle file '{}' failed", path.display())
            }
            InputSubtitleErrorKind::UnknownSubtitleFormat(path) => {
                write!(f, "unknown subtitle format for file '{}'", path.display())
            }
            InputSubtitleErrorKind::ParsingSubtitleFailed(path) => {
                write!(f, "parsing subtitle file '{}' failed", path.display())
            }
            InputSubtitleErrorKind::RetreivingSubtitleLinesFailed(path) => {
                write!(f, "retrieving subtitle file '{}' failed", path.display())
            }
        }
    }
}

define_error!(InputArgumentsError, InputArgumentsErrorKind);

#[derive(Clone, PartialEq, Debug, thiserror::Error)]
pub enum InputArgumentsErrorKind {
    #[error("expected value '{argument_name}' to be in range '{min}'-'{max}', found value '{value}'")]
    ValueNotInRange {
        argument_name: String,
        min: f64,
        max: f64,
        value: f64,
    },
    #[error("expected positive number for '{argument_name}', found '{value}'")]
    ExpectedPositiveNumber { argument_name: String, value: i64 },

    #[error("expected non-negative number for '{argument_name}', found '{value}'")]
    ExpectedNonNegativeNumber { argument_name: String, value: f64 },

    #[error("argument '{argument_name}' with value '{value}' could not be parsed")]
    ArgumentParseError { argument_name: String, value: String },

    #[error(
        "unknown encoding '{value}' for '{argument_name}'; use a label such as utf-8, windows-1252 or shift_jis, or 'auto'"
    )]
    UnknownEncoding { argument_name: String, value: String },
}

define_error!(TopLevelError, TopLevelErrorKind);

#[derive(Debug)]
pub enum TopLevelErrorKind {
    FileFormatMismatch {
        input_file_path: PathBuf,
        output_file_path: PathBuf,
        input_file_format: SubtitleFormat,
    },
    FailedToUpdateSubtitle,
    FailedToGenerateSubtitleData,
    FailedToInstantiateSubtitleFile,
}

/// Convert a subparse error while retaining every cause from its legacy error chain.
pub fn subparse_error(error: subparse::errors::Error) -> anyhow::Error {
    let legacy_error: &dyn failure::Fail = &error;
    let mut messages: Vec<_> = legacy_error.iter_chain().map(ToString::to_string).collect();
    let root = anyhow::Error::msg(messages.pop().expect("the chain contains the subparse error"));
    messages.into_iter().rev().fold(root, anyhow::Error::context)
}

impl fmt::Display for TopLevelErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            TopLevelErrorKind::FileFormatMismatch {
                input_file_path,
                output_file_path,
                input_file_format,
            } => write!(
                f,
                "output file '{}' seems to have a different format than input file '{}' with format '{}' (this program does not perform conversions)",
                output_file_path.display(),
                input_file_path.display(),
                input_file_format.get_name()
            ),
            TopLevelErrorKind::FailedToUpdateSubtitle => write!(f, "failed to change lines in the subtitle"),
            TopLevelErrorKind::FailedToGenerateSubtitleData => write!(f, "failed to generate data for subtitle"),
            TopLevelErrorKind::FailedToInstantiateSubtitleFile => write!(f, "failed to instantiate subtitle file"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_retrieving_subtitle_error_without_typo() {
        let error = InputSubtitleErrorKind::RetreivingSubtitleLinesFailed(PathBuf::from("movie.srt"));
        assert_eq!(error.to_string(), "retrieving subtitle file 'movie.srt' failed");
    }
}
