# modbus-bridge

Windows 上的 Modbus 小工具，两个功能可以同时开：

- **桥接**：浏览器(WebSocket) ⇄ 本程序 ⇄ 串口转 WiFi 模块或其他 Modbus 设备(TCP)。浏览器不能直接连 TCP，用它中转。断线会自动重连。
- **模拟器**：假装成一台或多台 Modbus 从机，不接硬件也能测试。

> **注意**：写入寄存器会直接控制真实设备（电源、电机、阀门等），操作前请确认安全。本软件按原样提供，风险由使用者承担。
> 监听的端口对局域网开放，而且没有密码，请只在可信的网络里使用。

## 桥接说明

填好模块的 IP 和端口，点「启动」，网页连 `ws://127.0.0.1:8080`。数据原样转发，不解析也不修改：WebSocket 的一条二进制消息就是一段要发给设备的字节，设备回的字节也以二进制消息发回来。

## 模拟器说明

- 默认同时监听 TCP 8899 和 WebSocket 8081，两边读写的是同一批从机。
- 可以添加多台从机，各有各的地址、范围、默认类型和寄存器；主站发给哪个地址就由哪台应答。
- RTU（透传）和 Modbus-TCP（网关）两种报文自动识别。
- 支持功能码 01、02、03、04、05、06、0F、10；其他功能码、超范围的地址会回异常码。
- 每个数据一张卡片，点卡片修改。支持 16 位、Long、ULong、Float（占 2 个地址）、Double（占 4 个），各有四种字节顺序。
- 数值变动时，卡片会闪一下黄色。
- 数值可以固定、每秒 +1 或小幅跳动；改过的寄存器和参数存在 exe 旁边的 `modbus-bridge.json`。
- 想连桥接一起测：桥接页的模块地址填 `127.0.0.1`、端口 8899。

## 编译

需要 Windows、[Rust](https://rustup.rs) 和 Visual Studio 的 C++ 生成工具。在本目录运行：

| 命令 | 作用 |
|---|---|
| `cargo run` | 编译并打开（调试版，带控制台，方便看报错） |
| `cargo check` | 只检查有没有写错，不生成 exe，最快 |
| `cargo test` | 跑测试 |
| `cargo build --release` | 出正式版：`target/release/modbus-bridge.exe` |

`target` 是编译缓存，占空间大，可以随时用 `cargo clean` 清掉。

## 建议的阅读顺序

1. `src/config.rs`：结构体、默认值、JSON 读写、出错怎么处理（`Result`）。
2. `src/device.rs`：模拟设备。只有普通逻辑，没有网络和界面，文件末尾的测试就是用法示例。
3. `src/format.rs`、`src/modbus.rs`：几个寄存器怎么拼成浮点，报文怎么拆、怎么装。
4. `ui/`：界面长什么样。`common.slint` 是配色和共用小组件，`app.slint` 是窗口和桥接页，`sim.slint` 是模拟器页。
5. `src/main.rs`、`src/bridge_page.rs`、`src/sim_page.rs`：按钮点下去发生什么，后台消息怎么显示到界面。
6. `src/simulator.rs`、`src/bridge.rs`：网络部分，用到异步（`async` / `select!`）和通道，最难，放最后。

## 练手的小改动

- 改 `ui/common.slint` 里 `Theme` 的颜色。
- 改 `src/bridge.rs` 里的 `RETRY_DELAYS`，调整重连间隔。
- 在状态卡片上多显示一项「已收发多少字节」：要改 `Event`、`bridge_page.rs` 里的 `tick` 和界面，正好把几个文件串一遍。

## 许可证

本项目代码用 [MIT](LICENSE) 许可证。用到的第三方库见 [THIRD-PARTY-LICENSES.txt](THIRD-PARTY-LICENSES.txt)，发布 exe 时请一起附上；升级依赖后要重新整理这个文件。

界面使用 [Slint](https://slint.dev)，按其 Royalty-free 许可证使用，该许可证要求保留下面的标识和程序里的「关于」页：

[![Made with Slint](https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png)](https://slint.dev)

Modbus 是其权利人的商标，本项目与其没有关联。
