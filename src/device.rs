//! 被模拟的设备：四块寄存器，以及收到读写请求时怎么反应。
//!
//! 存的永远是 16 位的原始寄存器；「这两个合起来是个浮点」只是另外记的标注（`Point`），
//! 主站读写时完全感觉不到，和真实设备一样。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::format::Format;

/// Modbus 的四块数据区
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Area {
    Coils,
    DiscreteInputs,
    Holding,
    Input,
}

impl Area {
    /// 顺序和界面下拉框一致
    pub const ALL: [Area; 4] = [Area::Holding, Area::Input, Area::Coils, Area::DiscreteInputs];

    /// 线圈和离散输入只有 0 / 1
    pub fn is_bits(self) -> bool {
        matches!(self, Area::Coils | Area::DiscreteInputs)
    }
}

/// 数值自己怎么变，用来模拟会跳动的读数
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    #[default]
    Fixed,
    /// 每秒 +1；线圈则是每秒翻转
    Step,
    /// 在设定值附近上下跳动（约 2%）；线圈则是随机翻转
    Wave,
}

impl Change {
    pub const ALL: [Change; 3] = [Change::Fixed, Change::Step, Change::Wave];
}

/// 给某个地址单独做的标注：是什么类型、怎么变
#[derive(Debug, Clone, Copy, PartialEq)]
struct Point {
    format: Format,
    change: Change,
    /// 设定值，`Wave` 围着它跳
    base: f64,
}

/// 表格里的一行：一个数据，可能占好几个地址
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub address: u16,
    pub format: Format,
    /// 类型是单独设的，还是跟随默认
    pub own_format: bool,
    pub change: Change,
    pub words: Vec<u16>,
}

/// 存进配置文件的一格
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedCell {
    pub area: Area,
    pub address: u16,
    pub value: u16,
    #[serde(default)]
    pub change: Change,
    /// 只有单独标注过类型的首地址才有
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<Format>,
}

/// 一台从机存进配置文件的全部内容
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceConfig {
    pub unit: u8,
    pub start: u16,
    pub count: u16,
    /// 没单独设置的寄存器按什么类型显示
    pub format: Format,
    pub cells: Vec<SavedCell>,
}

impl Default for DeviceConfig {
    fn default() -> Self {
        Self { unit: 1, start: 0, count: 100, format: Format::default(), cells: Vec::new() }
    }
}

/// Modbus 规定的异常码
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Exception {
    IllegalFunction = 1,
    IllegalAddress = 2,
    IllegalValue = 3,
}

/// 一台从机最多显示这么多地址
pub const MAX_COUNT: u16 = 2000;

pub struct Device {
    pub unit: u8,
    start: u16,
    count: u16,
    /// 只存写过的寄存器，没存的就是 0
    values: BTreeMap<(Area, u16), u16>,
    points: BTreeMap<(Area, u16), Point>,
    /// 没单独标注的寄存器按这个类型显示
    default_format: Format,
    /// 已应答的请求数
    pub requests: u32,
    /// 数据每变一次就 +1，界面据此判断要不要刷新
    pub version: u64,
}

impl Device {
    pub fn new(config: &DeviceConfig) -> Self {
        let saved = &config.cells;
        let mut device = Self {
            unit: config.unit.max(1),
            start: config.start,
            count: config.count.clamp(1, MAX_COUNT),
            values: saved.iter().map(|s| ((s.area, s.address), s.value)).collect(),
            points: BTreeMap::new(),
            default_format: config.format,
            requests: 0,
            version: 0,
        };
        for s in saved.iter().filter(|s| s.format.is_some() || s.change != Change::Fixed) {
            device.set_point(s.area, s.address, s.format, s.change);
        }
        device
    }

    pub fn start(&self) -> u16 {
        self.start
    }

    pub fn count(&self) -> u16 {
        self.count
    }

    pub fn default_format(&self) -> Format {
        self.default_format
    }

    pub fn set_range(&mut self, start: u16, count: u16) {
        (self.start, self.count) = (start, count);
        self.version += 1;
    }

    pub fn set_default_format(&mut self, format: Format) {
        self.default_format = format;
        self.version += 1;
    }

