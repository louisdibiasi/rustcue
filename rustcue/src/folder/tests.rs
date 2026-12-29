use super::plan::file_name;
use super::replace::*;
use super::*;
use std::fs;
use std::io;
use std::time::{Duration, Instant};

#[cfg(windows)]
#[test]
fn backup_move_preserves_hidden_attributes() {
    use std::os::windows::{ffi::OsStrExt, fs::MetadataExt};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetFileAttributesW(path: *const u16, attributes: u32) -> i32;
    }
    let scratch = Scratch::new();
    let path = scratch.path("hidden.srt");
    fs::write(&path, b"original").unwrap();
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    assert_ne!(unsafe { SetFileAttributesW(wide.as_ptr(), 2) }, 0);
    let occupied = scratch.path("occupied.srt");
    fs::write(&occupied, b"other").unwrap();
    assert!(move_noreplace(&path, &occupied).is_err());
    assert_ne!(fs::metadata(&path).unwrap().file_attributes() & 2, 0);
    assert_eq!(fs::read(&occupied).unwrap(), b"other");
    let backup = move_to_backup(&path, b"original").unwrap();
    assert_ne!(fs::metadata(&backup).unwrap().file_attributes() & 2, 0);
    let _ = put_back(&backup, &path, anyhow!("test restore"));
    assert_ne!(fs::metadata(&path).unwrap().file_attributes() & 2, 0);
}

#[cfg(windows)]
#[test]
fn replacement_and_backup_keep_windows_metadata() {
    use std::os::windows::fs::MetadataExt;
    use std::process::Command;

    let scratch = Scratch::new();
    let path = scratch.path("movie.srt");
    for protected in [false, true] {
        fs::write(&path, "original").unwrap();
        let powershell = |file: &Path, script: &str| {
            let output = Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command", script])
                .env("RUSTCUE_TEST_FILE", file)
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            output.stdout
        };
        let descriptor = |file: &Path| {
            powershell(
                file,
                "$ErrorActionPreference='Stop'; [IO.File]::GetAccessControl($env:RUSTCUE_TEST_FILE).Sddl",
            )
        };
        if protected {
            powershell(
                &path,
                "$ErrorActionPreference='Stop'; $p=$env:RUSTCUE_TEST_FILE; $acl=[IO.File]::GetAccessControl($p); $acl.SetAccessRuleProtection($true,$false); $rule=New-Object System.Security.AccessControl.FileSystemAccessRule([System.Security.Principal.WindowsIdentity]::GetCurrent().User,'FullControl','Allow'); $acl.SetAccessRule($rule); [IO.File]::SetAccessControl($p,$acl)",
            );
        }
        powershell(
            &path,
            "$ErrorActionPreference='Stop'; [IO.File]::SetAttributes($env:RUSTCUE_TEST_FILE,'Hidden,System,NotContentIndexed')",
        );
        let streams: [(&str, &[u8]); 3] = [
            ("Zone.Identifier", b"[ZoneTransfer]\r\nZoneId=3\r\n"),
            ("binary", b"\xff\0\x80"),
            ("empty", b""),
        ];
        let stream = |file: &Path, name| format!("{}:{name}", file.display());
        for (name, payload) in streams {
            fs::write(stream(&path, name), payload).unwrap();
        }
        let expected_security = descriptor(&path);
        let expected_flags = fs::metadata(&path).unwrap().file_attributes();
        let backup = replace_file(&path, b"original", b"corrected").unwrap();
        for (file, primary) in [(&path, "corrected"), (&backup, "original")] {
            assert_eq!(fs::read_to_string(file).unwrap(), primary);
            assert_eq!(descriptor(file), expected_security);
            assert_eq!(fs::metadata(file).unwrap().file_attributes(), expected_flags);
            for (name, payload) in streams {
                assert_eq!(fs::read(stream(file, name)).unwrap(), payload);
            }
        }
        fs::remove_file(&path).unwrap();
        fs::remove_file(&backup).unwrap();
    }
    assert!(scratch.names().is_empty());
}

#[cfg(windows)]
#[test]
fn named_stream_copy_failure_leaves_no_backup_or_stage() {
    let scratch = Scratch::new();
    let path = scratch.path("movie.srt");
    fs::write(&path, "original").unwrap();
    let stream = format!("{}:busy", path.display());
    let mut stream_writer = fs::File::create(&stream).unwrap();
    io::Write::write_all(&mut stream_writer, b"stream payload").unwrap();
    let error = replace_file(&path, b"original", b"corrected").unwrap_err();
    assert!(
        error.to_string().contains("cannot preserve Windows subtitle metadata"),
        "{error:#}"
    );
    assert_eq!(scratch.names(), ["movie.srt"]);
    assert_eq!(fs::read(&path).unwrap(), b"original");
    drop(stream_writer);
    assert_eq!(fs::read(stream).unwrap(), b"stream payload");
}

