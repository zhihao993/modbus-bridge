//! 「模拟器」页面：把界面（ui/sim.slint）和模拟设备（device.rs、simulator.rs）接起来。

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::{Arc, Mutex},
};

use slint::{ComponentHandle, Global, Model, ModelRc, SharedString, VecModel};
use tokio::{runtime::Handle, sync::mpsc, task::JoinHandle};

use crate::{
    AppWindow, CardLine, RegisterCard, Sim,
    common::{Event, Level, Reporter, listen, parse_port},
    config::SharedConfig,
    device::{Area, Change, Device, DeviceConfig, MAX_COUNT, Row},
    format::Format,
    log_view::LogView,
    simulator::{self, SharedDevices},
};

struct Running {
    task: JoinHandle<()>,
    events: mpsc::UnboundedReceiver<Event>,
}

pub struct SimPage {
    ui: slint::Weak<AppWindow>,
    runtime: Handle,
    config: SharedConfig,
    devices: SharedDevices,
    log: LogView,
    /// 一排排的卡片
    lines: Rc<VecModel<CardLine>>,
    /// 上一次显示的是设备的哪个版本、哪块数据区、一排几格；都没变就不用刷新
    shown: Option<(u64, Area, i32)>,
    /// 上一次显示的数据，用来找出哪些变了
    shown_rows: Vec<Row>,
    /// 有卡片正亮着，下次刷新要让它们开始淡出
    flashing: bool,
    running: Option<Running>,
}

impl SimPage {
    pub fn new(ui: &AppWindow, runtime: Handle, config: SharedConfig) -> Rc<RefCell<Self>> {
        let sim = Sim::get(ui);
        let log = LogView::default();
        let lines = Rc::new(VecModel::default());
        let devices = {
            let c = &config.borrow().sim;
            sim.set_tcp_port(c.tcp_port.to_string().into());
            sim.set_ws_port(c.ws_port.to_string().into());
            sim.set_show_data(c.show_data);
            Arc::new(Mutex::new(c.devices.iter().map(Device::new).collect::<Vec<_>>()))
        };
        // 面板里的类型比默认类型多一项「跟随默认」
        let names = || Format::all().map(|f| SharedString::from(f.name()));
        sim.set_formats(ModelRc::new(names().collect::<VecModel<_>>()));
        let edit = std::iter::once("跟随默认".into()).chain(names());
        sim.set_edit_formats(ModelRc::new(edit.collect::<VecModel<_>>()));
        sim.set_log(log.model());
        sim.set_lines(ModelRc::from(lines.clone()));

        let page = Rc::new(RefCell::new(Self {
            ui: ui.as_weak(),
            runtime,
            config,
            devices,
            log: log.clone(),
            lines,
            shown: None,
            shown_rows: Vec::new(),
            flashing: false,
            running: None,
        }));

        page.borrow_mut().show_device(0);

        sim.on_device_changed({
            let page = page.clone();
            move || {
                let mut page = page.borrow_mut();
                let index = page.current() as i32;
                page.show_device(index);
            }
        });
        sim.on_add_device({
            let page = page.clone();
            move || page.borrow_mut().add_device()
        });
        sim.on_remove_device({
            let page = page.clone();
            move || page.borrow_mut().remove_device()
        });
        sim.on_device_edited({
            let page = page.clone();
            move || page.borrow_mut().device_edited()
        });
        sim.on_toggle({
            let page = page.clone();
            move || page.borrow_mut().toggle()
        });
        sim.on_view_changed({
            let page = page.clone();
            move || page.borrow_mut().view_changed()
        });
        sim.on_select({
            let page = page.clone();
            move |address| page.borrow().select(address)
        });
        sim.on_edit_format_changed({
            let page = page.clone();
            move || page.borrow_mut().change_format()
        });
        sim.on_write({
            let page = page.clone();
            move || page.borrow_mut().write()
        });
        sim.on_show_data_toggled({
            let page = page.clone();
            move || {
                let page = page.borrow();
                let show = Sim::get(&page.ui.unwrap()).get_show_data();
                page.config.borrow_mut().sim.show_data = show;
                page.save();
            }
        });
        sim.on_clear_log({
            let log = log.clone();
            move || log.clear()
        });
        sim.on_copy_log({
            let ui = ui.as_weak();
            move || ui.unwrap().invoke_copy_text(log.text().into())
        });
        page
    }

