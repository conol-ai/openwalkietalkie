//! The hand-off itself (`deck_model::handoff`): bring a session's own app
//! forward, and never launch one.
//!
//! The order is the whole of the policy. The app must be running
//! (`NSRunningApplication`); then LaunchServices raises it (`/usr/bin/open
//! -b <id>`, openmicrokbd's "Return to task" path, the one a background
//! process is most likely to be allowed); only if that fails is AppKit
//! asked directly (`activateWithOptions`). `open -b` would launch an app
//! that is not running, and the running check a moment before it is what
//! keeps that window to milliseconds.
//!
//! No Apple Event, no Automation grant, no window or tab finer than the app.
//! macOS 14 made activation cooperative, and whether either path is honoured
//! from the daemon's launch agent has not been measured here (no test may
//! raise an app on this Mac): it is the owner's check on the installed
//! build. [`Raiser`] makes the order a one-line swap if `activateWithOptions`
//! has to go first.
use std::sync::Arc;
use std::time::Duration;

/// How long `/usr/bin/open` may take before it is killed and AppKit asked
/// instead.
pub const RAISE_BUDGET: Duration = Duration::from_secs(3);

/// What brings an app forward. The daemon's is [`MacRaiser`]; every test
/// uses `super::fakes::FakeRaiser`, because a real one would raise an app
/// on the machine the tests run on.
pub trait Raiser: Send + Sync + std::fmt::Debug {
    /// Whether an instance of `app`, a bundle identifier, is running.
    fn running(&self, app: &str) -> bool;
    /// Bring a running `app` forward, or say why not.
    fn raise(&self, app: &str) -> Result<(), String>;
    /// Hand `link`, a session's own link ([`valid_link`]), to the system's
    /// handler for its scheme, which opens that session in its app. A
    /// platform with no handler to ask says so.
    fn open(&self, link: &str) -> Result<(), String> {
        let _ = link;
        Err("no link handler on this platform".into())
    }
    /// Whether this raiser can type into an app at all ([`Raiser::type_into`]).
    fn types(&self) -> bool {
        false
    }
    /// Whether an order can be typed right now, or the `order.failed` word
    /// for why not. Asked before the app is brought forward: an order that
    /// cannot be typed must not take the foreground first.
    fn type_ready(&self) -> Result<(), &'static str> {
        Ok(())
    }
    /// Type `line` into `app`'s window and send it, for an app whose only
    /// way in is its own input box. Only while a window of `app` is the one
    /// in front: text typed anywhere else is text in the wrong place.
    fn type_into(&self, app: &str, line: &str) -> Result<(), String> {
        let _ = (app, line);
        Err("typing into an app is not supported on this platform".into())
    }
    /// For the log.
    fn name(&self) -> &'static str;
}

/// What a hand-off came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Raised,
    /// The session named no app the daemon may raise, so nothing was
    /// asked of macOS: the core's own answer (`Core::hand_off`), never the
    /// worker's.
    NoApp,
    /// Not running, so nothing was launched.
    NotRunning,
    /// macOS would not bring it forward, and why.
    Refused(String),
}

impl Outcome {
    /// The word the log line carries.
    #[must_use]
    pub fn word(&self) -> &'static str {
        match self {
            Outcome::Raised => "raised",
            Outcome::NoApp => "no_app",
            Outcome::NotRunning => "not_running",
            Outcome::Refused(_) => "refused",
        }
    }

    /// What the deck is shown for a hand-off that did not happen; `None`
    /// for one that did.
    #[must_use]
    pub fn failure(&self) -> Option<deck_model::HandoffFailure> {
        match self {
            Outcome::Raised => None,
            Outcome::NoApp => Some(deck_model::HandoffFailure::NoApp),
            Outcome::NotRunning => Some(deck_model::HandoffFailure::NotRunning),
            Outcome::Refused(_) => Some(deck_model::HandoffFailure::Refused),
        }
    }
}

