//! macOS: the system's request to terminate the app (`applicationShouldTerminate:`), handed
//! to the close gate (`terminate.rs`, #526).
//!
//! Dock ▸ Quit, Q in the app switcher, an Apple event `quit` (AppleScript, `osascript`), log
//! out, restart and shut down all reach the app as `-[NSApplication terminate:]`. AppKit then
//! asks its delegate `applicationShouldTerminate:` and, when the delegate has no such method,
//! terminates at once. tao 0.37.1 (and still 0.38.0) gives its delegate class
//! (`TaoAppDelegateParent`, `app_delegate.rs`) only `applicationWillTerminate:`, so these
//! routes ended the process through `RunEvent::Exit` without any `RunEvent::ExitRequested`,
//! past the close gate.
//!
//! [`install`] adds that one method to the class of the delegate tao set, and nothing else:
//! `class_addMethod` never replaces a method the class has, and [`install`] refuses a class
//! that already answers. The method returns what the handler says (`NSTerminateNow`,
//! `NSTerminateCancel` or `NSTerminateLater`); a later reply goes through [`answer`]
//! (`replyToApplicationShouldTerminate:`). Meanwhile AppKit runs the run loop in
//! `NSModalPanelRunLoopMode`, one of the common modes in which tao's sources and observers
//! keep running: Tauri's messages get through (`tests/macos_terminate.rs`), and the pages'
//! answers should too, by the same run loop (checked by hand, not by CI).
//!
//! What the compiler cannot check here is three blocks: the function pointer handed to the
//! runtime, the `class_addMethod` call, and the run loop block that carries an answer (see
//! their SAFETY comments). No other Objective-C method, class or object is touched.

use std::ffi::CString;
use std::io::Write;
use std::sync::OnceLock;

use block2::RcBlock;
use objc2::encode::Encode;
use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::{MainThreadMarker, sel};
use objc2_app_kit::{NSApplication, NSApplicationTerminateReply};
use objc2_core_foundation::{CFRunLoop, kCFRunLoopCommonModes};

use crate::close_gate::TerminateReply;

/// What the added method asks: the reply to give AppKit.
pub type Handler = Box<dyn Fn() -> TerminateReply + Send + Sync>;

static HANDLER: OnceLock<Handler> = OnceLock::new();

/// Why [`install`] added nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallError {
    /// Not called on the main thread (AppKit objects live there).
    NotMainThread,
    /// [`install`] already ran in this process.
    AlreadyInstalled,
    /// The application has no delegate (tao sets it when the event loop is created).
    NoDelegate,
    /// The delegate's class already has `applicationShouldTerminate:` (a newer tao?): it is
    /// left as it is, and these routes do whatever it does.
    AlreadyAnswered { class: String },
    /// The runtime refused the method.
    Refused { class: String },
}

impl std::fmt::Display for InstallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotMainThread => write!(f, "not on the main thread"),
            Self::AlreadyInstalled => write!(f, "already installed"),
            Self::NoDelegate => write!(f, "the application has no delegate"),
            Self::AlreadyAnswered { class } => {
                write!(f, "{class} already implements applicationShouldTerminate:")
            }
            Self::Refused { class } => {
                write!(
                    f,
                    "the runtime refused applicationShouldTerminate: on {class}"
                )
            }
        }
    }
}