    fn device_configs(&self) -> Vec<DeviceConfig> {
        self.devices.lock().unwrap().iter().map(Device::save).collect()
    }

    /// 界面上正在看第几台
    fn current(&self) -> usize {
        Sim::get(&self.ui.unwrap()).get_device().max(0) as usize
    }

    /// 对正在看的那台做点什么。锁只在 `action` 执行期间持有
    fn with_device<T>(&self, action: impl FnOnce(&mut Device) -> T) -> T {
        let mut devices = self.devices.lock().unwrap();
        // 至少有一台，而且序号由界面保证；万一不对也只是看到最后一台
        let index = self.current().min(devices.len() - 1);
        action(&mut devices[index])
    }

    /// 重设从机下拉框的内容。要整个换掉：只改其中一项的话，下拉框上的文字不会跟着变
    fn show_names(&self) {
        let devices = self.devices.lock().unwrap();
        let names = devices.iter().map(|device| format!("从机 {}", device.unit).into());
        let names = names.collect::<VecModel<SharedString>>();
        Sim::get(&self.ui.unwrap()).set_devices(ModelRc::new(names));
    }

    /// 切换到第几台：重填下拉框和参数
    fn show_device(&mut self, index: i32) {
        let ui = self.ui.unwrap();
        let sim = Sim::get(&ui);
        self.show_names();
        sim.set_device(index);
        sim.set_device_error("".into());
        sim.set_selected(-1);
        self.with_device(|device| {
            sim.set_unit(device.unit.to_string().into());
            sim.set_start(device.start().to_string().into());
            sim.set_count(device.count().to_string().into());
            sim.set_format(device.default_format().index() as i32);
        });
        self.shown = None; // 换了一台，卡片一定要重画
    }

    fn add_device(&mut self) {
        let index = {
            let mut devices = self.devices.lock().unwrap();
            // 找一个没用过的地址
            let Some(unit) = (1..=247).find(|unit| devices.iter().all(|d| d.unit != *unit)) else {
                return self.ui.unwrap().set_message("从机地址已经用完了".into());
            };
            devices.push(Device::new(&DeviceConfig { unit, ..Default::default() }));
            devices.len() - 1
        };
        self.show_device(index as i32);
        self.save();
    }

    fn remove_device(&mut self) {
        let index = self.current();
        let left = {
            let mut devices = self.devices.lock().unwrap();
            if devices.len() < 2 || index >= devices.len() {
                return;
            }
            devices.remove(index);
            devices.len()
        };
        self.show_device(index.min(left - 1) as i32);
        self.save();
    }

    /// 改了从机地址、起始或数量：填对了马上生效，运行中也可以改
    fn device_edited(&mut self) {
        let ui = self.ui.unwrap();
        let sim = Sim::get(&ui);
        let result = self.apply_device_fields(&sim);
        sim.set_device_error(result.err().unwrap_or_default().into());
    }

    fn apply_device_fields(&mut self, sim: &Sim) -> Result<(), String> {
        let unit: u8 = sim.get_unit().trim().parse().unwrap_or(0);
        if !(1..=247).contains(&unit) {
            return Err("从机地址要填 1~247".into());
        }
        let index = self.current();
        let used = |(i, d): (usize, &Device)| i != index && d.unit == unit;
        if self.devices.lock().unwrap().iter().enumerate().any(used) {
            return Err(format!("从机 {unit} 已经有了，换个地址"));
        }
        let start: u16 = sim.get_start().trim().parse().map_err(|_| "起始地址要填 0~65535")?;
        let count: u16 = sim.get_count().trim().parse().unwrap_or(0);
        if count == 0 || count > MAX_COUNT {
            return Err(format!("数量要填 1~{MAX_COUNT}"));
        }
        if u32::from(start) + u32::from(count) > 0x1_0000 {
            return Err("起始地址加数量超过了 65536".into());
        }
        self.with_device(|device| {
            device.unit = unit;
            device.set_range(start, count);
        });
        self.show_names();
        self.save();
        Ok(())
    }