#[test]
fn only_changes_beyond_the_accuracy_of_alignment_are_worth_a_new_file() {
    let span = |start, end| TimeSpan::new(TimePoint::from_msecs(start), TimePoint::from_msecs(end));
    let before = [span(1000, 2000), span(5000, 6000)];

    assert!(is_already_in_sync(&before, &before));
    assert!(is_already_in_sync(&before, &[span(1110, 2110), span(4890, 5890)]));
    assert!(!is_already_in_sync(&before, &[span(1000, 2000), span(5111, 6111)]));
    assert!(!is_already_in_sync(&before, &[span(1000, 2000), span(5000, 5889)]));
}

/// A scratch directory that is removed when the test ends.
struct Scratch(tempfile::TempDir);

impl Scratch {
    fn new() -> Scratch {
        Scratch(tempfile::tempdir().unwrap())
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn names(&self) -> Vec<String> {
        list_files(self.0.path())
            .unwrap()
            .iter()
            .map(|path| file_name(path))
            .collect()
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.path(name)).unwrap()
    }
}

#[test]
fn parallel_folder_keeps_order_and_backups_and_decodes_each_video_once() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let scratch = Scratch::new();
    for name in ["a.mkv", "a.en.srt", "a.fr.srt", "b.mkv", "b.srt"] {
        fs::write(scratch.path(name), "original").unwrap();
    }
    let plan = plan(&list_files(scratch.0.path()).unwrap());
    let opens = AtomicUsize::new(0);
    let outcomes = sync_all_parallel(
        &plan,
        false,
        2,
        |_| {
            opens.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
        |_, _, _, _| Ok(Correction::Apply(b"corrected".to_vec())),
    );
    assert_eq!(opens.load(Ordering::SeqCst), 2);
    assert_eq!(
        outcomes.iter().map(|(path, _)| file_name(path)).collect::<Vec<_>>(),
        ["a.en.srt", "a.fr.srt", "b.srt"]
    );
    for (path, outcome) in outcomes {
        let Outcome::Synced { backup } = outcome else {
            panic!("expected sync")
        };
        assert_eq!(fs::read(path).unwrap(), b"corrected");
        assert_eq!(fs::read(backup).unwrap(), b"original");
    }
}

#[test]
fn parallel_folder_preserves_a_concurrent_edit() {
    let scratch = Scratch::new();
    for name in ["a.mkv", "a.srt", "b.mkv", "b.srt"] {
        fs::write(scratch.path(name), "original").unwrap();
    }
    let plan = plan(&list_files(scratch.0.path()).unwrap());
    let barrier = std::sync::Barrier::new(2);
    let outcomes = sync_all_parallel(
        &plan,
        false,
        2,
        |_| Ok(()),
        |_, _, subtitle, _| {
            barrier.wait();
            if file_name(subtitle) == "a.srt" {
                fs::write(subtitle, "edited")?;
            }
            Ok(Correction::Apply(b"corrected".to_vec()))
        },
    );
    assert!(matches!(outcomes[0].1, Outcome::Failed(_)));
    assert_eq!(scratch.read("a.srt"), "edited");
    let Outcome::Synced { backup } = &outcomes[1].1 else {
        panic!("expected sync")
    };
    assert_eq!(fs::read(backup).unwrap(), b"original");
    assert_eq!(scratch.read("b.srt"), "corrected");
}

#[test]
fn backup_collision_after_selection_preserves_other_file() {
    let scratch = Scratch::new();
    let path = scratch.path("race.srt");
    fs::write(&path, b"original").unwrap();
    let occupied = scratch.path("race.srt.bak");
    let result = move_to_backup_with_hook(&path, b"original", |candidate| {
        if candidate == occupied {
            fs::write(candidate, b"other program").unwrap();
        }
    });
    assert_eq!(fs::read(&occupied).unwrap(), b"other program");
    let backup = result.unwrap();
    assert_ne!(backup, occupied);
    assert_eq!(fs::read(backup).unwrap(), b"original");
}

#[test]
fn never_overwrites_a_backup() {
    let scratch = Scratch::new();
    let path = scratch.path("a.srt");
    fs::write(&path, "original").unwrap();

    assert_eq!(
        replace_keeping_backup(&path, b"original", b"first").unwrap(),
        Some(scratch.path("a.srt.bak"))
    );
    assert_eq!(replace_keeping_backup(&path, b"first", b"first").unwrap(), None);
    assert_eq!(
        replace_keeping_backup(&path, b"first", b"second").unwrap(),
        Some(scratch.path("a.srt.bak2"))
    );

    assert_eq!(scratch.names(), ["a.srt", "a.srt.bak", "a.srt.bak2"]);
    assert_eq!(scratch.read("a.srt"), "second");
    assert_eq!(scratch.read("a.srt.bak"), "original");
    assert_eq!(scratch.read("a.srt.bak2"), "first");
}

