//! A process that starts preview copies for a long time, as `tandemcut mcp` does, collects no
//! finished children (#122). Its own test binary, since it sets the cache folder for the process.

#[cfg(target_os = "linux")]
mod common;

#[cfg(target_os = "linux")]
#[test]
// Setting the cache folder for this process is the one unsafe call.
#[allow(unsafe_code)]
fn finished_copy_processes_are_waited_for() {
    use std::path::Path;
    use std::time::{Duration, Instant};

    let Some(dir) = common::fixtures() else {
        return;
    };
    let cache = Path::new(env!("CARGO_TARGET_TMPDIR")).join("preview-reap");
    let _ = std::fs::remove_dir_all(&cache);
    // SAFETY: this binary's only test, so no other thread reads the environment.
    unsafe { std::env::set_var("TANDEMCUT_CACHE_DIR", &cache) };
    let source = dir.join("index-long-gop.mp4");
    // `true` stands in for `tandemcut preview-copy`: it exits at once, making no copy, so the
    // file is still missing its copy each time.
    for _ in 0..5 {
        tandemcut_media::start_previews(Path::new("/bin/true"), std::slice::from_ref(&source));
    }
    let me = std::process::id().to_string();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let zombies = zombie_children(&me);
        if zombies == 0 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "{zombies} finished children not waited for"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The children of process `parent` that have ended and were not waited for.
#[cfg(target_os = "linux")]
fn zombie_children(parent: &str) -> usize {
    std::fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter_map(|e| std::fs::read_to_string(e.path().join("stat")).ok())
        .filter(|stat| {
            // `pid (name) state ppid ...`; the name can hold spaces, so start after its `)`.
            let rest = stat.rsplit_once(')').map_or("", |(_, r)| r);
            let mut fields = rest.split_whitespace();
            fields.next() == Some("Z") && fields.next() == Some(parent)
        })
        .count()
}
