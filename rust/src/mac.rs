//! Hiding the whole app the way macOS does it (as with Cmd+H), so that a click
//! on its Dock icon brings it back by itself.

use std::ffi::{c_char, c_void, CStr};

#[link(name = "objc")]
extern "C" {
    fn objc_getClass(name: *const c_char) -> *mut c_void;
    fn sel_registerName(name: *const c_char) -> *mut c_void;
    fn objc_msgSend();
}

fn app() -> *mut c_void {
    unsafe {
        let send: extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void = std::mem::transmute(objc_msgSend as *const c_void);
        send(objc_getClass(c"NSApplication".as_ptr()), sel_registerName(c"sharedApplication".as_ptr()))
    }
}

fn tell(what: &CStr) {
    unsafe {
        let send: extern "C" fn(*mut c_void, *mut c_void, *mut c_void) = std::mem::transmute(objc_msgSend as *const c_void);
        send(app(), sel_registerName(what.as_ptr()), std::ptr::null_mut());
    }
}

/// These must be called on the window's thread.
pub fn hide() {
    tell(c"hide:");
}

pub fn show() {
    tell(c"unhide:");
}

pub fn is_hidden() -> bool {
    unsafe {
        let send: extern "C" fn(*mut c_void, *mut c_void) -> bool = std::mem::transmute(objc_msgSend as *const c_void);
        send(app(), sel_registerName(c"isHidden".as_ptr()))
    }
}