#[test]
fn replaces_subtitle_with_a_long_path_and_maximum_filename() {
    let scratch = Scratch::new();
    let folder = scratch.path(&"a".repeat(90)).join("b".repeat(90)).join("c".repeat(90));
    fs::create_dir_all(&folder).unwrap();
    let stem = "d".repeat(251);
    let subtitle = folder.join(format!("{stem}.srt"));
    fs::write(folder.join(format!("{stem}.mkv")), "media").unwrap();
    fs::write(&subtitle, "original").unwrap();
    let plan = plan(&list_files(&folder).unwrap());
    let outcomes = sync_all(
        &plan,
        |_| Ok(()),
        |_, _, _, _| Ok(Correction::Apply(b"corrected".to_vec())),
    );
    let [(_, Outcome::Synced { backup })] = outcomes.as_slice() else {
        panic!("unexpected folder outcomes: {outcomes:?}");
    };
    assert_eq!(fs::read(backup).unwrap(), b"original");
    assert_eq!(fs::read(subtitle).unwrap(), b"corrected");
}

#[test]
fn refuses_to_replace_a_subtitle_changed_during_alignment() {
    let scratch = Scratch::new();
    let path = scratch.path("a.srt");
    fs::write(&path, "edited").unwrap();

    let error = replace_keeping_backup(&path, b"original", b"new").unwrap_err();

    assert!(format!("{error:#}").contains("subtitle changed during synchronization"));
    assert_eq!(scratch.names(), ["a.srt"]);
    assert_eq!(scratch.read("a.srt"), "edited");
}

/// Another program saves the file, by renaming a new version over it, once the backup shows up.
#[test]
fn never_loses_an_edit_that_is_saved_during_replacement() {
    const ROUNDS: usize = 50;
    for round in 0..ROUNDS {
        let scratch = Scratch::new();
        let path = scratch.path("a.srt");
        fs::write(&path, "original").unwrap();
        let edit = scratch.path("edit.tmp");
        fs::write(&edit, "edited").unwrap();

        let editor = std::thread::spawn({
            let (path, backup) = (path.clone(), scratch.path("a.srt.bak"));
            let deadline = Instant::now() + Duration::from_secs(10);
            move || {
                while !backup.exists() && Instant::now() < deadline {
                    std::hint::spin_loop();
                }
                // Windows refuses the rename while the file is open elsewhere.
                while fs::rename(&edit, &path).is_err() && Instant::now() < deadline {
                    std::hint::spin_loop();
                }
            }
        });
        let result = replace_keeping_backup(&path, b"original", b"synced");
        editor.join().unwrap();

        let contents: Vec<String> = scratch.names().iter().map(|name| scratch.read(name)).collect();
        assert!(
            contents.iter().any(|content| content == "edited"),
            "round {round}: the edit is gone, result {result:?}, files {:?}",
            scratch.names()
        );
    }
}

#[test]
fn keeps_a_version_saved_while_the_original_is_the_backup() {
    let scratch = Scratch::new();
    let path = scratch.path("a.srt");
    fs::write(&path, "original").unwrap();
    #[cfg(not(windows))]
    let replacement = stage_file(scratch.0.path(), b"synced").unwrap();
    #[cfg(windows)]
    let destination = scratch.0.path().canonicalize().unwrap().join("a.srt");
    #[cfg(windows)]
    let replacement = crate::windows_replace::Replacement::prepare(&destination, b"synced", true).unwrap();

    let backup = move_to_backup(&path, b"original").unwrap();
    fs::write(&path, "edited").unwrap();
    #[cfg(not(windows))]
    let error = install(replacement, &path, &backup).unwrap_err();
    #[cfg(windows)]
    let error = replacement
        .install(&destination, false)
        .map_err(|error| put_back(&backup, &path, error.into()))
        .unwrap_err();

    assert!(format!("{error:#}").contains("another program saved"), "{error:#}");
    assert_eq!(scratch.names(), ["a.srt", "a.srt.bak"]);
    assert_eq!(scratch.read("a.srt"), "edited");
    assert_eq!(scratch.read("a.srt.bak"), "original");
}

#[test]
fn move_to_backup_refuses_a_read_only_subtitle() {
    let scratch = Scratch::new();
    let path = scratch.path("readonly.srt");
    fs::write(&path, b"original").unwrap();
    let original_permissions = fs::metadata(&path).unwrap().permissions();
    let mut permissions = original_permissions.clone();
    permissions.set_readonly(true);
    fs::set_permissions(&path, permissions).unwrap();
    let result = move_to_backup(&path, b"original");
    let existing = result.as_ref().ok().unwrap_or(&path);
    fs::set_permissions(existing, original_permissions).unwrap();
    let error = result.unwrap_err();
    assert!(format!("{error:#}").contains("subtitle is read-only"), "{error:#}");
    assert_eq!(scratch.read("readonly.srt"), "original");
}

