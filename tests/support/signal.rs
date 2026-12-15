//! Synchronize signal tests with shell initialization. Starting a timer
//! immediately after spawn can deliver the signal before handlers exist.
use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

pub fn spawn_ready(command: &mut Command, script: &str) -> Child {
    let mut child = command
        .args(["--norc", "-c", &format!("printf R >&2; {script}")])
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn jsh");
    let mut stderr = child.stderr.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut marker = [0];
        if stderr.read_exact(&mut marker).is_ok() && marker == *b"R" {
            let _ = sender.send(stderr);
        }
    });
    match receiver.recv_timeout(Duration::from_secs(5)) {
        Ok(stderr) => child.stderr = Some(stderr),
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            panic!("jsh did not signal readiness: {error}");
        }
    }
    child
}