/// Adds `applicationShouldTerminate:` to the class of the application's delegate, answered by
/// `handler`. On the main thread, once the event loop exists (in Tauri's `setup`). Returns
/// the name of the class the method was added to.
pub fn install(handler: Handler) -> Result<String, InstallError> {
    let mtm = MainThreadMarker::new().ok_or(InstallError::NotMainThread)?;
    if HANDLER.get().is_some() {
        return Err(InstallError::AlreadyInstalled);
    }
    let app = NSApplication::sharedApplication(mtm);
    let delegate = app.delegate().ok_or(InstallError::NoDelegate)?;
    let delegate: &AnyObject = (*delegate).as_ref();
    let class: &'static AnyClass = delegate.class();
    let name = class.name().to_string_lossy().into_owned();
    let selector = sel!(applicationShouldTerminate:);
    if class.responds_to(selector) {
        return Err(InstallError::AlreadyAnswered { class: name });
    }
    // Before the method exists: it never runs without its handler.
    HANDLER
        .set(handler)
        .map_err(|_| InstallError::AlreadyInstalled)?;
    // `- (NSApplicationTerminateReply)applicationShouldTerminate:(NSApplication *)sender`:
    // "Q@:@" on both architectures (return, self, _cmd, sender).
    let types = CString::new(format!(
        "{}{}{}{}",
        NSApplicationTerminateReply::ENCODING,
        <*mut AnyObject>::ENCODING,
        Sel::ENCODING,
        <*mut AnyObject>::ENCODING,
    ))
    .expect("an encoding has no NUL byte");
    type ShouldTerminate =
        extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) -> NSApplicationTerminateReply;
    let method: ShouldTerminate = should_terminate;
    // SAFETY: `Imp` is the type-erased function pointer the runtime stores; the runtime calls
    // it through `objc_msgSend` with the arguments of the selector it is registered under.
    // `should_terminate` has exactly that signature (self, _cmd, sender -> NSUInteger), the
    // one `types` describes, and it is registered under `applicationShouldTerminate:` only.
    let imp = unsafe { std::mem::transmute::<ShouldTerminate, Imp>(method) };
    // SAFETY: `class` is a registered class (the class of a live object), `selector` is a
    // valid selector, `imp` matches `types` (above) and `types` is a NUL-terminated string
    // the runtime copies. `class_addMethod` adds the method only when the class itself does
    // not implement the selector (checked above, and the runtime checks again); it never
    // replaces or removes a method, and the class keeps it for the life of the process.
    let added = unsafe {
        objc2::ffi::class_addMethod(
            class as *const AnyClass as *mut AnyClass,
            selector,
            imp,
            types.as_ptr(),
        )
    };
    if added.as_bool() {
        Ok(name)
    } else {
        Err(InstallError::Refused { class: name })
    }
}

/// `applicationShouldTerminate:` of the delegate: the handler's reply. A handler that panics
/// cancels the termination: nothing pending is dropped unasked, and the next request asks
/// again. No panic leaves this function (AppKit's frames are below it).
extern "C" fn should_terminate(
    _this: *mut AnyObject,
    _cmd: Sel,
    _sender: *mut AnyObject,
) -> NSApplicationTerminateReply {
    let reply = match HANDLER.get() {
        // Unreachable: the method is added once the handler is set.
        None => TerminateReply::Now,
        Some(handler) => std::panic::catch_unwind(std::panic::AssertUnwindSafe(handler))
            .unwrap_or_else(|_| {
                let _ = writeln!(
                    std::io::stderr(),
                    "tablemax: the quit request could not be handled, the app stays open"
                );
                TerminateReply::Cancel
            }),
    };
    match reply {
        TerminateReply::Now => NSApplicationTerminateReply::TerminateNow,
        TerminateReply::Later(_) => NSApplicationTerminateReply::TerminateLater,
        TerminateReply::Cancel => NSApplicationTerminateReply::TerminateCancel,
    }
}

/// Answers a termination that was told to wait (`NSTerminateLater`): true terminates the app
/// (`applicationWillTerminate:`, then `RunEvent::Exit`), false cancels the termination (a log
/// out or shut down is then interrupted and macOS says so). From any thread.
///
/// The reply runs later on the main thread, as a block of the main run loop in its common
/// modes: never from inside a tao callback (a "terminate" ends the process through
/// `applicationWillTerminate:`, which calls tao's event handler), and not through the main
/// dispatch queue either, which is not served while the main thread is inside one of its
/// blocks (rfd runs its file dialogs in such a block): the answer would never arrive.
pub fn answer(terminate: bool) {
    let Some(main) = CFRunLoop::main() else {
        return;
    };
    let reply = RcBlock::new(move || {
        // The main run loop runs on the main thread.
        if let Some(mtm) = MainThreadMarker::new() {
            NSApplication::sharedApplication(mtm).replyToApplicationShouldTerminate(terminate);
        }
    });
    // SAFETY: `kCFRunLoopCommonModes` is a constant string of CoreFoundation that lives as
    // long as the process. `CFRunLoopPerformBlock` may be called from any thread with a run
    // loop and a mode (a CFString, here the common modes); it copies the block, which owns one
    // `bool` and is therefore sendable, and the main run loop runs it once, on the main thread.
    unsafe {
        main.perform_block(kCFRunLoopCommonModes.map(|modes| &**modes), Some(&reply));
    }
    // A run loop asleep would not see the block before its next event.
    main.wake_up();
}