/// Raise `app` if it is running. Never launches it: `raise` is not called
/// at all for an app that is not.
#[must_use]
pub fn hand_off(raiser: &dyn Raiser, app: &str) -> Outcome {
    if !raiser.running(app) {
        return Outcome::NotRunning;
    }
    match raiser.raise(app) {
        Ok(()) => Outcome::Raised,
        Err(why) => Outcome::Refused(why),
    }
}

/// The scheme and path of a WorkBuddy session's link: WorkBuddy's own task
/// notifications open `workbuddy://chat/<session id>`, with the session id
/// its hooks report.
pub const WORKBUDDY_LINK: &str = "workbuddy://chat/";

/// The link that opens WorkBuddy session `id` in WorkBuddy, for an id that
/// is a plain token: 1 to 128 ASCII letters, digits, `-` and `_`. The id is
/// a hook payload's, and the link becomes an argument of another program.
#[must_use]
pub fn workbuddy_link(id: &str) -> Option<String> {
    let plain = (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    plain.then(|| format!("{WORKBUDDY_LINK}{id}"))
}

/// Whether `link` is one [`workbuddy_link`] builds: the only kind a raiser
/// may hand to the system.
#[must_use]
pub fn valid_link(link: &str) -> bool {
    link.strip_prefix(WORKBUDDY_LINK)
        .and_then(workbuddy_link)
        .is_some_and(|built| built == link)
}

/// [`hand_off`] for a session that has a link of its own: the link opens
/// that very session, and the app is still only ever *raised*. The app must
/// be running first, as for any hand-off: nothing is launched, and an app
/// started by its link comes up on an empty page instead of the session.
/// When the link cannot be handed over, the app is brought forward as it is.
#[must_use]
pub fn hand_off_to(raiser: &dyn Raiser, app: &str, link: Option<&str>) -> Outcome {
    let Some(link) = link.filter(|link| valid_link(link)) else {
        return hand_off(raiser, app);
    };
    if !raiser.running(app) {
        return Outcome::NotRunning;
    }
    match raiser.open(link) {
        Ok(()) => {
            // The app answers its own link by coming forward; asking as
            // well costs nothing when it already has, and its refusal does
            // not undo a link that was delivered.
            if let Err(why) = raiser.raise(app) {
                tracing::debug!(
                    app,
                    why,
                    "the session link was opened; the raise after it was refused"
                );
            }
            Outcome::Raised
        }
        Err(why) => {
            tracing::debug!(
                app,
                why,
                "the session link was not opened; raising the app instead"
            );
            hand_off(raiser, app)
        }
    }
}

/// How long an app is given, once it is in front, to show the session its
/// link named and put the keyboard in its input box.
pub const TYPE_SETTLE: Duration = Duration::from_millis(1200);
/// The longest order that is typed. A dictated order is a sentence or two;
/// anything longer is cut rather than typed for seconds on end.
pub const TYPE_MAX: usize = 2000;

/// An order as the one line that is typed: control characters (a line
/// break among them, which would send half the order) become spaces, runs
/// of white space one space, cut to [`TYPE_MAX`] bytes.
#[must_use]
pub fn order_line(text: &str) -> String {
    let flat: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    deck_model::sanitize::cut(&deck_model::sanitize::collapse(&flat), TYPE_MAX)
}

/// Deliver an order to an app that takes one only through its own window:
/// bring it forward on the session (`hand_off_to`), give it [`TYPE_SETTLE`]
/// (`settle`) to get there, then click its input box, type the order and
/// press Enter. Nothing is
/// typed unless the app is running, came forward, and is still the window
/// in front when the typing starts.
///
/// This takes the keyboard and the foreground for a moment, and it cannot
/// see whether the app put the text where it was meant to go: it is the
/// route of last resort, for an app with no other way in.
pub fn type_order(
    raiser: &dyn Raiser,
    app: &str,
    link: Option<&str>,
    text: &str,
    settle: Duration,
) -> Result<(), super::DesktopError> {
    use super::DesktopError::Typing;
    if !raiser.types() {
        return Err(Typing("no_route"));
    }
    let line = order_line(text);
    if line.is_empty() {
        return Err(Typing("empty"));
    }
    raiser.type_ready().map_err(Typing)?;
    match hand_off_to(raiser, app, link) {
        Outcome::Raised => {}
        Outcome::NotRunning => return Err(Typing("app_not_running")),
        Outcome::NoApp | Outcome::Refused(_) => return Err(Typing("raise_refused")),
    }
    std::thread::sleep(settle);
    raiser.type_into(app, &line).map_err(|why| {
        tracing::debug!(app, why, "an order was not typed");
        if why == NO_ACCESS {
            Typing(NO_ACCESS)
        } else {
            Typing("raise_refused")
        }
    })
}

/// The `order.failed` word for an order macOS would not let this process
/// type: the Accessibility grant is missing (System Settings > Privacy &
/// Security > Accessibility).
pub const NO_ACCESS: &str = "accessibility_denied";

/// How far above a chat window's bottom edge its input box is clicked.
pub const COMPOSER_FROM_BOTTOM: i32 = 100;

/// Where the input box of a chat app's window is, given the window's edges,
/// for a click that puts the keyboard in it: a little above the bottom
/// edge, left of the middle.
///
/// Measured on WorkBuddy 5.13.1 for Windows, whose box sits 35 to 165 px
/// above the bottom of the conversation pane at 100% scale and spans most
/// of that pane. 45% across stays inside it with the task list shown or
/// hidden and with the results panel open on the right, which the middle
/// does not. A window too short to have a box that far up is clicked a
/// sixth of its height from the bottom instead. The same app is the same
/// page on macOS and Linux, where this is the place clicked too, unmeasured.
#[must_use]
pub fn composer_at(left: i32, top: i32, right: i32, bottom: i32) -> (i32, i32) {
    let width = right.saturating_sub(left).max(0);
    let height = bottom.saturating_sub(top).max(0);
    let up = COMPOSER_FROM_BOTTOM.min(height / 6);
    (left + width * 45 / 100, bottom - up)
}

/// Whether this platform's desktop can type an order into an app at all:
/// always on Windows and macOS (where a missing Accessibility grant is a
/// refusal with its own word, at the time), on Linux only with an X
/// display and `xdotool`, and nowhere else.
#[must_use]
pub fn can_type() -> bool {
    #[cfg(any(windows, target_os = "macos"))]
    {
        true
    }
    #[cfg(target_os = "linux")]
    {
        super::xdo::available()
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        false
    }
}

/// The window class a Linux app id stands for: the id without its
/// `.desktop` (`WorkBuddy.desktop` is every window whose class has
/// `workbuddy` in it), and only a plain word, since it becomes an argument
/// and a pattern of another program.
#[cfg(any(target_os = "linux", test))]
fn window_class(app: &str) -> Option<String> {
    let class = app
        .strip_suffix(".desktop")
        .unwrap_or(app)
        .to_ascii_lowercase();
    let plain = (1..=64).contains(&class.len())
        && class
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && class
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    plain.then_some(class)
}

/// LaunchServices first, then AppKit.
#[cfg(target_os = "macos")]
#[derive(Debug, Default)]
pub struct MacRaiser;

#[cfg(target_os = "macos")]
impl MacRaiser {
    /// `f` over the running instances of `app`, inside an autorelease pool:
    /// the daemon's threads have none of their own.
    fn instances<T>(
        app: &str,
        f: impl Fn(&[objc2::rc::Retained<objc2_app_kit::NSRunningApplication>]) -> T,
    ) -> T {
        use objc2_app_kit::NSRunningApplication;
        use objc2_foundation::NSString;
        objc2::rc::autoreleasepool(|_| {
            let live: Vec<_> = NSRunningApplication::runningApplicationsWithBundleIdentifier(
                &NSString::from_str(app),
            )
            .iter()
            .filter(|instance| !instance.isTerminated())
            .collect();
            f(&live)
        })
    }
}

#[cfg(target_os = "macos")]
impl Raiser for MacRaiser {
    fn running(&self, app: &str) -> bool {
        Self::instances(app, |live| !live.is_empty())
    }

    fn raise(&self, app: &str) -> Result<(), String> {
        use objc2_app_kit::NSApplicationActivationOptions;
        if Self::instances(app, |live| live.iter().any(|i| i.isActive())) {
            return Ok(());
        }
        match open_b(app) {
            Ok(()) => return Ok(()),
            Err(why) => tracing::debug!(app, why, "open -b did not raise it; asking AppKit"),
        }
        let activated = Self::instances(app, |live| {
            live.first().is_some_and(|instance| {
                if instance.isHidden() {
                    let _ = instance.unhide();
                }
                instance.activateWithOptions(NSApplicationActivationOptions::ActivateAllWindows)
            })
        });
        if activated {
            Ok(())
        } else {
            Err("refused".into())
        }
    }

    fn open(&self, link: &str) -> Result<(), String> {
        if !valid_link(link) {
            return Err("not a session link".into());
        }
        run_open(&[link])
    }

    fn types(&self) -> bool {
        true
    }

    /// macOS takes posted clicks and keys only from a process with the
    /// Accessibility grant.
    fn type_ready(&self) -> Result<(), &'static str> {
        if super::keys::trusted(false) == Some(true) {
            Ok(())
        } else {
            Err(NO_ACCESS)
        }
    }

    /// Only while `app` is the active one: click its input box, type the
    /// line as characters and press Return.
    fn type_into(&self, app: &str, line: &str) -> Result<(), String> {
        let active = || Self::instances(app, |live| live.iter().any(|i| i.isActive()));
        if super::keys::trusted(false) != Some(true) {
            return Err(NO_ACCESS.into());
        }
        if !active() {
            return Err("another app is in front".into());
        }
        let (left, top, right, bottom) = super::mactype::front_window()
            .ok_or_else(|| "no window of the app is shown".to_string())?;
        let (x, y) = composer_at(left, top, right, bottom);
        super::mactype::click(x, y)?;
        std::thread::sleep(Duration::from_millis(200));
        if !active() {
            return Err("another app took the front".into());
        }
        super::mactype::type_line(line)?;
        std::thread::sleep(Duration::from_millis(120));
        super::keys::press("enter").map_err(|e| e.to_string())
    }

    fn name(&self) -> &'static str {
        "launchservices"
    }
}

