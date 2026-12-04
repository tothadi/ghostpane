//! What the page is told about the machine: the screen it is on and the user's languages. Taken from the
//! real system, so GhostPane reports what Chrome on the same machine would.

/// Screen geometry in CSS pixels (top-left origin), like `window.screen`.
#[derive(Clone, Copy, Debug)]
pub struct Display {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    /// Area without the menu bar and the Dock (`screen.availWidth/availHeight`).
    pub avail_x: i32,
    pub avail_y: i32,
    pub avail_width: i32,
    pub avail_height: i32,
    pub scale: f32,
}

impl Display {
    /// Fallback when the system can't be asked: a 14-inch MacBook Pro at its default resolution.
    #[cfg(target_os = "macos")]
    const FALLBACK: Display = Display {
        x: 0,
        y: 0,
        width: 1512,
        height: 982,
        avail_x: 0,
        avail_y: 33,
        avail_width: 1512,
        avail_height: 949,
        scale: 2.0,
    };

    /// Fallback elsewhere (e.g. a Linux server without a display): the most common desktop screen.
    #[cfg(not(target_os = "macos"))]
    const FALLBACK: Display = Display {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        avail_x: 0,
        avail_y: 0,
        avail_width: 1920,
        avail_height: 1080,
        scale: 1.0,
    };

    /// The main screen. Must be called on the main thread.
    pub fn main() -> Display {
        #[cfg(target_os = "macos")]
        if let Some(d) = mac::main_display() {
            return d;
        }
        Self::FALLBACK
    }
}

/// Height of Chrome's tab strip plus toolbar on macOS (Chrome 158: outerHeight 880, innerHeight 793).
pub const CHROME_TOOLBAR_HEIGHT: i32 = 87;

/// Where a Chrome window holding a viewport of the given size would sit: centred horizontally, near the
/// top of the usable area. Returns the window rectangle (x, y, width, height) in CSS pixels.
pub fn window_rect(display: &Display, width: i32, height: i32) -> (i32, i32, i32, i32) {
    let outer_height = height + CHROME_TOOLBAR_HEIGHT;
    let x = display.avail_x + ((display.avail_width - width) / 2).max(0);
    let y = display.avail_y + ((display.avail_height - outer_height) / 4).max(0);
    (x, y, width, outer_height)
}

/// The user's preferred languages as BCP 47 tags, most preferred first (e.g. `["hu-HU", "en-US"]`).
pub fn preferred_languages() -> Vec<String> {
    #[cfg(target_os = "macos")]
    {
        let langs = mac::preferred_languages();
        if !langs.is_empty() {
            return langs;
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let langs = posix_languages(
            std::env::var("LANGUAGE").ok().as_deref(),
            std::env::var("LC_ALL").or_else(|_| std::env::var("LANG")).ok().as_deref(),
        );
        if !langs.is_empty() {
            return langs;
        }
    }
    vec!["en-US".to_string()]
}

/// Languages from POSIX locale variables: `LANGUAGE` (`hu:en_US`) first, else `LANG` (`hu_HU.UTF-8`).
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn posix_languages(language: Option<&str>, lang: Option<&str>) -> Vec<String> {
    let to_tag = |s: &str| {
        let s = s.split(['.', '@']).next().unwrap_or("");
        (!s.is_empty() && s != "C" && s != "POSIX").then(|| s.replace('_', "-"))
    };
    let from_language: Vec<String> = language.unwrap_or("").split(':').filter_map(to_tag).collect();
    if !from_language.is_empty() {
        return from_language;
    }
    lang.and_then(to_tag).into_iter().collect()
}

/// Chrome's Accept-Language list for the given preferences: each tag followed by its base language,
/// without duplicates (`hu-HU, en-US` gives `hu-HU,hu,en-US,en`).
pub fn accept_language_list(langs: &[String]) -> String {
    let mut out: Vec<String> = Vec::new();
    for tag in langs {
        for candidate in [tag.as_str(), tag.split('-').next().unwrap_or(tag)] {
            if !out.iter().any(|l| l.eq_ignore_ascii_case(candidate)) {
                out.push(candidate.to_string());
            }
        }
    }
    out.join(",")
}

#[cfg(target_os = "macos")]
mod mac {
    use super::Display;
    use objc2_app_kit::NSScreen;
    use objc2_foundation::{MainThreadMarker, NSLocale};

    pub fn main_display() -> Option<Display> {
        let mtm = MainThreadMarker::new()?;
        let screens = NSScreen::screens(mtm);
        // Cocoa's global coordinates start at the bottom-left corner of the first screen.
        let primary_height = screens.get(0)?.frame().size.height;
        let screen = NSScreen::mainScreen(mtm)?;
        let (frame, visible) = (screen.frame(), screen.visibleFrame());
        let top = |y: f64, h: f64| (primary_height - (y + h)).round() as i32;
        Some(Display {
            x: frame.origin.x.round() as i32,
            y: top(frame.origin.y, frame.size.height),
            width: frame.size.width.round() as i32,
            height: frame.size.height.round() as i32,
            avail_x: visible.origin.x.round() as i32,
            avail_y: top(visible.origin.y, visible.size.height),
            avail_width: visible.size.width.round() as i32,
            avail_height: visible.size.height.round() as i32,
            scale: screen.backingScaleFactor() as f32,
        })
    }

    pub fn preferred_languages() -> Vec<String> {
        // SAFETY: a plain class property getter without preconditions.
        let langs = unsafe { NSLocale::preferredLanguages() };
        langs.iter().map(|l| l.to_string()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accept_languages_add_base_languages() {
        let langs = ["hu-HU", "en-US"].map(String::from);
        // Measured with Chrome 158 on macOS with system languages hu-HU, en-US.
        assert_eq!(accept_language_list(&langs), "hu-HU,hu,en-US,en");
    }

    #[test]
    fn posix_locale_variables() {
        assert_eq!(posix_languages(None, Some("hu_HU.UTF-8")), ["hu-HU"]);
        assert_eq!(posix_languages(Some("hu:en_US"), Some("hu_HU.UTF-8")), ["hu", "en-US"]);
        assert!(posix_languages(None, Some("C.UTF-8")).is_empty());
    }
}
