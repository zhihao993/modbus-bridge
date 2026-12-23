//! 主程序：打开窗口，把两个页面装上去。
//!
//! 界面跑在主线程，网络收发跑在 tokio 的后台线程。

// 正式版不弹出 cmd 黑框；调试版（cargo run）保留，方便看报错
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// 界面
mod bridge_page;
mod log_view;
mod sim_page;
mod win11;
// 功能，不依赖界面
mod bridge;
mod common;
mod config;
mod device;
mod format;
mod modbus;
mod simulator;

use std::{cell::RefCell, rc::Rc, time::Duration};

use bridge_page::BridgePage;
use config::Config;
use sim_page::SimPage;
use slint::{ComponentHandle, Timer, TimerMode, winit_030::WinitWindowAccessor};
use tokio::runtime::Runtime;

// 引入 build.rs 从 .slint 文件生成的 AppWindow、Sim、LogLine 等类型
slint::include_modules!();

/// 应用云母背景；系统切换深浅色时会再调一次
fn update_mica(ui: &AppWindow) {
    let dark = ui.get_dark();
    let ok = ui.window().with_winit_window(|window| win11::apply_mica(window, dark));
    ui.set_mica(ok == Some(true));
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let runtime = Runtime::new()?;
    let ui = AppWindow::new()?;
    ui.set_version(env!("CARGO_PKG_VERSION").into());
    let config = Rc::new(RefCell::new(Config::load()));
    let autostart = config.borrow().autostart;

    let bridge = BridgePage::new(&ui, runtime.handle().clone(), config.clone());
    let sim = SimPage::new(&ui, runtime.handle().clone(), config);

    ui.on_theme_changed({
        let ui = ui.as_weak();
        move || update_mica(&ui.unwrap())
    });
    // 窗口要等事件循环跑起来才真正创建，所以在这里等它
    slint::spawn_local({
        let ui = ui.as_weak();
        async move {
            let ui = ui.unwrap();
            if ui.window().winit_window().await.is_ok() {
                update_mica(&ui);
            }
        }
    })?;

    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_millis(100), {
        let ui = ui.as_weak();
        let (bridge, sim) = (bridge.clone(), sim.clone());
        move || {
            bridge.borrow_mut().tick();
            sim.borrow_mut().tick();
            // 放在这里而不是每写一行就滚：等列表排好版再滚，位置才准
            ui.unwrap().invoke_follow_log();
        }
    });

    // 上次是开着桥接关的窗口：这次打开就自动启动
    if autostart {
        bridge.borrow_mut().toggle();
    }

    ui.run()?; // 一直停在这里，直到窗口关闭
    sim.borrow().save_if_changed();
    Ok(()) // runtime 离开作用域，后台任务随之停止
}
