//! 界面上的日志列表，桥接和模拟器各有一份。

use std::rc::Rc;

use slint::{Model, ModelRc, VecModel};

use crate::{LogLevel, LogLine, common::Level};

const MAX_LINES: usize = 2000;

/// `VecModel` 是 Slint 的列表数据：往里加一行，界面会自动更新
#[derive(Clone, Default)]
pub struct LogView(Rc<VecModel<LogLine>>);

impl LogView {
    pub fn model(&self) -> ModelRc<LogLine> {
        ModelRc::from(self.0.clone())
    }

    pub fn push(&self, level: Level, text: impl Into<String>) {
        if self.0.row_count() >= MAX_LINES {
            self.0.remove(0);
        }
        self.0.push(LogLine {
            time: chrono::Local::now().format("%H:%M:%S").to_string().into(),
            text: text.into().into(),
            level: match level {
                Level::Info => LogLevel::Info,
                Level::Ok => LogLevel::Ok,
                Level::Error => LogLevel::Error,
                Level::Data => LogLevel::Data,
            },
        });
    }

    pub fn clear(&self) {
        self.0.set_vec(Vec::new());
    }

    pub fn text(&self) -> String {
        self.0.iter().map(|l| format!("[{}] {}\n", l.time, l.text)).collect()
    }
}
