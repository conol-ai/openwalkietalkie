//! Linux (X11): find, raise, click and type into an app's window with the
//! desktop's own tools, for the app whose only way in is its input box
//! (`super::raise::type_order`).
//!
//! deckd links no X library. It runs `xdotool` (windows, pointer, keys),
//! `xclip` when there is one (the order goes in as a paste, which is how
//! text in any script arrives whole; without it the order is typed key by
//! key) and `xdg-open` (a session's link). **Without `xdotool`, or with no
//! `DISPLAY`, nothing here is offered** ([`available`]): the session then
//! says it takes no orders and stays read-only, as before.
//!
//! An app is named by its window class, matched the way `xdotool search
//! --class` matches (a pattern, any case).
//!
//! **Not run on a Linux desktop by the people who wrote it** (2026-12-18):
//! built from the tools' documented behaviour and type-checked for the
//! target. A Wayland session reaches only the windows that run under
//! XWayland. `docs/host-service.md` §5.11 lists what a real machine has to
//! show.
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// How long one tool may take before it is killed.
pub const BUDGET: Duration = Duration::from_secs(3);
/// How long a paste is given to be read before the clipboard is put back.
const PASTE_SETTLE: Duration = Duration::from_millis(300);

/// `name` as a program on `PATH`.
fn tool(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// Whether this desktop can be driven at all: an X display and `xdotool`.
#[must_use]
pub fn available() -> bool {
    std::env::var_os("DISPLAY").is_some_and(|display| !display.is_empty())
        && tool("xdotool").is_some()
}

/// Run `name` with `args`, `input` on its standard input, and give back
/// what it printed when `capture` asks for it. Killed after [`BUDGET`].
///
/// `capture` is off for a tool that leaves a process behind (`xclip`
/// serving the clipboard): that process would hold the pipe open.
fn run(name: &str, args: &[&str], input: Option<&str>, capture: bool) -> Result<String, String> {
    let program = tool(name).ok_or_else(|| format!("{name} is not installed"))?;
    let mut child = Command::new(program)
        .args(args)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(if capture {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{name} did not start: {e}"))?;
    if let (Some(text), Some(mut stdin)) = (input, child.stdin.take()) {
        // Dropped at the end of this block: the tool reads to the end.
        let _ = stdin.write_all(text.as_bytes());
    }
    // Read while it runs: a tool with much to say (a full clipboard)
    // would otherwise wait on a full pipe until it was killed.
    let reader = child.stdout.take().map(|mut stdout| {
        std::thread::spawn(move || {
            let mut out = String::new();
            let _ = stdout.read_to_string(&mut out);
            out
        })
    });
    let deadline = Instant::now() + BUDGET;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{name} timed out"));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(15)),
            Err(e) => return Err(format!("{name}: {e}")),
        }
    };
    if !status.success() {
        return Err(format!("{name} {status}"));
    }
    Ok(reader
        .and_then(|reader| reader.join().ok())
        .unwrap_or_default())
}

/// The window ids in what `xdotool search` or `getactivewindow` printed.
fn ids(output: &str) -> Vec<String> {
    output
        .lines()
        .map(str::trim)
        .filter(|line| {
            !line.is_empty() && line.len() <= 20 && line.bytes().all(|b| b.is_ascii_digit())
        })
        .map(str::to_string)
        .collect()
}

/// A window's edges (left, top, right, bottom) in what `xdotool
/// getwindowgeometry --shell` printed (`X=`, `Y=`, `WIDTH=`, `HEIGHT=`).
fn edges(output: &str) -> Option<(i32, i32, i32, i32)> {
    let field = |name: &str| -> Option<i32> {
        output
            .lines()
            .find_map(|line| line.trim().strip_prefix(name)?.strip_prefix('='))
            .and_then(|value| value.trim().parse().ok())
    };
    let (x, y, width, height) = (field("X")?, field("Y")?, field("WIDTH")?, field("HEIGHT")?);
    (width > 0 && height > 0).then(|| (x, y, x.saturating_add(width), y.saturating_add(height)))
}

/// The visible windows whose class matches `class`, in the order the
/// window manager lists them.
#[must_use]
pub fn windows(class: &str) -> Vec<String> {
    run(
        "xdotool",
        &["search", "--onlyvisible", "--class", class],
        None,
        true,
    )
    .map(|out| ids(&out))
    .unwrap_or_default()
}

/// The window in front, when it is one of `class`'s.
#[must_use]
pub fn in_front(class: &str) -> Option<String> {
    let active = run("xdotool", &["getactivewindow"], None, true).ok()?;
    let active = ids(&active).pop()?;
    windows(class).contains(&active).then_some(active)
}

/// Bring a window of `class` forward.
pub fn raise(class: &str) -> Result<(), String> {
    if in_front(class).is_some() {
        return Ok(());
    }
    let window = windows(class)
        .pop()
        .ok_or_else(|| "no window of the app is shown".to_string())?;
    run(
        "xdotool",
        &["windowactivate", "--sync", &window],
        None,
        false,
    )
    .map(drop)
}

/// The edges of `window`.
#[must_use]
pub fn geometry(window: &str) -> Option<(i32, i32, i32, i32)> {
    run(
        "xdotool",
        &["getwindowgeometry", "--shell", window],
        None,
        true,
    )
    .ok()
    .and_then(|out| edges(&out))
}

/// Click at (`x`, `y`) and put the pointer back where it was.
pub fn click(x: i32, y: i32) -> Result<(), String> {
    let (x, y) = (x.max(0).to_string(), y.max(0).to_string());
    run(
        "xdotool",
        &["mousemove", &x, &y, "click", "1", "mousemove", "restore"],
        None,
        false,
    )
    .map(drop)
}

/// Put `line` into the window that has the keyboard, then press Enter.
///
/// With `xclip` the line is pasted: the clipboard's text is read, replaced
/// by the line, pasted with Ctrl+V and put back. Without it the line is
/// typed key by key, which a browser-built app can drop characters from.
/// Either way the line goes to the tool on its standard input, never as an
/// argument another user's `ps` could read.
pub fn type_line(line: &str) -> Result<(), String> {
    const CLIPBOARD: [&str; 2] = ["-selection", "clipboard"];
    if tool("xclip").is_some() {
        let before = run("xclip", &[CLIPBOARD[0], CLIPBOARD[1], "-o"], None, true).ok();
        run(
            "xclip",
            &[CLIPBOARD[0], CLIPBOARD[1], "-i"],
            Some(line),
            false,
        )?;
        let pasted = run(
            "xdotool",
            &["key", "--clearmodifiers", "ctrl+v"],
            None,
            false,
        );
        std::thread::sleep(PASTE_SETTLE);
        if let Some(before) = before {
            let _ = run(
                "xclip",
                &[CLIPBOARD[0], CLIPBOARD[1], "-i"],
                Some(&before),
                false,
            );
        }
        pasted?;
    } else {
        run(
            "xdotool",
            &["type", "--clearmodifiers", "--delay", "25", "--file", "-"],
            Some(line),
            false,
        )?;
    }
    std::thread::sleep(Duration::from_millis(120));
    run(
        "xdotool",
        &["key", "--clearmodifiers", "Return"],
        None,
        false,
    )
    .map(drop)
}

/// Hand `link` to the desktop's handler for its scheme. The caller has
/// checked the link.
pub fn open(link: &str) -> Result<(), String> {
    run("xdg-open", &[link], None, false).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the tools print is read for exactly what is needed, and
    /// anything else in it is passed over.
    #[test]
    fn window_ids_and_edges_are_read_from_what_xdotool_prints() {
        assert_eq!(
            ids("52428803\n 52428999 \n\n"),
            vec!["52428803", "52428999"]
        );
        assert!(ids("Defaulting to search window name\nno such window\n-1\n").is_empty());
        let shell = "WINDOW=52428803\nX=100\nY=64\nWIDTH=1400\nHEIGHT=900\nSCREEN=0\n";
        assert_eq!(edges(shell), Some((100, 64, 1500, 964)));
        assert_eq!(edges("X=1\nY=2\nWIDTH=0\nHEIGHT=10\n"), None);
        assert_eq!(edges("X=1\nY=2\nWIDTH=wide\nHEIGHT=10\n"), None);
        assert_eq!(edges("WINDOW=7\n"), None);
    }

    /// A tool that is not installed is said so, and nothing is run.
    #[test]
    fn a_missing_tool_is_reported_and_nothing_runs() {
        let why = run("deckd-no-such-tool", &[], None, true).unwrap_err();
        assert!(why.contains("not installed"), "{why}");
    }
}
