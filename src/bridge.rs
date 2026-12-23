//! 桥接核心：浏览器(WebSocket) ⇄ 本程序 ⇄ 串口转 WiFi 模块(TCP)
//!
//! 只搬运字节，不懂 Modbus。这里不碰界面，只通过 `Event` 往外报告发生了什么。
//!
//! 数据怎么流动：
//!
//! ```text
//! 浏览器A ─┐                      ┌─→ 浏览器A
//!          ├─ mpsc ─→ 模块任务 ─ broadcast
//! 浏览器B ─┘        (唯一的TCP)   └─→ 浏览器B
//! ```
//!
//! - `mpsc`     ：多个发送者、一个接收者。所有浏览器的请求汇总到模块任务。
//! - `broadcast`：一个发送者、多个接收者。模块的回复发给每个浏览器。

use std::{io, net::SocketAddr, time::Duration};

use futures_util::{SinkExt, StreamExt};
use socket2::{SockRef, TcpKeepalive};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{broadcast, mpsc},
    time::{Instant, sleep, timeout},
};
use tokio_tungstenite::{accept_async, tungstenite::Message};

use crate::common::{Event, Level, ModuleState, Reporter, accept_loop, hex};

/// 模块重连间隔（秒），之后一直按最后一个值重试
const RETRY_DELAYS: [u64; 4] = [1, 2, 3, 5];
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// 运行桥接，永远不会自己结束。
///
/// 停止的办法是直接丢弃（abort）这个任务：Rust 会依次释放里面的所有东西，
/// 端口、模块连接、浏览器连接都随之关闭，不需要手写清理代码。
pub async fn run(listener: TcpListener, host: String, tcp_port: u16, report: Reporter) {
    let (to_module, from_clients) = mpsc::channel::<Vec<u8>>(64);
    let (to_clients, _) = broadcast::channel::<Vec<u8>>(256);

    // 两件事同时跑：维护模块连接、接受浏览器
    tokio::join!(
        module_loop(host, tcp_port, from_clients, to_clients.clone(), report.clone()),
        accept_loop(listener, report.clone(), |stream, addr| {
            serve_client(stream, addr, to_module.clone(), to_clients.clone(), report.clone())
        }),
    );
}

// ── 模块这一侧 ───────────────────────────────────────────────────

async fn module_loop(
    host: String,
    port: u16,
    mut from_clients: mpsc::Receiver<Vec<u8>>,
    to_clients: broadcast::Sender<Vec<u8>>,
    report: Reporter,
) {
    let mut attempt = 0;
    report.send(Event::Module(ModuleState::Connecting));

    loop {
        // 连接期间浏览器还在发请求：丢掉，不能攒着等连上后一股脑发给设备
        let connected = discard_while(connect(&host, port), &mut from_clients).await;
        let stream = match connected {
            Ok(stream) => stream,
            Err(e) => {
                if attempt == 0 {
                    report.log(Level::Error, format!("连不上模块 {host}:{port}：{e}"));
                    report.log(Level::Info, "检查：模块是否上电、是否在同一 WiFi、IP 和端口是否填对");
                    report.log(Level::Info, "会一直自动重试，直到点「停止」（失败不再逐条显示）");
                    report.send(Event::Module(ModuleState::Retrying));
                } else if attempt % 12 == 0 {
                    report.log(Level::Info, format!("仍在重连模块（已试 {} 次）：{e}", attempt + 1));
                }
                let secs = RETRY_DELAYS[attempt.min(RETRY_DELAYS.len() - 1)];
                attempt += 1;
                discard_while(sleep(Duration::from_secs(secs)), &mut from_clients).await;
                continue;
            }
        };

        attempt = 0;
        report.log(Level::Ok, format!("已连上模块 {host}:{port}"));
        report.send(Event::Module(ModuleState::Connected));

        let since = Instant::now();
        let reason = pump_module(stream, &mut from_clients, &to_clients, &report).await;
        report.log(
            Level::Error,
            format!("与模块断开（连了 {} 秒）：{reason}", since.elapsed().as_secs()),
        );
        report.log(Level::Info, "正在重连，浏览器连接保持不断");
        report.send(Event::Module(ModuleState::Retrying));
        discard_while(sleep(Duration::from_secs(RETRY_DELAYS[0])), &mut from_clients).await;
    }
}

async fn connect(host: &str, port: u16) -> io::Result<TcpStream> {
    let stream = timeout(CONNECT_TIMEOUT, TcpStream::connect((host, port)))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "连接超时"))??;
    stream.set_nodelay(true)?;
    // TCP 保活：WiFi 掉线这类「对方没了却没通知」的情况能更快发现
    let keepalive = TcpKeepalive::new()
        .with_time(Duration::from_secs(10))
        .with_interval(Duration::from_secs(3));
    SockRef::from(&stream).set_tcp_keepalive(&keepalive)?;
    Ok(stream)
}

