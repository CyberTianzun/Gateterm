use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: u64,
    pub name: String,
    pub cols: u16,
    pub rows: u16,
    pub created_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AttachMode {
    Replay,
    Resync,
}

/// 一个 agent 会话此刻在干什么。
///
/// 刻意只有六档 —— 它要驱动的是「列表上一个状态点」和「有没有人在等你」,不是
/// 一套动画。参考实现 clawd-on-desk 有十一档,那是桌宠的需要,对客户端中立的
/// 协议是负担(R13)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentState {
    Idle,
    Thinking,
    Working,
    /// **在等人**。这是整条链路里唯一必须精确的状态:客户端的「有事找你」全靠它。
    Waiting,
    Done,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionEventKind {
    Created,
    Renamed,
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ClientMsg {
    Hello { token: String, proto: u32 },
    ListSessions,
    /// `cwd` 是启动目录。之所以要它:客户端菜单里的启动项来自系统上已有终端的
    /// profile(见服务端 `launcher` 模块),而那些 profile 的"工作目录"和"命令"
    /// 是一体的 —— 只传 command 会把 Windows Terminal 的 `startingDirectory`、
    /// iTerm2 的 `Custom Directory` 悄悄丢掉,变成"读了配置但行为对不上"。
    /// 缺省 / 目录不存在时回落到服务端的默认启动目录。
    NewSession {
        name: Option<String>,
        command: Option<Vec<String>>,
        #[serde(default)]
        cwd: Option<String>,
    },
    KillSession { id: u64 },
    RenameSession { id: u64, name: String },
    Preview { id: u64 },
    /// `colors` 见 [`TermColors`]。新增可选字段(X4),旧客户端不发,不 bump proto。
    Attach {
        id: u64,
        channel: u32,
        last_seq: Option<u64>,
        cols: u16,
        rows: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        colors: Option<TermColors>,
    },
    Detach { channel: u32 },
    /// 主题变了而尺寸没变时,客户端也可以带着原尺寸和新 `colors` 发一次 resize。
    Resize {
        channel: u32,
        cols: u16,
        rows: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        colors: Option<TermColors>,
    },
}

/// 客户端渲染这个会话用的默认前景/背景色,`#rrggbb`。
///
/// 终端查询(OSC 10/11 问颜色、DSR 问光标、DA 问身份……)统一由服务端应答:
/// 应答要赶在发问的程序超时之前到,绕一圈网络经常赶不上,迟到的应答就成了
/// shell 的输入。光标、身份服务端自己知道,只有"客户端用什么颜色画"得由客户端
/// 告诉它。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermColors {
    pub fg: String,
    pub bg: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", from = "RawServerMsg")]
pub enum ServerMsg {
    /// `os` 是服务端的 `std::env::consts::OS`("windows" / "macos" / "linux" …)。
    /// 客户端需要它来决定键盘编码:Windows 上中间隔着 ConPTY,传统 VT 字节会
    /// 丢掉按键身份/修饰键。只有 win32_input_mode 为 true 时才能采用精确按键序列。旧服务端不发
    /// 这个字段,按缺省空串解析,客户端视为"未知"、维持原有编码。
    HelloOk {
        proto: u32,
        #[serde(default)]
        os: String,
        /// Windows 10 的系统 ConPTY 不支持精确按键包;显式为 false 时安全回退普通 VT。
        /// 若旧版 Windows 服务端省略了该字段,默认按 `os == "windows"` 启用。
        #[serde(default)]
        win32_input_mode: bool,
        /// 本机登录 Gateterm Cloud 后的 server_id。手机收到推送时用它找回本地保存的连接。
        /// 新增可选字段,旧客户端忽略,不 bump proto。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cloud_server_id: Option<String>,
    },
    /// `channel` 有值时表示这个错误是针对某个具体 channel 的操作(attach/
    /// detach/resize/input)失败;省略(None)表示连接级/会话级错误,序列化时
    /// 直接不出现这个字段(旧客户端按缺省 None 解析,兼容)。
    Error {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel: Option<u32>,
    },
    Sessions { sessions: Vec<SessionInfo> },
    SessionEvent { event: SessionEventKind, session: SessionInfo },
    /// data = base64 编码的 ANSI 重绘序列
    PreviewData { id: u64, data: String },
    /// seq 记账不变式(客户端必须遵守):
    ///
    /// 客户端只能从控制消息锚定 `last_seq` —— 要么是 `mode: Replay` 时自己发出的
    /// `last_seq`(重放数据不改变这个锚点,因为重放的字节本就是从该点续接的),
    /// 要么是 `ResyncEnd.seq`;此后每收到一条数据帧,把它的字节长度累加到
    /// `last_seq` 上。`Attached.seq` 只是"重放会在哪个 seq 结束"的参考信息,
    /// 绝不能被客户端当作锚点使用 —— 用它会与按字节推进的账本重复计数。
    Attached { channel: u32, seq: u64, mode: AttachMode },
    /// 会话的权威尺寸(G1)。pty 只有一个尺寸,而 `attach`/`resize` 只是本端的
    /// 尺寸诉求(G2);服务端按 window-size 策略归并所有 attach 之后用这条消息
    /// 通知每个 attach。客户端必须按这里的尺寸渲染,而不是自己请求的那个(G7)。
    Resized { channel: u32, cols: u16, rows: u16 },
    ResyncBegin { channel: u32 },
    /// resync 的权威锚点:重绘(repaint)字节是合成的,不计入 seq 账本;
    /// 客户端收到本消息后应把 `last_seq` 直接置为 `seq`,此后按数据帧字节长度累加。
    ResyncEnd { channel: u32, seq: u64 },
    SessionExited { channel: u32, id: u64 },
    /// 托管会话里的 coding agent 状态变了。
    ///
    /// 走 server→client 的新消息类型是兼容的(X2:客户端忽略未知 type),因此**不需要
    /// bump proto**。反方向(客户端回答一个 pending)刻意不走控制消息,而是
    /// `POST /api/agents/answer` —— 新增 client→server 类型按 X3 是破坏性变更,
    /// 为一个低频请求付「所有已打开页面全断」的代价不值。
    ///
    /// 只描述状态,不含任何窗口/标签/面板语义(R13):怎么渲染是客户端的事。
    AgentEvent {
        agent_id: String,
        /// agent 自己的会话标识(它在 hook payload 里给的 `session_id`)
        agent_session_id: String,
        /// 关联到的 gateterm 托管会话。目前恒有值 —— 拿不到关联的 hook 在鉴权那一层
        /// 就被挡掉了;留成 Option 是为了将来支持非托管会话时不必 bump proto(X4)。
        #[serde(default)]
        session: Option<u64>,
        state: AgentState,
        /// 有值表示正在等人回答,值是 `POST /api/agents/answer` 的自然键(C5/R5)。
        #[serde(default)]
        pending: Option<String>,
        /// 一行给人看的说明(在等什么/在跑什么工具)。展示用,客户端不解析。
        #[serde(default)]
        detail: Option<String>,
        #[serde(default, skip_serializing_if = "is_false")]
        unread_done: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        progress: Option<u8>,
    },
    /// 会话里的程序要求「复制到剪贴板」(OSC 52,或服务端在 Windows 上观察到会话内
    /// 进程写了系统剪贴板)。**只发给一个 attach**:最近一次向该会话输入过按键/鼠标
    /// 的那一端 —— 拖选复制、`/copy` 都是那一端的操作触发的。其他 attach 收不到,
    /// 断线重连的 replay 里也不会再出现(OSC 52 已从字节流里剥掉)。
    ///
    /// server→client 新类型,按 X2 旧客户端忽略,不 bump proto。
    Clipboard { channel: u32, text: String },
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
enum RawServerMsg {
    HelloOk {
        proto: u32,
        #[serde(default)]
        os: String,
        #[serde(default)]
        win32_input_mode: Option<bool>,
        #[serde(default)]
        cloud_server_id: Option<String>,
    },
    Error {
        message: String,
        #[serde(default)]
        channel: Option<u32>,
    },
    Sessions {
        sessions: Vec<SessionInfo>,
    },
    SessionEvent {
        event: SessionEventKind,
        session: SessionInfo,
    },
    PreviewData {
        id: u64,
        data: String,
    },
    Attached {
        channel: u32,
        seq: u64,
        mode: AttachMode,
    },
    Resized {
        channel: u32,
        cols: u16,
        rows: u16,
    },
    ResyncBegin {
        channel: u32,
    },
    ResyncEnd {
        channel: u32,
        seq: u64,
    },
    SessionExited {
        channel: u32,
        id: u64,
    },
    AgentEvent {
        agent_id: String,
        agent_session_id: String,
        #[serde(default)]
        session: Option<u64>,
        state: AgentState,
        #[serde(default)]
        pending: Option<String>,
        #[serde(default)]
        detail: Option<String>,
        #[serde(default)]
        unread_done: bool,
        #[serde(default)]
        progress: Option<u8>,
    },
    Clipboard {
        channel: u32,
        text: String,
    },
}

impl From<RawServerMsg> for ServerMsg {
    fn from(raw: RawServerMsg) -> Self {
        match raw {
            RawServerMsg::HelloOk {
                proto,
                os,
                win32_input_mode,
                cloud_server_id,
            } => {
                let win32_input_mode =
                    win32_input_mode.unwrap_or_else(|| os.eq_ignore_ascii_case("windows"));
                Self::HelloOk {
                    proto,
                    os,
                    win32_input_mode,
                    cloud_server_id,
                }
            }
            RawServerMsg::Error { message, channel } => Self::Error { message, channel },
            RawServerMsg::Sessions { sessions } => Self::Sessions { sessions },
            RawServerMsg::SessionEvent { event, session } => {
                Self::SessionEvent { event, session }
            }
            RawServerMsg::PreviewData { id, data } => Self::PreviewData { id, data },
            RawServerMsg::Attached { channel, seq, mode } => {
                Self::Attached { channel, seq, mode }
            }
            RawServerMsg::Resized {
                channel,
                cols,
                rows,
            } => Self::Resized {
                channel,
                cols,
                rows,
            },
            RawServerMsg::ResyncBegin { channel } => Self::ResyncBegin { channel },
            RawServerMsg::ResyncEnd { channel, seq } => Self::ResyncEnd { channel, seq },
            RawServerMsg::SessionExited { channel, id } => Self::SessionExited { channel, id },
            RawServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                session,
                state,
                pending,
                detail,
                unread_done,
                progress,
            } => Self::AgentEvent {
                agent_id,
                agent_session_id,
                session,
                state,
                pending,
                detail,
                unread_done,
                progress,
            },
            RawServerMsg::Clipboard { channel, text } => Self::Clipboard { channel, text },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_msg_wire_format() {
        let msg = ClientMsg::Attach {
            id: 3,
            channel: 1,
            last_seq: Some(42),
            cols: 80,
            rows: 24,
            colors: None,
        };
        let json = serde_json::to_value(&msg).unwrap();
        assert_eq!(json["type"], "attach");
        assert_eq!(json["last_seq"], 42);
        assert!(json.get("colors").is_none(), "absent colors must not be serialized");
        let back: ClientMsg = serde_json::from_value(json).unwrap();
        assert_eq!(back, msg);
    }

    #[test]
    fn hello_ok_roundtrips_disabled_input_capability() {
        let msg: ServerMsg = serde_json::from_str(
            r#"{"type":"hello-ok","proto":1,"os":"windows","win32_input_mode":false}"#,
        ).unwrap();
        let json = serde_json::to_value(msg).unwrap();
        assert_eq!(json["win32_input_mode"], false);
    }

    #[test]
    fn hello_ok_accepts_old_servers_and_reports_os() {
        let old: ServerMsg = serde_json::from_str(r#"{"type":"hello-ok","proto":1}"#).unwrap();
        assert_eq!(old, ServerMsg::HelloOk { proto: 1, os: String::new(), win32_input_mode: false, cloud_server_id: None });
        let old_win: ServerMsg =
            serde_json::from_str(r#"{"type":"hello-ok","proto":1,"os":"windows"}"#).unwrap();
        assert_eq!(
            old_win,
            ServerMsg::HelloOk {
                proto: 1,
                os: "windows".into(),
                win32_input_mode: true,
                cloud_server_id: None,
            }
        );
        let current = ServerMsg::HelloOk { proto: 1, os: "windows".into(), win32_input_mode: true, cloud_server_id: None };
        let json = serde_json::to_value(&current).unwrap();
        assert_eq!(json["os"], "windows");
        assert_eq!(serde_json::from_value::<ServerMsg>(json).unwrap(), current);
    }

    #[test]
    fn hello_ok_cloud_server_id_is_optional() {
        let none = ServerMsg::HelloOk { proto: 1, os: "macos".into(), win32_input_mode: false, cloud_server_id: None };
        assert!(serde_json::to_value(&none).unwrap().get("cloud_server_id").is_none());
        let some = ServerMsg::HelloOk { proto: 1, os: "macos".into(), win32_input_mode: false, cloud_server_id: Some("srv".into()) };
        let json = serde_json::to_value(&some).unwrap();
        assert_eq!(json["cloud_server_id"], "srv");
        assert_eq!(serde_json::from_value::<ServerMsg>(json).unwrap(), some);
    }

    #[test]
    fn agent_event_optional_unread_done_and_progress_roundtrip_and_omit_defaults() {
        let legacy: ServerMsg = serde_json::from_str(
            r#"{"type":"agent-event","agent_id":"claude-code","agent_session_id":"s1","session":1,"state":"idle"}"#,
        ).unwrap();
        let legacy_json = serde_json::to_value(&legacy).unwrap();
        assert!(legacy_json.get("unread_done").is_none());
        assert!(legacy_json.get("progress").is_none());

        let rich = ServerMsg::AgentEvent {
            agent_id: "cargo".into(),
            agent_session_id: "osc7501-1".into(),
            session: Some(1),
            state: AgentState::Idle,
            pending: None,
            detail: Some("done".into()),
            unread_done: true,
            progress: Some(42),
        };
        let json = serde_json::to_value(&rich).unwrap();
        assert_eq!(json["unread_done"], true);
        assert_eq!(json["progress"], 42);
        assert_eq!(serde_json::from_value::<ServerMsg>(json).unwrap(), rich);
    }

    #[test]
    fn fixtures_roundtrip() {
        let raw = include_str!("../fixtures/client-msgs.json");
        let msgs: Vec<ClientMsg> = serde_json::from_str(raw).unwrap();
        assert!(msgs.len() >= 5);
        let raw = include_str!("../fixtures/server-msgs.json");
        let msgs: Vec<ServerMsg> = serde_json::from_str(raw).unwrap();
        assert!(msgs.len() >= 5);
    }
}
