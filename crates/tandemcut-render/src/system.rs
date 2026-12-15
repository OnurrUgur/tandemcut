//! What the render asks of the operating system (D10): a low priority for its threads, how
//! much memory the process holds, and whether another process still runs. The first two are
//! macOS only and do nothing elsewhere.
#![allow(unsafe_code)]

/// Memory of this process, in bytes, as Mach's `task_info` gives it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Memory {
    /// Resident now (RSS).
    pub resident: u64,
    /// The most it was resident at any time since the process started.
    pub peak: u64,
}

/// The memory of this process now. `None` where it cannot be read.
pub fn memory() -> Option<Memory> {
    #[cfg(target_os = "macos")]
    {
        mac::memory()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// Moves the calling thread to QoS "utility": macOS runs it after the work a person waits for,
/// and on the efficiency cores when it can. False where that is not possible.
pub fn lower_priority() -> bool {
    #[cfg(target_os = "macos")]
    {
        mac::lower_priority()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// A thread's priority, for the threads it starts to take ([`Priority::take`]). On macOS a new
/// thread starts at default QoS whatever its creator's, so work split over threads would run
/// above the render's "utility"; on Linux a new thread keeps its creator's `nice` by itself.
#[derive(Debug, Clone, Copy)]
pub struct Priority {
    /// The QoS class.
    #[cfg(target_os = "macos")]
    class: u32,
}

impl Priority {
    /// The calling thread's.
    pub fn current() -> Priority {
        Priority {
            #[cfg(target_os = "macos")]
            class: mac::qos_class(),
        }
    }

    /// Moves the calling thread to it. Does nothing where that is not possible.
    pub fn take(self) {
        #[cfg(target_os = "macos")]
        mac::set_qos_class(self.class);
    }

    /// Starts `work` on a new thread of `scope`, which takes this priority first.
    pub fn spawn_in<'scope, 'env, T: Send + 'scope>(
        self,
        scope: &'scope std::thread::Scope<'scope, 'env>,
        work: impl FnOnce() -> T + Send + 'scope,
    ) -> std::thread::ScopedJoinHandle<'scope, T> {
        scope.spawn(move || {
            self.take();
            work()
        })
    }
}

/// Lowers this process's priority for work nobody waits for, such as a preview copy (D10):
/// `nice` 10, so the work a person waits for runs first. Not macOS's background policy, which
/// made a 4K copy about 9 times slower by holding back its decoding and disk access while the
/// hardware encoder kept its priority (#122 review). On Linux `nice` holds for the calling
/// thread and the threads it starts afterwards, so call it before starting any. False where it
/// could not be set.
pub fn lower_process_priority() -> bool {
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn setpriority(which: i32, who: u32, priority: i32) -> i32;
        }
        const PRIO_PROCESS: i32 = 0;
        // SAFETY: changes only this process's (on Linux, this thread's) priority; no pointers.
        unsafe { setpriority(PRIO_PROCESS, 0, 10) == 0 }
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Whether a process with this id runs, asked with `kill(pid, 0)`, which sends nothing. Where
/// that cannot be asked, the process counts as running.
pub fn process_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn kill(pid: i32, signal: i32) -> i32;
        }
        const ESRCH: i32 = 3;
        let Ok(pid) = i32::try_from(pid) else {
            return true;
        };
        if pid <= 0 {
            // 0 and below name process groups, not a process.
            return true;
        }
        // SAFETY: signal 0 only checks that the process exists and may be signalled.
        if unsafe { kill(pid, 0) } == 0 {
            return true;
        }
        // EPERM: it runs, as another user.
        std::io::Error::last_os_error().raw_os_error() != Some(ESRCH)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::c_int;

    use super::Memory;

    /// `time_value_t`.
    #[repr(C)]
    #[derive(Default)]
    struct TimeValue {
        seconds: c_int,
        microseconds: c_int,
    }

    /// `mach_task_basic_info`: 48 bytes, the same with C's `pack(4)` as here.
    #[repr(C)]
    #[derive(Default)]
    struct TaskBasicInfo {
        virtual_size: u64,
        resident_size: u64,
        resident_size_max: u64,
        user_time: TimeValue,
        system_time: TimeValue,
        policy: c_int,
        suspend_count: c_int,
    }

    const MACH_TASK_BASIC_INFO: u32 = 20;
    pub(super) const QOS_CLASS_UTILITY: u32 = 0x11;

    unsafe extern "C" {
        /// The port of this task, which `mach_task_self()` reads.
        static mach_task_self_: u32;
        fn task_info(task: u32, flavor: u32, info: *mut c_int, count: *mut u32) -> c_int;
        fn pthread_set_qos_class_self_np(class: u32, relative_priority: c_int) -> c_int;
        pub(super) fn qos_class_self() -> u32;
    }

    pub(super) fn memory() -> Option<Memory> {
        let mut info = TaskBasicInfo::default();
        let mut count = (size_of::<TaskBasicInfo>() / size_of::<c_int>()) as u32;
        // SAFETY: `info` has room for `count` integers, which is all `task_info` writes; the
        // task port is this process's own, set before `main`.
        let result = unsafe {
            task_info(
                mach_task_self_,
                MACH_TASK_BASIC_INFO,
                (&raw mut info).cast(),
                &mut count,
            )
        };
        (result == 0).then_some(Memory {
            resident: info.resident_size,
            peak: info.resident_size_max,
        })
    }

    pub(super) fn lower_priority() -> bool {
        // SAFETY: changes only the calling thread's QoS class; no pointers.
        unsafe { pthread_set_qos_class_self_np(QOS_CLASS_UTILITY, 0) == 0 }
    }

    pub(super) fn qos_class() -> u32 {
        // SAFETY: reads the calling thread's QoS class; no pointers.
        unsafe { qos_class_self() }
    }

    pub(super) fn set_qos_class(class: u32) {
        // `QOS_CLASS_UNSPECIFIED`, which cannot be set: the new thread keeps the default.
        if class != 0 {
            // SAFETY: changes only the calling thread's QoS class; no pointers.
            unsafe {
                pthread_set_qos_class_self_np(class, 0);
            }
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod linux_tests {
    use super::*;

    #[test]
    fn background_work_runs_at_nice_10() {
        unsafe extern "C" {
            fn getpriority(which: i32, who: u32) -> i32;
        }
        // On Linux the priority is the calling thread's, so the test's own thread keeps its own.
        std::thread::spawn(|| {
            assert!(lower_process_priority());
            // SAFETY: reads the calling thread's priority.
            assert_eq!(unsafe { getpriority(0, 0) }, 10);
            // A thread started afterwards gets it too.
            std::thread::spawn(|| {
                // SAFETY: as above.
                assert_eq!(unsafe { getpriority(0, 0) }, 10);
            })
            .join()
            .unwrap();
        })
        .join()
        .unwrap();
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn memory_grows_with_what_the_process_holds() {
        let before = memory().unwrap();
        assert!(before.resident > 1 << 20, "{before:?}");
        assert!(before.peak >= before.resident);
        let held = vec![1u8; 64 << 20];
        let after = memory().unwrap();
        assert!(
            after.resident >= before.resident + (60 << 20),
            "{before:?} {after:?}"
        );
        assert!(after.peak >= after.resident);
        drop(held);
    }

    #[test]
    fn a_render_thread_runs_at_utility() {
        std::thread::spawn(|| {
            assert!(lower_priority());
            // SAFETY: reads the calling thread's QoS class.
            assert_eq!(unsafe { mac::qos_class_self() }, mac::QOS_CLASS_UTILITY);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn a_scoped_thread_runs_at_the_priority_it_is_started_with() {
        std::thread::spawn(|| {
            assert!(lower_priority());
            let priority = Priority::current();
            let class = std::thread::scope(|scope| priority.spawn_in(scope, mac::qos_class).join());
            assert_eq!(class.unwrap(), mac::QOS_CLASS_UTILITY);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn a_thread_started_can_take_its_starters_priority() {
        std::thread::spawn(|| {
            assert!(lower_priority());
            let priority = Priority::current();
            std::thread::spawn(move || {
                priority.take();
                // SAFETY: reads the calling thread's QoS class.
                assert_eq!(unsafe { mac::qos_class_self() }, mac::QOS_CLASS_UTILITY);
            })
            .join()
            .unwrap();
        })
        .join()
        .unwrap();
    }
}
