use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use base64::Engine;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use gateterm_protocol::{AttachMode, CONTROL_CHANNEL, ClientMsg, Frame, ServerMsg, TermColors};
use tokio::sync::mpsc;

use crate::app::AppState;
use crate::session::pty::{Session, SessionOutput, Viewport};

const COALESCE_MAX: usize = 64 * 1024;

/// Byte and geometry progress are independent: resizing need not emit output.
#[derive(Default)]
struct OutputWatermark {
    seq: u64,
    resize_revision: u64,
}

/// 依据水位线裁剪广播消息:去掉已经通过 replay/resync 送达客户端的前缀。
/// 返回需要发送的字节(None = 整条已覆盖);推进水位线到 end_seq。
fn trim_by_watermark(watermark: &mut u64, end_seq: u64, bytes: &[u8]) -> Option<Vec<u8>> {
    let start = end_seq.saturating_sub(bytes.len() as u64);
    if end_seq <= *watermark {
        return None; // 完全在已送达范围内,水位线不动
    }
    let skip = watermark.saturating_sub(start) as usize;
    *watermark = end_seq;
    Some(bytes[skip..].to_vec())
}

pub(crate) fn control_frame(msg: &ServerMsg) -> Message {
    Message::Binary(
        Frame::new(CONTROL_CHANNEL, serde_json::to_vec(msg).unwrap())
            .encode()
            .into(),
    )
}

/// 告知这个 channel 会话的权威尺寸。返回 false 表示连接已断。
async fn send_resized(out: &mpsc::Sender<Message>, channel: u32, (cols, rows): (u16, u16)) -> bool {
    out.send(control_frame(&ServerMsg::Resized {
        channel,
        cols,
        rows,
    }))
    .await
    .is_ok()
}

/// 发送一次完整的 resync:快照 → Resized → ResyncBegin → 重绘帧 → ResyncEnd{seq},
/// 并把水位线推进到快照的 end_seq。任意一步发送失败则返回 false(调用方应结束泵)。
async fn send_resync(
    session: &Arc<Session>,
    channel: u32,
    out: &mpsc::Sender<Message>,
    watermark: &mut OutputWatermark,
) -> bool {
    let snap = session.snapshot();
    // 重绘是整屏的,客户端必须先按重绘所用的尺寸调整,再吃这一帧(G6)
    if !send_resized(out, channel, (snap.cols, snap.rows)).await {
        return false;
    }
    if out
        .send(control_frame(&ServerMsg::ResyncBegin { channel }))
        .await
        .is_err()
    {
        return false;
    }
    if out
        .send(Message::Binary(
            Frame::new(channel, snap.repaint).encode().into(),
        ))
        .await
        .is_err()
    {
        return false;
    }
    if out
        .send(control_frame(&ServerMsg::ResyncEnd {
            channel,
            seq: snap.end_seq,
        }))
        .await
        .is_err()
    {
        return false;
    }
    *watermark = OutputWatermark {
        seq: snap.end_seq,
        resize_revision: snap.resize_revision,
    };
    true
}

/// 追踪某条附着通道是否有尚未闭合的 Bracketed Paste (`\x1b[200~` 已写入但尚未写入 `\x1b[201~`)。
/// 当客户端在粘贴中途断连或 detach 时自动补发 `\x1b[201~`,防止 shell / Agent 卡死在粘贴模式。
#[derive(Default, Debug, Clone)]
pub(crate) struct BracketedPasteTracker {
    open: bool,
    tail: Vec<u8>,
}

impl BracketedPasteTracker {
    const START: &'static [u8] = b"\x1b[200~";
    const END: &'static [u8] = b"\x1b[201~";

    pub(crate) fn feed(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let mut buf = Vec::with_capacity(self.tail.len() + data.len());
        buf.extend_from_slice(&self.tail);
        buf.extend_from_slice(data);

        let mut i = 0;
        while i + 6 <= buf.len() {
            if &buf[i..i + 6] == Self::START {
                self.open = true;
                i += 6;
            } else if &buf[i..i + 6] == Self::END {
                self.open = false;
                i += 6;
            } else {
                i += 1;
            }
        }
        let keep_from = buf.len().saturating_sub(5);
        self.tail.clear();
        self.tail.extend_from_slice(&buf[keep_from..]);
    }

