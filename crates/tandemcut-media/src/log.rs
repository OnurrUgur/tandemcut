//! FFmpeg's log lines go to `tracing`, target `ffmpeg`, instead of stderr.
//!
//! FFmpeg logs through a C callback that receives a `printf` format and its `va_list`, so this
//! module needs `unsafe`. It is the only place in the crate that does.
#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::ffi::{CStr, CString, c_char, c_int, c_void};

use ffmpeg_next::ffi;
use ffmpeg_next::util::log::Level;

/// Replaces FFmpeg's stderr logger with [`callback`]. FFmpeg's own level (default: info) still
/// decides what is formatted at all; `tracing` filters the rest.
pub(crate) fn install() {
    // SAFETY: `callback` has the signature FFmpeg expects, and it only uses its arguments during
    // the call.
    unsafe { ffi::av_log_set_callback(Some(callback)) };
}

/// Logs `message` through FFmpeg (`av_log`), exactly as FFmpeg's own code would.
pub(crate) fn emit(level: Level, message: &str) {
    let Ok(message) = CString::new(message) else {
        return;
    };
    // SAFETY: "%s\n" takes one C string, and `message` is a valid one that outlives the call.
    unsafe {
        ffi::av_log(
            std::ptr::null_mut(),
            level.into(),
            c"%s\n".as_ptr(),
            message.as_ptr(),
        );
    }
}

thread_local! {
    /// FFmpeg's "start of a new line" flag for `av_log_format_line2`, kept per thread as FFmpeg
    /// logs from its own threads too.
    static PRINT_PREFIX: Cell<c_int> = const { Cell::new(1) };
    /// A line FFmpeg logged in pieces, until its newline arrives.
    static PENDING: RefCell<(c_int, String)> = const { RefCell::new((0, String::new())) };
}

unsafe extern "C" fn callback(
    avcl: *mut c_void,
    level: c_int,
    format: *const c_char,
    args: ffi::va_list,
) {
    // SAFETY: a plain getter.
    if level > unsafe { ffi::av_log_get_level() } || !enabled(level) {
        return;
    }
    let mut buf: [c_char; 1024] = [0; 1024];
    let mut print_prefix = PRINT_PREFIX.get();
    // SAFETY: FFmpeg hands us a valid format string with its matching `va_list`; the buffer is
    // ours, and its length is passed along, so FFmpeg never writes past it.
    let written = unsafe {
        ffi::av_log_format_line2(
            avcl,
            level,
            format,
            args,
            buf.as_mut_ptr(),
            buf.len() as c_int,
            &mut print_prefix,
        )
    };
    PRINT_PREFIX.set(print_prefix);
    if written < 0 {
        return;
    }
    // SAFETY: `av_log_format_line2` always NUL-terminates inside the buffer.
    let piece = unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy();

    let line = PENDING.with_borrow_mut(|(first_level, pending)| {
        if pending.is_empty() {
            *first_level = level;
        }
        pending.push_str(&piece);
        if !pending.ends_with('\n') && pending.len() < 4096 {
            return None;
        }
        Some((*first_level, std::mem::take(pending)))
    });
    if let Some((level, line)) = line {
        send(level, line.trim_end());
    }
}

/// FFmpeg's levels, from panic (0) to trace (56), mapped onto `tracing`'s five.
#[derive(Clone, Copy)]
enum Severity {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

fn severity(level: c_int) -> Severity {
    if level <= ffi::AV_LOG_ERROR {
        Severity::Error
    } else if level <= ffi::AV_LOG_WARNING {
        Severity::Warn
    } else if level <= ffi::AV_LOG_INFO {
        Severity::Info
    } else if level <= ffi::AV_LOG_VERBOSE {
        Severity::Debug
    } else {
        Severity::Trace
    }
}

/// Whether `tracing` wants an FFmpeg line of this level, so we skip formatting when not.
fn enabled(level: c_int) -> bool {
    match severity(level) {
        Severity::Error => tracing::enabled!(target: "ffmpeg", tracing::Level::ERROR),
        Severity::Warn => tracing::enabled!(target: "ffmpeg", tracing::Level::WARN),
        Severity::Info => tracing::enabled!(target: "ffmpeg", tracing::Level::INFO),
        Severity::Debug => tracing::enabled!(target: "ffmpeg", tracing::Level::DEBUG),
        Severity::Trace => tracing::enabled!(target: "ffmpeg", tracing::Level::TRACE),
    }
}

fn send(level: c_int, line: &str) {
    if line.is_empty() {
        return;
    }
    match severity(level) {
        Severity::Error => tracing::error!(target: "ffmpeg", "{line}"),
        Severity::Warn => tracing::warn!(target: "ffmpeg", "{line}"),
        Severity::Info => tracing::info!(target: "ffmpeg", "{line}"),
        Severity::Debug => tracing::debug!(target: "ffmpeg", "{line}"),
        Severity::Trace => tracing::trace!(target: "ffmpeg", "{line}"),
    }
}
