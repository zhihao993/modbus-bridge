//! 参数的保存和读取：exe 旁边的 modbus-bridge.json。

use std::{cell::RefCell, fs, io, path::PathBuf, rc::Rc};

use serde::{Deserialize, Serialize};

use crate::device::DeviceConfig;

/// 两个页面共用同一份参数
pub type SharedConfig = Rc<RefCell<Config>>;

/// `serde(default)`：文件里缺哪一项，就用下面 `Default` 里的值补上
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub host: String,
    pub tcp_port: u16,
    pub ws_port: u16,
    pub show_data: bool,
    pub autostart: bool,
    /// 模拟器页面的参数
    pub sim: SimConfig,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SimConfig {
    pub tcp_port: u16,
    pub ws_port: u16,
    pub show_data: bool,
    pub devices: Vec<DeviceConfig>,
    /// 早先只能模拟一台，参数直接写在这一层；只用来读旧文件，不再写出
    #[serde(flatten, skip_serializing)]
    old: DeviceConfig,
}

impl Default for SimConfig {
    fn default() -> Self {
        Self {
            tcp_port: 8899,
            ws_port: 8081, // 8080 留给桥接，两边可以同时开
            show_data: true,
            devices: Vec::new(),
            old: DeviceConfig::default(),
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            host: "192.168.1.8".into(),
            tcp_port: 8899,
            ws_port: 8080,
            show_data: false,
            autostart: false,
            sim: SimConfig::default(),
        }
    }
}

fn path() -> io::Result<PathBuf> {
    Ok(std::env::current_exe()?.with_file_name("modbus-bridge.json"))
}

impl Config {
    /// 文件不存在或内容坏了，都退回默认值
    pub fn load() -> Self {
        let config: Self = path()
            .and_then(fs::read_to_string)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        config.upgrade()
    }

    /// 至少要有一台从机：没有就用旧版的那一台（也没有旧版参数时，就是一台空的）
    fn upgrade(mut self) -> Self {
        let old = std::mem::take(&mut self.sim.old);
        if self.sim.devices.is_empty() {
            self.sim.devices.push(old);
        }
        self
    }

    pub fn save(&self) -> io::Result<()> {
        fs::write(path()?, serde_json::to_string_pretty(self)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_fields_use_defaults() {
        let c: Config = serde_json::from_str(r#"{"host":"10.0.0.5"}"#).unwrap();
        assert_eq!(c, Config { host: "10.0.0.5".into(), ..Config::default() });
    }

    #[test]
    fn old_single_device_file_is_upgraded() {
        let old = r#"{"host":"10.0.0.5","sim":{"tcp_port":8082,"unit":3,"start":10,"count":5,
            "format":"s32_badc","cells":[{"area":"holding","address":10,"value":7,"format":"bin"}]}}"#;
        let c = serde_json::from_str::<Config>(old).unwrap().upgrade();
        assert_eq!(c.sim.tcp_port, 8082);
        let [device] = &c.sim.devices[..] else { panic!("应该正好一台") };
        assert_eq!((device.unit, device.start, device.count), (3, 10, 5));
        assert_eq!((device.cells.len(), device.cells[0].value), (1, 7));

        // 新格式存了再读，不变，也不会再冒出旧的那台
        let text = serde_json::to_string(&c).unwrap();
        assert_eq!(serde_json::from_str::<Config>(&text).unwrap().upgrade(), c);
        assert_eq!(serde_json::from_str::<Config>("{}").unwrap().upgrade().sim.devices.len(), 1);
    }
}