    pub(crate) fn is_open(&self) -> bool {
        self.open
    }
}

struct Attachment {
    session: Arc<Session>,
    /// 本 attach 在会话尺寸表里的席位:Attachment 一旦从 map 里移除(detach、
    /// 或连接结束时整张表被 drop),它跟着析构,会话尺寸自动重算。
    viewport: Viewport,
    pump: tokio::task::JoinHandle<()>,
    paste_tracker: BracketedPasteTracker,
}

impl Drop for Attachment {
    fn drop(&mut self) {
        self.pump.abort();
        if self.paste_tracker.is_open() {
            let _ = self.session.write_input(b"\x1b[201~");
        }
    }
}

#[derive(Default)]
struct ConnState {
    attachments: HashMap<u32, Attachment>,
}

pub async fn run(socket: WebSocket, state: AppState) {
    let (sink, stream) = socket.split();
    // 所有出站消息统一走 out 队列(容量 64,写端在慢客户端上自然阻塞)
    let (out, out_rx) = mpsc::channel::<Message>(64);
    let writer = tokio::spawn(write_loop(sink, out_rx));

    // 会话事件推送
    let mut events = state.manager.events();
    let out_events = out.clone();
    let event_task = tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(msg) => {
                    if out_events.send(control_frame(&msg)).await.is_err() {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
    });

    let mut conn = ConnState::default();
    read_loop(stream, &state, &out, &mut conn).await;

    drop(conn.attachments);
    event_task.abort();
    drop(out);
    let _ = writer.await;
}

const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(30);
const READ_TIMEOUT: Duration = Duration::from_secs(90);

/// 每 30s 主动发一个 Ping,让中间的代理/负载均衡不至于因为连接"看起来空闲"
/// 而把它掐断;同时给 read_loop 的 90s 超时判活打个底(客户端的 Pong 会重置
/// 那个超时——见 read_loop 的注释)。
async fn write_loop(mut sink: SplitSink<WebSocket, Message>, mut rx: mpsc::Receiver<Message>) {
    let mut keepalive = tokio::time::interval_at(
        tokio::time::Instant::now() + KEEPALIVE_INTERVAL,
        KEEPALIVE_INTERVAL,
    );
    loop {
        tokio::select! {
            msg = rx.recv() => {
                match msg {
                    Some(msg) => {
                        if sink.send(msg).await.is_err() {
                            break;
                        }
                    }
                    None => break,
                }
            }
            _ = keepalive.tick() => {
                if sink.send(Message::Ping(Vec::new().into())).await.is_err() {
                    break;
                }
            }
        }
    }
    let _ = sink.close().await;
}

async fn read_loop(
    mut stream: SplitStream<WebSocket>,
    state: &AppState,
    out: &mpsc::Sender<Message>,
    conn: &mut ConnState,
) {
    loop {
        // 90s 内一帧都没收到(包括 Pong)就认为连接已经死了:pumps 由 run()
        // 里既有的清理逻辑负责收尾,这里只需要退出、让上层做 abort/drop。
        let next = match tokio::time::timeout(READ_TIMEOUT, stream.next()).await {
            Ok(next) => next,
            Err(_) => break,
        };
        let Some(Ok(msg)) = next else { break };
        let Message::Binary(data) = msg else { continue };
        let Ok(frame) = Frame::decode(&data) else {
            continue;
        };
        if frame.channel == CONTROL_CHANNEL {
            match serde_json::from_slice::<ClientMsg>(&frame.payload) {
                Ok(msg) => handle_control(msg, state, out, conn).await,
                Err(e) => {
                    tracing::warn!(error = %e, "malformed control message");
                    send_err(out, "malformed control message").await;
                }
            }
        } else {
            match conn.attachments.get_mut(&frame.channel) {
                Some(a) => {
                    a.paste_tracker.feed(&frame.payload);
                    if let Err(e) = a.session.write_input(&frame.payload) {
                        tracing::warn!(channel = frame.channel, error = %e, "session input failed");
                        send_err_ch(out, &format!("session input failed: {e:#}"), frame.channel)
                            .await;
                    } else {
                        a.session.note_input(a.viewport.id());
                        if !frame.payload.is_empty() {
                            for updated in state
                                .agent_sessions
                                .on_terminal_input(a.session.id, &frame.payload)
                            {
                                state.manager.publish(updated.to_msg());
                            }
                        }
                    }
                }
                None => send_err_ch(out, "no such channel", frame.channel).await,
            }
        }
    }
}

