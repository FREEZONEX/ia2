# Modbus TCP 流量回环

**Loopback only. Never connect this example to field equipment.** 只使用新启动的 IA2 内置演示从站 `127.0.0.1:5502`。这份程序会写线圈和保持寄存器，且反馈恢复后可自行恢复输出。请勿改指现场设备、网关或转发端口，也不要部署到边缘设备。

## 启动与验证

在解压后的 IA2 发布包根目录执行以下命令。若使用源码构建，请在仓库根目录操作，将下文的 `./bin/` 换成 `./target/release/`，`./web` 换成 `./apps/web/dist`。

先确认没有其他程序在使用 3001 或 5502。在第一个终端启动服务器，保持运行。

```sh
RUST_LOG=info ./bin/server --bind 127.0.0.1:3001 --demo-modbus-addr 127.0.0.1:5502 --static-dir ./web
```

确认**本次启动的同一进程**打印了两条成功日志，分别为 `server listening` 对应 `127.0.0.1:3001` 和 `demo modbus slave listening` 对应 `127.0.0.1:5502`。如果端口占用、从站启动失败或缺少任一成功日志，立即停止本次演示。新版 `/health` 的 `demo_modbus_addr` 返回本进程实际绑定的地址，监听失败时为空。旧版只返回配置地址。

确认 `examples/modbus_loopback/devices/demo.toml` 仍指向上述本机地址。在第二个终端进入相同目录，运行以下命令。

```sh
export IA2_SERVER=http://127.0.0.1:3001
export IA2_PROJECT=modbus_loopback
demo="$(mktemp -d)/modbus_loopback"
cp -R examples/modbus_loopback "$demo"
./bin/cs project check "$demo"
./bin/cs project open "$demo"
./bin/cs check hmi/flow
./bin/cs sim run "$demo/scenarios/track.toml"
./bin/cs sim run "$demo/scenarios/limits.toml"
```

`track.toml` 先确认反馈有效，再启用回路。流量依次跟踪 72% 和 28%，每个阶段检查误差在满量程 ±0.5% 以内保持 500 ms。停用后，启用回读变为关、阀位回到零，流量衰减到 0.1% 以下。最后检查扫描看门狗未触发。`limits.toml` 接着检查越界停用和恢复。设定为 101% 或 −1% 时，回读必须停用且阀位归零。在 100% 和 0% 两个边界，回路都能重新启用。

`limits.toml` 最后把设定值调到 60%，等阀位和流量回读都升高，再故意让 5 次扫描超期。看门狗触发后，场景会检查 C0 已关闭、HR0 和 HR1 都回到零，并确认后续扫描没有解除锁定。此时日志中的 `scan watchdog` 是预期结果。每个场景结束时程序自动停止。

## 手动体验

执行 `./bin/cs run`，在 [本机 IDE](http://127.0.0.1:3001/?project=modbus_loopback) 打开 **HMI → flow**。三条曲线默认共用百分比刻度，点击趋势图的 **shared** 可切换成独立刻度。依次点「设为 72%」「启用」，等跟踪指示灯亮起，再点「设为 28%」。每次写入都需要确认。也可以输入 0–100 的设定值并按回车。

观察阀位先快速变化，流量随后靠近设定值。点「停用」并确认，等待流量回落，再执行 `./bin/cs stop`。在第一个终端按 Ctrl+C 退出服务器。

## 回路如何工作

ST 每 25 ms 执行一次，Modbus 每 10 ms 轮询。各地址均从零开始，寄存器原始值 0–10000 对应满量程 0–100%。可在程序运行时用 `./bin/cs api GET /api/_demo/slave` 单独查看从站存储值。

| 地址 | 写入变量 | 回读变量 | 作用 |
|---|---|---|---|
| C0 | `enable_cmd` | `enable_fb` | 使能软件对象 |
| HR0 | `valve_cmd` | `valve_fb` | 向对象提供阀位 |
| HR1 | `sim_flow` | `flow_fb` | 向控制器提供流量反馈 |

控制器以设定值加上 0.7 倍偏差计算阀位，限制在 0–100%。一阶对象每次扫描向回读阀位靠近剩余差值的 8%，停用时向零衰减。控制器只从 HR1 读取流量，软件对象只从 C0、HR0 获取执行状态。若总线不健康或最近一次成功轮询已超过 200 ms，程序将启用指令和阀位指令置零。断线时无法确认从站收到指令，模拟回读也不能证明物理设备动作。
