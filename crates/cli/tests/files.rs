//! The `openpresser` program and the files it is given: a command that
//! fails must leave every file as it found it.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A folder of this test's own, empty.
fn folder(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("cli-files-{name}"));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn run(arguments: &[&std::ffi::OsStr]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_openpresser"))
        .args(arguments)
        .output()
        .unwrap()
}

fn text() -> Vec<u8> {
    b"it was the best of times, it was the worst of times. ".repeat(400)
}

/// The files in `folder`, by name.
fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn there_and_back_leaves_only_the_files_asked_for() {
    let folder = folder("round");
    let (plain, packed, back) = (
        folder.join("a.txt"),
        folder.join("a.ppmo"),
        folder.join("b.txt"),
    );
    std::fs::write(&plain, text()).unwrap();

    assert!(run(&["compress".as_ref(), plain.as_ref(), packed.as_ref()])
        .status
        .success());
    assert!(run(&["verify".as_ref(), packed.as_ref()]).status.success());
    assert!(run(&["info".as_ref(), packed.as_ref()]).status.success());
    assert!(
        run(&["decompress".as_ref(), packed.as_ref(), back.as_ref()])
            .status
            .success()
    );

    assert!(std::fs::read(&back).unwrap() == text());
    assert!(std::fs::metadata(&packed).unwrap().len() < text().len() as u64);
    // Nothing but the files that were asked for.
    assert_eq!(names(&folder), ["a.ppmo", "a.txt", "b.txt"]);
}

/// `compress a a` and `decompress a a` are refused, and `a` is as it was.
///
/// The result is copied into the output at the end. If that copy is cut
/// short (the command is killed, the power goes), the input is the whole
/// copy that is left, unless the output IS the input.
#[test]
fn the_input_as_the_output_is_refused() {
    let folder = folder("onto-itself");
    let file = folder.join("notes.txt");
    std::fs::write(&file, text()).unwrap();

    let done = run(&["compress".as_ref(), file.as_ref(), file.as_ref()]);
    assert!(!done.status.success());
    let said = String::from_utf8_lossy(&done.stderr);
    assert!(said.contains("are the same file"), "{said}");
    assert!(std::fs::read(&file).unwrap() == text());

    // The same for an archive onto itself.
    let packed = folder.join("notes.ppmo");
    assert!(run(&["compress".as_ref(), file.as_ref(), packed.as_ref()])
        .status
        .success());
    let before = std::fs::read(&packed).unwrap();
    let done = run(&["decompress".as_ref(), packed.as_ref(), packed.as_ref()]);
    assert!(!done.status.success());
    assert!(std::fs::read(&packed).unwrap() == before);
    assert_eq!(names(&folder), ["notes.ppmo", "notes.txt"]);
}

/// A command that fails leaves a file that was at the output's place as it
/// was, and leaves nothing new.
#[test]
fn a_failed_command_leaves_what_was_there() {
    let folder = folder("failed");
    let (plain, kept, bad) = (
        folder.join("a.txt"),
        folder.join("kept"),
        folder.join("bad.ppmo"),
    );
    std::fs::write(&plain, text()).unwrap();
    std::fs::write(&kept, b"I was here first").unwrap();

    // Not an archive.
    let done = run(&["decompress".as_ref(), plain.as_ref(), kept.as_ref()]);
    assert!(!done.status.success());
    assert_eq!(std::fs::read(&kept).unwrap(), b"I was here first");

    // An archive with its last byte changed: all blocks but the last decode.
    assert!(run(&[
        "compress".as_ref(),
        plain.as_ref(),
        bad.as_ref(),
        "--block-kb".as_ref(),
        "1".as_ref()
    ])
    .status
    .success());
    let mut bytes = std::fs::read(&bad).unwrap();
    *bytes.last_mut().unwrap() ^= 0xFF;
    std::fs::write(&bad, &bytes).unwrap();
    assert!(!run(&["decompress".as_ref(), bad.as_ref(), kept.as_ref()])
        .status
        .success());
    assert_eq!(std::fs::read(&kept).unwrap(), b"I was here first");
    assert!(!run(&["verify".as_ref(), bad.as_ref()]).status.success());

    // Options the library refuses.
    let done = run(&[
        "compress".as_ref(),
        plain.as_ref(),
        kept.as_ref(),
        "--block-kb".as_ref(),
        "0".as_ref(),
    ]);
    assert!(!done.status.success());
    assert_eq!(std::fs::read(&kept).unwrap(), b"I was here first");

    // An input that is not there.
    let missing = folder.join("missing");
    assert!(
        !run(&["compress".as_ref(), missing.as_ref(), kept.as_ref()])
            .status
            .success()
    );
    assert_eq!(std::fs::read(&kept).unwrap(), b"I was here first");

    // The same with no file at the output's place: none appears.
    let none = folder.join("none");
    assert!(!run(&["decompress".as_ref(), bad.as_ref(), none.as_ref()])
        .status
        .success());
    assert_eq!(names(&folder), ["a.txt", "bad.ppmo", "kept"]);
}