/// 连接正常时来回搬运字节，直到断开，返回断开原因。
async fn pump_module(
    mut stream: TcpStream,
    from_clients: &mut mpsc::Receiver<Vec<u8>>,
    to_clients: &broadcast::Sender<Vec<u8>>,
    report: &Reporter,
) -> String {
    let (mut reader, mut writer) = stream.split();
    let mut buf = [0u8; 4096];
    loop {
        // select!：哪边先有动静就处理哪边
        tokio::select! {
            received = reader.read(&mut buf) => match received {
                Ok(0) => return "模块主动关闭了连接".into(),
                Ok(n) => {
                    report.log(Level::Data, format!("模块 → 浏览器  {}", hex(&buf[..n])));
                    // 没有浏览器在线时会返回错误，忽略即可
                    let _ = to_clients.send(buf[..n].to_vec());
                }
                Err(e) => return e.to_string(),
            },
            Some(data) = from_clients.recv() => {
                report.log(Level::Data, format!("浏览器 → 模块  {}", hex(&data)));
                if let Err(e) = writer.write_all(&data).await {
                    return format!("发送失败：{e}");
                }
            }
        }
    }
}

/// 等 `work` 完成，期间收到的浏览器请求全部丢弃。
async fn discard_while<T>(
    work: impl Future<Output = T>,
    from_clients: &mut mpsc::Receiver<Vec<u8>>,
) -> T {
    tokio::pin!(work);
    loop {
        tokio::select! {
            // biased：按顺序检查。work 完成的瞬间，先把排队的旧请求清空再返回
            biased;
            Some(_) = from_clients.recv() => {}
            result = &mut work => return result,
        }
    }
}

// ── 浏览器这一侧 ─────────────────────────────────────────────────

async fn serve_client(
    stream: TcpStream,
    addr: SocketAddr,
    to_module: mpsc::Sender<Vec<u8>>,
    to_clients: broadcast::Sender<Vec<u8>>,
    report: Reporter,
) {
    let ws = match timeout(HANDSHAKE_TIMEOUT, accept_async(stream)).await {
        Ok(Ok(ws)) => ws,
        Ok(Err(e)) => {
            return report.log(Level::Error, format!("{addr} 不是有效的 WebSocket 连接：{e}"));
        }
        Err(_) => return report.log(Level::Error, format!("{addr} WebSocket 握手超时")),
    };

    let mut from_module = to_clients.subscribe();
    report.log(Level::Ok, format!("浏览器 {addr} 已接入"));
    report.send(Event::ClientJoined);

    let (mut sink, mut source) = ws.split();
    let reason = loop {
        tokio::select! {
            incoming = source.next() => match incoming {
                // ping/pong 由 tungstenite 自动处理，这里只关心数据
                Some(Ok(msg @ (Message::Binary(_) | Message::Text(_)))) => {
                    // 只有模块任务结束时才会失败，那时整个桥接也在停止
                    if to_module.send(msg.into_data().to_vec()).await.is_err() {
                        break "桥接已停止".to_string();
                    }
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => break e.to_string(),
                None => break "浏览器关闭了连接".to_string(),
            },
            outgoing = from_module.recv() => match outgoing {
                Ok(data) => {
                    if let Err(e) = sink.send(Message::Binary(data.into())).await {
                        break e.to_string();
                    }
                }
                // 这个浏览器太慢，漏了几条：跳过继续
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => break "桥接已停止".to_string(),
            }
        }
    };

    report.log(Level::Info, format!("浏览器 {addr} 已断开：{reason}"));
    report.send(Event::ClientLeft);
}

// ── 测试：cargo test ─────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_tungstenite::connect_async;

    /// 假模块：收到什么就原样回什么，处理一个连接
    async fn echo_once(listener: &TcpListener) {
        let (mut s, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 256];
        while let Ok(n @ 1..) = s.read(&mut buf).await {
            s.write_all(&buf[..n]).await.unwrap();
        }
    }

    /// 一直发，直到收到回复（模块断线期间的请求会被丢弃，属于正常现象）
    async fn wait_echo<S>(ws: &mut S, payload: &[u8])
    where
        S: StreamExt<Item = Result<Message, tokio_tungstenite::tungstenite::Error>>
            + SinkExt<Message>
            + Unpin,
    {
        for _ in 0..50 {
            assert!(ws.send(Message::Binary(payload.to_vec().into())).await.is_ok());
            if let Ok(reply) = timeout(Duration::from_millis(200), ws.next()).await {
                let msg = reply.expect("WebSocket 不应该断开").unwrap();
                assert_eq!(msg.into_data().as_ref(), payload);
                return;
            }
        }
        panic!("一直没有收到回复");
    }

    #[tokio::test]
    async fn module_drop_keeps_browser_connected() {
        let module = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let module_port = module.local_addr().unwrap().port();
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", server.local_addr().unwrap());

        let (tx, _rx) = mpsc::unbounded_channel();
        let bridge = tokio::spawn(run(server, "127.0.0.1".into(), module_port, Reporter(tx)));

        let (mut ws, _) = connect_async(&url).await.unwrap();

        // 第一次连接：能收到回复，然后模块断开
        tokio::select! {
            _ = echo_once(&module) => panic!("模块不应该先断"),
            _ = wait_echo(&mut ws, &[1, 3, 0, 0]) => {}
        }
        // 模块重新上线：同一条 WebSocket 继续可用
        tokio::select! {
            _ = echo_once(&module) => panic!("模块不应该先断"),
            _ = wait_echo(&mut ws, &[1, 3, 0, 1]) => {}
        }

        // 停止桥接：浏览器连接要跟着关闭
        bridge.abort();
        let end = timeout(Duration::from_secs(2), ws.next()).await.expect("应该很快断开");
        assert!(matches!(end, None | Some(Err(_))));
    }
}
