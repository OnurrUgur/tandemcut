//! `Curl` running a fake `curl` script. No network.
#![cfg(unix)]

use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::sync::mpsc;
use std::time::Duration;

use tandemcut_whisper::models::{Curl, Error, Source};

/// Fails every write, like a full disk.
struct FullDisk;

impl Write for FullDisk {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::Error::other("no space left on device"))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_failed_write_stops_curl_instead_of_hanging() {
    let dir = std::env::temp_dir().join(format!("tandemcut-fake-curl-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let curl = dir.join("curl");
    // Writes without end, as a big download does.
    std::fs::write(&curl, "#!/bin/sh\nexec cat /dev/zero\n").unwrap();
    std::fs::set_permissions(&curl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let (done, finished) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(Curl::at(curl).fetch("https://example.invalid/model.bin", &mut FullDisk));
    });
    let result = finished
        .recv_timeout(Duration::from_secs(20))
        .expect("fetch hung after a failed write");
    let err = result.unwrap_err();
    assert!(matches!(err, Error::Io(_)), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}