/// A command that cannot finish leaves a good result that was there, and
/// `info` reads an archive from a pipe, which does not say how long it is.
#[test]
fn an_archive_that_is_cut_short_does_not_cost_the_output() {
    let folder = folder("cut");
    let (plain, packed, back) = (
        folder.join("a.txt"),
        folder.join("a.ppmo"),
        folder.join("b.txt"),
    );
    std::fs::write(&plain, text()).unwrap();
    assert!(run(&["compress".as_ref(), plain.as_ref(), packed.as_ref()])
        .status
        .success());
    assert!(
        run(&["decompress".as_ref(), packed.as_ref(), back.as_ref()])
            .status
            .success()
    );

    let cut = folder.join("cut.ppmo");
    let archive = std::fs::read(&packed).unwrap();
    std::fs::write(&cut, &archive[..archive.len() / 2]).unwrap();
    assert!(!run(&["decompress".as_ref(), cut.as_ref(), back.as_ref()])
        .status
        .success());
    assert!(!run(&["info".as_ref(), cut.as_ref()]).status.success());
    assert!(std::fs::read(&back).unwrap() == text());
    assert_eq!(names(&folder), ["a.ppmo", "a.txt", "b.txt", "cut.ppmo"]);

    #[cfg(unix)]
    {
        use std::io::Write;
        use std::process::Stdio;
        let mut child = Command::new(env!("CARGO_BIN_EXE_openpresser"))
            .args(["info".as_ref(), Path::new("/dev/stdin").as_os_str()])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(&archive).unwrap();
        assert!(child.wait().unwrap().success());
    }
}

/// A file this user may not write is not written, and is left as it was.
#[cfg(unix)]
#[test]
fn an_output_that_may_not_be_written_is_kept() {
    use std::os::unix::fs::PermissionsExt;

    let folder = folder("read-only");
    let (plain, kept) = (folder.join("a.txt"), folder.join("kept.ppmo"));
    std::fs::write(&plain, text()).unwrap();
    std::fs::write(&kept, b"I was here first").unwrap();
    std::fs::set_permissions(&kept, std::fs::Permissions::from_mode(0o444)).unwrap();
    if std::fs::OpenOptions::new().write(true).open(&kept).is_ok() {
        // Run by a user the mode does not hold back (root): nothing to see.
        return;
    }

    let done = run(&["compress".as_ref(), plain.as_ref(), kept.as_ref()]);
    assert!(!done.status.success());
    assert_eq!(std::fs::read(&kept).unwrap(), b"I was here first");
    assert_eq!(names(&folder), ["a.txt", "kept.ppmo"]);
}

/// The output is written into, not replaced: a file that only its owner
/// could read is not readable by everybody afterwards.
#[cfg(unix)]
#[test]
fn an_output_that_was_there_keeps_its_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let folder = folder("mode");
    let (plain, packed, secret) = (
        folder.join("a.txt"),
        folder.join("a.ppmo"),
        folder.join("secret.txt"),
    );
    std::fs::write(&plain, text()).unwrap();
    std::fs::write(&secret, b"old").unwrap();
    std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o600)).unwrap();

    assert!(run(&["compress".as_ref(), plain.as_ref(), packed.as_ref()])
        .status
        .success());
    assert!(
        run(&["decompress".as_ref(), packed.as_ref(), secret.as_ref()])
            .status
            .success()
    );
    assert!(std::fs::read(&secret).unwrap() == text());
    let mode = std::fs::metadata(&secret).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "mode is {mode:o}");
}

