//! Permission checks for macOS system-audio capture.
//!
//! Capturing an output device ("[out] MacBook Pro Speakers") goes through a
//! Core Audio process tap plus a private aggregate device. Since macOS 15 that
//! is gated by the `kTCCServiceAudioCapture` TCC service, and **a denial is
//! silent**: `AudioHardwareCreateProcessTap` returns `noErr`, the aggregate
//! device is created, the IOProc runs at the right rate and channel count, and
//! every sample is `0.0`. Nothing in cpal or in this crate sees an error, so
//! without the checks here a denied session looks exactly like a healthy one
//! that happens to be transcribing nothing.
//!
//! `tccd` logs the refusal:
//!
//! ```text
//! AUTHREQ_PROMPTING: service=kTCCServiceAudioCapture, subject=...
//! usage description: (null)
//! Refusing authorization request for service kTCCServiceAudioCapture and
//! subject ... without NSAudioCaptureUsageDescription key
//! ```
//!
//! Two things follow from that log line. First, the request is judged against
//! the *responsible* process, which for a binary launched from a shell is the
//! terminal, not us — so a `tauri dev` build can never capture an output
//! device however its own `Info.plist` is written. Second, the decision is made
//! on the presence of an `Info.plist` key, which is something this process can
//! inspect before starting a stream.

use std::path::{Path, PathBuf};

/// The `Info.plist` key macOS requires before it will even consider granting
/// `kTCCServiceAudioCapture`.
pub const TAP_USAGE_DESCRIPTION_KEY: &str = "NSAudioCaptureUsageDescription";

/// Deep link to Privacy & Security → Screen & System Audio Recording, where the
/// grant lives.
pub const PRIVACY_PANE_URL: &str =
    "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_AudioCapture";

/// How long capture is given to deliver a single non-zero sample before a
/// monitor source is called silent. Long enough for a tap to spin up, short
/// enough that the notice arrives while the user is still looking.
pub const SILENT_TAP_GRACE_MS: u64 = 3_000;

/// A reason the running process cannot be granted system-audio capture, found
/// before any tap is created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TapBlocker {
    /// The executable is not inside a `.app` bundle, so the tap request is
    /// attributed to whatever launched it — a terminal, an IDE, `npm` — and
    /// none of those declare the usage key.
    NotBundled(PathBuf),
    /// The bundle exists but its `Info.plist` does not declare the usage key.
    MissingUsageKey(PathBuf),
}

/// The `.app` root containing `exe`, if `exe` sits at `…/Foo.app/Contents/MacOS/foo`.
pub fn app_bundle_root(exe: &Path) -> Option<&Path> {
    let macos_dir = exe.parent()?;
    if macos_dir.file_name()? != "MacOS" {
        return None;
    }
    let contents = macos_dir.parent()?;
    if contents.file_name()? != "Contents" {
        return None;
    }
    let bundle = contents.parent()?;
    if bundle.extension()? != "app" {
        return None;
    }
    Some(bundle)
}

/// Whether a raw `Info.plist` declares the tap usage key.
///
/// Searches bytes rather than parsing, so it holds for both the XML plist Tauri
/// writes and a binary plist, which stores key names as plain ASCII too.
pub fn plist_declares_tap_usage(info_plist: &[u8]) -> bool {
    let needle = TAP_USAGE_DESCRIPTION_KEY.as_bytes();
    info_plist.windows(needle.len()).any(|w| w == needle)
}

/// Looks for a reason this process cannot be granted system-audio capture.
///
/// Fails open: when the executable path or its `Info.plist` cannot be read
/// there is nothing to conclude, so capture is allowed to proceed and the
/// silence watchdog remains the backstop.
pub fn tap_permission_blocker() -> Option<TapBlocker> {
    let exe = std::env::current_exe().ok()?;
    let bundle = match app_bundle_root(&exe) {
        Some(bundle) => bundle.to_path_buf(),
        None => return Some(TapBlocker::NotBundled(exe)),
    };
    let info_plist = bundle.join("Contents").join("Info.plist");
    let bytes = std::fs::read(&info_plist).ok()?;
    if plist_declares_tap_usage(&bytes) {
        None
    } else {
        Some(TapBlocker::MissingUsageKey(bundle))
    }
}