    /// 把寄存器和参数写进配置文件
    pub fn save(&self) {
        self.config.borrow_mut().sim.devices = self.device_configs();
        if let Err(e) = self.config.borrow().save() {
            self.log.push(Level::Error, format!("参数没保存成功：{e}"));
        }
    }

    /// 关窗口时调用：寄存器有变化才写文件
    pub fn save_if_changed(&self) {
        if self.config.borrow().sim.devices != self.device_configs() {
            self.save();
        }
    }

    fn toggle(&mut self) {
        if self.running.is_some() {
            self.stop();
        } else if let Err(msg) = self.start() {
            self.log.push(Level::Error, &*msg);
            // 用户可能正看着寄存器页，用提示条提醒，免得以为按钮没反应
            self.ui.unwrap().set_message(msg.into());
        }
    }

    fn start(&mut self) -> Result<(), String> {
        let ui = self.ui.unwrap();
        let sim = Sim::get(&ui);
        let tcp_port = parse_port(&sim.get_tcp_port()).ok_or("TCP 端口要填 1~65535")?;
        let ws_port = parse_port(&sim.get_ws_port()).ok_or("WebSocket 端口要填 1~65535")?;
        if tcp_port == ws_port {
            return Err("TCP 和 WebSocket 不能用同一个端口".into());
        }
        self.apply_device_fields(&sim)?;

        let open = |port| {
            self.runtime
                .block_on(listen(port))
                .map_err(|e| format!("端口 {port} 打不开，可能被别的程序占用：{e}"))
        };
        let (tcp, ws) = (open(tcp_port)?, open(ws_port)?);

        {
            let mut devices = self.devices.lock().unwrap();
            devices.iter_mut().for_each(|device| device.requests = 0);
        }
        let (tx, events) = mpsc::unbounded_channel();
        let task =
            self.runtime.spawn(simulator::run(tcp, ws, self.devices.clone(), Reporter(tx)));
        self.running = Some(Running { task, events });

        {
            let c = &mut self.config.borrow_mut().sim;
            (c.tcp_port, c.ws_port) = (tcp_port, ws_port);
        }
        self.save();
        sim.set_connections(0);
        sim.set_running(true);
        self.log.push(
            Level::Ok,
            format!("已启动：TCP 127.0.0.1:{tcp_port}，网页可以连 ws://127.0.0.1:{ws_port}"),
        );
        Ok(())
    }

    fn stop(&mut self) {
        if let Some(running) = self.running.take() {
            running.task.abort();
            let _ = self.runtime.block_on(running.task);
            let ui = self.ui.unwrap();
            Sim::get(&ui).set_running(false);
            self.save();
            self.log.push(Level::Info, "已停止");
        }
    }

    fn area(&self) -> Area {
        Area::ALL[Sim::get(&self.ui.unwrap()).get_area() as usize]
    }

    /// 换了数据区或默认类型
    fn view_changed(&mut self) {
        let ui = self.ui.unwrap();
        let sim = Sim::get(&ui);
        if let Some(format) = Format::from_index(sim.get_format() as usize)
            && self.with_device(|device| device.default_format()) != format
        {
            self.with_device(|device| device.set_default_format(format));
            self.save();
        }
    }

    /// 修改面板正在改的那个数据
    fn selected_row(&self) -> Option<Row> {
        let address = u16::try_from(Sim::get(&self.ui.unwrap()).get_selected()).ok()?;
        Some(self.with_device(|device| device.row(self.area(), address)))
    }

