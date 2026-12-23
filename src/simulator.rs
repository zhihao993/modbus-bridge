//! 模拟器的网络部分：同时开一个 TCP 口和一个 WebSocket 口，两边读写的是同一批从机。

use std::{
    future::pending,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures_util::{SinkExt, StreamExt};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::{interval, sleep, timeout},
};
use tokio_tungstenite::{accept_async, tungstenite::Message};

use crate::{
    common::{Event, Level, Reporter, accept_loop, hex},
    device::Device,
    modbus::{self, Decoder, Framing},
};

/// 只收到半条请求时，最多等这么久
const PARTIAL_TIMEOUT: Duration = Duration::from_millis(300);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// 界面和每个连接都要读写同一批从机，而且在不同线程：
/// `Arc` 让大家共同持有，`Mutex` 保证同一刻只有一个在用。
pub type SharedDevices = Arc<Mutex<Vec<Device>>>;

/// 运行模拟器，停止的办法和桥接一样：丢弃这个任务
pub async fn run(tcp: TcpListener, ws: TcpListener, devices: SharedDevices, report: Reporter) {
    let new_session = || Session {
        devices: devices.clone(),
        report: report.clone(),
        decoder: Decoder::default(),
    };
    tokio::join!(
        accept_loop(tcp, report.clone(), |stream, addr| serve_tcp(stream, addr, new_session())),
        accept_loop(ws, report.clone(), |stream, addr| serve_ws(stream, addr, new_session())),
        async {
            let mut every_second = interval(Duration::from_secs(1));
            loop {
                every_second.tick().await;
                devices.lock().unwrap().iter_mut().for_each(Device::tick);
            }
        },
    );
}

/// 一个连接的状态
struct Session {
    devices: SharedDevices,
    report: Reporter,
    decoder: Decoder,
}

impl Session {
    /// 喂进收到的字节，返回要发回去的若干条回复
    fn feed(&mut self, data: &[u8]) -> Vec<Vec<u8>> {
        self.decoder.push(data);
        let mut replies = Vec::new();
        while let Some(request) = self.decoder.next_request() {
            let raw = modbus::encode(request.framing, request.unit, &request.pdu);
            let what = modbus::describe(&request.pdu);

            // 锁只在这一小段里持有，不会跨越 await
            let mut devices = self.devices.lock().unwrap();
            let rtu = request.framing == Framing::Rtu;
            self.report.log(Level::Data, format!("收 {}  从机 {}：{what}", hex(&raw), request.unit));
            // RTU 的 0 号是广播：每台都照做，但都不回复
            if rtu && request.unit == 0 {
                devices.iter_mut().for_each(|device| drop(device.execute(&request.pdu)));
                continue;
            }
            let index = devices.iter().position(|device| device.unit == request.unit).or_else(|| {
                // TCP 的 0 和 255 习惯上表示「就是你」，交给第一台
                (!rtu && matches!(request.unit, 0 | 255)).then_some(0)
            });
            let Some(device) = index.and_then(|i| devices.get_mut(i)) else {
                self.report.log(Level::Data, format!("没有从机 {}，不回复", request.unit));
                continue;
            };
            let pdu = device.execute(&request.pdu);
            drop(devices);

            let reply = modbus::encode(request.framing, request.unit, &pdu);
            let note = match pdu[..] {
                [code, 1] if code >= 0x80 => "  异常 1：不支持的功能码",
                [code, 2] if code >= 0x80 => "  异常 2：地址超出范围",
                [code, 3] if code >= 0x80 => "  异常 3：数量或数值不对",
                _ => "",
            };
            self.report.log(Level::Data, format!("发 {}{note}", hex(&reply)));
            replies.push(reply);
        }
        replies
    }

    /// 缓冲区里有半条数据时，过一会儿就完成；没有就永远等着
    async fn partial_expired(&self) {
        if self.decoder.is_empty() { pending().await } else { sleep(PARTIAL_TIMEOUT).await }
    }

    fn joined(&self, kind: &str, addr: SocketAddr) {
        self.report.log(Level::Ok, format!("{kind} {addr} 已连接"));
        self.report.send(Event::ClientJoined);
    }

    fn left(&self, kind: &str, addr: SocketAddr, reason: &str) {
        self.report.log(Level::Info, format!("{kind} {addr} 已断开：{reason}"));
        self.report.send(Event::ClientLeft);
    }
}

