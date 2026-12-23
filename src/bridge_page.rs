//! 「桥接」页面：把界面（ui/app.slint）和桥接核心（bridge.rs）接起来。

use std::{cell::RefCell, rc::Rc};

use slint::ComponentHandle;
use tokio::{runtime::Handle, sync::mpsc, task::JoinHandle};

use crate::{
    AppWindow, Status, bridge,
    common::{Event, Level, ModuleState, Reporter, lan_ip, listen, parse_port},
    config::SharedConfig,
    log_view::LogView,
};

/// 正在运行的一次桥接
struct Running {
    task: JoinHandle<()>,
    events: mpsc::UnboundedReceiver<Event>,
}

pub struct BridgePage {
    ui: slint::Weak<AppWindow>,
    runtime: Handle,
    config: SharedConfig,
    log: LogView,
    /// Some = 运行中，None = 已停止
    running: Option<Running>,
}

impl BridgePage {
    /// 填好初始值，挂上按钮的回调。
    ///
    /// `Rc` 让几个回调共用同一个页面；`RefCell` 保证同一刻只有一处在修改
    pub fn new(ui: &AppWindow, runtime: Handle, config: SharedConfig) -> Rc<RefCell<Self>> {
        let log = LogView::default();
        {
            let c = config.borrow();
            ui.set_host(c.host.as_str().into());
            ui.set_tcp_port(c.tcp_port.to_string().into());
            ui.set_ws_port(c.ws_port.to_string().into());
            ui.set_show_data(c.show_data);
        }
        ui.set_log(log.model());

        let page = Rc::new(RefCell::new(Self {
            ui: ui.as_weak(),
            runtime,
            config,
            log: log.clone(),
            running: None,
        }));

        ui.on_toggle({
            let page = page.clone();
            move || page.borrow_mut().toggle()
        });
        ui.on_show_data_toggled({
            let page = page.clone();
            move || {
                let page = page.borrow();
                page.config.borrow_mut().show_data = page.ui.unwrap().get_show_data();
                page.save_config();
            }
        });
        ui.on_clear_log({
            let log = log.clone();
            move || log.clear()
        });
        ui.on_copy_log({
            let ui = ui.as_weak();
            move || ui.unwrap().invoke_copy_text(log.text().into())
        });
        page
    }

    fn save_config(&self) {
        if let Err(e) = self.config.borrow().save() {
            self.log.push(Level::Error, format!("参数没保存成功：{e}"));
        }
    }

    pub fn toggle(&mut self) {
        if self.running.is_some() {
            self.stop();
            self.config.borrow_mut().autostart = false; // 手动停的，下次打开就不自动启动
            self.save_config();
        } else if let Err(msg) = self.start() {
            self.log.push(Level::Error, msg);
        }
    }

    /// `?` 的意思是：出错就立刻返回这个错误，否则取出结果继续
    fn start(&mut self) -> Result<(), String> {
        let ui = self.ui.unwrap();
        let host = ui.get_host().trim().to_string();
        if host.is_empty() {
            return Err("请填模块 IP".into());
        }
        let tcp_port = parse_port(&ui.get_tcp_port()).ok_or("模块端口要填 1~65535")?;
        let ws_port = parse_port(&ui.get_ws_port()).ok_or("本机 WebSocket 端口要填 1~65535")?;

        let listener = self
            .runtime
            .block_on(listen(ws_port))
            .map_err(|e| format!("本机端口 {ws_port} 打不开，可能被别的程序占用：{e}"))?;

        let (tx, events) = mpsc::unbounded_channel();
        let task = self
            .runtime
            .spawn(bridge::run(listener, host.clone(), tcp_port, Reporter(tx)));
        self.running = Some(Running { task, events });

        {
            let mut c = self.config.borrow_mut();
            (c.host, c.tcp_port, c.ws_port, c.autostart) = (host, tcp_port, ws_port, true);
        }
        self.save_config();
        ui.set_clients(0);
        ui.set_status(Status::Connecting);
        ui.set_lan_url(lan_ip().map(|ip| format!("ws://{ip}:{ws_port}")).unwrap_or_default().into());
        self.log.push(Level::Ok, format!("已启动，网页可以连 ws://127.0.0.1:{ws_port}"));
        Ok(())
    }

    fn stop(&mut self) {
        // take()：把 Some 取走，原处留下 None
        if let Some(running) = self.running.take() {
            running.task.abort();
            // 等它真正结束，保证端口已释放，可以马上重新启动
            let _ = self.runtime.block_on(running.task);
            let ui = self.ui.unwrap();
            ui.set_status(Status::Stopped);
            ui.set_clients(0);
            ui.set_lan_url("".into());
            self.log.push(Level::Info, "已停止");
        }
    }

    /// 取出后台发来的所有消息，更新界面。由定时器每 100ms 调一次。
    pub fn tick(&mut self) {
        let Some(running) = &mut self.running else { return };
        let ui = self.ui.unwrap();
        while let Ok(event) = running.events.try_recv() {
            match event {
                Event::Log(Level::Data, _) if !ui.get_show_data() => {}
                Event::Log(level, text) => self.log.push(level, text),
                Event::Module(state) => ui.set_status(match state {
                    ModuleState::Connecting => Status::Connecting,
                    ModuleState::Connected => Status::Connected,
                    ModuleState::Retrying => Status::Retrying,
                }),
                Event::ClientJoined => ui.set_clients(ui.get_clients() + 1),
                Event::ClientLeft => ui.set_clients(ui.get_clients() - 1),
            }
        }
    }
}