    /// 有效地址的终点（不含）
    fn end(&self) -> usize {
        (usize::from(self.start) + usize::from(self.count)).min(0x1_0000)
    }

    pub fn get(&self, area: Area, address: u16) -> u16 {
        self.values.get(&(area, address)).copied().unwrap_or(0)
    }

    fn read(&self, area: Area, address: u16, count: usize) -> Vec<u16> {
        (0..count).map(|i| self.get(area, address.wrapping_add(i as u16))).collect()
    }

    /// 从某个地址开始的那一行
    pub fn row(&self, area: Area, address: u16) -> Row {
        let point = self.points.get(&(area, address));
        let mut format = match point {
            _ if area.is_bits() => Format::UNSIGNED,
            Some(point) => point.format,
            None => self.default_format,
        };
        // 后面的地址不够，或者已经单独标注成别的数据：只能按 16 位显示
        let next = usize::from(address) + format.words();
        let taken = point.is_none()
            && (usize::from(address) + 1..next.min(0x1_0000))
                .any(|a| self.points.contains_key(&(area, a as u16)));
        if next > self.end() || taken {
            format = Format::UNSIGNED;
        }
        Row {
            address,
            format,
            own_format: point.is_some() && !area.is_bits(),
            change: point.map_or(Change::Fixed, |p| p.change),
            words: self.read(area, address, format.words()),
        }
    }

    /// 整块数据区排成表格
    pub fn rows(&self, area: Area) -> Vec<Row> {
        let mut rows = Vec::new();
        let mut address = usize::from(self.start);
        while address < self.end() {
            let row = self.row(area, address as u16);
            address += row.words.len();
            rows.push(row);
        }
        rows
    }

    /// 标注类型和变化方式。`format` 为 None 表示跟随默认
    pub fn set_point(&mut self, area: Area, address: u16, format: Option<Format>, change: Change) {
        self.version += 1;
        self.points.remove(&(area, address));
        if format.is_none() && change == Change::Fixed {
            return;
        }
        // 会变的数据必须记住自己的类型，不然默认类型一换就乱了
        let format = format.unwrap_or_else(|| self.row(area, address).format);
        // 一个寄存器只能属于一个数据：和新标注重叠的旧标注去掉
        let last = address.saturating_add(format.words() as u16 - 1);
        self.points.retain(|&(other_area, other), point| {
            let other_last = other.saturating_add(point.format.words() as u16 - 1);
            other_area != area || other_last < address || other > last
        });
        let base = format.to_number(&self.read(area, address, format.words()));
        self.points.insert((area, address), Point { format, change, base });
    }

    /// 写入若干个寄存器，界面和主站都走这里。标注不变，只更新设定值
    pub fn write(&mut self, area: Area, address: u16, words: &[u16]) {
        for (i, &word) in words.iter().enumerate() {
            self.values.insert((area, address.wrapping_add(i as u16)), word);
        }
        self.version += 1;
        // 往前多看 3 个：Double 占 4 个地址，写的可能是它的后半截
        let last = address.saturating_add(words.len().max(1) as u16 - 1);
        let touched: Vec<_> = self
            .points
            .range((area, address.saturating_sub(3))..=(area, last))
            .map(|(&(_, a), point)| (a, point.format))
            .filter(|(a, format)| usize::from(*a) + format.words() > usize::from(address))
            .collect();
        for (a, format) in touched {
            let base = format.to_number(&self.read(area, a, format.words()));
            if let Some(point) = self.points.get_mut(&(area, a)) {
                point.base = base;
            }
        }
    }

    pub fn save(&self) -> DeviceConfig {
        DeviceConfig {
            unit: self.unit,
            start: self.start,
            count: self.count,
            format: self.default_format,
            cells: self.save_cells(),
        }
    }

    fn save_cells(&self) -> Vec<SavedCell> {
        let mut values = self.values.clone();
        for (&(area, address), point) in &self.points {
            // 跳动中的存设定值，否则每次打开都会偏一点
            let words = match point.change {
                Change::Wave => point.format.from_number(point.base),
                _ => self.read(area, address, point.format.words()),
            };
            for (i, word) in words.into_iter().enumerate() {
                values.insert((area, address.wrapping_add(i as u16)), word);
            }
        }
        values
            .into_iter()
            .map(|((area, address), value)| {
                let point = self.points.get(&(area, address));
                SavedCell {
                    area,
                    address,
                    value,
                    change: point.map_or(Change::Fixed, |p| p.change),
                    format: point.map(|p| p.format),
                }
            })
            .filter(|cell| cell.value != 0 || cell.format.is_some())
            .collect()
    }

