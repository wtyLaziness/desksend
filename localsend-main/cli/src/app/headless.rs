//! The headless `send --to` mode: discover the destination, send the files
//! or the text message, exit with the transfer result. There is no keyboard and no overlay — only
//! the network events a send needs are handled, and incoming transfer
//! requests are declined.

use super::sending::{self, Payload, SendState};
use super::receive::SenderTarget;
use super::target::{ScopedIp, TargetSelector};
use super::{AppEvent, Network, discovery, spawn_staged_discovery, start_network, stop_network};
use crate::sanitize;
use crate::storage::Repository;
use crate::ui::{Category, Ui};
use crate::util;
use localsend::discovery::{DiscoveryEvent, DiscoveryHandle};
use localsend::http::server::V2Limits;
use localsend::http::server::common::save::FileUploadTarget;
use localsend::http::server::v2::{PrepareUploadDecisionV2, ServerEventV2, SessionEndReasonV2};
use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

pub(super) async fn run(
    mut storage: Repository,
    target: TargetSelector,
    payload: Payload,
    pin: Option<String>,
    cancel_stdin: bool,
) -> anyhow::Result<()> {
    let cancel = CancellationToken::new();
    if cancel_stdin {
        let cancel = cancel.clone();
        // 使用独立线程读管道，正常发送完成时无需等待父进程关闭标准输入。
        std::thread::spawn(move || {
            let mut input = std::io::stdin().lock();
            while let Ok(Some(line)) = util::read_bounded_line(&mut input, 1024) {
                if line == "CANCEL" {
                    cancel.cancel();
                    break;
                }
            }
        });
    }

    let mut ui = Ui::new();
    let (events_tx, mut events_rx) = mpsc::channel::<AppEvent>(64);
    let Network {
        server,
        server_stop_tx,
        server_tx: _,
        mut server_rx,
        discovery,
        mut discovery_rx,
        discovery_stop_tx,
    } = start_network(&storage.identity, V2Limits::default()).await?;
    Arc::make_mut(&mut storage.identity).port = server.port();
    let identity = storage.identity.clone();

    // Probe the destination's address directly when `--to` is an IP.
    let direct_channel = target.direct_channel();
    let mut known_channels = storage.paired.known_http_channels();
    if let Some(channel) = &direct_channel
        && !known_channels.contains(channel)
    {
        known_channels.insert(0, channel.clone());
    }
    spawn_staged_discovery(
        discovery.clone(),
        events_tx.clone(),
        known_channels,
        direct_channel,
        identity.port,
    );
    ui.log_plain(&format!("Discovering destination {target}..."));

    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut send: Option<SendState> = None;
    let mut cancel_requested = false;
    let result = loop {
        let event = tokio::select! {
            _ = cancel.cancelled(), if !cancel_requested => {
                let Some(send) = &send else {
                    println!("SEND_CANCELLED");
                    break Err(anyhow::anyhow!("Transfer cancelled"));
                };
                cancel_requested = true;
                send.cancel.token.cancel();
                continue;
            }
            Some(event) = events_rx.recv() => event,
            Some(event) = server_rx.recv() => AppEvent::Server(event),
            Some(event) = discovery_rx.recv() => AppEvent::Discovery(event),
            _ = tick.tick() => AppEvent::Tick,
        };
        match event {
            AppEvent::Server(event) => {
                handle_server_event(&mut ui, &storage, &discovery, &mut send, event)
            }
            AppEvent::Discovery(event) => {
                handle_discovery(&mut ui, &mut storage, &discovery, event)
            }
            AppEvent::Tick => render_progress(&mut ui, &mut send),
            AppEvent::Log { category, text } => ui.log(category, &text),
            AppEvent::DiscoveryFinished => {
                match start_send(
                    &mut ui,
                    &storage,
                    &discovery,
                    &target,
                    &payload,
                    pin.clone(),
                    &events_tx,
                ) {
                    Ok(state) => send = Some(state),
                    Err(reason) => break Err(anyhow::anyhow!(reason)),
                }
            }
            AppEvent::SendSessionStarted {
                session_id,
                accepted_bytes,
            } => {
                if let Some(send) = &mut send {
                    send.session_id = Some(session_id);
                    send.total_bytes = accepted_bytes;
                    println!("SEND_PROGRESS:0:{}", accepted_bytes);
                }
            }
            AppEvent::SendEnded { success } => {
                if success && let Some(send) = &send {
                    println!("SEND_PROGRESS:{}:{}", send.total_bytes, send.total_bytes);
                }
                let cancelled = cancel_requested || send.as_ref().is_some_and(|state| state.cancel.token.is_cancelled());
                if !success && cancelled {
                    println!("SEND_CANCELLED");
                }
                break match success {
                    true => Ok(()),
                    false if cancelled => Err(anyhow::anyhow!("Transfer cancelled")),
                    false => Err(anyhow::anyhow!("Transfer failed")),
                };
            }
            // No keyboard, no accepted receive sessions and no web links in
            // this mode.
            AppEvent::Key(_) | AppEvent::ReceiveFileResult { .. } | AppEvent::Web(_) => {}
        }
    };
    ui.set_status(None);
    stop_network(&server, Some(server_stop_tx), &discovery, discovery_stop_tx).await;
    result
}

