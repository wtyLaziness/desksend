use localsend::crypto::cert::{generate_self_signed, SelfSignedCert};
use localsend::http::client::LsHttpClientV2;
use localsend::model::discovery::ProtocolType;
use std::io::{BufRead, BufReader, ErrorKind};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

struct Receiver(Child, PathBuf);

impl Drop for Receiver {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

async fn verify_receiver(endpoint: SocketAddr, alias: &str, identity: &SelfSignedCert) {
    // 每次都新建客户端，确保接收器能接受新连接并返回自身的身份。
    let client = LsHttpClientV2::try_new(&identity.private_key_pem, &identity.certificate_pem, None,
                                         Some(Duration::from_secs(5))).unwrap();
    let info = client.info(ProtocolType::Https, &endpoint.ip().to_string(), endpoint.port())
        .await.expect("receiver did not answer the HTTPS info request");
    assert_eq!(info.alias, alias, "unexpected receiver at {endpoint}");
}

#[tokio::test]
async fn closing_stdin_stops_only_the_parent_managed_receiver() {
    let identity = generate_self_signed().unwrap();
    for managed in [true, false] {
        let alias = format!("localsend-lifecycle-{}", uuid::Uuid::new_v4());
        let dir = std::env::temp_dir().join(&alias);
        std::fs::create_dir(&dir).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_localsend-cli"));
        command.env("XDG_CONFIG_HOME", &dir)
            .args(["--alias", &alias, "--port", "0", "--destination"]).arg(&dir)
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
        let ipv6 = SocketAddr::from((Ipv6Addr::LOCALHOST, port));
        let mut endpoints = vec![SocketAddr::from((Ipv4Addr::LOCALHOST, port))];
        // 接收器始终监听 IPv4；平台支持时还在同一端口监听 IPv6。
        if TcpStream::connect_timeout(&ipv6, Duration::from_secs(2)).is_ok() {
            endpoints.push(ipv6);
        }
        for &endpoint in &endpoints {
            verify_receiver(endpoint, &alias, &identity).await;
        }
        drop(receiver.0.stdin.take());
        if managed {
            // 子进程退出时 stdout 关闭，读取线程随即释放通道的发送端。
            assert_eq!(rx.recv_timeout(Duration::from_secs(8)), Err(mpsc::RecvTimeoutError::Disconnected),
                       "managed receiver ignored EOF");
            let status = receiver.0.wait().unwrap();
            assert!(status.success(), "{status}");
            for endpoint in endpoints {
                let err = TcpStream::connect_timeout(&endpoint, Duration::from_secs(2))
                    .expect_err("receiver still accepts connections after exit");
                // Windows 的回环连接可能在系统返回拒绝前先达到连接时限。
                assert!(matches!(err.kind(), ErrorKind::ConnectionRefused | ErrorKind::TimedOut),
                        "{endpoint}: {err}");
            }
        } else {
            for endpoint in endpoints {
                verify_receiver(endpoint, &alias, &identity).await;
            }
            assert!(receiver.0.try_wait().unwrap().is_none());
        }
    }
}