/// An output given as a link stays a link, and the file it leads to gets
/// the result.
#[cfg(unix)]
#[test]
fn an_output_that_is_a_link_is_written_through() {
    let folder = folder("link");
    let inner = folder.join("inner");
    std::fs::create_dir_all(&inner).unwrap();
    let (plain, packed) = (folder.join("a.txt"), folder.join("a.ppmo"));
    let (real, link, nowhere) = (
        inner.join("real.txt"),
        folder.join("link"),
        folder.join("nowhere"),
    );
    std::fs::write(&plain, text()).unwrap();
    std::fs::write(&real, b"old").unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    std::os::unix::fs::symlink(inner.join("made.txt"), &nowhere).unwrap();

    assert!(run(&["compress".as_ref(), plain.as_ref(), packed.as_ref()])
        .status
        .success());
    assert!(
        run(&["decompress".as_ref(), packed.as_ref(), link.as_ref()])
            .status
            .success()
    );
    assert!(std::fs::symlink_metadata(&link)
        .unwrap()
        .file_type()
        .is_symlink());
    assert!(std::fs::read(&real).unwrap() == text());

    // A damaged archive through a link to a file that is not there yet:
    // the file is not made.
    let bad = folder.join("bad.ppmo");
    let mut bytes = std::fs::read(&packed).unwrap();
    *bytes.last_mut().unwrap() ^= 0xFF;
    std::fs::write(&bad, &bytes).unwrap();
    assert!(
        !run(&["decompress".as_ref(), bad.as_ref(), nowhere.as_ref()])
            .status
            .success()
    );
    assert_eq!(names(&inner), ["real.txt"]);

    // A good one: the file is made.
    assert!(
        run(&["decompress".as_ref(), packed.as_ref(), nowhere.as_ref()])
            .status
            .success()
    );
    assert!(std::fs::symlink_metadata(&nowhere)
        .unwrap()
        .file_type()
        .is_symlink());
    assert!(std::fs::read(inner.join("made.txt")).unwrap() == text());

    assert_eq!(
        names(&folder),
        ["a.ppmo", "a.txt", "bad.ppmo", "inner", "link", "nowhere"]
    );
    assert_eq!(names(&inner), ["made.txt", "real.txt"]);

    // The input reached through a link to the output is the same file
    // too: refused, and the file is as it was.
    let again = folder.join("again");
    std::os::unix::fs::symlink(&real, &again).unwrap();
    for (input, output) in [(&again, &real), (&real, &again)] {
        let done = run(&["compress".as_ref(), input.as_ref(), output.as_ref()]);
        assert!(!done.status.success());
        assert!(String::from_utf8_lossy(&done.stderr).contains("are the same file"));
        assert!(std::fs::read(&real).unwrap() == text());
    }
}

/// Two names of one file (hard links) are the same file, by either name:
/// refused, and both names still hold what they held.
#[cfg(unix)]
#[test]
fn two_names_of_one_file_are_the_same_file() {
    let folder = folder("two-names");
    let (one, other) = (folder.join("one"), folder.join("other"));
    std::fs::write(&one, text()).unwrap();
    std::fs::hard_link(&one, &other).unwrap();

    for command in ["compress", "decompress"] {
        let done = run(&[command.as_ref(), one.as_ref(), other.as_ref()]);
        assert!(!done.status.success());
        assert!(String::from_utf8_lossy(&done.stderr).contains("are the same file"));
    }
    assert!(std::fs::read(&one).unwrap() == text());
    assert!(std::fs::read(&other).unwrap() == text());
    assert_eq!(names(&folder), ["one", "other"]);
}

