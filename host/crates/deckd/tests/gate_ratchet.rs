//! The macOS test inventory and docs are one fact written in two places.
//! The gate lists libtest entries (including ignored tests), independently
//! of execution results. It requires equality on darwin and for explicit
//! overrides; other native hosts report inventory without comparing platforms.
//!
//! This row keeps the script default, published total and per-crate sum in
//! step. It also exercises the gate's actual Bash comparator, so a stale
//! but internally consistent table cannot silently make excess tests pass.

use std::path::PathBuf;

/// The repository root: this crate lives at `<repo>/host/crates/deckd`.
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .expect("the crate sits three levels under the repository root")
}

fn read(relative: &str) -> String {
    let path = repo_root().join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The run of ASCII digits immediately after `marker`.
fn number_after(text: &str, what: &str, marker: &str) -> u32 {
    let at = text
        .find(marker)
        .unwrap_or_else(|| panic!("{what} no longer contains {marker:?}"));
    text[at + marker.len()..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .unwrap_or_else(|_| panic!("{what}: {marker:?} is not followed by a number"))
}

/// The run of ASCII digits immediately before `marker`.
fn number_before(text: &str, what: &str, marker: &str) -> u32 {
    let at = text
        .find(marker)
        .unwrap_or_else(|| panic!("{what} no longer contains {marker:?}"));
    let head = &text[..at];
    let start = head.len() - head.chars().rev().take_while(char::is_ascii_digit).count();
    head[start..]
        .parse()
        .unwrap_or_else(|_| panic!("{what}: {marker:?} is not preceded by a number"))
}

/// Exercise the real Bash comparator without compiling another host's crates.
#[cfg(unix)]
fn check_count_policy(script: &str) {
    let start = script
        .find("check_test_count() {\n")
        .expect("the ratchet comparator exists");
    let tail = &script[start..];
    let end = tail
        .find("\n}\n")
        .expect("the comparator has a closing brace")
        + 3;
    let program = format!("{}\ncheck_test_count \"$@\"\n", &tail[..end]);
    let darwin = "aarch64-apple-darwin";
    let linux = "x86_64-unknown-linux-gnu";
    let windows = "x86_64-pc-windows-msvc";
    for (total, host, override_flag, exit_code, message) in [
        ("10", darwin, "", 0, "10 =="),
        ("11", darwin, "", 1, "found more"),
        ("9", darwin, "", 1, "found fewer"),
        ("11", linux, "", 0, "cannot be compared"),
        ("9", linux, "", 0, "cannot be compared"),
        ("10", linux, "", 0, "cannot be compared"),
        ("11", windows, "", 0, "cannot be compared"),
        ("9", windows, "", 0, "cannot be compared"),
        ("11", linux, "x", 1, "found more"),
        ("9", linux, "x", 1, "found fewer"),
        ("10", linux, "x", 0, "10 =="),
        ("11", darwin, "x", 1, "found more"),
        ("9", darwin, "x", 1, "found fewer"),
    ] {
        let output = std::process::Command::new("bash")
            .args([
                "-c",
                &program,
                "ratchet-policy",
                total,
                "10",
                host,
                override_flag,
            ])
            .output()
            .expect("run the gate's Bash comparator");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(exit_code),
            "total={total} host={host} override={override_flag}: {stdout}{stderr}"
        );
        assert!(
            stdout.contains(message),
            "missing {message:?}: {stdout}{stderr}"
        );
        if message == "found more" {
            assert!(stdout.contains("raise min_tests to 11"), "{stdout}");
            assert!(stdout.contains("docs/host-service.md"), "{stdout}");
        }
        if message == "found fewer" {
            assert!(
                stdout.contains("tests were removed or cfg excluded tests"),
                "{stdout}"
            );
            assert!(
                stdout.contains("investigate before changing any counts"),
                "{stdout}"
            );
        }
        if override_flag == "x" {
            assert!(stdout.contains("override"), "{stdout}");
            assert!(!stdout.contains("cannot be compared"), "{stdout}");
        } else if host != darwin {
            assert!(stdout.contains("macOS baseline"), "{stdout}");
            assert!(stdout.contains("cannot be compared"), "{stdout}");
            assert!(
                stdout.contains(&format!("OWT_MIN_HOST_WS_TESTS={total}")),
                "{stdout}"
            );
            assert!(!stdout.contains("found fewer"), "{stdout}");
            assert!(!stdout.contains("found more"), "{stdout}");
            assert!(!stdout.contains("ok    test ratchet:"), "{stdout}");
            println!(
                "non-darwin/no override: host={host}, total={total}, expected=10, exit={}",
                output.status.code().unwrap_or(-1)
            );
        }
    }
}

#[test]
fn the_test_ratchet_and_the_published_counts_are_the_same_number() {
    let script = read("tools/host-test.sh");
    let ratchet = number_after(
        &script,
        "tools/host-test.sh",
        "min_tests=${OWT_MIN_HOST_WS_TESTS:-",
    );

    // Scope the search to the gate's own sentence: the file names `deckd` and
    // plenty of other numbers elsewhere.
    let docs = read("docs/host-service.md");
    let at = docs
        .find("the gate is `tools/host-test.sh`")
        .expect("docs/host-service.md still introduces the gate");
    let sentence = &docs[at..];
    let what = "docs/host-service.md";

    let published = number_before(sentence, what, " tests — ");
    assert_eq!(
        published, ratchet,
        "docs/host-service.md publishes {published} tests but the ratchet in \
         tools/host-test.sh is {ratchet}; raising one means raising the other"
    );

    // Every crate the gate counts is broken out in that sentence, and the
    // parts make the total.
    let crates = script
        .lines()
        .find_map(|l| l.strip_prefix("crates=(").and_then(|l| l.strip_suffix(')')))
        .expect("tools/host-test.sh still lists the crates it tests")
        .split_whitespace()
        .collect::<Vec<_>>();
    assert!(!crates.is_empty(), "tools/host-test.sh tests no crates");

    let per_crate: Vec<(&str, u32)> = crates
        .iter()
        .map(|c| (*c, number_after(sentence, what, &format!("`{c}` "))))
        .collect();
    let sum: u32 = per_crate.iter().map(|(_, n)| n).sum();
    assert_eq!(
        sum, published,
        "the published per-crate counts {per_crate:?} add up to {sum}, not the \
         {published} tests the same sentence claims"
    );

    #[cfg(unix)]
    check_count_policy(&script);
}
