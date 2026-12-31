use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::{Value, json};

const REFERENCE: &str = include_str!("../../test_data/rename-baseline/reference.srt");
const INPUT: &str = include_str!("../../test_data/rename-baseline/offset.srt");

fn cli(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rustcue"))
        .current_dir(root)
        .args(args)
        .output()
        .unwrap()
}

fn result(run: &Output, code: i32) -> Value {
    assert_eq!(
        run.status.code(),
        Some(code),
        "{}\n{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    serde_json::from_slice(&run.stdout).unwrap()
}

fn fixture() -> tempfile::TempDir {
    let scratch = tempfile::tempdir().unwrap();
    fs::create_dir(scratch.path().join("out")).unwrap();
    fs::write(scratch.path().join("ref.srt"), REFERENCE).unwrap();
    for name in ["a.srt", "b with spaces.srt", "-c.srt"] {
        fs::write(scratch.path().join(name), INPUT).unwrap();
    }
    scratch
}

#[test]
fn automatic_batch_reuses_reference_and_preserves_order_and_bytes() {
    let scratch = fixture();
    let root = scratch.path();
    let single = cli(root, &["ref.srt", "a.srt", "single.srt", "--json"]);
    let expected = result(&single, 0);
    let batch = cli(
        root,
        &[
            "ref.srt",
            "--out-dir",
            "out",
            "--json",
            "b with spaces.srt",
            "a.srt",
            "--",
            "-c.srt",
        ],
    );
    let envelope = result(&batch, 0);
    assert_eq!(envelope["schema_version"], 1);
    assert_eq!(envelope["summary"]["written"], 3);
    assert_eq!(
        String::from_utf8_lossy(&batch.stderr)
            .matches("reference: subtitle file")
            .count(),
        1
    );
    for (index, name) in ["b with spaces.srt", "a.srt", "-c.srt"].into_iter().enumerate() {
        let file = &envelope["files"][index];
        assert_eq!(file["index"], index);
        assert_eq!(file["input_path"], name);
        assert_eq!(file["exit_code"], 0);
        assert_eq!(file["status"], "written");
        for key in [
            "reference",
            "fps_scale",
            "offsets_ms",
            "split_count",
            "confidence",
            "warnings",
        ] {
            assert_eq!(file[key], expected[key], "{key}");
        }
        assert_eq!(
            fs::read(root.join("out").join(name)).unwrap(),
            fs::read(root.join("single.srt")).unwrap()
        );
    }
}

#[test]
fn single_and_batch_modes_have_explicit_selection_and_preview() {
    let scratch = fixture();
    let root = scratch.path();
    for flags in [vec![], vec!["--single"], vec!["--batch"]] {
        let mut args = vec!["ref.srt", "--out-dir=out", "a.srt", "--dry-run", "--json"];
        args.extend_from_slice(&flags);
        let value = result(&cli(root, &args), 0);
        if flags == ["--batch"] {
            assert_eq!(value["files"][0]["status"], "dry_run");
            assert_eq!(value["files"][0]["written"], false);
        } else {
            assert_eq!(value["status"], "done");
            assert_eq!(value["written"], false);
        }
    }
    let args = ["ref.srt", "a.srt", "other.srt", "--dry-run", "--json"];
    let mut explicit = args.to_vec();
    explicit.push("--single");
    assert_eq!(cli(root, &args).stdout, cli(root, &explicit).stdout);
    for invalid in [
        vec![
            "ref.srt",
            "--single",
            "--out-dir",
            "out",
            "a.srt",
            "-g",
            "b with spaces.srt",
        ],
        vec!["ref.srt", "--batch", "a.srt", "b.srt"],
        vec!["--single", "--batch", "--manifest", "jobs.json"],
        vec!["--folder", ".", "--out-dir", "out"],
        vec!["--list-tracks", "film.mkv", "--batch"],
        vec!["--manifest", "jobs.json"],
    ] {
        assert_eq!(cli(root, &invalid).status.code(), Some(2), "{invalid:?}");
    }
    assert_eq!(fs::read_dir(root.join("out")).unwrap().count(), 0);
}

#[test]
fn manifest_resolves_relative_paths_and_continues_after_failures() {
    let scratch = fixture();
    let root = scratch.path();
    fs::create_dir(root.join("manifests")).unwrap();
    fs::write(root.join("alt.srt"), REFERENCE).unwrap();
    fs::write(root.join("out/existing.srt"), "preserve").unwrap();
    let jobs = json!({"schema_version": 1, "jobs": [
        {"reference": "../ref.srt", "input": "../a.srt", "output": "../out/first.srt"},
        {"reference": "../alt.srt", "input": "../missing.srt", "output": "../out/failed.srt"},
        {"reference": "../alt.srt", "input": "../a.srt", "output": "../out/existing.srt"},
        {"reference": "../alt.srt", "input": "../a.srt", "output": "../out/third.srt"},
        {"reference": ".././ref.srt", "input": "../b with spaces.srt", "output": "../out/last.srt"}
    ]});
    fs::write(root.join("manifests/jobs.json"), jobs.to_string()).unwrap();
    let run = cli(root, &["--batch", "--manifest=manifests/jobs.json", "--json"]);
    let value = result(&run, 1);
    assert_eq!(value["summary"]["written"], 3);
    assert_eq!(value["summary"]["error"], 2);
    for (index, code) in [0, 1, 1, 0, 0].into_iter().enumerate() {
        assert_eq!(value["files"][index]["index"], index);
        assert_eq!(value["files"][index]["exit_code"], code);
    }
    assert_eq!(
        String::from_utf8_lossy(&run.stderr)
            .matches("reference: subtitle file")
            .count(),
        2
    );
    let logs = String::from_utf8_lossy(&run.stderr);
    let first = logs.find("b with spaces.srt'").unwrap();
    let second = logs.find("alt.srt)").unwrap();
    assert!(first < second, "{logs}");
    assert_eq!(fs::read(root.join("out/existing.srt")).unwrap(), b"preserve");
    assert_eq!(fs::read_dir(root.join("out")).unwrap().count(), 4);
}

#[test]
fn preflight_rejects_the_entire_colliding_plan() {
    let scratch = fixture();
    let root = scratch.path();
    fs::hard_link(root.join("a.srt"), root.join("out/linked.srt")).unwrap();
    let mut conflicts = vec!["out/./unique.srt", "./a.srt", "./ref.srt", "out/linked.srt"];
    if cfg!(windows) {
        conflicts.push("OUT/UNIQUE.SRT");
    }
    for conflict in conflicts {
        let jobs = json!({"schema_version": 1, "jobs": [
            {"reference": "ref.srt", "input": "a.srt", "output": "out/unique.srt"},
            {"reference": "ref.srt", "input": "b with spaces.srt", "output": conflict}
        ]});
        fs::write(root.join("jobs.json"), jobs.to_string()).unwrap();
        let value = result(&cli(root, &["--batch", "--manifest", "jobs.json", "--json"]), 2);
        assert_eq!(value["exit_code"], 2, "{conflict}");
        assert!(!root.join("out/unique.srt").exists());
        assert_eq!(fs::read(root.join("a.srt")).unwrap(), INPUT.as_bytes());
    }
}

#[cfg(unix)]
#[test]
fn preflight_rejects_an_output_that_would_create_a_missing_input_through_a_symlink() {
    let scratch = fixture();
    let root = scratch.path();
    std::os::unix::fs::symlink("out/future.srt", root.join("link.srt")).unwrap();
    let jobs = json!({"schema_version": 1, "jobs": [
        {"reference": "ref.srt", "input": "a.srt", "output": "out/future.srt"},
        {"reference": "ref.srt", "input": "link.srt", "output": "out/other.srt"}
    ]});
    fs::write(root.join("jobs.json"), jobs.to_string()).unwrap();
    let run = cli(root, &["--batch", "--manifest", "jobs.json", "--json"]);
    assert_eq!(result(&run, 2)["status"], "error");
    assert_eq!(fs::read_dir(root.join("out")).unwrap().count(), 0);
}

#[test]
fn batch_exit_code_prioritizes_missing_tools_and_reports_all_files() {
    let scratch = fixture();
    let root = scratch.path();
    fs::write(root.join("media.mkv"), b"test media placeholder").unwrap();
    let jobs = json!({"schema_version": 1, "jobs": [
        {"reference": "media.mkv", "input": "a.srt", "output": "out/media.srt"},
        {"reference": "ref.srt", "input": "missing.srt", "output": "out/missing.srt"},
        {"reference": "ref.srt", "input": "a.srt", "output": "out/refused.srt"},
        {"reference": "media.mkv", "input": "b with spaces.srt", "output": "out/media-2.srt"},
        {"reference": "ref.srt", "input": "ref.srt", "output": "out/aligned.srt"}
    ]});
    fs::write(root.join("jobs.json"), jobs.to_string()).unwrap();
    let run = Command::new(env!("CARGO_BIN_EXE_rustcue"))
        .current_dir(root)
        .args([
            "--batch",
            "--manifest",
            "jobs.json",
            "--json",
            "--max-offset",
            "0",
            "--dry-run",
            "-l",
            "-g",
        ])
        .env("RUSTCUE_FFMPEG_PATH", root.join("missing-ffmpeg"))
        .env("RUSTCUE_FFPROBE_PATH", root.join("missing-ffprobe"))
        .output()
        .unwrap();
    let value = result(&run, 4);
    assert_eq!(value["exit_code"], 4);
    assert_eq!(
        value["summary"],
        json!({"total": 5, "written": 0, "dry_run": 1, "needs_review": 1, "error": 3})
    );
    for (index, code) in [4, 1, 3, 4, 0].into_iter().enumerate() {
        assert_eq!(value["files"][index]["exit_code"], code);
    }
    assert_eq!(fs::read_dir(root.join("out")).unwrap().count(), 0);
}

#[test]
fn invalid_manifest_or_bare_extra_input_is_a_usage_error() {
    let scratch = fixture();
    let root = scratch.path();
    for manifest in [
        r#"{"schema_version":2,"jobs":[{"reference":"ref.srt","input":"a.srt","output":"out/a.srt"}]}"#,
        r#"{"schema_version":1,"jobs":[]}"#,
        r#"{"schema_version":1,"jobs":[{"reference":"ref.srt","input":"a.srt","output":"out/a.srt"},{}]}"#,
    ] {
        fs::write(root.join("jobs.json"), manifest).unwrap();
        let run = cli(root, &["--batch", "--manifest", "jobs.json", "--json"]);
        assert_eq!(result(&run, 2)["status"], "error");
    }
    let bare = cli(root, &["ref.srt", "a.srt", "b with spaces.srt", "-g", "more.srt"]);
    assert_eq!(bare.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bare.stderr).contains("rustcue REF --out-dir DIR INPUT"));
    assert_eq!(fs::read_dir(root.join("out")).unwrap().count(), 0);
}