    /// 打开修改面板，填好现在的内容
    fn select(&self, address: i32) {
        let ui = self.ui.unwrap();
        let sim = Sim::get(&ui);
        self.fill_panel(address as u16);
        sim.set_selected(address);
        sim.set_open_count(sim.get_open_count().wrapping_add(1));
    }

    fn fill_panel(&self, address: u16) {
        let area = self.area();
        let row = self.with_device(|device| device.row(area, address));
        let ui = self.ui.unwrap();
        let sim = Sim::get(&ui);
        let name = match area {
            Area::Holding => "保持寄存器",
            Area::Input => "输入寄存器",
            Area::Coils => "线圈",
            Area::DiscreteInputs => "离散输入",
        };
        sim.set_edit_title(format!("{name} · 地址 {}（0x{address:04X}）", address_text(&row)).into());
        sim.set_edit_error("".into());
        sim.set_edit_value(row.format.show(&row.words).into());
        let change = Change::ALL.iter().position(|&c| c == row.change).unwrap_or(0);
        sim.set_edit_change(change as i32);
        sim.set_edit_format(if row.own_format { row.format.index() as i32 + 1 } else { 0 });
    }

    /// 面板里换了类型：马上按新类型重新解读这几个寄存器，数据本身不动
    fn change_format(&mut self) {
        let ui = self.ui.unwrap();
        let sim = Sim::get(&ui);
        let Some(row) = self.selected_row() else { return };
        let mut error = String::new();
        // 第 0 项是「跟随默认」，减 1 变成负数，正好得到 None
        let format = usize::try_from(sim.get_edit_format() - 1).ok().and_then(Format::from_index);
        let area = self.area();
        self.with_device(|device| {
            device.set_point(area, row.address, format, row.change);
            let fits = device.row(area, row.address).format;
            if let Some(format) = format
                && fits != format
            {
                // 放不下：恢复原样
                let old = row.own_format.then_some(row.format);
                device.set_point(area, row.address, old, row.change);
                error = format!("后面的地址不够，这个类型要占 {} 个", format.words());
            }
        });
        self.save();
        self.fill_panel(row.address);
        sim.set_edit_error(error.into());
    }

    fn write(&mut self) {
        let ui = self.ui.unwrap();
        let sim = Sim::get(&ui);
        let area = self.area();
        let Some(row) = self.selected_row() else { return };
        let words = match row.format.parse(&sim.get_edit_value()) {
            Ok(words) if area.is_bits() && words[0] > 1 => Err("只能填 0 或 1".into()),
            other if area.is_bits() => other.map_err(|_| "只能填 0 或 1".into()),
            other => other,
        };
        let words = match words {
            Ok(words) => words,
            Err(hint) => return sim.set_edit_error(hint.into()),
        };
        let change = Change::ALL[sim.get_edit_change() as usize];
        self.with_device(|device| {
            let format = row.own_format.then_some(row.format);
            device.set_point(area, row.address, format, change);
            device.write(area, row.address, &words);
        });
        self.save();
        sim.set_selected(-1); // 写好了，收起面板
    }