/// `/usr/bin/open -b <app>`, with nothing on its standard streams, killed
/// after [`RAISE_BUDGET`]. `app` is checked again here, where it becomes an
/// argument of another program.
#[cfg(target_os = "macos")]
fn open_b(app: &str) -> Result<(), String> {
    if !crate::hook::app::valid_bundle_id(app) {
        return Err("not a bundle identifier".into());
    }
    run_open(&["-b", app])
}

/// `/usr/bin/open <args>`, with nothing on its standard streams, killed
/// after [`RAISE_BUDGET`]. Every caller has checked what it passes.
#[cfg(target_os = "macos")]
fn run_open(args: &[&str]) -> Result<(), String> {
    use std::process::{Command, Stdio};
    let mut child = Command::new("/usr/bin/open")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("open did not start: {e}"))?;
    let deadline = std::time::Instant::now() + RAISE_BUDGET;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => return Err(format!("open {status}")),
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("open timed out".into());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(format!("open: {e}")),
        }
    }
}

/// Windows: the app is a program's executable name, and its front-most
/// window is brought forward (`crate::winwin`). Never launches anything.
#[cfg(windows)]
#[derive(Debug, Default)]
pub struct WinRaiser;

#[cfg(windows)]
impl Raiser for WinRaiser {
    fn running(&self, app: &str) -> bool {
        crate::winwin::running(app)
    }

