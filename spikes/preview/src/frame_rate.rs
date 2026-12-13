//! `SPIKE_FPS=<hz>`: ask macOS to fire GPUI's display link at that rate.
//!
//! GPUI 0.3 paces each window with the `CADisplayLink` from `-[NSView displayLinkWithTarget:selector:]`
//! and leaves its `preferredFrameRateRange` at the default. GPUI has no setting for it, so the spike
//! wraps that NSView method: the original runs, then the link gets the requested range. In GPUI
//! itself this would be one call where the link is made (`gpui_platform_apple::display_link`).

use std::sync::OnceLock;

use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::sel;
use objc2_quartz_core::{CADisplayLink, CAFrameRateRange};

type MakeLink =
    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, Sel) -> *mut CADisplayLink;

static ORIGINAL: OnceLock<MakeLink> = OnceLock::new();
static RATE: OnceLock<f32> = OnceLock::new();

unsafe extern "C-unwind" fn make_link_at_rate(
    this: *mut AnyObject,
    cmd: Sel,
    target: *mut AnyObject,
    selector: Sel,
) -> *mut CADisplayLink {
    // SAFETY: ORIGINAL is NSView's own implementation of this method, called with its own arguments.
    let link = unsafe { ORIGINAL.get().unwrap()(this, cmd, target, selector) };
    // SAFETY: the method returns a live (autoreleased) CADisplayLink or nil.
    if let Some(link) = unsafe { link.as_ref() } {
        let hz = *RATE.get().unwrap();
        link.setPreferredFrameRateRange(CAFrameRateRange {
            minimum: hz,
            maximum: hz,
            preferred: hz,
        });
    }
    link
}

/// Installs the wrapper if `SPIKE_FPS` is set; returns the requested rate. Call before GPUI starts.
pub fn install_from_env() -> Option<f32> {
    let hz: f32 = std::env::var("SPIKE_FPS")
        .ok()?
        .parse()
        .expect("SPIKE_FPS=<hz>");
    let class = AnyClass::get(c"NSView").expect("NSView");
    let method = class
        .instance_method(sel!(displayLinkWithTarget:selector:))
        .expect("-[NSView displayLinkWithTarget:selector:] (macOS 14+)");
    RATE.set(hz).unwrap();
    // SAFETY: the new implementation has the method's exact signature, and the old one is kept
    // with that signature before anything can call the new one (GPUI has not started yet).
    unsafe {
        let new: Imp = std::mem::transmute::<MakeLink, Imp>(make_link_at_rate);
        let old = method.set_implementation(new);
        ORIGINAL
            .set(std::mem::transmute::<Imp, MakeLink>(old))
            .ok()
            .unwrap();
    }
    Some(hz)
}