#[test]
fn manifest_outputs_must_name_a_file_without_a_directory_suffix() {
    let scratch = fixture();
    let root = scratch.path();
    let mut paths = vec!["out/trailing.srt/", "out/trailing.srt/."];
    if cfg!(windows) {
        paths.extend(["out\\trailing.srt\\", "out\\trailing.srt\\."]);
    }
    for output in paths {
        let jobs = json!({"schema_version": 1, "jobs": [
            {"reference": "ref.srt", "input": "a.srt", "output": output}
        ]});
        fs::write(root.join("jobs.json"), jobs.to_string()).unwrap();
        let run = cli(root, &["--batch", "--manifest=jobs.json", "--json"]);
        let error = result(&run, 2);
        assert!(error["error"].as_str().unwrap().contains("expected an output filename"));
        assert_eq!(fs::read_dir(root.join("out")).unwrap().count(), 0);
    }
}

#[test]
fn oversized_manifest_reports_the_size_limit_before_parsing() {
    let scratch = fixture();
    let root = scratch.path();
    let path = root.join("jobs.json");
    // An oversized file is rejected before parsing its invalid trailing data.
    fs::write(&path, r#"{"schema_version":1,"jobs":[]}"#).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_len(4 * 1024 * 1024 + 1)
        .unwrap();
    let error = result(&cli(root, &["--batch", "--manifest=jobs.json", "--json"]), 2);
    assert!(error["error"].as_str().unwrap().contains("4 MiB size limit"), "{error}");
}

#[test]
fn oversized_manifest_reports_the_job_limit_before_preflight() {
    let scratch = fixture();
    let root = scratch.path();
    let job = json!({"reference": "ref.srt", "input": "a.srt", "output": "out/a.srt"});
    let jobs = json!({"schema_version": 1, "jobs": vec![job; 10_001]});
    fs::write(root.join("jobs.json"), jobs.to_string()).unwrap();
    let error = result(&cli(root, &["--batch", "--manifest=jobs.json", "--json"]), 2);
    assert!(error["error"].as_str().unwrap().contains("10000-job limit"), "{error}");
    assert_eq!(fs::read_dir(root.join("out")).unwrap().count(), 0);
}

#[test]
fn shared_reference_failures_describe_each_jobs_own_path() {
    let scratch = fixture();
    let root = scratch.path();
    fs::write(root.join("broken-a.srt"), "not a subtitle").unwrap();
    fs::hard_link(root.join("broken-a.srt"), root.join("broken-b.srt")).unwrap();
    let jobs = json!({"schema_version": 1, "jobs": [
        {"reference": "broken-a.srt", "input": "a.srt", "output": "out/a.srt"},
        {"reference": "broken-b.srt", "input": "a.srt", "output": "out/b.srt"}
    ]});
    fs::write(root.join("jobs.json"), jobs.to_string()).unwrap();
    let run = cli(root, &["--batch", "--manifest=jobs.json", "--json", "--dry-run"]);
    let value = result(&run, 1);
    for (index, (own, other)) in [("broken-a.srt", "broken-b.srt"), ("broken-b.srt", "broken-a.srt")]
        .into_iter()
        .enumerate()
    {
        let error = value["files"][index]["error"].as_str().unwrap();
        assert!(error.contains(own) && !error.contains(other), "{error}");
    }
}

#[cfg(windows)]
#[test]
fn manifest_cannot_read_its_new_output_through_a_short_alias() {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;

    let scratch = fixture();
    let root = scratch.path();
    let long = root.join("out/long Windows generated subtitle filename.srt");
    fs::write(&long, INPUT).unwrap();
    let wide: Vec<_> = long.as_os_str().encode_wide().chain([0]).collect();
    let mut short = vec![0; 32768];
    // Both buffers are valid for the indicated lengths, and `wide` is NUL-terminated.
    let length = unsafe { GetShortPathNameW(wide.as_ptr(), short.as_mut_ptr(), short.len() as u32) } as usize;
    assert!(
        length > 0 && length < short.len(),
        "{}",
        std::io::Error::last_os_error()
    );
    let short = std::path::PathBuf::from(std::ffi::OsString::from_wide(&short[..length]));
    let short = root.join("out").join(short.file_name().unwrap());
    if short.file_name() == long.file_name() {
        eprintln!("8.3 alias generation is disabled on the test volume");
        return;
    }
    assert!(rustcue::file_identity(&long).unwrap() == rustcue::file_identity(&short).unwrap());

    let run_manifest = |jobs: Value| {
        let manifest = json!({"schema_version": 1, "jobs": jobs});
        fs::write(root.join("jobs.json"), manifest.to_string()).unwrap();
        cli(root, &["--batch", "--manifest=jobs.json", "--json", "-g"])
    };
    let first = json!({"reference": "ref.srt", "input": "a.srt", "output": long});
    let another_output = json!({"reference": "ref.srt", "input": "a.srt", "output": short});
    let input_alias = json!({"reference": "ref.srt", "input": short, "output": "out/dependent.srt"});
    let reference_alias = json!({"reference": short, "input": "a.srt", "output": "out/dependent-ref.srt"});
    for conflict in [&another_output, &input_alias, &reference_alias] {
        let value = result(&run_manifest(json!([first, conflict])), 2);
        assert_eq!(value["status"], "error");
        assert_eq!(fs::read(&long).unwrap(), INPUT.as_bytes());
    }
    fs::remove_file(&long).unwrap();
    assert!(!short.exists());
    // A media job forces serial processing. Its missing input keeps FFmpeg out of the test.
    let serial = json!({"reference": "media.mkv", "input": "missing.srt", "output": "out/control.srt"});
    let run = run_manifest(json!([first, input_alias, reference_alias, serial]));
    let value = result(&run, 1);
    assert!(short.exists(), "the published file did not receive the expected alias");
    assert_eq!(value["summary"]["written"], 1, "{value}");
    assert!(
        value["files"][1]["error"]
            .as_str()
            .unwrap()
            .contains("before the batch")
    );
    assert!(
        value["files"][2]["error"]
            .as_str()
            .unwrap()
            .contains("before the batch")
    );
    assert!(!root.join("out/dependent.srt").exists());
    assert!(!root.join("out/dependent-ref.srt").exists());

    // The alias of a new output exists only after publication. The second job's no-clobber
    // write must fail even though both output paths were free during preflight.
    let expected = fs::read(&long).unwrap();
    fs::remove_file(&long).unwrap();
    let distinct_input = json!({"reference": "ref.srt", "input": "ref.srt", "output": short});
    let run = run_manifest(json!([first, distinct_input, serial]));
    let value = result(&run, 1);
    assert_eq!(value["files"][0]["status"], "written");
    assert_eq!(value["files"][1]["status"], "error");
    assert_eq!(fs::read(&short).unwrap(), expected);
}

#[test]
fn confidence_refusal_and_override_reuse_single_file_checks() {
    let scratch = fixture();
    let root = scratch.path();
    let args = [
        "ref.srt",
        "--batch",
        "--out-dir",
        "out",
        "a.srt",
        "--max-offset",
        "0",
        "--json",
    ];
    let refused = result(&cli(root, &args), 3);
    assert_eq!(refused["files"][0]["status"], "needs_review");
    assert_eq!(refused["files"][0]["written"], false);
    assert!(
        refused["files"][0]["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("--max-offset"))
    );
    assert!(!root.join("out/a.srt").exists());
    let mut override_args = args.to_vec();
    override_args.push("--allow-low-confidence");
    let allowed = result(&cli(root, &override_args), 0);
    assert_eq!(allowed["files"][0]["status"], "written");
    assert_eq!(allowed["files"][0]["confidence"], "low");
    assert_eq!(allowed["files"][0]["warnings"], refused["files"][0]["warnings"]);
    assert!(root.join("out/a.srt").exists());
}

#[test]
fn help_and_usage_show_how_to_start_a_batch() {
    let scratch = fixture();
    for args in [&["--help"][..], &["-h"], &[]] {
        let text = String::from_utf8(cli(scratch.path(), args).stdout).unwrap();
        for flag in ["--out-dir", "--batch", "--single", "--manifest"] {
            assert!(text.contains(flag), "{args:?} does not mention {flag}: {text}");
        }
    }
}

#[test]
fn plan_errors_are_reported_once() {
    let scratch = fixture();
    let args = ["ref.srt", "--out-dir", "absent", "a.srt", "--batch"];
    let message = "output directory 'absent' must already exist";
    let plain = cli(scratch.path(), &args);
    let log = String::from_utf8(plain.stderr).unwrap();
    assert_eq!(log.matches(message).count(), 1, "{log}");
    let json = result(&cli(scratch.path(), &[&args[..], &["--json"]].concat()), 2);
    assert_eq!(json["error"], format!("invalid batch plan: {message}"));
}

// macOS filesystems treat these as the same file, so both cannot exist there.
#[cfg(not(target_os = "macos"))]
#[test]
fn distinct_names_that_only_match_after_full_uppercasing_are_not_duplicates() {
    let scratch = fixture();
    let root = scratch.path();
    let names = ["stra\u{df}e.srt", "strasse.srt", "\u{131}.srt", "i.srt"];
    for name in names {
        fs::write(root.join(name), INPUT).unwrap();
    }
    let args = [&["ref.srt", "--out-dir", "out", "--json"], &names[..]].concat();
    assert_eq!(result(&cli(root, &args), 0)["summary"]["written"], 4);
    assert_eq!(fs::read_dir(root.join("out")).unwrap().count(), 4);
}

#[cfg(windows)]
#[test]
fn names_that_differ_only_in_case_are_still_duplicates() {
    let scratch = fixture();
    let root = scratch.path();
    fs::create_dir(root.join("other")).unwrap();
    fs::write(root.join("\u{e4}.srt"), INPUT).unwrap();
    fs::write(root.join("other/\u{c4}.SRT"), INPUT).unwrap();
    let args = [
        "ref.srt",
        "--out-dir",
        "out",
        "\u{e4}.srt",
        "other/\u{c4}.SRT",
        "--json",
    ];
    result(&cli(root, &args), 2);
    assert_eq!(fs::read_dir(root.join("out")).unwrap().count(), 0);
}

#[cfg(windows)]
#[test]
fn wildcards_in_the_last_component_are_expanded_in_name_order() {
    let scratch = fixture();
    let root = scratch.path();
    fs::create_dir(root.join("in")).unwrap();
    for name in ["e10.srt", "E02.SRT", "e01.srt", "notes.txt"] {
        fs::write(root.join("in").join(name), INPUT).unwrap();
    }
    fs::create_dir(root.join("in/folder.srt")).unwrap();
    let inputs = |value: &Value| -> Vec<String> {
        let files = value["files"].as_array().unwrap();
        files
            .iter()
            .map(|file| file["input_path"].as_str().unwrap().replace('\\', "/"))
            .collect()
    };
    let all = ["ref.srt", "--out-dir", "out", "in/*.srt", "--json", "--dry-run"];
    let mut found = inputs(&result(&cli(root, &all), 0));
    found.iter_mut().for_each(|name| name.make_ascii_lowercase());
    assert_eq!(found, ["in/e01.srt", "in/e02.srt", "in/e10.srt"]);
    let one = ["ref.srt", "--out-dir", "out", "in/e?0.srt", "--batch", "--json"];
    assert_eq!(inputs(&result(&cli(root, &one), 0)), ["in/e10.srt"]);

    let none = ["ref.srt", "--out-dir", "out", "in/x*.srt", "--json"];
    let error = result(&cli(root, &none), 2);
    assert!(
        error["error"].as_str().unwrap().contains("no files match 'in/x*.srt'"),
        "{error}"
    );
}

#[cfg(windows)]
#[test]
fn question_mark_matches_one_original_unicode_character() {
    let scratch = fixture();
    let root = scratch.path();
    fs::write(root.join("i.srt"), INPUT).unwrap();
    fs::write(root.join("\u{130}.srt"), INPUT).unwrap();
    let args = ["ref.srt", "--batch", "--out-dir=out", "?.srt", "--dry-run", "--json"];
    let value = result(&cli(root, &args), 0);
    assert_eq!(value["files"][0]["input_path"], "a.srt");
    assert_eq!(value["files"][1]["input_path"], "i.srt");
    assert_eq!(value["files"][2]["input_path"], "\u{130}.srt");
}

#[cfg(windows)]
#[test]
fn wildcard_job_limit_counts_matches_across_patterns() {
    let scratch = fixture();
    let mut args = vec!["ref.srt", "--batch", "--out-dir=out", "--dry-run", "--json"];
    // Each pattern matches the fixture's four subtitles, while the arguments still fit in
    // the Windows command line. The limit should be reported before preflight sees duplicates.
    args.extend(std::iter::repeat_n("*.srt", 2_501));
    let error = result(&cli(scratch.path(), &args), 2);
    assert!(error["error"].as_str().unwrap().contains("10000-job limit"), "{error}");
    assert_eq!(fs::read_dir(scratch.path().join("out")).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn new_outputs_follow_the_umask_and_replaced_outputs_keep_their_mode() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = fixture();
    let root = scratch.path();
    let mode = |path: &str| fs::metadata(root.join(path)).unwrap().permissions().mode() & 0o777;
    // A plain new file shows what the umask of this process allows.
    fs::write(root.join("plain"), "").unwrap();
    let expected = mode("plain");
    assert!(cli(root, &["ref.srt", "a.srt", "single.srt"]).status.success());
    assert!(
        cli(root, &["ref.srt", "--batch", "--out-dir", "out", "a.srt"])
            .status
            .success()
    );
    assert_eq!((mode("single.srt"), mode("out/a.srt")), (expected, expected));

    fs::set_permissions(root.join("single.srt"), fs::Permissions::from_mode(0o600)).unwrap();
    assert!(cli(root, &["ref.srt", "a.srt", "single.srt"]).status.success());
    assert_eq!(mode("single.srt"), 0o600);
}