/// Resolves the destination among the discovered devices and spawns the send
/// task towards it.
fn start_send(
    ui: &mut Ui,
    storage: &Repository,
    discovery: &DiscoveryHandle,
    target: &TargetSelector,
    payload: &Payload,
    pin: Option<String>,
    events_tx: &mpsc::Sender<AppEvent>,
) -> Result<SendState, String> {
    let fingerprint = target.resolve(&discovery.devices())?;
    let mut device = discovery
        .device_by_fingerprint(&fingerprint)
        .ok_or_else(|| format!("Destination {target} was not discovered"))?;
    if matches!(target, TargetSelector::Address(..)) {
        let direct_http = target.matching_channel(&device)
            .ok_or_else(|| format!("Destination {target} has no matching HTTPS address"))?;
        let direct_ch = localsend::discovery::DeviceChannel::Http(direct_http);
        device.device.channel = direct_ch.clone();
        device.channels.retain(|ch, _| *ch == direct_ch);
    }
    match payload {
        Payload::Files(paths) => sending::spawn_send(
            storage.identity.clone(),
            device,
            paths.clone(),
            pin,
            events_tx.clone(),
        ),
        Payload::Text(text) => sending::spawn_send_text(
            ui,
            storage.identity.clone(),
            device,
            text.clone(),
            pin,
            events_tx.clone(),
        ),
    }
}

fn handle_server_event(
    ui: &mut Ui,
    storage: &Repository,
    discovery: &Arc<DiscoveryHandle>,
    send: &mut Option<SendState>,
    event: ServerEventV2,
) {
    match event {
        // Peers answer the startup announcement by registering here; this is
        // how the destination usually enters the device store.
        ServerEventV2::Register { ip, info } => {
            discovery::device_confirmed(
                discovery,
                &storage.identity.fingerprint,
                ip.to_string(),
                info,
            );
        }
        ServerEventV2::PrepareUpload {
            info, decision_tx, ..
        } => {
            // Receiving needs the interactive Y/N prompt; decline instead of
            // leaving the sender hanging.
            let _ = decision_tx.send(PrepareUploadDecisionV2::Decline);
            ui.log(
                Category::Receive,
                &format!(
                    "{}: Declined the incoming request (busy sending)",
                    sanitize::single_line(&info.alias)
                ),
            );
        }
        ServerEventV2::CancelReceived { ip, session_id } => {
            if let Some(send) = send
                && send.session_id.as_deref() == Some(session_id.as_str())
                && send.host == ip.to_string()
            {
                send.cancel.by_peer.store(true, Ordering::Relaxed);
                send.cancel.token.cancel();
            }
        }
        ServerEventV2::ListenerFailed { error } => {
            ui.log(Category::Receive, &format!("Server stopped: {error}"));
        }
        // No receive session is ever accepted; dropping the responders
        // rejects the requests.
        ServerEventV2::FileUpload { .. }
        | ServerEventV2::SessionEnd { .. }
        | ServerEventV2::PrepareUploadAborted { .. } => {}
    }
}