async fn send_err(out: &mpsc::Sender<Message>, message: &str) {
    let _ = out
        .send(control_frame(&ServerMsg::Error {
            message: message.into(),
            channel: None,
        }))
        .await;
}

/// 带 channel 上下文的错误:attach/detach/resize/input 失败时用这个,
/// 客户端才能把错误关联到具体的 channel(比如据此关闭对应的终端页面)。
async fn send_err_ch(out: &mpsc::Sender<Message>, message: &str, channel: u32) {
    let _ = out
        .send(control_frame(&ServerMsg::Error {
            message: message.into(),
            channel: Some(channel),
        }))
        .await;
}

async fn handle_control(
    msg: ClientMsg,
    state: &AppState,
    out: &mpsc::Sender<Message>,
    conn: &mut ConnState,
) {
    match msg {
        ClientMsg::Hello { .. } => send_err(out, "already authenticated").await,
        ClientMsg::ListSessions => {
            let _ = out
                .send(control_frame(&ServerMsg::Sessions {
                    sessions: state.manager.list(),
                }))
                .await;
        }
        ClientMsg::NewSession { name, command, cwd } => {
            match state.manager.create(name, command, cwd) {
                Ok(s) => tracing::info!(session = s.id, "new-session ok"),
                Err(e) => {
                    tracing::error!(error = %e, "new-session failed");
                    send_err(out, &format!("spawn failed: {e:#}")).await;
                }
            }
            // 成功时 Created 事件经事件推送到达客户端
        }
        ClientMsg::KillSession { id } => {
            if !state.manager.kill(id) {
                tracing::warn!(session = id, "kill-session: no such session");
                send_err(out, "no such session").await;
            }
        }
        ClientMsg::RenameSession { id, name } => {
            if !state.manager.rename(id, &name) {
                send_err(out, "no such session").await;
            }
        }
        ClientMsg::Preview { id } => match state.manager.get(id) {
            Some(session) => {
                let snap = session.snapshot();
                let data = base64::engine::general_purpose::STANDARD.encode(snap.repaint);
                let _ = out
                    .send(control_frame(&ServerMsg::PreviewData { id, data }))
                    .await;
            }
            None => send_err(out, "no such session").await,
        },
        ClientMsg::Attach {
            id,
            channel,
            last_seq,
            cols,
            rows,
            colors,
        } => {
            if channel == CONTROL_CHANNEL || conn.attachments.contains_key(&channel) {
                return send_err_ch(out, "channel unavailable", channel).await;
            }
            let Some(session) = state.manager.get(id) else {
                tracing::warn!(session = id, channel, "attach: no such session");
                return send_err_ch(out, "no such session", channel).await;
            };
            // 先登记尺寸诉求再订阅:这次 attach 引起的尺寸变化广播给已有的
            // attach 就够了,本端的权威尺寸由下面的 resized 一并带出去。
            let viewport = session.viewport(cols, rows);
            if let Some(colors) = &colors {
                set_default_colors(&session, colors, channel);
            }
            let rx = session.subscribe(); // 先订阅再快照,不丢中间字节

            // 决定 replay 还是 resync,并发送恢复数据
            let replay = last_seq.and_then(|seq| session.replay_snapshot_from(seq));
            let (mode, seq) = match &replay {
                Some(replay) => (AttachMode::Replay, replay.end_seq),
                None => (AttachMode::Resync, 0), // resync 的权威 seq 在 ResyncEnd 里
            };
            let _ = out
                .send(control_frame(&ServerMsg::Attached { channel, seq, mode }))
                .await;
            let mut watermark = OutputWatermark::default();
            match replay {
                Some(replay) => {
                    // 权威尺寸未必是本端请求的那个(取决于 window-size 策略),
                    // 画面字节之前先告诉客户端该按多大渲染(G6)
                    send_resized(out, channel, (replay.cols, replay.rows)).await;
                    if !replay.bytes.is_empty() {
                        let _ = out
                            .send(Message::Binary(
                                Frame::new(channel, replay.bytes).encode().into(),
                            ))
                            .await;
                    }
                    watermark = OutputWatermark {
                        seq: replay.end_seq,
                        resize_revision: replay.resize_revision,
                    };
                }
                // resync 自带 resized(见 send_resync)
                None => {
                    send_resync(&session, channel, out, &mut watermark).await;
                }
            }

            let pump = tokio::spawn(pump_output(
                channel,
                id,
                viewport.id(),
                session.clone(),
                rx,
                out.clone(),
                watermark,
            ));
            conn.attachments.insert(
                channel,
                Attachment {
                    session,
                    viewport,
                    pump,
                    paste_tracker: BracketedPasteTracker::default(),
                },
            );
            for msg in state.agent_sessions.on_session_attached(id) {
                state.manager.publish(msg);
            }
        }
        ClientMsg::Detach { channel } => match conn.attachments.remove(&channel) {
            Some(_a) => {} // _a 在此析构 → pump abort + 未闭合粘贴补齐 + viewport 摘除 → 尺寸重算
            None => send_err_ch(out, "no such channel", channel).await,
        },
        ClientMsg::Resize {
            channel,
            cols,
            rows,
            colors,
        } => match conn.attachments.get(&channel) {
            Some(a) => {
                if let Some(colors) = &colors {
                    set_default_colors(&a.session, colors, channel);
                }
                if let Err(e) = a.viewport.set(cols, rows) {
                    tracing::warn!(channel, error = %e, "resize failed");
                    send_err_ch(out, &format!("resize failed: {e:#}"), channel).await;
                }
            }
            None => send_err_ch(out, "no such channel", channel).await,
        },
    }
}

