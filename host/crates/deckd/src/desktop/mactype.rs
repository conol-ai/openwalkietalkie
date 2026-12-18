//! macOS: a click and a line of text into the window in front, for the app
//! whose only way in is its own input box (`super::raise::type_order`).
//!
//! Everything here is posted through CoreGraphics' event tap, which macOS
//! takes only from a process with the Accessibility grant: the caller reads
//! the grant first (`super::keys::trusted`) and refuses by name without it.
//! Nothing here asks whose window is in front; the caller has.
//!
//! **Not run on a Mac by the people who wrote it** (2026-12-18): it is
//! built from the documented CoreGraphics calls and type-checked for the
//! target. `docs/host-service.md` §5.11 lists what a real machine has to
//! show.
use std::ffi::c_void;
use std::time::Duration;

/// `CGPoint`: a place on the screens, from the main one's top left.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CgPoint {
    pub x: f64,
    pub y: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct CgSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct CgRect {
    origin: CgPoint,
    size: CgSize,
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    static kCGWindowLayer: *const c_void;
    static kCGWindowBounds: *const c_void;
    fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> *const c_void;
    fn CGRectMakeWithDictionaryRepresentation(dict: *const c_void, rect: *mut CgRect) -> bool;
    fn CGEventSourceCreate(state: i32) -> *mut c_void;
    fn CGEventCreate(source: *mut c_void) -> *mut c_void;
    fn CGEventGetLocation(event: *mut c_void) -> CgPoint;
    fn CGEventCreateMouseEvent(
        source: *mut c_void,
        kind: u32,
        at: CgPoint,
        button: u32,
    ) -> *mut c_void;
    fn CGEventCreateKeyboardEvent(source: *mut c_void, key: u16, down: bool) -> *mut c_void;
    fn CGEventKeyboardSetUnicodeString(event: *mut c_void, len: usize, text: *const u16);
    fn CGEventSetFlags(event: *mut c_void, flags: u64);
    fn CGEventPost(tap: u32, event: *mut c_void);
    fn CGWarpMouseCursorPosition(at: CgPoint) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(cf: *const c_void);
    fn CFArrayGetCount(array: *const c_void) -> isize;
    fn CFArrayGetValueAtIndex(array: *const c_void, index: isize) -> *const c_void;
    fn CFDictionaryGetValue(dict: *const c_void, key: *const c_void) -> *const c_void;
    fn CFNumberGetValue(number: *const c_void, kind: isize, value: *mut c_void) -> u8;
}

const HID_SYSTEM_STATE: i32 = 1;
const HID_EVENT_TAP: u32 = 0;
/// `kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements`.
const ON_SCREEN_NO_DESKTOP: u32 = 1 | 16;
/// `kCFNumberSInt32Type`.
const NUMBER_I32: isize = 3;
const LEFT_DOWN: u32 = 1;
const LEFT_UP: u32 = 2;
const MOUSE_MOVED: u32 = 5;
/// The smallest window taken for an app's own: a tooltip or a popover is
/// not where its input box is.
const MIN_SIDE: f64 = 200.0;
/// The most UTF-16 units one key event carries
/// (`CGEventKeyboardSetUnicodeString` takes about twenty).
const UNITS_PER_EVENT: usize = 16;

/// The edges (left, top, right, bottom) of the window in front: the first
/// ordinary window (layer 0) in the system's front-to-back list. The
/// caller has checked that the app it wants is the active one, so that
/// window is the app's.
#[must_use]
pub fn front_window() -> Option<(i32, i32, i32, i32)> {
    // SAFETY: CoreGraphics hands back an array of dictionaries this owns
    // and releases; every value read from it is checked for null first,
    // and nothing borrowed from it outlives the release.
    unsafe {
        let windows = CGWindowListCopyWindowInfo(ON_SCREEN_NO_DESKTOP, 0);
        if windows.is_null() {
            return None;
        }
        let mut found = None;
        for index in 0..CFArrayGetCount(windows) {
            let window = CFArrayGetValueAtIndex(windows, index);
            if window.is_null() {
                continue;
            }
            let layer = CFDictionaryGetValue(window, kCGWindowLayer);
            let mut level: i32 = -1;
            if layer.is_null()
                || CFNumberGetValue(layer, NUMBER_I32, std::ptr::addr_of_mut!(level).cast()) == 0
                || level != 0
            {
                continue;
            }
            let bounds = CFDictionaryGetValue(window, kCGWindowBounds);
            let mut rect = CgRect::default();
            if bounds.is_null()
                || !CGRectMakeWithDictionaryRepresentation(bounds, std::ptr::addr_of_mut!(rect))
            {
                continue;
            }
            if rect.size.width < MIN_SIDE || rect.size.height < MIN_SIDE {
                continue;
            }
            found = Some(edges(
                rect.origin.x,
                rect.origin.y,
                rect.size.width,
                rect.size.height,
            ));
            break;
        }
        CFRelease(windows);
        found
    }
}