fn handle_discovery(
    ui: &mut Ui,
    storage: &mut Repository,
    discovery: &DiscoveryHandle,
    event: DiscoveryEvent,
) {
    let device = match &event {
        DiscoveryEvent::Discovered { device } | DiscoveryEvent::Updated { device } => device,
        DiscoveryEvent::MulticastFailed => {
            ui.log(
                Category::Discovery,
                "Multicast stopped, no longer hearing announcements",
            );
            return;
        }
    };
    discovery::refresh_paired_channels(ui, &mut storage.paired, discovery, &device.fingerprint);

    let DiscoveryEvent::Discovered { device } = event else {
        // Re-confirmations update the store silently.
        return;
    };
    let host = device
        .http()
        .map(|http| http.host.as_str())
        .unwrap_or("unknown address");
    ui.log(
        Category::Discovery,
        &format!("{} ({host})", sanitize::single_line(&device.alias)),
    );
}

/// The status line: the progress bar of the running transfer.
fn render_progress(ui: &mut Ui, send: &mut Option<SendState>) {
    let Some(send) = send else {
        ui.set_status(None);
        return;
    };
    let done = send.sent.load(Ordering::Relaxed);
    println!("SEND_PROGRESS:{}:{}", done, send.total_bytes);
}

#[derive(Default)]
struct ReceiveProgress {
    total: u64,
    files: HashMap<String, Arc<AtomicU64>>,
    failures: HashMap<String, (PathBuf, String)>,
    expected_files: usize,
    received_files: usize,
    in_flight: usize,
    end: Option<SessionEndReasonV2>,
    sender: Option<SenderTarget>,
}

struct ReceiveFileResult {
    file_id: String,
    path: PathBuf,
    bytes: Arc<AtomicU64>,
    result: Result<(), String>,
}

impl ReceiveProgress {
    fn report(&self, session_id: &str) {
        if self.end == Some(SessionEndReasonV2::Cancelled) {
            return;
        }
        let done: u64 = self.files.values().map(|p| p.load(Ordering::Relaxed)).sum();
        println!("RECEIVE_PROGRESS:{}:{}:{}", session_id, done.min(self.total), self.total);
    }

    fn start_file(&mut self, file_id: String) -> Arc<AtomicU64> {
        let bytes = Arc::new(AtomicU64::new(0));
        self.failures.remove(&file_id);
        self.files.insert(file_id, bytes.clone());
        self.in_flight += 1;
        bytes
    }

    fn complete_file(&mut self, file: ReceiveFileResult) -> Option<PathBuf> {
        self.in_flight -= 1;
        // 同一个文件的上一次保存结果可能晚于重传到达。
        if !self.files.get(&file.file_id).is_some_and(|bytes| Arc::ptr_eq(bytes, &file.bytes)) {
            return None;
        }
        match file.result {
            Ok(()) => {
                self.received_files += 1;
                Some(file.path)
            }
            Err(error) => {
                self.failures.insert(file.file_id, (file.path, error));
                None
            }
        }
    }
}

fn is_ip_allowed(ip_str: &str, allow_spec: Option<&str>, paired_contains: bool) -> bool {
    if paired_contains {
        return true;
    }
    let Some(spec) = allow_spec.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    if spec == "*" {
        return true;
    }
    let Ok(Some(peer)) = ScopedIp::parse(ip_str.trim()) else {
        return false;
    };
    let canonical = peer.ip.to_canonical();
    spec.split(',').map(str::trim).any(|item| {
        if item == "*" {
            return true;
        }
        if let Ok(Some(allowed)) = ScopedIp::parse(item) {
            if allowed.matches(peer) {
                return true;
            }
            if allowed.scope.is_some() {
                return false;
            }
            let allowed_canonical = allowed.ip.to_canonical();
            if canonical.is_loopback() && allowed_canonical.is_loopback() {
                return true;
            }
            if allowed_canonical.is_loopback()
                && let IpAddr::V4(v4) = canonical
                && localsend::util::interface::local_interface_addresses(
                    &localsend::util::interface::InterfaceFilter::default(),
                )
                .is_ok_and(|addrs| addrs.contains(&v4))
            {
                return true;
            }
        }
        false
    })
}