    fn types(&self) -> bool {
        true
    }

    fn type_into(&self, app: &str, line: &str) -> Result<(), String> {
        if !crate::winwin::in_front(app) {
            return Err("another window is in front".into());
        }
        // Being in front is not having the keyboard in the input box: a
        // WorkBuddy opened on a session by its link leaves the focus on the
        // page, and the first order typed this way went nowhere. So the box
        // is clicked first.
        crate::winwin::click_composer()?;
        std::thread::sleep(Duration::from_millis(200));
        if !crate::winwin::in_front(app) {
            return Err("another window took the front".into());
        }
        crate::winwin::type_line(line)
    }

    fn raise(&self, app: &str) -> Result<(), String> {
        crate::winwin::raise(app)
    }

    /// Through the shell's own protocol handler (`url.dll`), with no
    /// console window and no command interpreter between: the link is the
    /// one argument, and it is a checked one.
    fn open(&self, link: &str) -> Result<(), String> {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        if !valid_link(link) {
            return Err("not a session link".into());
        }
        let status = Command::new("rundll32.exe")
            .args(["url.dll,FileProtocolHandler", link])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .map_err(|e| format!("the link handler did not start: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("the link handler {status}"))
        }
    }

    fn name(&self) -> &'static str {
        "windows"
    }
}

