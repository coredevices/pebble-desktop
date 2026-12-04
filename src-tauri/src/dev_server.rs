//! Pebble Dev only: keeps the Index web app dev server (the checkout beside this one,
//! ~/dev/index-webapp) running and healthy, and reloads the windows when it recovers.
//! The server is left running on quit; its process group id is kept in a file so a
//! later launch can still restart it.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

const PORT: u16 = 3017;
/// Checks in a row (10 s apart) answering 5xx before the server is restarted.
const SICK_CHECKS: u32 = 3;

/// Status code of `GET /signin`, or None if nothing listens. Something that listens
/// but gives no proper answer counts as 503: there, but not working.
fn status() -> Option<u16> {
    let mut stream = ("localhost", PORT).to_socket_addrs().ok()?
        .find_map(|a| TcpStream::connect_timeout(&a, Duration::from_millis(300)).ok())?;
    let mut answer = || -> Option<u16> {
        // Generous: the first request after a start compiles the page.
        stream.set_read_timeout(Some(Duration::from_secs(60))).ok()?;
        stream.set_write_timeout(Some(Duration::from_secs(5))).ok()?;
        stream.write_all(b"GET /signin HTTP/1.0\r\nHost: localhost\r\n\r\n").ok()?;
        let mut head = [0u8; 12];
        stream.read_exact(&mut head).ok()?;
        if !head.starts_with(b"HTTP/") { return None; }
        std::str::from_utf8(&head[9..12]).ok()?.parse().ok()
    };
    Some(answer().unwrap_or(503))
}

fn start(dir: &Path, logs: &Path) {
    // The project's own Next, never `npx next`: with node_modules mid-install, npx
    // downloads whatever version is newest, which breaks the checkout.
    if !dir.join("node_modules/.bin/next").exists() {
        crate::log(format!("No node_modules/.bin/next in {}; run npm install there", dir.display()));
        return;
    }
    let _ = std::fs::create_dir_all(logs);
    let Ok(out) = std::fs::File::create(logs.join("index-webapp.log")) else { return };
    let Ok(err) = out.try_clone() else { return };
    // A login shell puts node on PATH when launched from Finder or at login.
    let spawned = std::process::Command::new("/bin/zsh")
        .args(["-lc", &format!("exec node_modules/.bin/next dev -p {PORT}")])
        .current_dir(dir).stdout(out).stderr(err).process_group(0).spawn();
    match spawned {
        Ok(mut child) => {
            let _ = std::fs::write(logs.join("index-webapp.pid"), child.id().to_string());
            std::thread::spawn(move || child.wait()); // reaped when it exits
            crate::log(format!("Started dev server in {}", dir.display()));
        }
        Err(e) => crate::log(format!("Couldn't start dev server in {}: {e}", dir.display())),
    }
}

fn output(cmd: &str, args: &[&str]) -> String {
    std::process::Command::new(cmd).args(args).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
}

/// Stops the server on the port if a Pebble Dev launch started it (never one run by
/// hand, nor whatever process group later reuses a stale id).
fn stop(logs: &Path) {
    let Ok(group) = std::fs::read_to_string(logs.join("index-webapp.pid")) else { return };
    let group = group.trim();
    let listeners = output("/usr/sbin/lsof", &["-ti", &format!("tcp:{PORT}"), "-sTCP:LISTEN"]);
    let ours = listeners.lines().any(|pid| output("/bin/ps", &["-o", "pgid=", "-p", pid]).trim() == group);
    if !ours {
        crate::log("Dev server wasn't started by Pebble Dev; leaving it alone".into());
        return;
    }
    let _ = std::fs::remove_file(logs.join("index-webapp.pid"));
    let _ = std::process::Command::new("/bin/kill").args(["-TERM", "--", &format!("-{group}")]).status();
}

pub fn supervise(logs: PathBuf, reload: impl Fn() + Send + 'static) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../index-webapp");
    std::thread::spawn(move || {
        let (mut healthy, mut sick, mut waited) = (true, 0, 0);
        loop {
            match status() {
                Some(code) if code < 500 => {
                    if !healthy { crate::log("Dev server healthy again, reloading windows".into()); reload(); }
                    (healthy, sick, waited) = (true, 0, 0);
                }
                Some(code) => {
                    healthy = false;
                    sick += 1;
                    if sick >= SICK_CHECKS {
                        sick = 0;
                        crate::log(format!("Dev server answering {code}, restarting it"));
                        // Started again by a later check, once the old one has let go of the port.
                        stop(&logs);
                        waited = 0;
                    }
                }
                None => {
                    (healthy, sick) = (false, 0);
                    // Started a moment ago: give it time to listen before starting another.
                    if waited == 0 { start(&dir, &logs); }
                    waited = (waited + 1) % 6;
                }
            }
            std::thread::sleep(Duration::from_secs(10));
        }
    });
}