/// An input that does not say how long it is: read whole, then compressed.
#[cfg(unix)]
#[test]
fn a_pipe_can_be_compressed() {
    use std::process::Stdio;

    let folder = folder("pipe");
    let (packed, back) = (folder.join("p.ppmo"), folder.join("p.txt"));
    let mut child = Command::new(env!("CARGO_BIN_EXE_openpresser"))
        .args([
            "compress".as_ref(),
            Path::new("/dev/stdin").as_os_str(),
            packed.as_os_str(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        child.stdin.take().unwrap().write_all(&text()).unwrap();
    }
    assert!(child.wait().unwrap().success());
    assert!(
        run(&["decompress".as_ref(), packed.as_ref(), back.as_ref()])
            .status
            .success()
    );
    assert!(std::fs::read(&back).unwrap() == text());

    // A device as the output is written to, and is still there afterwards.
    assert!(
        run(&["decompress".as_ref(), packed.as_ref(), "/dev/null".as_ref()])
            .status
            .success()
    );
    assert!(Path::new("/dev/null").exists());
}

/// Some files say they are empty and are not: those under `/proc` are made
/// as they are read. Such a file is compressed for what is in it.
#[cfg(target_os = "linux")]
#[test]
fn a_file_that_says_it_is_empty_is_read_all_the_same() {
    let folder = folder("proc");
    let (packed, back) = (folder.join("s.ppmo"), folder.join("s.txt"));
    let source = Path::new("/proc/self/status");
    assert_eq!(std::fs::metadata(source).unwrap().len(), 0);

    assert!(
        run(&["compress".as_ref(), source.as_ref(), packed.as_ref()])
            .status
            .success()
    );
    assert!(
        run(&["decompress".as_ref(), packed.as_ref(), back.as_ref()])
            .status
            .success()
    );
    let text = std::fs::read_to_string(&back).unwrap();
    assert!(text.contains("Name:\topenpresser"), "{text:?}");

    // The other way round: a file that says it holds more than it does.
    // Those under `/sys` say 4096 bytes whatever is in them.
    let source = Path::new("/sys/devices/system/cpu/online");
    if let Ok(real) = std::fs::read(source) {
        if (real.len() as u64) < std::fs::metadata(source).unwrap().len() {
            assert!(
                run(&["compress".as_ref(), source.as_ref(), packed.as_ref()])
                    .status
                    .success()
            );
            assert!(
                run(&["decompress".as_ref(), packed.as_ref(), back.as_ref()])
                    .status
                    .success()
            );
            assert_eq!(std::fs::read(&back).unwrap(), real);
        }
    }

    // And a file that really is empty gives an archive of nothing.
    let empty = folder.join("empty");
    std::fs::write(&empty, b"").unwrap();
    assert!(run(&["compress".as_ref(), empty.as_ref(), packed.as_ref()])
        .status
        .success());
    assert!(
        run(&["decompress".as_ref(), packed.as_ref(), back.as_ref()])
            .status
            .success()
    );
    assert_eq!(std::fs::metadata(&back).unwrap().len(), 0);
    assert_eq!(names(&folder), ["empty", "s.ppmo", "s.txt"]);
}

/// A full disk as the output: the command fails and says so. (`/dev/full`
/// takes no byte.) Nothing is left in the folder for temporary files.
#[cfg(target_os = "linux")]
#[test]
fn an_output_with_no_room_fails_and_says_so() {
    let folder = folder("full");
    let (plain, packed) = (folder.join("a.txt"), folder.join("a.ppmo"));
    std::fs::write(&plain, text()).unwrap();
    assert!(run(&["compress".as_ref(), plain.as_ref(), packed.as_ref()])
        .status
        .success());

    for arguments in [
        [
            "decompress".as_ref(),
            packed.as_os_str(),
            Path::new("/dev/full").as_os_str(),
        ],
        [
            "compress".as_ref(),
            plain.as_os_str(),
            Path::new("/dev/full").as_os_str(),
        ],
    ] {
        let done = run(&arguments);
        assert!(!done.status.success());
        assert!(String::from_utf8_lossy(&done.stderr).contains("/dev/full"));
    }
    assert_eq!(names(&folder), ["a.ppmo", "a.txt"]);
    // Nor in the system's folder for temporary files, where `compress`
    // makes its archive when the output is a device.
    let left: Vec<_> = std::fs::read_dir(std::env::temp_dir())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".openpresser-") && name.ends_with(".tmp"))
        .collect();
    assert!(left.is_empty(), "left behind: {left:?}");
}

/// `info` reads the header and the directory, and no block. An archive
/// that is cut short, or has more after its end, is still found out: a
/// file says how long it is, and a pipe is read to its end and counted.
#[cfg(unix)]
#[test]
fn info_on_a_pipe_sees_an_archive_that_is_cut_short() {
    use std::process::Stdio;

    let folder = folder("info-pipe");
    let (plain, packed) = (folder.join("a.txt"), folder.join("a.ppmo"));
    std::fs::write(&plain, text()).unwrap();
    assert!(run(&["compress".as_ref(), plain.as_ref(), packed.as_ref()])
        .status
        .success());
    let archive = std::fs::read(&packed).unwrap();

    let info_of = |bytes: &[u8]| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_openpresser"))
            .args(["info", "/dev/stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        {
            use std::io::Write;
            // The program may stop reading before all is sent.
            let _ = child.stdin.take().unwrap().write_all(bytes);
        }
        child.wait_with_output().unwrap()
    };

    let whole = info_of(&archive);
    assert!(
        whole.status.success(),
        "{}",
        String::from_utf8_lossy(&whole.stderr)
    );

    // Cut inside the blocks: the header and the directory are whole.
    let cut = info_of(&archive[..archive.len() - 5]);
    assert!(!cut.status.success());
    assert!(String::from_utf8_lossy(&cut.stderr).contains("not a valid PPMO archive"));

    let mut longer = archive.clone();
    longer.extend_from_slice(b"more");
    let more = info_of(&longer);
    assert!(!more.status.success());
    assert!(String::from_utf8_lossy(&more.stderr).contains("not a valid PPMO archive"));

    // The same three as files.
    let (short_file, long_file) = (folder.join("short.ppmo"), folder.join("long.ppmo"));
    std::fs::write(&short_file, &archive[..archive.len() - 5]).unwrap();
    std::fs::write(&long_file, &longer).unwrap();
    assert!(run(&["info".as_ref(), packed.as_ref()]).status.success());
    assert!(!run(&["info".as_ref(), short_file.as_ref()])
        .status
        .success());
    assert!(!run(&["info".as_ref(), long_file.as_ref()]).status.success());
}
