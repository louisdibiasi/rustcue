//! End-to-end tests that run the `rustcue` binary.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// A scratch directory that is removed when the test ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("rustcue-test-{}-{}", std::process::id(), name));
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    fn file(&self, name: &str, content: &str) -> PathBuf {
        let path = self.path(name);
        fs::write(&path, content).unwrap();
        path
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn rustcue(paths: &[&Path], flags: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rustcue"))
        .args(paths)
        .args(flags)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "rustcue failed:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn output_matches_the_rename_baseline() {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../test_data/rename-baseline");
    let scratch = Scratch::new("baseline");

    let cases: [(&str, &str, &[&str]); 3] = [
        ("offset", "offset", &["--no-split"]),
        ("split", "split", &[]),
        ("split", "split.no-split", &["--no-split"]),
    ];

    for (input, expected, flags) in cases {
        let output_path = scratch.path(&format!("{expected}.srt"));
        let output = rustcue(
            &[&data.join("reference.srt"), &data.join(format!("{input}.srt")), &output_path],
            flags,
        );

        assert_success(&output);
        assert_eq!(
            fs::read(&output_path).unwrap(),
            fs::read(data.join(format!("{expected}.before.srt"))).unwrap(),
            "{expected} differs from the baseline"
        );
    }
}
