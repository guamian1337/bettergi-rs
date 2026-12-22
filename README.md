# bettergi-rs

BetterGI Rust 原生重构仓库（独立 Cargo Workspace，解耦控制面 + Slint 桌面界面 + 原生视觉与寻路引擎）。

## Workspace 结构

- `crates/bgi-control`: UI 与后台 Core 的纯数据控制/事件协议与持久化配置（无 UI/Win32/OpenCV 依赖）
- `crates/bgi-capture`: Win32 窗口枚举、WGC 抓屏（支持同步低延迟 / 双缓冲高吞吐回读策略）与固定容量帧池
- `crates/bgi-input`: `SendInput` 键鼠模拟 + 进程级单例 `RawInputHub` 全局热键监听
- `crates/bgi-cv`: OpenCV 5.1.0 视觉匹配、小地图定位与大地图 SIFT 识别
- `crates/bgi-infer`: PaddleOCR 双后端推理（支持 `ONNX Runtime` 与 `OpenCV 5.1 DNN` 实时切换）
- `crates/bgi-mask`: 悬浮遮罩层（地图点位遮罩、后台角色技能 CD 悬浮提示、自定义 HTML HUD）
- `crates/bgi-pathing`: 路径 `.json` 解析、两段式到达判定、默认传送与基米传送执行器
- `crates/bgi-script`: 原生 JS 自动化脚本运行时、键鼠录制回放与任务合集编排
- `crates/bgi-task`: 一条龙、自动秘境、地脉花、首领讨伐、幽境危战及日常自动化任务
- `crates/bgi-ui`: `Slint 1.19` 声明式界面（工作区内部仅依赖 `bgi-control`，支持深/浅双主题与悬浮小窗）
- `crates/bgi-app`: `bettergi.exe` 入口（`mimalloc`、Win32 托盘生命周期、Slint Skia GPU / Software 自适应渲染）

## 设计文档

- [Slint UI 设计规范与布局约束](docs/ui-design-spec.md)
- [Native JS v2 运行时设计](docs/native-js-v2-design.md)

## 构建

```powershell
# 编译与运行
cargo build --workspace
cargo run -p bgi-app

# 准备原生依赖（ONNX Runtime / OpenCV 5.1.0 SDK）
.\scripts\setup_native_deps.ps1
```