async fn serve_tcp(mut stream: TcpStream, addr: SocketAddr, mut session: Session) {
    session.joined("TCP", addr);
    let mut buf = [0u8; 1024];
    let reason = 'connection: loop {
        tokio::select! {
            received = stream.read(&mut buf) => match received {
                Ok(0) => break "对方关闭了连接".to_string(),
                Ok(n) => {
                    for reply in session.feed(&buf[..n]) {
                        if let Err(e) = stream.write_all(&reply).await {
                            break 'connection e.to_string();
                        }
                    }
                }
                Err(e) => break e.to_string(),
            },
            _ = session.partial_expired() => session.decoder.clear(),
        }
    };
    session.left("TCP", addr, &reason);
}

async fn serve_ws(stream: TcpStream, addr: SocketAddr, mut session: Session) {
    let mut ws = match timeout(HANDSHAKE_TIMEOUT, accept_async(stream)).await {
        Ok(Ok(ws)) => ws,
        _ => {
            let msg = format!("{addr} 不是有效的 WebSocket 连接（TCP 工具请连 TCP 端口）");
            return session.report.log(Level::Error, msg);
        }
    };
    session.joined("WebSocket", addr);
    let reason = 'connection: loop {
        tokio::select! {
            incoming = ws.next() => match incoming {
                Some(Ok(msg @ (Message::Binary(_) | Message::Text(_)))) => {
                    for reply in session.feed(&msg.into_data()) {
                        if let Err(e) = ws.send(Message::Binary(reply.into())).await {
                            break 'connection e.to_string();
                        }
                    }
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => break e.to_string(),
                None => break "对方关闭了连接".to_string(),
            },
            _ = session.partial_expired() => session.decoder.clear(),
        }
    };
    session.left("WebSocket", addr, &reason);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::DeviceConfig;
    use tokio::sync::mpsc;
    use tokio_tungstenite::connect_async;

    /// TCP 写进去，WebSocket 读出来：两个口是同一批从机
    #[tokio::test]
    async fn both_ports_reach_every_device() {
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (tcp_addr, ws_addr) = (tcp.local_addr().unwrap(), ws.local_addr().unwrap());
        let config = |unit| DeviceConfig { unit, ..Default::default() };
        let devices = Arc::new(Mutex::new(vec![Device::new(&config(1)), Device::new(&config(2))]));
        let (tx, _rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(run(tcp, ws, devices, Reporter(tx)));

        let mut a = TcpStream::connect(tcp_addr).await.unwrap();
        let write = modbus::encode(Framing::Rtu, 1, &[6, 0, 0, 0, 9]);
        // 先来半条坏数据，过期后应自动恢复
        a.write_all(&[1, 3, 0]).await.unwrap();
        sleep(PARTIAL_TIMEOUT * 2).await;
        // 发给别的从机：不应该有任何回复
        a.write_all(&modbus::encode(Framing::Rtu, 9, &[3, 0, 0, 0, 1])).await.unwrap();
        a.write_all(&write).await.unwrap();
        let mut echo = [0u8; 8];
        a.read_exact(&mut echo).await.unwrap();
        assert_eq!(echo[..], write[..]);

        let (mut b, _) = connect_async(format!("ws://{ws_addr}")).await.unwrap();
        let framing = Framing::Tcp { transaction: 42 };
        let mut read = async |unit| {
            let request = modbus::encode(framing, unit, &[3, 0, 0, 0, 1]);
            b.send(Message::Binary(request.into())).await.unwrap();
            b.next().await.unwrap().unwrap().into_data().to_vec()
        };
        let reply = |unit, value| modbus::encode(framing, unit, &[3, 2, 0, value]);
        // 各有各的寄存器：1 号写了 9，2 号还是 0
        assert_eq!(read(1).await, reply(1, 9));
        assert_eq!(read(2).await, reply(2, 0));
        assert_eq!(read(255).await, reply(255, 9)); // 255 = 第一台
        // 广播：两台都写，都不回复
        a.write_all(&modbus::encode(Framing::Rtu, 0, &[6, 0, 0, 0, 5])).await.unwrap();
        a.write_all(&modbus::encode(Framing::Rtu, 2, &[3, 0, 0, 0, 1])).await.unwrap();
        let mut answer = [0u8; 7];
        a.read_exact(&mut answer).await.unwrap();
        assert_eq!(answer[..], modbus::encode(Framing::Rtu, 2, &[3, 2, 0, 5])[..]);
        assert_eq!(read(1).await, reply(1, 5));

        task.abort();
        assert_eq!(timeout(Duration::from_secs(2), a.read(&mut echo)).await.unwrap().unwrap_or(0), 0);
    }
}