/// Linux (X11): the app is a desktop entry id, its windows are the ones
/// whose class matches it ([`window_class`]), and everything is done with
/// the desktop's own tools (`super::xdo`). Without them nothing is running
/// as far as this can tell, and nothing is typed. Never launches anything.
#[cfg(target_os = "linux")]
#[derive(Debug, Default)]
pub struct LinuxRaiser;

#[cfg(target_os = "linux")]
impl Raiser for LinuxRaiser {
    fn running(&self, app: &str) -> bool {
        super::xdo::available()
            && window_class(app).is_some_and(|class| !super::xdo::windows(&class).is_empty())
    }

    fn raise(&self, app: &str) -> Result<(), String> {
        let class = window_class(app).ok_or_else(|| "not an app id".to_string())?;
        super::xdo::raise(&class)
    }

    fn open(&self, link: &str) -> Result<(), String> {
        if !valid_link(link) {
            return Err("not a session link".into());
        }
        super::xdo::open(link)
    }

    fn types(&self) -> bool {
        super::xdo::available()
    }

    /// Only while a window of `app` is the active one: click its input
    /// box, put the line in and press Return.
    fn type_into(&self, app: &str, line: &str) -> Result<(), String> {
        let class = window_class(app).ok_or_else(|| "not an app id".to_string())?;
        let window =
            super::xdo::in_front(&class).ok_or_else(|| "another window is in front".to_string())?;
        let (left, top, right, bottom) = super::xdo::geometry(&window)
            .ok_or_else(|| "the window has no place on the screen".to_string())?;
        let (x, y) = composer_at(left, top, right, bottom);
        super::xdo::click(x, y)?;
        std::thread::sleep(Duration::from_millis(200));
        if super::xdo::in_front(&class).is_none() {
            return Err("another window took the front".into());
        }
        super::xdo::type_line(line)
    }

    fn name(&self) -> &'static str {
        "x11"
    }
}

/// No app is ever raised where there is no desktop to raise it on.
#[derive(Debug, Default)]
pub struct NoRaiser;

impl Raiser for NoRaiser {
    fn running(&self, _app: &str) -> bool {
        false
    }

    fn raise(&self, _app: &str) -> Result<(), String> {
        Err("no desktop on this platform".into())
    }

    fn name(&self) -> &'static str {
        "none"
    }
}

