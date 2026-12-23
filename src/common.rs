//! 桥接和模拟器都要用到的小东西。

use std::{io, net::SocketAddr, time::Duration};

use tokio::{
    net::{TcpListener, TcpStream},
    sync::mpsc,
    task::JoinSet,
    time::sleep,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Ok,
    Error,
    /// 收发的数据帧，可以在界面上关掉
    Data,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleState {
    Connecting,
    Connected,
    Retrying,
}

/// 后台任务发给界面的消息
#[derive(Debug)]
pub enum Event {
    Log(Level, String),
    Module(ModuleState),
    ClientJoined,
    ClientLeft,
}

/// 往界面发消息的小包装。`Clone` 很便宜，每个任务各拿一份。
#[derive(Clone)]
pub struct Reporter(pub mpsc::UnboundedSender<Event>);

impl Reporter {
    pub fn send(&self, event: Event) {
        // 界面已经关掉时会发送失败，忽略即可
        let _ = self.0.send(event);
    }
    pub fn log(&self, level: Level, msg: impl Into<String>) {
        self.send(Event::Log(level, msg.into()));
    }
}

/// 监听本机端口。单独拿出来，是为了让「端口被占用」能立刻反馈给用户。
pub async fn listen(port: u16) -> io::Result<TcpListener> {
    TcpListener::bind(("0.0.0.0", port)).await
}

/// 不断接受新连接，每个连接交给 `serve` 单独处理，互不影响。
pub async fn accept_loop<F, Fut>(listener: TcpListener, report: Reporter, serve: F)
where
    F: Fn(TcpStream, SocketAddr) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    // JoinSet 被丢弃时会自动取消里面所有任务，所以停止时所有连接也会关掉
    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, addr)) => {
                    let _ = stream.set_nodelay(true);
                    clients.spawn(serve(stream, addr));
                }
                Err(e) => {
                    report.log(Level::Error, format!("接受连接出错：{e}"));
                    sleep(Duration::from_millis(200)).await;
                }
            },
            // 顺手回收已经结束的任务
            Some(_) = clients.join_next() => {}
        }
    }
}

/// 字节转成十六进制文字，太长只显示开头
pub fn hex(data: &[u8]) -> String {
    const MAX: usize = 24;
    let shown: Vec<String> = data.iter().take(MAX).map(|b| format!("{b:02X}")).collect();
    let more = if data.len() > MAX { " …" } else { "" };
    format!("[{} 字节] {}{more}", data.len(), shown.join(" "))
}

pub fn parse_port(text: &str) -> Option<u16> {
    text.trim().parse().ok().filter(|port| *port != 0)
}

/// 本机局域网 IP。UDP 的 connect 只是选路由，不会真的发数据。
pub fn lan_ip() -> Option<std::net::IpAddr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("10.255.255.255:1").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_loopback()).then_some(ip)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_is_readable() {
        assert_eq!(hex(&[0x01, 0x0A, 0xFF]), "[3 字节] 01 0A FF");
        assert!(hex(&[0; 30]).ends_with(" …"));
    }
}
