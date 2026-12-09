//! Runtime capability probe for embedded WebView (`gpui-webview`) support.
//!
//! Embedded WebView rendering is compiled by default on Windows and macOS,
//! and opt-in on Linux via the `linux-webview` Cargo feature. Even when
//! compiled on Linux, child-window embedding requires an X11 session because
//! GPUI selects Wayland whenever `WAYLAND_DISPLAY` is set.

use std::ffi::OsStr;

/// Whether `gpui-webview` is compiled into this binary for the current target
/// and Cargo feature set.
pub const EMBEDDED_WEBVIEW_COMPILED: bool = cfg!(any(
    windows,
    target_os = "macos",
    all(target_os = "linux", feature = "linux-webview")
));

/// Pure capability decision helper for unit testing across platform/session
/// combinations.
pub fn can_embed_webview_for(
    compiled: bool,
    is_linux: bool,
    has_wayland: bool,
    has_x11: bool,
) -> bool {
    compiled && (!is_linux || (has_x11 && !has_wayland))
}

/// Returns `true` if this runtime environment can mount an embedded
/// `gpui_webview::WebView` without falling back to the external-browser banner.
pub fn can_embed_webview() -> bool {
    can_embed_webview_for(
        EMBEDDED_WEBVIEW_COMPILED,
        cfg!(target_os = "linux"),
        env_non_empty("WAYLAND_DISPLAY"),
        env_non_empty("DISPLAY"),
    )
}

fn is_non_empty_env_value(value: Option<&OsStr>) -> bool {
    value.is_some_and(|v| !v.is_empty())
}

fn env_non_empty(key: &str) -> bool {
    is_non_empty_env_value(std::env::var_os(key).as_deref())
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::{EMBEDDED_WEBVIEW_COMPILED, can_embed_webview_for, is_non_empty_env_value};

    #[test]
    fn windows_and_macos_allow_embedded_webview_when_compiled() {
        assert!(can_embed_webview_for(true, false, false, false));
        assert!(!can_embed_webview_for(false, false, false, false));
        // Non-Linux platforms ignore Linux display environment flags.
        assert!(can_embed_webview_for(true, false, true, false));
        assert!(can_embed_webview_for(true, false, true, true));
        assert!(can_embed_webview_for(true, false, false, true));
    }

    #[test]
    fn linux_requires_compiled_feature_x11_and_no_wayland_session() {
        // Default Linux release (compiled = false) always falls back.
        assert!(!can_embed_webview_for(false, true, false, true));
        // Pure X11 with linux-webview compiled enables embedded WebView.
        assert!(can_embed_webview_for(true, true, false, true));
        // Pure Wayland or dual Wayland+XWayland (GPUI platform layer picks Wayland) falls back.
        assert!(!can_embed_webview_for(true, true, true, false));
        assert!(!can_embed_webview_for(true, true, true, true));
        // Headless without DISPLAY falls back.
        assert!(!can_embed_webview_for(true, true, false, false));
    }

    #[test]
    fn env_value_helper_distinguishes_unset_empty_and_non_empty() {
        assert!(!is_non_empty_env_value(None));
        assert!(!is_non_empty_env_value(Some(OsStr::new(""))));
        assert!(is_non_empty_env_value(Some(OsStr::new(":0"))));
        assert!(is_non_empty_env_value(Some(OsStr::new("wayland-0"))));
    }

    #[test]
    fn compiled_constant_matches_target_cfg() {
        let expected = cfg!(any(
            windows,
            target_os = "macos",
            all(target_os = "linux", feature = "linux-webview")
        ));
        assert_eq!(EMBEDDED_WEBVIEW_COMPILED, expected);
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn runtime_probe_returns_true_on_windows_and_macos() {
        assert!(super::can_embed_webview());
    }

    #[cfg(all(target_os = "linux", not(feature = "linux-webview")))]
    #[test]
    fn runtime_probe_returns_false_on_default_linux_build() {
        assert!(!super::can_embed_webview());
    }
}