#[derive(Debug, PartialEq, Eq)]
enum AuthCommand {
    Grant(String),
    Revoke(String),
    Cancel(String),
}

fn parse_auth_command(line: &str) -> Option<AuthCommand> {
    let trimmed = line.trim();
    if let Some(token) = trimmed.strip_prefix("GRANT ") {
        let token = token.trim();
        if !token.is_empty() && token.len() <= 256 && !token.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
            return Some(AuthCommand::Grant(token.to_string()));
        }
    } else if let Some(token) = trimmed.strip_prefix("REVOKE ") {
        let token = token.trim();
        if !token.is_empty() && token.len() <= 256 && !token.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
            return Some(AuthCommand::Revoke(token.to_string()));
        }
    } else if let Some(id) = trimmed.strip_prefix("CANCEL ")
        && uuid::Uuid::parse_str(id).is_ok()
    {
        return Some(AuthCommand::Cancel(id.to_string()));
    }
    None
}

async fn next_receive_event(
    server_rx: &mut mpsc::Receiver<ServerEventV2>,
    queued_prepare: &mut Option<ServerEventV2>,
    session_in_progress: bool,
) -> Option<ServerEventV2> {
    if !session_in_progress && let Some(event) = queued_prepare.take() {
        return Some(event);
    }

    while let Some(event) = server_rx.recv().await {
        if session_in_progress && matches!(event, ServerEventV2::PrepareUpload { .. }) {
            *queued_prepare = Some(event);
        } else {
            return Some(event);
        }
    }
    None
}