/// 颜色写坏不影响 attach/resize 本身,只记日志:最坏是 OSC 10/11 没人回答。
fn set_default_colors(session: &Session, colors: &TermColors, channel: u32) {
    if let Err(e) = session.set_default_colors(colors) {
        tracing::warn!(channel, error = %e, "ignoring client colors");
    }
}

async fn send_clipboard(out: &mpsc::Sender<Message>, channel: u32, text: &str) -> bool {
    out.send(control_frame(&ServerMsg::Clipboard {
        channel,
        text: text.to_string(),
    }))
    .await
    .is_ok()
}

/// `attach` 是本 attach 的席位号(`Viewport::id`):剪贴板事件只转发 target 等于它的那条。
async fn pump_output(
    channel: u32,
    session_id: u64,
    attach: u64,
    session: Arc<Session>,
    mut rx: tokio::sync::broadcast::Receiver<SessionOutput>,
    out: mpsc::Sender<Message>,
    mut watermark: OutputWatermark,
) {
    use tokio::sync::broadcast::error::{RecvError, TryRecvError};
    loop {
        match rx.recv().await {
            Ok(SessionOutput::Data { end_seq, bytes }) => {
                // 合帧:非阻塞追加积压数据,单帧不超过 64 KiB;每条消息先过水位线去重
                let mut buf =
                    trim_by_watermark(&mut watermark.seq, end_seq, &bytes).unwrap_or_default();
                let mut exited = false;
                // tokio broadcast 只报告一次 Lagged:下一轮 try_recv()/recv() 会
                // 直接跳到间隙之后的数据,若不在这里显式 resync 就会静默丢字节。
                let mut lagged = false;
                let mut resized = None;
                // 合帧期间遇到的剪贴板事件:等本帧发出去之后再发
                let mut clips: Vec<Arc<str>> = Vec::new();
                loop {
                    match rx.try_recv() {
                        Ok(SessionOutput::Clipboard { target, text }) => {
                            if target == attach {
                                clips.push(text);
                            }
                        }
                        Ok(SessionOutput::Title { .. }) => {}
                        Ok(SessionOutput::Data { end_seq, bytes }) => {
                            let Some(trimmed) =
                                trim_by_watermark(&mut watermark.seq, end_seq, &bytes)
                            else {
                                continue;
                            };
                            if !buf.is_empty()
                                && buf.len() + trimmed.len() > COALESCE_MAX
                                && out
                                    .send(Message::Binary(
                                        Frame::new(channel, std::mem::take(&mut buf))
                                            .encode()
                                            .into(),
                                    ))
                                    .await
                                    .is_err()
                            {
                                return;
                            }
                            buf.extend_from_slice(&trimmed);
                        }
                        // 尺寸变化必须夹在正确的位置:它之前的字节按旧尺寸渲染,
                        // 之后的按新尺寸。先把已合的帧发出去,再发 resized。
                        Ok(SessionOutput::Resized {
                            cols,
                            rows,
                            revision,
                        }) => {
                            if revision <= watermark.resize_revision {
                                continue;
                            }
                            resized = Some((cols, rows, revision));
                            break;
                        }
                        Ok(SessionOutput::Exited) => {
                            exited = true;
                            break;
                        }
                        Err(TryRecvError::Empty) | Err(TryRecvError::Closed) => break,
                        Err(TryRecvError::Lagged(_)) => {
                            lagged = true;
                            break;
                        }
                    }
                }
                if !buf.is_empty()
                    && out
                        .send(Message::Binary(Frame::new(channel, buf).encode().into()))
                        .await
                        .is_err()
                {
                    return;
                }
                for text in clips {
                    if !send_clipboard(&out, channel, &text).await {
                        return;
                    }
                }
                if let Some((cols, rows, revision)) = resized {
                    if !send_resized(&out, channel, (cols, rows)).await {
                        return;
                    }
                    watermark.resize_revision = revision;
                }
                if exited {
                    let _ = out
                        .send(control_frame(&ServerMsg::SessionExited {
                            channel,
                            id: session_id,
                        }))
                        .await;
                    return;
                }
                if lagged {
                    // 排空剩余积压(非阻塞,与下方 outer Lagged 分支同语义):
                    // 途中遇到 Exited 直接通知退出并结束泵,不再走 resync。
                    loop {
                        match rx.try_recv() {
                            Ok(SessionOutput::Exited) => {
                                let _ = out
                                    .send(control_frame(&ServerMsg::SessionExited {
                                        channel,
                                        id: session_id,
                                    }))
                                    .await;
                                return;
                            }
                            // 丢弃的字节和途中的尺寸变化都由紧接着的 resync 兜底:
                            // 它带着当前的权威尺寸和整屏重绘(G6)。剪贴板事件
                            // 丢了就丢了:迟到的复制比没复制更让人困惑。
                            Ok(SessionOutput::Data { .. })
                            | Ok(SessionOutput::Resized { .. })
                            | Ok(SessionOutput::Title { .. })
                            | Ok(SessionOutput::Clipboard { .. }) => {
                                continue;
                            }
                            Err(TryRecvError::Lagged(_)) => continue,
                            Err(TryRecvError::Empty) | Err(TryRecvError::Closed) => break,
                        }
                    }
                    if !send_resync(&session, channel, &out, &mut watermark).await {
                        return;
                    }
                }
            }
            Ok(SessionOutput::Resized {
                cols,
                rows,
                revision,
            }) => {
                if revision <= watermark.resize_revision {
                    continue;
                }
                if !send_resized(&out, channel, (cols, rows)).await {
                    return;
                }
                watermark.resize_revision = revision;
            }
            Ok(SessionOutput::Clipboard { target, text }) => {
                if target == attach && !send_clipboard(&out, channel, &text).await {
                    return;
                }
            }
            Ok(SessionOutput::Title { .. }) => {}
            Ok(SessionOutput::Exited) => {
                let _ = out
                    .send(control_frame(&ServerMsg::SessionExited {
                        channel,
                        id: session_id,
                    }))
                    .await;
                return;
            }
            Err(RecvError::Lagged(_)) => {
                // 慢客户端:丢弃积压,resync 到最新画面。若排空过程中遇到 Exited,
                // 直接通知退出并结束泵,不再走 resync。
                loop {
                    match rx.try_recv() {
                        Ok(SessionOutput::Exited) => {
                            let _ = out
                                .send(control_frame(&ServerMsg::SessionExited {
                                    channel,
                                    id: session_id,
                                }))
                                .await;
                            return;
                        }
                        // 丢弃的字节和途中的尺寸变化都由紧接着的 resync 兜底:
                        // 它带着当前的权威尺寸和整屏重绘(G6)。
                        Ok(
                            SessionOutput::Data { .. }
                            | SessionOutput::Resized { .. }
                            | SessionOutput::Title { .. }
                            | SessionOutput::Clipboard { .. },
                        ) => continue,
                        Err(TryRecvError::Lagged(_)) => continue,
                        Err(TryRecvError::Empty) | Err(TryRecvError::Closed) => break,
                    }
                }
                if !send_resync(&session, channel, &out, &mut watermark).await {
                    return;
                }
            }
            Err(RecvError::Closed) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::pty::test_support;

    fn drain_frames(rx: &mut mpsc::Receiver<Message>) -> Vec<Frame> {
        let mut frames = Vec::new();
        while let Ok(Message::Binary(bytes)) = rx.try_recv() {
            frames.push(Frame::decode(&bytes).unwrap());
        }
        frames
    }

    #[tokio::test]
    async fn snapshot_suppresses_queued_resize_events_already_represented_by_its_geometry() {
        let session = test_support::session();
        let rx = session.subscribe();
        let viewport = session.viewport(100, 30);
        viewport.set(120, 40).unwrap();
        let (out, mut messages) = mpsc::channel(16);
        let mut watermark = OutputWatermark::default();
        assert!(send_resync(&session, 1, &out, &mut watermark).await);
        let snapshot = drain_frames(&mut messages);
        assert_eq!(
            serde_json::from_slice::<ServerMsg>(&snapshot[0].payload).unwrap(),
            ServerMsg::Resized {
                channel: 1,
                cols: 120,
                rows: 40
            }
        );

        let pump = pump_output(1, session.id, 0, session.clone(), rx, out, watermark);
        tokio::pin!(pump);
        assert!(futures_util::poll!(&mut pump).is_pending());
        assert!(
            drain_frames(&mut messages).is_empty(),
            "queued old geometry must not undo a snapshot resize"
        );
    }

    #[tokio::test]
    async fn coalescing_skips_snapshot_covered_resizes_between_covered_data() {
        let session = test_support::session();
        let rx = session.subscribe();
        test_support::output(&session, b"a");
        let viewport = session.viewport(100, 30);
        test_support::output(&session, b"b");
        viewport.set(120, 40).unwrap();
        let (out, mut messages) = mpsc::channel(16);
        let mut watermark = OutputWatermark::default();
        assert!(send_resync(&session, 1, &out, &mut watermark).await);
        drain_frames(&mut messages);
        test_support::output(&session, b"c");

        let pump = pump_output(1, session.id, 0, session.clone(), rx, out, watermark);
        tokio::pin!(pump);
        assert!(futures_util::poll!(&mut pump).is_pending());
        assert_eq!(drain_frames(&mut messages), [Frame::new(1, b"c".to_vec())]);
    }

    #[tokio::test]
    async fn new_resize_without_new_output_survives_snapshot_watermark() {
        let session = test_support::session();
        let rx = session.subscribe();
        let viewport = session.viewport(100, 30);
        let (out, mut messages) = mpsc::channel(16);
        let mut watermark = OutputWatermark::default();
        assert!(send_resync(&session, 1, &out, &mut watermark).await);
        drain_frames(&mut messages);
        viewport.set(120, 40).unwrap();

        let pump = pump_output(1, session.id, 0, session.clone(), rx, out, watermark);
        tokio::pin!(pump);
        assert!(futures_util::poll!(&mut pump).is_pending());
        let frames = drain_frames(&mut messages);
        assert_eq!(frames.len(), 1);
        assert_eq!(
            serde_json::from_slice::<ServerMsg>(&frames[0].payload).unwrap(),
            ServerMsg::Resized {
                channel: 1,
                cols: 120,
                rows: 40
            }
        );
    }

    #[tokio::test]
    async fn resize_during_blocked_resync_is_newer_than_the_captured_snapshot() {
        let session = test_support::session();
        let rx = session.subscribe();
        let viewport = session.viewport(100, 30);
        let (out, mut messages) = mpsc::channel(1);
        let mut watermark = OutputWatermark::default();
        let mut snapshot_frames = Vec::new();
        {
            let resync = send_resync(&session, 1, &out, &mut watermark);
            tokio::pin!(resync);
            assert!(futures_util::poll!(&mut resync).is_pending());
            viewport.set(120, 40).unwrap();
            loop {
                match futures_util::poll!(&mut resync) {
                    std::task::Poll::Ready(ok) => {
                        assert!(ok);
                        break;
                    }
                    std::task::Poll::Pending => snapshot_frames.extend(drain_frames(&mut messages)),
                }
            }
        }
        snapshot_frames.extend(drain_frames(&mut messages));
        assert_eq!(snapshot_frames.len(), 4);
        assert_eq!(
            serde_json::from_slice::<ServerMsg>(&snapshot_frames[0].payload).unwrap(),
            ServerMsg::Resized {
                channel: 1,
                cols: 100,
                rows: 30
            }
        );

        let (out, mut messages) = mpsc::channel(16);
        let pump = pump_output(1, session.id, 0, session.clone(), rx, out, watermark);
        tokio::pin!(pump);
        assert!(futures_util::poll!(&mut pump).is_pending());
        let frames = drain_frames(&mut messages);
        assert_eq!(frames.len(), 1);
        assert_eq!(
            serde_json::from_slice::<ServerMsg>(&frames[0].payload).unwrap(),
            ServerMsg::Resized {
                channel: 1,
                cols: 120,
                rows: 40
            }
        );
    }

    #[tokio::test]
    async fn clipboard_events_reach_only_the_targeted_attach() {
        let session = test_support::session();
        let (out_a, mut msgs_a) = mpsc::channel(16);
        let (out_b, mut msgs_b) = mpsc::channel(16);
        let pump_a = tokio::spawn(pump_output(
            1, session.id, 7, session.clone(), session.subscribe(), out_a, OutputWatermark::default(),
        ));
        let pump_b = tokio::spawn(pump_output(
            2, session.id, 8, session.clone(), session.subscribe(), out_b, OutputWatermark::default(),
        ));
        session.note_input(8);
        test_support::output(&session, b"\x1b]52;c;c2VjcmV0\x07");
        test_support::output(&session, b"z");

        let recv = |rx: &mut mpsc::Receiver<Message>| {
            let msg = rx.try_recv().ok()?;
            let Message::Binary(bytes) = msg else { return None };
            Some(Frame::decode(&bytes).unwrap())
        };
        for _ in 0..200 {
            if !msgs_b.is_empty() && !msgs_a.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let first_b = recv(&mut msgs_b).expect("b gets the clipboard");
        assert_eq!(first_b.channel, CONTROL_CHANNEL);
        assert_eq!(
            serde_json::from_slice::<ServerMsg>(&first_b.payload).unwrap(),
            ServerMsg::Clipboard { channel: 2, text: "secret".into() }
        );
        // a 的第一条就是后面的普通输出:剪贴板既没发给它,也没混进字节流
        let first_a = recv(&mut msgs_a).expect("a gets output");
        assert_eq!(first_a, Frame::new(1, b"z".to_vec()));
        pump_a.abort();
        pump_b.abort();
    }

    #[test]
    fn fully_covered_message_returns_none_and_leaves_watermark() {
        let mut watermark = 100u64;
        let bytes = b"hello".to_vec(); // covers [95, 100)
        let out = trim_by_watermark(&mut watermark, 100, &bytes);
        assert_eq!(out, None);
        assert_eq!(watermark, 100);
    }

    #[test]
    fn partially_covered_message_trims_prefix_and_advances_watermark() {
        let mut watermark = 3u64;
        let bytes = b"abcde".to_vec(); // covers [0, 5); watermark at 3 means [0,3) already delivered
        let out = trim_by_watermark(&mut watermark, 5, &bytes);
        assert_eq!(out, Some(b"de".to_vec()));
        assert_eq!(watermark, 5);
    }

    #[test]
    fn fully_new_message_passes_through_whole_and_advances_watermark() {
        let mut watermark = 0u64;
        let bytes = b"xyz".to_vec(); // covers [0, 3), nothing delivered yet
        let out = trim_by_watermark(&mut watermark, 3, &bytes);
        assert_eq!(out, Some(b"xyz".to_vec()));
        assert_eq!(watermark, 3);
    }

    #[test]
    fn bracketed_paste_tracker_detects_unclosed_and_split_sequences() {
        let mut tracker = BracketedPasteTracker::default();
        assert!(!tracker.is_open());

        // Split start sequence across two frames
        tracker.feed(b"\x1b[2");
        assert!(!tracker.is_open());
        tracker.feed(b"00~hello world");
        assert!(tracker.is_open());

        // Split end sequence across two frames
        tracker.feed(b"\x1b[20");
        assert!(tracker.is_open());
        tracker.feed(b"1~");
        assert!(!tracker.is_open());

        // Multiple start/end in one frame leaves final state accurate
        tracker.feed(b"\x1b[200~a\x1b[201~\x1b[200~unclosed");
        assert!(tracker.is_open());
    }
}