    /// 由定时器每 100ms 调一次：显示后台消息，刷新表格
    pub fn tick(&mut self) {
        let ui = self.ui.unwrap();
        let sim = Sim::get(&ui);
        if let Some(running) = &mut self.running {
            while let Ok(event) = running.events.try_recv() {
                match event {
                    Event::Log(Level::Data, _) if !sim.get_show_data() => {}
                    Event::Log(level, text) => self.log.push(level, text),
                    Event::ClientJoined => sim.set_connections(sim.get_connections() + 1),
                    Event::ClientLeft => sim.set_connections(sim.get_connections() - 1),
                    Event::Module(_) => {} // 只有桥接才有
                }
            }
        }

        let area = self.area();
        let columns = sim.get_columns();
        let requests = self.devices.lock().unwrap().iter().map(|d| d.requests).sum::<u32>();
        sim.set_requests(requests as i32);
        let now = Some((self.with_device(|device| device.version), area, columns));
        if self.shown == now && !self.flashing {
            return;
        }
        // 换了从机或数据区时，数值不同不算「变动」
        let same_view = self.shown.is_some_and(|(_, shown_area, _)| shown_area == area);
        self.shown = now;
        let rows = self.with_device(|device| device.rows(area));
        let changed =
            if same_view { changed_addresses(&self.shown_rows, &rows) } else { HashSet::new() };
        self.flashing = !changed.is_empty();
        // 每 columns 个数据排成一排
        let lines = rows
            .chunks(columns.max(1) as usize)
            .map(|line| line.iter().map(|row| card(area, row, &changed)).collect::<Vec<_>>());
        // 只动有变化的卡片，滚动位置不会跳
        while self.lines.row_count() > lines.len() {
            self.lines.remove(self.lines.row_count() - 1);
        }
        for (i, cards) in lines.enumerate() {
            match self.lines.row_data(i) {
                Some(line) if line.cards.row_count() == cards.len() => {
                    for (j, card) in cards.into_iter().enumerate() {
                        if line.cards.row_data(j).as_ref() != Some(&card) {
                            line.cards.set_row_data(j, card);
                        }
                    }
                }
                Some(_) => self.lines.set_row_data(i, new_line(cards)),
                None => self.lines.push(new_line(cards)),
            }
        }
        self.shown_rows = rows;
    }
}

fn new_line(cards: Vec<RegisterCard>) -> CardLine {
    CardLine { cards: ModelRc::new(VecModel::from(cards)) }
}

/// 哪些地址的数值变了。占用的地址个数变了是改了类型，不算
fn changed_addresses(old: &[Row], new: &[Row]) -> HashSet<u16> {
    let old: HashMap<u16, &[u16]> = old.iter().map(|row| (row.address, &row.words[..])).collect();
    new.iter()
        .filter(|row| {
            old.get(&row.address)
                .is_some_and(|words| words.len() == row.words.len() && *words != row.words)
        })
        .map(|row| row.address)
        .collect()
}

fn address_text(row: &Row) -> String {
    match row.words.len() {
        1 => row.address.to_string(),
        n => format!("{} – {}", row.address, usize::from(row.address) + n - 1),
    }
}

/// 一个数据 → 卡片上显示的文字
fn card(area: Area, row: &Row, changed: &HashSet<u16>) -> RegisterCard {
    let bits = area.is_bits();
    let on = bits && row.words[0] != 0;
    let change = match (row.change, bits) {
        (Change::Fixed, _) => "",
        (Change::Step, false) => "+1",
        (Change::Step, true) => "翻转",
        (Change::Wave, false) => "跳动",
        (Change::Wave, true) => "随机",
    };
    let raw: Vec<String> = row.words.iter().map(|w| format!("{w:04X}")).collect();
    RegisterCard {
        address: row.address.into(),
        title: address_text(row).into(),
        format: if row.own_format { row.format.short_name() } else { String::new() }.into(),
        value: match (bits, on) {
            (true, true) => "ON".into(),
            (true, false) => "OFF".into(),
            _ => row.format.show(&row.words).into(),
        },
        raw: if bits { "".into() } else { raw.join(" ").into() },
        change: change.into(),
        on,
        changed: changed.contains(&row.address),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_real_value_changes_flash() {
        let row = |address, words: &[u16]| Row {
            address,
            format: Format::UNSIGNED,
            own_format: false,
            change: Change::Fixed,
            words: words.to_vec(),
        };
        let old = [row(0, &[1]), row(1, &[2]), row(2, &[3, 4]), row(4, &[5])];
        // 0 变了；1 没变；2 从两个地址拆成一个；3 是拆出来的；4 变了
        let new = [row(0, &[9]), row(1, &[2]), row(2, &[3]), row(3, &[4]), row(4, &[6])];
        assert_eq!(changed_addresses(&old, &new), HashSet::from([0, 4]));
        assert!(changed_addresses(&new, &new).is_empty());
    }
}