    /// 每秒调一次，让会变的数据变一变
    pub fn tick(&mut self) {
        for (&(area, address), point) in &self.points {
            let format = point.format;
            let words = self.read(area, address, format.words());
            let new = match (point.change, area.is_bits()) {
                (Change::Fixed, _) => continue,
                (Change::Step, false) => format.step(&words),
                (Change::Step, true) => vec![1 - words[0].min(1)],
                (Change::Wave, false) => format.from_number(wave(point.base, format.is_float())),
                (Change::Wave, true) => vec![fastrand::u16(0..=1)],
            };
            for (i, word) in new.into_iter().enumerate() {
                self.values.insert((area, address.wrapping_add(i as u16)), word);
            }
            self.version += 1;
        }
    }

    /// 执行一条请求（PDU），返回要回复的 PDU
    pub fn execute(&mut self, pdu: &[u8]) -> Vec<u8> {
        self.requests = self.requests.wrapping_add(1);
        let function = pdu.first().copied().unwrap_or(0);
        self.try_execute(function, pdu).unwrap_or_else(|e| vec![function | 0x80, e as u8])
    }

    fn try_execute(&mut self, function: u8, pdu: &[u8]) -> Result<Vec<u8>, Exception> {
        let word = |i: usize| match pdu.get(i..i + 2) {
            Some(b) => Ok(u16::from_be_bytes([b[0], b[1]])),
            None => Err(Exception::IllegalValue),
        };
        match function {
            1 | 2 => {
                let area = if function == 1 { Area::Coils } else { Area::DiscreteInputs };
                let range = self.check(word(1)?, word(3)?, 2000)?;
                let mut bytes = vec![0u8; range.len().div_ceil(8)];
                for (i, address) in range.enumerate() {
                    // 每 8 个线圈挤进一个字节，低位在前
                    bytes[i / 8] |= u8::from(self.get(area, address as u16) != 0) << (i % 8);
                }
                let mut reply = vec![function, bytes.len() as u8];
                reply.extend(bytes);
                Ok(reply)
            }
            3 | 4 => {
                let area = if function == 3 { Area::Holding } else { Area::Input };
                let range = self.check(word(1)?, word(3)?, 125)?;
                let mut reply = vec![function, range.len() as u8 * 2];
                for address in range {
                    reply.extend(self.get(area, address as u16).to_be_bytes());
                }
                Ok(reply)
            }
            5 => {
                let on = match word(3)? {
                    0xFF00 => 1,
                    0x0000 => 0,
                    _ => return Err(Exception::IllegalValue),
                };
                self.check(word(1)?, 1, 1)?;
                self.write(Area::Coils, word(1)?, &[on]);
                Ok(pdu[..5].to_vec()) // 写单个：原样回复
            }
            6 => {
                self.check(word(1)?, 1, 1)?;
                self.write(Area::Holding, word(1)?, &[word(3)?]);
                Ok(pdu[..5].to_vec())
            }
            0x0F | 0x10 => {
                let bits = function == 0x0F;
                let count = word(3)?;
                let range = self.check(word(1)?, count, if bits { 1968 } else { 123 })?;
                let data = pdu.get(6..).ok_or(Exception::IllegalValue)?;
                let expected = if bits { range.len().div_ceil(8) } else { range.len() * 2 };
                if data.len() != expected || usize::from(pdu[5]) != expected {
                    return Err(Exception::IllegalValue);
                }
                let start = range.start as u16;
                if bits {
                    let coils: Vec<u16> =
                        (0..range.len()).map(|i| u16::from(data[i / 8] >> (i % 8) & 1)).collect();
                    self.write(Area::Coils, start, &coils);
                } else {
                    let words: Vec<u16> =
                        data.chunks(2).map(|b| u16::from_be_bytes([b[0], b[1]])).collect();
                    self.write(Area::Holding, start, &words);
                }
                Ok(pdu[..5].to_vec())
            }
            _ => Err(Exception::IllegalFunction),
        }
    }