/// A window's origin and size as whole-pixel edges.
#[allow(clippy::cast_possible_truncation)]
fn edges(x: f64, y: f64, width: f64, height: f64) -> (i32, i32, i32, i32) {
    (
        x.round() as i32,
        y.round() as i32,
        (x + width).round() as i32,
        (y + height).round() as i32,
    )
}

/// Click at (`x`, `y`) and put the pointer back where it was.
pub fn click(x: i32, y: i32) -> Result<(), String> {
    let at = CgPoint {
        x: f64::from(x),
        y: f64::from(y),
    };
    // SAFETY: plain CoreGraphics calls; every event created here is
    // released here, and a null one is reported, never posted.
    unsafe {
        let here = CGEventCreate(std::ptr::null_mut());
        let was = if here.is_null() {
            None
        } else {
            let was = CGEventGetLocation(here);
            CFRelease(here);
            Some(was)
        };
        let source = CGEventSourceCreate(HID_SYSTEM_STATE);
        let mut result = Ok(());
        for kind in [MOUSE_MOVED, LEFT_DOWN, LEFT_UP] {
            let event = CGEventCreateMouseEvent(source, kind, at, 0);
            if event.is_null() {
                result = Err("the system made no mouse event".to_string());
                break;
            }
            CGEventSetFlags(event, 0);
            CGEventPost(HID_EVENT_TAP, event);
            CFRelease(event);
            std::thread::sleep(Duration::from_millis(40));
        }
        if !source.is_null() {
            CFRelease(source);
        }
        if let Some(was) = was {
            CGWarpMouseCursorPosition(was);
        }
        result
    }
}

/// `line` cut into pieces one key event can carry, never between the two
/// halves of a character outside the basic plane.
fn pieces(line: &str) -> Vec<Vec<u16>> {
    let mut pieces = Vec::new();
    let mut piece: Vec<u16> = Vec::new();
    let mut units = [0u16; 2];
    for c in line.chars() {
        let encoded = c.encode_utf16(&mut units);
        if piece.len() + encoded.len() > UNITS_PER_EVENT {
            pieces.push(std::mem::take(&mut piece));
        }
        piece.extend_from_slice(encoded);
    }
    if !piece.is_empty() {
        pieces.push(piece);
    }
    pieces
}

/// Type `line` as key events that carry the characters themselves, so the
/// text arrives whatever keyboard layout or input method is active. Enter
/// is the caller's to press.
pub fn type_line(line: &str) -> Result<(), String> {
    // SAFETY: plain CoreGraphics calls; each event is released after it is
    // posted, a null one is reported, and the text a key event is given is
    // copied by the call that takes it.
    unsafe {
        let source = CGEventSourceCreate(HID_SYSTEM_STATE);
        let mut result = Ok(());
        'typing: for piece in pieces(line) {
            for down in [true, false] {
                let event = CGEventCreateKeyboardEvent(source, 0, down);
                if event.is_null() {
                    result = Err("the system made no key event".to_string());
                    break 'typing;
                }
                // No modifier a hand is holding may turn the text into a
                // shortcut.
                CGEventSetFlags(event, 0);
                CGEventKeyboardSetUnicodeString(event, piece.len(), piece.as_ptr());
                CGEventPost(HID_EVENT_TAP, event);
                CFRelease(event);
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        if !source.is_null() {
            CFRelease(source);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A long line is typed in pieces a key event can carry, with every
    /// character whole and none lost.
    #[test]
    fn a_line_is_cut_into_pieces_without_splitting_a_character() {
        let line = "run the tests, 然后告诉我结果 😀😀😀😀😀😀😀😀😀 done";
        let cut = pieces(line);
        assert!(cut.len() > 1);
        assert!(cut
            .iter()
            .all(|p| !p.is_empty() && p.len() <= UNITS_PER_EVENT));
        let whole: Vec<u16> = cut.concat();
        assert_eq!(String::from_utf16(&whole).unwrap(), line);
        for piece in &cut {
            assert!(String::from_utf16(piece).is_ok(), "a split character");
        }
        assert!(pieces("").is_empty());
        assert_eq!(edges(10.4, 20.6, 100.0, 50.0), (10, 21, 110, 71));
    }
}