/// Runs the CLI in headless receive mode (no TTY/raw mode required).
pub(super) async fn run_receive(
    storage: Repository,
    auto_accept_from: Option<String>,
    auth_stdin: bool,
    received_paths_hex: bool,
) -> anyhow::Result<()> {
    anyhow::ensure!(!received_paths_hex || storage.destination.to_str().is_some(), "Invalid UTF-8 receive destination");
    let max_session_bytes = match std::env::var("DESKSEND_MAX_RECEIVE_BYTES") {
        Ok(value) => Some(value.parse::<u64>()?),
        Err(std::env::VarError::NotPresent) => None,
        Err(err) => return Err(err.into()),
    };
    let limits = V2Limits { require_token: auth_stdin, max_session_bytes, ..V2Limits::default() };
    let identity = storage.identity.clone();
    let (results_tx, mut results_rx) = mpsc::channel::<(String, ReceiveFileResult)>(64);
    let Network {
        server,
        server_stop_tx,
        server_tx: _,
        mut server_rx,
        discovery,
        mut discovery_rx,
        discovery_stop_tx,
    } = start_network(&identity, limits).await?;

    let mut auth_rx = if auth_stdin {
        let (tx, rx) = mpsc::channel::<AuthCommand>(64);
        std::thread::spawn(move || {
            let stdin = std::io::stdin();
            let mut input = stdin.lock();
            while let Ok(Some(line)) = util::read_bounded_line(&mut input, 1024) {
                if let Some(cmd) = parse_auth_command(&line)
                    && tx.blocking_send(cmd).is_err()
                {
                    break;
                }
            }
        });
        Some(rx)
    } else {
        None
    };

    println!("LOCALSEND_RECEIVER_READY port={} dest={}", server.port(), storage.destination.display());

    let mut progress: HashMap<String, ReceiveProgress> = HashMap::new();
    let mut queued_prepare = None;
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let result = loop {
        tokio::select! {
            auth_cmd = async {
                match auth_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                match auth_cmd {
                    Some(AuthCommand::Grant(token)) => {
                        server.grant_v2_token(token).await;
                    }
                    Some(AuthCommand::Revoke(token)) => {
                        server.revoke_v2_token(&token).await;
                    }
                    Some(AuthCommand::Cancel(session_id)) => {
                        if progress.get(&session_id).is_some_and(|state| state.end.is_none())
                            && server.cancel_v2_session(&session_id).await
                        {
                            let sender = progress.get(&session_id).and_then(|state| state.sender.clone());
                            end_receive_session(&mut progress, &session_id, SessionEndReasonV2::Cancelled);
                            if let Some(sender) = sender {
                                let identity = identity.clone();
                                tokio::spawn(async move {
                                    sender.notify_cancel(&identity, &session_id).await;
                                });
                            }
                        }
                    }
                    // 授权管道的写端属于父进程，关闭后应释放监听端口。
                    None => break Ok(()),
                }
            }
            _ = tick.tick() => {
                for (sid, state) in &progress {
                    state.report(sid);
                }
            }
            _ = tokio::signal::ctrl_c() => {
                break Ok(());
            }
            // 先输出上一批的结束消息和文件结果，再接受下一批。已有文件结果格式不含会话 ID。
            Some(event) = next_receive_event(&mut server_rx, &mut queued_prepare, !progress.is_empty()) => {
                match event {
                    ServerEventV2::Register { ip, info } => {
                        discovery::device_confirmed(
                            &discovery,
                            &storage.identity.fingerprint,
                            ip.to_string(),
                            info,
                        );
                    }
                    ServerEventV2::PrepareUpload {
                        session_id,
                        ip,
                        info,
                        cert_fingerprint,
                        files,
                        pin_tag,
                        token_authenticated,
                        decision_tx,
                    } => {
                        let has_client_cert = cert_fingerprint.is_some();
                        let fp = cert_fingerprint.unwrap_or_else(|| info.fingerprint.clone());
                        let paired = !auth_stdin && storage.paired.contains(&fp);
                        let ip_str = ip.to_string();
                        let authorized = (!auth_stdin || (has_client_cert && token_authenticated && pin_tag.is_some()))
                            && is_ip_allowed(&ip_str, auto_accept_from.as_deref(), paired);
                        let total = files.values().try_fold(0u64, |sum, file| sum.checked_add(file.size));
                        if let (true, Some(total)) = (authorized, total) {
                            let ids: HashSet<String> = files.keys().cloned().collect();
                            if decision_tx.send(PrepareUploadDecisionV2::Accept(ids)).is_ok() {
                                match pin_tag.as_deref() {
                                    Some(tag) => println!(
                                        "RECEIVE_SESSION_STARTED:{}:{}:{}:tok={}",
                                        session_id,
                                        ip,
                                        files.len(),
                                        tag
                                    ),
                                    None => println!(
                                        "RECEIVE_SESSION_STARTED:{}:{}:{}",
                                        session_id,
                                        ip,
                                        files.len()
                                    ),
                                }
                                let state = ReceiveProgress {
                                    total,
                                    expected_files: files.len(),
                                    sender: auth_stdin.then(|| SenderTarget {
                                        host: ip_str,
                                        port: info.port,
                                        protocol: info.protocol,
                                        fingerprint: fp,
                                    }),
                                    ..Default::default()
                                };
                                state.report(&session_id);
                                progress.insert(session_id, state);
                            }
                        } else {
                            let _ = decision_tx.send(PrepareUploadDecisionV2::Decline);
                            println!("RECEIVE_DECLINED:{}", ip);
                        }
                    }
                    ServerEventV2::FileUpload {
                        session_id,
                        file_id,
                        file,
                        target_tx,
                    } => {
                        let Some(state) = progress.get_mut(&session_id).filter(|state| state.end.is_none()) else {
                            continue;
                        };
                        let path = match util::unique_nested_path(&storage.destination, &file.file_name, received_paths_hex) {
                            Ok(path) => path,
                            Err(err) => {
                                state.files.remove(&file_id);
                                state.failures.insert(file_id, (PathBuf::new(), err.to_string()));
                                continue;
                            }
                        };
                        let (result_tx, result_rx) = oneshot::channel::<Result<(), String>>();
                        let bytes = state.start_file(file_id.clone());
                        let (progress_tx, mut progress_rx) = mpsc::channel::<u64>(16);
                        let final_bytes = bytes.clone();
                        let file_size = file.size;
                        let progress_task = tokio::spawn(async move {
                            while let Some(written) = progress_rx.recv().await {
                                bytes.store(written, Ordering::Relaxed);
                            }
                        });
                        let results_tx = results_tx.clone();
                        let result_path = path.clone();
                        tokio::spawn(async move {
                            let result = match result_rx.await {
                                Ok(r) => r,
                                Err(_) => Err("Upload aborted".to_string()),
                            };
                            progress_task.abort();
                            let _ = progress_task.await;
                            if result.is_ok() {
                                final_bytes.store(file_size, Ordering::Relaxed);
                            }
                            let _ = results_tx
                                .send((session_id, ReceiveFileResult {
                                    file_id,
                                    path: result_path,
                                    bytes: final_bytes,
                                    result,
                                }))
                                .await;
                        });
                        let target = FileUploadTarget::StagedPath { path, result_tx, progress_tx: Some(progress_tx) };
                        let _ = target_tx.send(target);
                    }
                    ServerEventV2::SessionEnd { session_id, reason } => {
                        end_receive_session(&mut progress, &session_id, reason);
                    }
                    ServerEventV2::PrepareUploadAborted { session_id } => {
                        end_receive_session(&mut progress, &session_id, SessionEndReasonV2::Cancelled);
                    }
                    ServerEventV2::CancelReceived { .. } => {}
                    ServerEventV2::ListenerFailed { error } => break Err(anyhow::anyhow!("Receiver listener stopped: {error}")),
                }
            }
            Some((session_id, file)) = results_rx.recv() => {
                let Some(state) = progress.get_mut(&session_id) else {
                    continue;
                };
                let path = state.complete_file(file);
                state.report(&session_id);
                if let Some(path) = path {
                    if !received_paths_hex {
                        println!("RECEIVED_FILE:{}", path.display());
                    } else if let Some(path) = path.to_str() {
                        println!("RECEIVED_FILE_HEX:{}", util::encode_path_hex(path));
                    } else {
                        println!("RECEIVE_FILE_FAILED:invalid UTF-8 path");
                    }
                }
                finish_receive_session_if_drained(&mut progress, &session_id);
            }
            Some(_disc) = discovery_rx.recv() => {}
        }
    };

    stop_network(&server, Some(server_stop_tx), &discovery, discovery_stop_tx).await;
    result
}