    /// 检查数量和地址范围。用 usize 算，避免地址加数量超过 65535 时溢出
    fn check(&self, address: u16, count: u16, max: u16) -> Result<std::ops::Range<usize>, Exception> {
        if count == 0 || count > max {
            return Err(Exception::IllegalValue);
        }
        let range = usize::from(address)..usize::from(address) + usize::from(count);
        if range.start < usize::from(self.start) || range.end > self.end() {
            return Err(Exception::IllegalAddress);
        }
        Ok(range)
    }
}

/// 在设定值附近取一个随机值，幅度约 2%
fn wave(base: f64, float: bool) -> f64 {
    if !base.is_finite() {
        return base;
    }
    let random = fastrand::f64() * 2.0 - 1.0; // -1 ~ 1
    if !float {
        return base + (random * (base.abs() / 50.0).max(1.0)).round();
    }
    let swing = if base == 0.0 { 1.0 } else { base.abs() / 50.0 };
    // 保留 4 位有效数字，像真实仪表的读数，不要拖一长串小数
    format!("{:.3e}", base + random * swing).parse().unwrap_or(base)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device() -> Device {
        Device::new(&DeviceConfig::default())
    }

    #[test]
    fn write_then_read_registers() {
        let mut d = device();
        assert_eq!(d.execute(&[0x10, 0, 2, 0, 2, 4, 0x01, 0xF4, 0x05, 0xDC]), [0x10, 0, 2, 0, 2]);
        assert_eq!(d.execute(&[3, 0, 2, 0, 2]), [3, 4, 0x01, 0xF4, 0x05, 0xDC]);
        assert_eq!(d.execute(&[6, 0, 0, 0, 9]), [6, 0, 0, 0, 9]);
        assert_eq!(d.get(Area::Holding, 0), 9);
        // 输入寄存器是另一块，不受影响
        assert_eq!(d.execute(&[4, 0, 2, 0, 1]), [4, 2, 0, 0]);
    }

    #[test]
    fn coils_are_packed_low_bit_first() {
        let mut d = device();
        assert_eq!(d.execute(&[0x0F, 0, 0, 0, 10, 2, 0b0000_0101, 0b10]), [0x0F, 0, 0, 0, 10]);
        assert_eq!(d.execute(&[1, 0, 0, 0, 10]), [1, 2, 0b0000_0101, 0b10]);
        assert_eq!(d.execute(&[5, 0, 1, 0xFF, 0]), [5, 0, 1, 0xFF, 0]);
        assert_eq!(d.execute(&[1, 0, 0, 0, 3]), [1, 1, 0b111]);
    }

    #[test]
    fn exceptions_and_limits() {
        let mut d = device();
        assert_eq!(d.execute(&[0x2B, 0]), [0xAB, 1]); // 不支持的功能码
        assert_eq!(d.execute(&[3, 0, 99, 0, 2]), [0x83, 2]); // 超出范围
        assert_eq!(d.execute(&[3, 0, 0, 0, 0]), [0x83, 3]); // 数量为 0
        assert_eq!(d.execute(&[3, 0, 0, 0, 126]), [0x83, 3]); // 数量太多
        assert_eq!(d.execute(&[5, 0, 0, 0, 1]), [0x85, 3]); // 线圈只能是 FF00 / 0000
        assert_eq!(d.execute(&[3]), [0x83, 3]); // 残缺
        assert_eq!(d.execute(&[]), [0x80, 1]);

        d.set_range(0xFFFF, 1); // 地址到顶也不能溢出
        assert_eq!(d.execute(&[3, 0xFF, 0xFF, 0, 1]), [3, 2, 0, 0]);
        assert_eq!(d.execute(&[3, 0xFF, 0xFF, 0, 2]), [0x83, 2]);
        assert_eq!(d.rows(Area::Holding).len(), 1);
    }

    fn format(id: &str) -> Format {
        id.to_string().try_into().unwrap()
    }

    /// 界面上改一格：先标注再写值
    fn put(d: &mut Device, address: u16, id: &str, text: &str, change: Change) {
        let f = format(id);
        d.set_point(Area::Holding, address, Some(f), change);
        d.write(Area::Holding, address, &f.parse(text).unwrap());
    }

    fn shown(d: &Device, address: u16) -> String {
        let row = d.row(Area::Holding, address);
        row.format.show(&row.words)
    }

    #[test]
    fn values_move_and_master_write_keeps_the_mode() {
        let mut d = device();
        put(&mut d, 0, "u16", "65535", Change::Step);
        put(&mut d, 1, "u16", "1000", Change::Wave);
        put(&mut d, 2, "u16", "7", Change::Fixed);
        put(&mut d, 4, "f32_cdab", "-12.5", Change::Wave);
        for _ in 0..50 {
            d.tick();
            assert!((980..=1020).contains(&d.get(Area::Holding, 1)));
            let float: f64 = shown(&d, 4).parse().unwrap();
            assert!((-12.75..=-12.25).contains(&float), "{float}");
        }
        assert_eq!(shown(&d, 0), "49"); // 65535 之后回到 0
        assert_eq!(shown(&d, 2), "7");
        d.execute(&[6, 0, 0, 0, 5]);
        d.tick();
        assert_eq!(shown(&d, 0), "6");

        let saved = d.save();
        let reopened = Device::new(&saved);
        assert_eq!(reopened.save(), saved);
        assert_eq!(shown(&reopened, 1), "1000");
        assert_eq!(shown(&reopened, 4), "-12.5"); // 存的是设定值，不是跳动后的值
    }

    #[test]
    fn master_sees_plain_registers_and_can_rewrite_a_float() {
        let mut d = device();
        put(&mut d, 2, "f32_abcd", "12.5", Change::Wave);
        assert_eq!(d.execute(&[3, 0, 2, 0, 2]), [3, 4, 0x41, 0x48, 0, 0]);
        // 主站把它写成 100.0（42C8 0000），以后就围着 100 跳
        d.execute(&[0x10, 0, 2, 0, 2, 4, 0x42, 0xC8, 0, 0]);
        d.tick();
        let float: f64 = shown(&d, 2).parse().unwrap();
        assert!((98.0..=102.0).contains(&float), "{float}");
    }

    #[test]
    fn rows_merge_and_never_overlap() {
        let mut d = device();
        d.set_range(0, 8);
        let layout = |d: &Device| -> Vec<(u16, usize)> {
            d.rows(Area::Holding).iter().map(|r| (r.address, r.words.len())).collect()
        };
        d.set_point(Area::Holding, 1, Some(format("f64_abcd")), Change::Fixed);
        assert_eq!(layout(&d), [(0, 1), (1, 4), (5, 1), (6, 1), (7, 1)]);
        // 默认改成 Float：0 号后面被占了，7 号后面没地址了，都退回 16 位
        d.set_default_format(format("f32_abcd"));
        assert_eq!(layout(&d), [(0, 1), (1, 4), (5, 2), (7, 1)]);
        // 新标注盖住旧的一部分：旧的整个取消
        d.set_point(Area::Holding, 0, Some(format("u32_abcd")), Change::Fixed);
        assert_eq!(layout(&d), [(0, 2), (2, 2), (4, 2), (6, 2)]);
        d.set_point(Area::Holding, 0, None, Change::Fixed);
        assert!(d.points.is_empty());
        // 线圈不受类型影响
        assert_eq!(d.rows(Area::Coils).len(), 8);
        // 超出 65535 也不能崩
        d.set_range(0xFFFE, 2);
        d.set_point(Area::Holding, 0xFFFF, Some(format("f64_abcd")), Change::Step);
        d.tick();
        assert_eq!(layout(&d), [(0xFFFE, 1), (0xFFFF, 1)]);
    }

    #[test]
    fn old_config_without_format_still_loads() {
        let saved: Vec<SavedCell> = serde_json::from_str(
            r#"[{"area":"holding","address":3,"value":7,"change":"step"},{"area":"coils","address":1,"value":1}]"#,
        )
        .unwrap();
        let mut d = Device::new(&DeviceConfig { cells: saved, ..Default::default() });
        d.tick();
        assert_eq!(shown(&d, 3), "8");
        assert_eq!(d.get(Area::Coils, 1), 1);
    }
}