#[test]
fn preserves_rename_error_when_backup_placeholder_cannot_be_removed() {
    let scratch = Scratch::new();
    let placeholder = scratch.path("a.srt.bak");
    fs::create_dir(&placeholder).unwrap();
    let error = finish_failed_backup_rename(
        &placeholder,
        io::Error::new(io::ErrorKind::PermissionDenied, "original rename failure"),
    );
    let chain = format!("{error:#}");
    assert!(chain.contains("original rename failure"), "{chain}");
    assert!(chain.contains("a.srt.bak"), "{chain}");
    assert!(placeholder.is_dir());
}

#[test]
fn puts_the_original_back_when_the_new_file_cannot_be_installed() {
    let scratch = Scratch::new();
    let path = scratch.path("a.srt");
    fs::write(&path, "original").unwrap();
    let backup = move_to_backup(&path, b"original").unwrap();

    let error = put_back(&backup, &path, anyhow!("disk failure"));

    assert_eq!(format!("{error:#}"), "disk failure");
    assert_eq!(scratch.names(), ["a.srt"]);
    assert_eq!(scratch.read("a.srt"), "original");
}

#[cfg(windows)]
#[test]
fn refuses_to_replace_a_read_only_subtitle() {
    let scratch = Scratch::new();
    let path = scratch.path("a.srt");
    fs::write(&path, "original").unwrap();
    let set_read_only = |read_only| {
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(read_only);
        fs::set_permissions(&path, permissions).unwrap();
    };
    set_read_only(true);

    let result = replace_keeping_backup(&path, b"original", b"new");
    set_read_only(false);

    assert!(result.is_err());
    assert_eq!(scratch.names(), ["a.srt"]);
    assert_eq!(scratch.read("a.srt"), "original");
}

#[cfg(windows)]
#[test]
fn leaves_only_the_original_when_replacement_is_denied() {
    use std::os::windows::fs::OpenOptionsExt;

    let scratch = Scratch::new();
    let path = scratch.path("a.srt");
    fs::write(&path, "original").unwrap();
    // FILE_SHARE_READ permits checking the contents but denies replacing the file.
    let _reader = fs::OpenOptions::new().read(true).share_mode(1).open(&path).unwrap();

    assert!(replace_keeping_backup(&path, b"original", b"new").is_err());
    assert_eq!(scratch.names(), ["a.srt"]);
    assert_eq!(scratch.read("a.srt"), "original");
}

#[test]
fn continues_after_skips_errors_and_panics() {
    let scratch = Scratch::new();
    for name in [
        "a.mkv", "a.en.srt", "a.de.srt", "a.fr.srt", "a.es.srt", "b.mkv", "b.srt", "c.mkv", "c.srt",
    ] {
        fs::write(scratch.path(name), "original").unwrap();
    }

    let outcomes = sync_all(
        &plan(&list_files(scratch.0.path()).unwrap()),
        |video| match file_name(video).as_str() {
            "b.mkv" => Err(anyhow!("no audio")),
            name => Ok(name.to_string()),
        },
        |_, reference, subtitle, _| match file_name(subtitle).as_str() {
            "a.de.srt" => Err(anyhow!("broken file")),
            "a.en.srt" => panic!("expected in this test"),
            "a.es.srt" => Ok(Correction::NeedsReview("weak overlap")),
            _ => Ok(Correction::Apply(format!("synced to {reference}").into_bytes())),
        },
    );

    let failed: Vec<(String, String)> = outcomes
        .iter()
        .filter_map(|(path, outcome)| match outcome {
            Outcome::Failed(error) => Some((file_name(path), format!("{error:#}"))),
            _ => None,
        })
        .collect();
    let failed: Vec<(&str, &str)> = failed.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    assert_eq!(
        failed,
        [
            ("a.de.srt", "broken file"),
            ("a.en.srt", "internal error, this is a bug in rustcue"),
            ("b.srt", "no audio"),
        ]
    );
    assert!(outcomes.iter().any(|(path, outcome)| {
        file_name(path) == "a.es.srt" && matches!(outcome, Outcome::NeedsReview("weak overlap"))
    }));
    for untouched in ["a.de.srt", "a.en.srt", "a.es.srt", "b.srt"] {
        assert_eq!(scratch.read(untouched), "original");
        assert!(!scratch.names().contains(&format!("{untouched}.bak")));
    }
    for (synced, content) in [("a.fr.srt", "synced to a.mkv"), ("c.srt", "synced to c.mkv")] {
        assert_eq!(scratch.read(synced), content);
        assert_eq!(scratch.read(&format!("{synced}.bak")), "original");
    }
}
