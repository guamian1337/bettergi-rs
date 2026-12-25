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
- `crates/bgi-ui-slint`: Slint 编译与组件资源 crate
- `crates/bgi-app`: `bettergi.exe` 入口（`mimalloc`、Win32 托盘生命周期、Slint Skia GPU / Software 自适应渲染）

## 设计文档

- [Slint UI 设计规范与布局约束](docs/ui-design-spec.md)
- [Native JS v2 运行时设计](docs/native-js-v2-design.md)

## 环境前置

- Rust（edition 2024，`x86_64-pc-windows-msvc` 工具链）
- Visual Studio C++ 生成工具与 Windows 10/11 SDK（`ucrt` / `shared` / `um`）
- LLVM / `libclang`（默认 `C:\Program Files\LLVM\bin`，或设置环境变量 `LIBCLANG_PATH`）
- OpenCV 5.1.0 Windows SDK（手动解压至 `vendor/opencv51/opencv`，包含 `build/include`、`build/x64/vc16/lib/opencv_world510.lib` 与 `build/x64/vc16/bin/opencv_world510.dll`；`setup_native_deps.ps1` 的 `-DownloadOpenCv` 自动下载已移除）
- ONNX Runtime 动态库（通过 `-OrtSourceDir <包含 onnxruntime.dll 的目录>` 复制至 `vendor/ort/`）

> 注：`vendor/opencv-binding-generator` 是针对 OpenCV 5.1.0 `dnn` 缺失导出符号（`cv_dnn_Net_argType_const_Arg`、`cv_dnn_GlobalAveragePoolLayer_create_const_LayerParamsR`）的最小 patch，已纳入 Git 跟踪。

## 构建与资产准备

```powershell
# 1. 生成 .cargo/config.toml 并复制 ONNX Runtime / OpenCV 运行库
.\scripts\setup_native_deps.ps1 -OrtSourceDir "<path-to-onnxruntime-dir>"

# 2. 同步 NuGet 地图/模型/通用资产与 GameTask 必需子集（或给上一步加 -SyncNuGetAssets）
.\scripts\setup_nuget_assets.ps1
# 若仓库不在 better-genshin-impact 同级目录，可显式指定 GameTask 来源：
.\scripts\setup_nuget_assets.ps1 -GameTaskSourceDir "<path-to-BetterGenshinImpact\GameTask>"
# 注：BetterGI.Assets.Model 1.0.41 已包含战斗模型（avatar_side_classify_sim.onnx、e_classify_sim.onnx、q_classify_sim.onnx），
# 仅在需要重新校验 SHA256 或手动替换模型时运行 .\scripts\setup_combat_assets.ps1。
# 另注：PP-OCRv6_tiny_* 为核心必需模型（BetterGI.Assets.Model 1.0.41 未包含），
# setup_nuget_assets.ps1 会自动从官方 PaddlePaddle/PP-OCRv6_tiny_{det,rec}_onnx 下载并校验 SHA-256，
# package_dist.ps1 也会强制校验该 4 个文件（缺失即失败，不回退 PP-OCRv6_small_*）。

# 3. 编译、测试与运行
cargo build --workspace
cargo test --workspace
cargo run -p bgi-app

# 4. 对外发布构建与白名单打包（启用 thin LTO、关闭调试符号与增量编译）
cargo build --profile dist -p bgi-app
.\scripts\setup_native_deps.ps1
.\scripts\package_dist.ps1 -Profile dist -AllowCleanOutput
# 可选：加 -SkipUnusedModels 裁剪未引用模型，加 -IncludeVcRedist 附带 vc_redist.x64.exe
```

## 干净用户机器运行前置条件

- Windows 10/11 x64
- **Microsoft Visual C++ 2015–2022 Redistributable (x64)**（提供 `MSVCP140.dll`、`MSVCP140_1.dll`、`VCRUNTIME140.dll`、`VCRUNTIME140_1.dll`、`CONCRT140.dll`）
- **Media Feature Pack**（仅 Windows 10/11 N/KN 版需要，供 `opencv_world510.dll` 加载 `MFPlat.DLL` / `MF.dll` / `MFReadWrite.dll`）
- **Microsoft Edge WebView2 Runtime**（仅在启用 `HtmlMask` 悬浮窗时需要）
- **中文字体**（Slint UI 使用系统 `Microsoft YaHei UI` 与 `Consolas`）
- 无 GPU / 驱动异常或虚拟机环境可通过 `--software-ui` 强制启用 CPU 渲染

发布目录必须同时包含：`bettergi.exe`、`opencv_world510.dll`、`onnxruntime.dll`、`assets/`、`LICENSE`、`THIRD_PARTY_NOTICES.md` 及 `licenses/`。

## 许可

本项目采用 **GPL-3.0-only** 许可证，详见 [LICENSE](LICENSE) 与 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。
