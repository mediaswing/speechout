//! "Read Aloud with Common Speech Output" on Finder's right-click menu: a macOS
//! service, which the app's Info.plist (src/package/macos.rs) describes. macOS
//! starts the app if it isn't open, then calls the method here with the file.

use objc2::rc::Retained;
use objc2::runtime::NSObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSApplication, NSPasteboard, NSPasteboardTypeFileURL};
use objc2_foundation::{NSString, NSURL};

use crate::handover::Request;
use crate::worker::Reporter;

define_class!(
    // SAFETY: NSObject has no requirements of its subclasses, and this has no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "CommonSpeechService"]
    #[ivars = Reporter]
    struct Service;

    impl Service {
        /// `NSMessage` in Info.plist is the first part of this name.
        // SAFETY: this is the signature macOS documents for a service's method.
        #[unsafe(method(readAloud:userData:error:))]
        fn read_aloud(&self, pasteboard: &NSPasteboard, _data: Option<&NSString>, _error: *mut *mut NSString) {
            match file_on(pasteboard) {
                Some(path) => {
                    // Hidden with Cmd+H, it couldn't come to the front.
                    NSApplication::sharedApplication(self.mtm()).unhide(None);
                    self.ivars().open_file(Request { path, read: true });
                }
                None => log::warn!("Finder asked for a file to be read, but didn't say which"),
            }
        }
    }
);

/// The file on the pasteboard, or the first if there are several.
fn file_on(pasteboard: &NSPasteboard) -> Option<std::path::PathBuf> {
    // SAFETY: a constant that AppKit always has.
    let url = pasteboard.stringForType(unsafe { NSPasteboardTypeFileURL })?;
    let url = NSURL::URLWithString(&url)?;
    if !url.isFileURL() {
        return None;
    }
    url.to_file_path()
}

/// Starts answering Finder. Must be called on the main thread, once the app
/// has started.
pub fn offer_service(rep: Reporter) {
    let Some(main_thread) = MainThreadMarker::new() else {
        log::error!("Finder's menu can only be answered from the main thread");
        return;
    };
    let service = Service::alloc(main_thread).set_ivars(rep);
    // SAFETY: NSObject's init takes nothing and returns the object.
    let service: Retained<Service> = unsafe { msg_send![super(service), init] };
    // SAFETY: the object has the method that Info.plist names.
    unsafe { NSApplication::sharedApplication(main_thread).setServicesProvider(Some(&service)) };
    // Needed until the app closes, and the application may not keep it.
    std::mem::forget(service);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_file_on_the_pasteboard() {
        let pasteboard = NSPasteboard::pasteboardWithUniqueName();
        assert_eq!(file_on(&pasteboard), None);
        // macOS gives accents in paths as characters of their own.
        let path = std::path::Path::new("/tmp/A cafe\u{301} #1 100%.txt");
        let url = NSURL::from_file_path(path).unwrap().absoluteString().unwrap();
        pasteboard.clearContents();
        assert!(pasteboard.setString_forType(&url, unsafe { NSPasteboardTypeFileURL }));
        assert_eq!(file_on(&pasteboard).as_deref(), Some(path));
        pasteboard.clearContents();
        pasteboard
            .setString_forType(&NSString::from_str("https://example.com/a.txt"), unsafe { NSPasteboardTypeFileURL });
        assert_eq!(file_on(&pasteboard), None);
    }
}