/// Message for a capture that cannot be authorized, returned instead of
/// starting a stream that would only ever deliver silence.
pub fn permission_error(device_name: &str, blocker: &TapBlocker) -> String {
    let cause = match blocker {
        TapBlocker::NotBundled(exe) => format!(
            "this process is a bare executable ({}), so macOS attributes the request to \
             whatever launched it — for `npm run tauri dev` that is the terminal, which does \
             not declare the key. Output capture needs a bundled build: `npm run tauri build`, \
             then launch the .app",
            exe.display()
        ),
        TapBlocker::MissingUsageKey(bundle) => format!(
            "the bundle at {} does not declare {TAP_USAGE_DESCRIPTION_KEY} in \
             Contents/Info.plist",
            bundle.display()
        ),
    };
    format!(
        "Cannot capture '{device_name}': macOS grants system-audio capture only to an app \
         bundle whose Info.plist declares {TAP_USAGE_DESCRIPTION_KEY}, and {cause}. Once \
         bundled, allow it under Privacy & Security → Screen & System Audio Recording. \
         Microphone inputs are unaffected."
    )
}

/// Message for a monitor source that started cleanly and delivered nothing but
/// digital silence.
///
/// Deliberately not fatal: a denied tap and an output nobody is playing to are
/// indistinguishable from the samples alone, and the second is a perfectly
/// ordinary state to start a session in.
pub fn silent_tap_warning(device_name: &str) -> String {
    format!(
        "No audio from '{device_name}': every sample so far was digital silence. Either \
         nothing is playing to that output, or macOS denied system-audio capture — a denied \
         Core Audio tap returns silence rather than an error. Check Privacy & Security → \
         Screen & System Audio Recording, and that '{device_name}' is the output your audio \
         is actually going to."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_bundle_root_finds_the_bundle_above_a_bundled_executable() {
        let exe = Path::new("/Applications/larmindon.app/Contents/MacOS/larmindon");
        assert_eq!(
            app_bundle_root(exe),
            Some(Path::new("/Applications/larmindon.app"))
        );
    }

    #[test]
    fn app_bundle_root_rejects_a_bare_executable() {
        assert_eq!(
            app_bundle_root(Path::new("/Users/me/app/src-tauri/target/debug/larmindon")),
            None
        );
    }

    #[test]
    fn app_bundle_root_rejects_a_partial_bundle_layout() {
        // Right leaf directories, no .app extension: a plain directory tree
        // that happens to be named like a bundle's interior.
        assert_eq!(
            app_bundle_root(Path::new("/tmp/staging/Contents/MacOS/larmindon")),
            None
        );
        // Missing the Contents level.
        assert_eq!(
            app_bundle_root(Path::new("/tmp/larmindon.app/MacOS/larmindon")),
            None
        );
    }

    #[test]
    fn plist_declares_tap_usage_reads_an_xml_plist() {
        let plist = br#"<plist version="1.0"><dict>
            <key>NSMicrophoneUsageDescription</key><string>mic</string>
            <key>NSAudioCaptureUsageDescription</key><string>system audio</string>
            </dict></plist>"#;
        assert!(plist_declares_tap_usage(plist));
    }

    #[test]
    fn plist_declares_tap_usage_rejects_a_plist_with_only_the_microphone_key() {
        let plist = br#"<plist version="1.0"><dict>
            <key>NSMicrophoneUsageDescription</key><string>mic</string>
            </dict></plist>"#;
        assert!(!plist_declares_tap_usage(plist));
    }

    #[test]
    fn plist_declares_tap_usage_handles_a_plist_shorter_than_the_key() {
        assert!(!plist_declares_tap_usage(b""));
        assert!(!plist_declares_tap_usage(b"NSAudio"));
    }

    #[test]
    fn permission_error_names_the_device_the_cause_and_the_remedy() {
        let message = permission_error(
            "[out] MacBook Pro Speakers",
            &TapBlocker::NotBundled(PathBuf::from("/tmp/target/debug/larmindon")),
        );
        assert!(message.contains("[out] MacBook Pro Speakers"));
        assert!(message.contains(TAP_USAGE_DESCRIPTION_KEY));
        assert!(message.contains("/tmp/target/debug/larmindon"));
        assert!(message.contains("tauri build"));
    }

    #[test]
    fn permission_error_names_a_bundle_missing_the_key() {
        let message = permission_error(
            "[out] MacBook Pro Speakers",
            &TapBlocker::MissingUsageKey(PathBuf::from("/Applications/larmindon.app")),
        );
        assert!(message.contains("/Applications/larmindon.app"));
        assert!(message.contains("Contents/Info.plist"));
    }

    #[test]
    fn silent_tap_warning_offers_both_explanations() {
        let message = silent_tap_warning("[out] MacBook Pro Speakers");
        assert!(message.contains("nothing is playing"));
        assert!(message.contains("denied"));
    }
}