fn end_receive_session(
    progress: &mut HashMap<String, ReceiveProgress>,
    session_id: &str,
    reason: SessionEndReasonV2,
) {
    if let Some(state) = progress.get_mut(session_id).filter(|state| state.end.is_none()) {
        state.end = Some(reason);
        state.report(session_id);
        finish_receive_session_if_drained(progress, session_id);
    }
}

fn finish_receive_session_if_drained(progress: &mut HashMap<String, ReceiveProgress>, session_id: &str) {
    let Some(state) = progress.get(session_id).filter(|state| state.in_flight == 0) else {
        return;
    };
    let Some(reason) = state.end else {
        return;
    };
    let state = progress.remove(session_id).unwrap();
    match reason {
        SessionEndReasonV2::Finished => {
            // 到会话结束时还存在的失败才是文件的最终结果。
            for (path, error) in state.failures.values() {
                println!("RECEIVE_FILE_FAILED:{}:{}", sanitize::single_line(&path.to_string_lossy()), sanitize::single_line(error));
            }
            for _ in (state.received_files + state.failures.len())..state.expected_files {
                println!("RECEIVE_FILE_FAILED::Upload ended without a file result");
            }
            println!("RECEIVE_SESSION_FINISHED:{session_id}");
        }
        SessionEndReasonV2::Cancelled => println!("RECEIVE_SESSION_CANCELLED:{session_id}"),
    }
}

#[cfg(test)]
mod tests {
    use super::{AuthCommand, ReceiveFileResult, ReceiveProgress, ServerEventV2, SessionEndReasonV2, end_receive_session, finish_receive_session_if_drained, mpsc, next_receive_event, oneshot, parse_auth_command};
    use localsend::http::dto_v2::RegisterDtoV2;
    use localsend::http::server::PeerIp;
    use localsend::model::discovery::ProtocolType;

