//! FFmpeg's log lines go to `tracing`, target `ffmpeg`, instead of stderr.
//!
//! FFmpeg logs through a C callback that receives a `printf` format and its `va_list`, so this
//! module needs `unsafe`. It, `videotoolbox.rs` and `demux.rs` are the only places in the crate
//! that do.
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

/// The callback's `va_list` parameter. On x86_64 (not Windows) C's `va_list` is an array, so it
/// reaches a function as a pointer to its first element; elsewhere it is passed as is.
#[cfg(all(target_arch = "x86_64", not(windows)))]
type VaList = *mut ffi::__va_list_tag;
#[cfg(not(all(target_arch = "x86_64", not(windows))))]
type VaList = ffi::va_list;

/// The longest piece we format; a longer one is cut and ends its line.
const PIECE: usize = 1024;

unsafe extern "C" fn callback(
    avcl: *mut c_void,
    level: c_int,
    format: *const c_char,
    args: VaList,
) {
    // A panic must not unwind into C (it would abort the process): a log line is not worth it.
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: FFmpeg passes a valid format and its arguments, for the length of this call.
        unsafe { handle(avcl, level, format, args) }
    });
}

/// # Safety
/// The arguments must be the ones FFmpeg passed to [`callback`].
unsafe fn handle(avcl: *mut c_void, level: c_int, format: *const c_char, args: VaList) {
    // Like FFmpeg's own logger: the low byte is the level, higher bits are colour hints.
    let level = level & 0xff;
    // SAFETY: a plain getter.
    if level > unsafe { ffi::av_log_get_level() } || !enabled(level) {
        // Keep the "new line" flag right for the next piece we do format.
        // SAFETY: FFmpeg's format is a valid C string.
        let ends_line = unsafe { CStr::from_ptr(format) }.to_bytes().last() == Some(&b'\n');
        let _ = PRINT_PREFIX.try_with(|p| p.set(c_int::from(ends_line)));
        return;
    }
    let mut buf: [c_char; PIECE] = [0; PIECE];
    let mut print_prefix = PRINT_PREFIX.try_with(Cell::get).unwrap_or(1);
    // SAFETY: FFmpeg hands us a valid format string with its matching `va_list`; the buffer is
    // ours, and its length is passed along, so FFmpeg never writes past it.
    let written = unsafe {
        ffi::av_log_format_line2(
            avcl,
            level,
            format,
            args,
            buf.as_mut_ptr(),
            PIECE as c_int,
            &mut print_prefix,
        )
    };
    if written < 0 {
        return;
    }
    // A cut piece lost its newline; end the line here so the next message is not glued to it.
    let cut = written as usize >= PIECE;
    let _ = PRINT_PREFIX.try_with(|p| p.set(if cut { 1 } else { print_prefix }));
    // SAFETY: `av_log_format_line2` always NUL-terminates inside the buffer.
    let piece = unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy();

    let line = PENDING.try_with(|pending| {
        let (first_level, pending) = &mut *pending.borrow_mut();
        if pending.is_empty() {
            *first_level = level;
        }
        pending.push_str(&piece);
        if !cut && !pending.ends_with('\n') && pending.len() < 4096 {
            return None;
        }
        Some((*first_level, std::mem::take(pending)))
    });
    if let Ok(Some((level, line))) = line {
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
