use std::io::{BufRead, BufReader};
use std::net::{Ipv4Addr, TcpListener};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

struct Receiver(Child, PathBuf);

impl Drop for Receiver {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

#[test]
fn closing_stdin_stops_only_the_parent_managed_receiver() {
    for managed in [true, false] {
        let dir = std::env::temp_dir().join(format!("localsend-lifecycle-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_localsend-cli"));
        command.env("XDG_CONFIG_HOME", &dir)
            .args(["--port", "0", "--destination"]).arg(&dir)
            .args(["receive", "--auto-accept-from", "127.0.0.1"])
            .stdin(Stdio::piped()).stdout(Stdio::piped());
        if managed { command.arg("--auth-stdin"); }
        let mut receiver = Receiver(command.spawn().unwrap(), dir);
        let stdout = receiver.0.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(port) = line.strip_prefix("LOCALSEND_RECEIVER_READY port=")
                    .and_then(|line| line.split_once(' ')).and_then(|(p, _)| p.parse::<u16>().ok())
                {
                    let _ = tx.send(port);
                }
            }
        });
        let port = rx.recv_timeout(Duration::from_secs(30)).expect("receiver did not start");
        drop(receiver.0.stdin.take());
        if managed {
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                if let Some(status) = receiver.0.try_wait().unwrap() {
                    assert!(status.success(), "{status}");
                    break;
                }
                assert!(Instant::now() < deadline, "managed receiver ignored EOF");
                std::thread::sleep(Duration::from_millis(25));
            }
            TcpListener::bind((Ipv4Addr::LOCALHOST, port)).expect("receiver still owns its port");
        } else {
            std::thread::sleep(Duration::from_millis(350));
            assert!(receiver.0.try_wait().unwrap().is_none());
            assert!(TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_err());
        }
    }
}