    #[test]
    fn receive_allowlist_matches_only_the_requested_ipv6_scope() {
        assert!(super::is_ip_allowed("fe80::1%3", Some("fe80::1%3"), false));
        assert!(!super::is_ip_allowed("fe80::1%2", Some("fe80::1%3"), false));
        assert!(super::is_ip_allowed("fe80::1%3", Some("fe80::1"), false));
        assert!(super::is_ip_allowed("::ffff:192.0.2.1", Some("192.0.2.1"), false));
    }
    #[test]
    fn parse_auth_command_handles_valid_and_invalid_lines() {
        assert_eq!(
            parse_auth_command("GRANT deadbeef0123\r\n"),
            Some(AuthCommand::Grant("deadbeef0123".to_string()))
        );
        assert_eq!(
            parse_auth_command("  REVOKE abc  "),
            Some(AuthCommand::Revoke("abc".to_string()))
        );
        assert_eq!(parse_auth_command("GRANT   "), None);
        assert_eq!(parse_auth_command("REVOKE"), None);
        assert_eq!(parse_auth_command("UNKNOWN abc"), None);
    }

    #[test]
    fn cancelling_receive_waits_for_started_files_only() {
        let mut state = ReceiveProgress::default();
        let bytes = state.start_file("started".into());
        let mut progress = std::collections::HashMap::from([("first".into(), state)]);

        end_receive_session(&mut progress, "first", SessionEndReasonV2::Cancelled);
        assert_eq!(progress["first"].end, Some(SessionEndReasonV2::Cancelled));
        let path = progress.get_mut("first").unwrap().complete_file(ReceiveFileResult {
            file_id: "started".into(), path: "completed.txt".into(), bytes, result: Ok(()),
        });
        assert_eq!(path.unwrap(), std::path::Path::new("completed.txt"));
        finish_receive_session_if_drained(&mut progress, "first");
        assert!(!progress.contains_key("first"));
    }

    #[test]
    fn earlier_failed_attempt_does_not_override_successful_retry() {
        for failure_arrives_first in [true, false] {
            let mut state = ReceiveProgress::default();
            let bytes = state.start_file("file".into());
            let mut failed = Some(ReceiveFileResult {
                file_id: "file".into(), path: "first-attempt.txt".into(), bytes,
                result: Err("Checksum mismatch".into()),
            });
            if failure_arrives_first {
                assert!(state.complete_file(failed.take().unwrap()).is_none());
                assert_eq!(state.failures.len(), 1);
            }
            let bytes = state.start_file("file".into());
            let path = state.complete_file(ReceiveFileResult {
                file_id: "file".into(), path: "retry.txt".into(), bytes, result: Ok(()),
            });
            assert_eq!(path.unwrap(), std::path::Path::new("retry.txt"));
            if let Some(failed) = failed {
                assert!(state.complete_file(failed).is_none());
            }
            assert!(state.failures.is_empty());
            assert_eq!(state.in_flight, 0);
        }
    }

    #[tokio::test]
    async fn next_prepare_waits_for_previous_receive_results() {
        let (tx, mut rx) = mpsc::channel(2);
        let (decision_tx, _decision_rx) = oneshot::channel();
        tx.send(ServerEventV2::PrepareUpload {
            session_id: "next".into(),
            ip: PeerIp { ip: "127.0.0.1".parse().unwrap(), scope_id: None },
            info: RegisterDtoV2 {
                alias: "test".into(),
                version: "2.2".into(),
                device_model: None,
                device_type: None,
                fingerprint: "test".into(),
                port: 53318,
                protocol: ProtocolType::Https,
                download: false,
            },
            cert_fingerprint: None,
            files: Default::default(),
            pin_tag: None,
            token_authenticated: false,
            decision_tx,
        }).await.unwrap();
        tx.send(ServerEventV2::SessionEnd {
            session_id: "previous".into(),
            reason: SessionEndReasonV2::Finished,
        }).await.unwrap();

        let mut queued = None;
        let end = next_receive_event(&mut rx, &mut queued, true).await;
        assert!(matches!(end, Some(ServerEventV2::SessionEnd { session_id, .. }) if session_id == "previous"));
        let waiting = next_receive_event(&mut rx, &mut queued, true);
        assert!(tokio::time::timeout(std::time::Duration::ZERO, waiting).await.is_err());
        let next = next_receive_event(&mut rx, &mut queued, false).await;
        assert!(matches!(next, Some(ServerEventV2::PrepareUpload { session_id, .. }) if session_id == "next"));
    }
}