/// The daemon's raiser on this platform.
#[must_use]
pub fn default_raiser() -> Arc<dyn Raiser> {
    #[cfg(target_os = "macos")]
    {
        Arc::new(MacRaiser)
    }
    #[cfg(windows)]
    {
        Arc::new(WinRaiser)
    }
    #[cfg(target_os = "linux")]
    {
        Arc::new(LinuxRaiser)
    }
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    {
        Arc::new(NoRaiser)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::fakes::FakeRaiser;

    #[test]
    fn a_hand_off_never_launches_an_app_that_is_not_running() {
        let fake = FakeRaiser::new();
        assert_eq!(hand_off(&fake, "dev.zed.Zed"), Outcome::NotRunning);
        assert!(fake.raised().is_empty(), "raise was never asked");
        assert_eq!(Outcome::NotRunning.word(), "not_running");
    }

    #[test]
    fn a_running_app_is_raised_once() {
        let fake = FakeRaiser::new().with_running("dev.zed.Zed");
        assert_eq!(hand_off(&fake, "dev.zed.Zed"), Outcome::Raised);
        assert_eq!(fake.raised(), vec!["dev.zed.Zed".to_string()]);
        assert_eq!(Outcome::Raised.word(), "raised");
    }

    #[test]
    fn a_refusal_is_reported_by_word() {
        let fake = FakeRaiser::new()
            .with_running("com.mitchellh.ghostty")
            .refusing("refused");
        let outcome = hand_off(&fake, "com.mitchellh.ghostty");
        assert_eq!(outcome, Outcome::Refused("refused".into()));
        assert_eq!(outcome.word(), "refused");
        assert_eq!(fake.raised(), vec!["com.mitchellh.ghostty".to_string()]);
    }

    /// Every outcome but a raise is a failure the deck is shown.
    #[test]
    fn only_a_raise_is_not_a_failure() {
        use deck_model::HandoffFailure;
        assert_eq!(Outcome::Raised.failure(), None);
        assert_eq!(Outcome::NoApp.failure(), Some(HandoffFailure::NoApp));
        assert_eq!(
            Outcome::NotRunning.failure(),
            Some(HandoffFailure::NotRunning)
        );
        assert_eq!(
            Outcome::Refused("refused".into()).failure(),
            Some(HandoffFailure::Refused)
        );
        assert_eq!(Outcome::NoApp.word(), "no_app");
    }

    /// Off macOS nothing is ever running, so nothing is ever raised.
    /// The click that puts the keyboard in a chat window's input box is in
    /// the same place of the window on every platform, and a Linux app id
    /// names a window class only when it is a plain word.
    #[test]
    fn the_input_box_and_the_window_class_are_found_the_same_way_everywhere() {
        // The Windows measurement (`crate::winwin`): 980 by 1150 at (940, 0).
        assert_eq!(composer_at(940, 0, 1920, 1150), (1381, 1050));
        // A macOS window below the menu bar, a short one, and one with no size.
        assert_eq!(composer_at(0, 25, 1440, 900), (648, 800));
        assert_eq!(composer_at(100, 100, 500, 400), (280, 350));
        assert_eq!(composer_at(10, 10, 10, 10), (10, 10));
        assert_eq!(composer_at(-1200, 300, -200, 1000), (-750, 900));
        assert_eq!(
            window_class("WorkBuddy.desktop").as_deref(),
            Some("workbuddy")
        );
        assert_eq!(window_class("code").as_deref(), Some("code"));
        for odd in ["", ".desktop", "--sync", "a b", "work.buddy", "x|y", "w*"] {
            assert_eq!(window_class(odd), None, "{odd:?}");
        }
        if cfg!(any(windows, target_os = "macos")) {
            assert!(can_type());
        }
        assert_eq!(NO_ACCESS, "accessibility_denied");
    }

    #[test]
    fn no_raiser_raises_nothing() {
        assert_eq!(hand_off(&NoRaiser, "dev.zed.Zed"), Outcome::NotRunning);
        assert!(NoRaiser.raise("dev.zed.Zed").is_err());
    }
}
