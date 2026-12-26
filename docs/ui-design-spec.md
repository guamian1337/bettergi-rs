# BetterGI-RS Slint UI 设计规范

本文档记录 `crates/bgi-ui-slint/ui/` 的视觉层级、双主题对比度标准、统一术语、去重原则、公共组件契约与响应式布局约束，作为后续新增页面或设置项的统一准绳。

## 1. 表面层级与双主题对比度 (`theme.slint`)

采用 4 层灰阶表面体系，严禁在页面 `.slint` 中硬编码色值（`#hex` / `rgba(...)`），所有前景/背景均须引用 `Theme.*` 语义 Token：

- **Layer 0 (`bg-canvas`)**：应用画布底色（深 `#0c1017` / 浅 `#e8eef5`）
- **Layer 1 (`bg-sidebar`, `bg-topbar`)**：导航与顶栏底色（深 `#111620` / 浅 `#f8fafc`）
- **Layer 2 (`bg-card`)**：主卡片容器（深 `#161d2b` / 浅 `#ffffff`），浅色模式带轻阴影
- **Layer 3 (`bg-card-alt`, `bg-input`)**：嵌套子面板、从属参数区（如高速传送延时微调）及输入框；**卡片内嵌套折叠卡时必须设置 `alt: true`** 以避免浅色模式双重阴影

**WCAG AA 对比度红线（正文 ≥ 4.5:1，非文本 UI 边界 ≥ 3.0:1）**：
- 浅色模式语义文字色：`text-sky: #075985`、`text-green: #166534`、`text-amber: #92400e`、`text-red: #b91c1c`
- `border-strong`（深 `#647999` / 浅 `#7b8ba1`）：深色模式下对 `bg-card-alt` 为 **3.46:1**、对 `bg-card` 为 **3.81:1**、对 `bg-input` 为 **4.09:1**（满足 WCAG 1.4.11 ≥ 3.0:1）
- `soft-blue` 按钮悬停态统一引用 `Theme.soft-blue-hover`（浅色透明度 `0.16`，避免压低 `text-sky` 对比度）
- 激活行 / 选中行（底色 `Theme.soft-green` 或 `Theme.soft-blue`）内部状态徽标使用 `bg-color: Theme.bg-card; bordered: true;`，禁止双层浅底叠加
- 非悬停拖拽手柄与行内轮廓图标不透明度不低于 `0.70`

**语义禁用态 Token（禁止整块 `opacity` 降低对比度）**：
- `bg-input-disabled`（深 `#0e1420` / 浅 `#f1f5f9`）、`border-disabled`（深 `rgba(255, 255, 255, 0.08)` / 浅 `#cbd5e1`）、`text-disabled`（深 `#8193ab` / 浅 `#526074`）
- 实测 WCAG AA 对比度（均 ≥ 4.5:1）：
  - 深色 `text-disabled` 在 `bg-input-disabled` 上为 **5.87:1**，在 `bg-card` 上为 **5.38:1**，在 `bg-card-alt` 上为 **4.90:1**
  - 浅色 `text-disabled` 在 `bg-input-disabled` 上为 **5.84:1**，在 `bg-card` 上为 **6.39:1**
- `BgiButton`、`BgiSwitchTrack`、`BgiToggleRow`、`BgiInputRow`、`BgiSearchInput`、`BgiTextAreaRow` 与禁用列表行统一使用上述语义 Token（含标签与占位符）

**按钮交互态对比度规范**：
- `BgiButton` 的 `loading` / `pressed` 状态不得对主色或文字使用 `with-alpha(...)`（避免浅色模式洗白降对比度）：
  - `loading` 使用不透明语义悬停底色并维持前景 100% 对比度，后缀统一使用 Unicode `…`
  - `pressed` 使用 `.darker(...)`（`ghost` / `ghost-danger` 使用对应悬停底色 `.darker(...)`）提供清晰按压反馈

**导航徽标与滑块 Token**：
- `bg-nav-badge`：深 `rgba(255, 255, 255, 0.06)` / 浅 `rgba(15, 23, 42, 0.10)`
- `bg-nav-badge-active`：深 `rgba(59, 130, 246, 0.18)` / 浅 `rgba(37, 99, 235, 0.14)`
- `shadow-seg-thumb`：已接入 `BgiSubTab` 激活滑块的轻阴影（当前 `theme.slint` 零废弃 Token）

## 2. 统一术语与中文文案规范

所有 `.slint` 页面与 `crates/bgi-ui` 用户可见字符串统一以 `app.slint` 新版导航命名为准：

- **辅助开关**：`开启辅助` / `正在开启` / `停止辅助`（不使用旧词「开始监听 / 停止监听」）
- **任务组织**：`每日一条龙` / `自由清单` / `子清单` / `单项任务`（不使用旧词「任务合集 / 合集 / 子合集」）
- **资源与脚本**：`下载资源` / `在线仓库` / `采集路线` / `地图追踪` / `自动化脚本`（不使用旧词「资源仓库 / 订阅仓库 / 寻路」）
- **搜索与筛选清空**：仅清空搜索词用 `清空搜索`（含 `BgiSearchInput` 右侧 `×` 提示）；同时重置搜索词与全部过滤条件用 `清空筛选`
- **标点规范**：省略号统一使用 `…`（禁用 ASCII `...`）；中文语境括号与冒号统一使用全角 `（）` / `：`（代码标识符、快捷键显示如 `Ctrl+K`、时间戳 `12:34:56`、分辨率与比例保留半角）
- **玩家友好表达**：避免在选项或状态中暴露开发过程标记、调试 `{:?}` 格式或无说明缩写（如用「技能冷却」代替「CD」、「地图点位提示」代替「地图遮罩」、「诊断目录」代替内部路径名）；底层报错先给出可读结论与下一步建议，完整堆栈仅写入运行日志
- **Slint `@tr(...)` 注意事项**：含 JSON 示例等字面花括号 `{}` 的占位符须去掉 `@tr(...)` 或转义 `{{` / `}}`，避免编译期将其误判为格式占位符；静态按钮/标题/状态文案优先包裹 `@tr(...)`

## 3. 按钮去重与单一控制入口原则

同一视图内禁止对同一动作并排出现多个高权重按钮或重复徽标：

- **辅助开关**：统一常驻于顶栏右侧（`开启辅助 / 正在开启 / 停止辅助`），首页状态卡与步骤卡不再重复放置
- **窗口退出**：依赖系统窗口原生关闭按钮，顶栏不放置冗余「退出」按钮
- **全局急停**：空闲无任务时首页不再展示冗余急停按钮；任务运行态由顶栏下方 `34px` 全局进度条统一承载单颗红色 `急停（快捷键）` 按钮，全屏任意时刻仅保留 1 处急停入口
- **运行中任务停止**：
  - `自由清单` 页仅在右侧工具栏保留单一红色停止切换按钮，进度横幅内不再重复
  - `下载资源` 顶部仅在非对应子页显示单一跨子页停止按钮（非 `地图追踪` 子页显示「停止追踪」，非 `自动化脚本` 子页显示「停止脚本」），避免与子页内停止按钮重复
- **快捷键捕获取消**：行内按钮已切换为红色「取消」，卡片头部不再额外放置「取消捕获」
- **筛选清空**：`BgiSearchInput` 右侧预留固定 `26px` 清除槽位（避免显隐 `×` 时输入框宽度跳变），仅清空搜索词；工具栏 `清空筛选` 一键重置搜索词与全部过滤条件

## 4. 响应式断点与布局约束

- **窗口最小尺寸 (`app.slint`)**：常规窗口 `min-width: 720px`（悬浮小窗 `pip-active` 时允许收缩至 `300px`）
- **侧栏断点 (`sidebar-compact: root.width < Theme.bp-wide`)**：`< 1020px` 时收窄为 `58px` 紧凑模式；收起态保留状态/计数角标圆点（`has-dot || badge`）并在 `accessible-label` 中补充计数
- **顶栏断点（基于主内容区宽度 `main-width = root.width - sidebar-width - 1px` 计算，覆盖 720px / 820px / 920px / 1020px 临界宽度无裁切）**：
  - `compact-topbar: main-width < 940px`：搜索入口折叠为纯图标按钮，状态胶囊限宽 `160px`
  - `ultra-compact-topbar: main-width < 740px`：紧缩内边距与窗口下拉宽至 `132px`、`悬浮小窗` 收敛为 `小窗`、状态胶囊限宽 `128px`
  - `show-autosave-badge: ShellStore.auto-saved-visible && main-width >= 820px`
  - 左区配置 `horizontal-stretch: 1; min-width: 0px;`，页面标题与状态胶囊均配置 `overflow: elide`
- **进度条与 Toast**：全局任务进度条固定 `height: 34px`（详情文本 `max-width: main-width * 0.36`，进度条 `min-width: 60px`）；Toast 文本配置 `min-width: 0px; wrap: word-wrap;` 且内部放置 `TouchArea {}` 吸收点击防穿透
- **悬浮小窗 (`pip-active`)**：允许收缩至 `300px`，`< 360px` 时隐藏快捷键徽标；无画面帧时按 `preview-enabled` 区分「等待画面帧…」与「未开启画面预览」；预览 `Image` 配置 `accessible-role: image` 与 `accessible-label`
- **同行基线对齐**：`compact` `BgiButton`（`28px`）与 `ComboBox` / `BgiInputRow`（`30px`）同行时，须显式居中；无显式高度的 `HorizontalLayout` 内不要直接对子项写 `y: (parent.height - self.height) / 2;`（改用外层 `VerticalLayout { alignment: center; }` 避免布局拉伸告警）
- **表单与窄窗防溢出**：
  - 禁止给 `ComboBox` 或长输入框写死不可收缩的大宽度；常规表单行优先弹性伸缩（整行 `BgiToggleRow` 建议收敛至 `max-width: 560px`），避免宽屏下开关滑块与标题视线断裂
  - 多于 4 个控件的横向工具/选项行（如寻路选项、6 项画面识别探测 `ProbeTile`）拆分为 2 行或 2×3 / 3×2 网格
  - `ScrollView` 内承载多张卡片的 `VerticalLayout` 必须设置 `alignment: start;`，防止卡片被纵向拉伸产生大片空白
- **空状态与文本截断**：
  - 所有列表页须区分「无数据空态」与「搜索/筛选无匹配空态」（后者提供一键 `清空筛选` / `清空搜索`）；运行日志页通过 `LogsStore.log-total-count` 精确区分两类空态
  - 长文件名、长路径、动态标题、徽标及按钮文字须配置 `overflow: elide` 或 `max-width`
  - 日志列表时间戳、等级与模块列使用等宽字体（`Consolas`），底部详情面板使用固定高度容器防止撑爆视口

## 5. 设置页信息架构与控件视觉规范 (`settings.slint`)

常规设置拆分为 3 张主卡片 + 1 张默认折叠的开发者卡片，内容区居中收敛（`max-width: 840px`）：

**控件选型阶梯**：
- **核心模式 / 场景预设（2～3 项且需直观说明）**：使用可选中卡片 `PresetCard`（选中态 `Theme.soft-blue` + `Theme.accent-blue` 描边 + 右上角 `8px` 蓝色圆点）
- **2～3 选 1 策略项**：使用模型驱动的 `SettingSegmentRow`（左侧「标题 + 生效徽标 + 随选项实时切换的说明」，右侧 `BgiSubTabBar` 分段胶囊切换器，窄窗支持 `stacked` 堆叠）
- **4 项以上精细数值档位**（如倍率微调）：保留紧凑 `ComboBox`，并在上方提供分段预设胶囊

**卡片分区**：
1. **外观与基础配置**：界面主题、失焦自动激活窗口、首选游戏进程名（含国服 / 国际服快选）、资源目录（保留固定宽度「恢复默认」防抖动）
2. **传送设置**：`默认传送（推荐）` 与 `高速传送（低延迟）` 双列卡片；高速传送子容器提供延时预设与 5 档滚轮速度实时说明
3. **渲染、抓屏与识别引擎**：顶部提供 `日常推荐` / `多开 / 远程桌面` / `本地高性能` 三列预设卡与「自定义组合」徽标；下方 4 项引擎策略采用 `SettingSegmentRow`，配生效徽标（`重启生效` / `即时生效`）与白话说明
4. **高级与诊断选项（默认折叠）**：E 技能状态分类器、全量诊断日志录制、导出诊断包、打开诊断目录

## 6. 公共组件契约与弹窗体系

- **公共组件 (`components.slint`)**：
  - 开关统一复用 `BgiSwitch` / `BgiToggleRow`（含悬停轨道反馈与浅色滑块描边）；指标卡统一复用 `BgiStatBox`
  - 可选向后兼容扩展属性（均带默认值）：`BgiCard.card-padding: 12px`、`BgiSearchInput.enabled: true`、`BgiTextAreaRow.enabled: true`、`BgiComboBox.a11y-label: ""`
  - 所有设置了 `accessible-label` 的元素必须同时显式声明 `accessible-role`（如 `BgiComboBox` 外层使用 `groupbox`，预览 `Image` 使用 `image`）
  - 输入与选择控件（`BgiInputRow` / `BgiSearchInput` / `BgiComboBox` / `BgiTextAreaRow`）统一提供 `1.5px` `Theme.accent-sky` 聚焦环
- **统一弹窗壳 (`BgiModal`) 与焦点陷阱 (`modals.slint`)**：
  - 所有模态弹窗（确认框、分享链接导入、参数编辑、新建/重命名/复制自由清单、取消订阅、添加项目、命令面板）统一复用 `BgiModal`（`Theme.modal-backdrop`、`1px` `Theme.border-subtle` 外框、`card-padding: 16px`、带关闭按钮标题栏与底栏分割线）
  - 主界面外层 `FocusScope` 绑定 `enabled: !root.any-modal-open` 防止 `Tab` 穿透；`Ctrl+K` 仅在无其他阻塞弹窗打开时唤起命令面板（已打开时可再次按 `Ctrl+K` 或 `Esc` 关闭）
  - `settings-modal` 支持 `Ctrl+Enter` 保存、无参数空态展示、搜索无匹配一键 `清空搜索`、`恢复默认` 使用 `ButtonVariant.ghost-danger`
  - `unsub-modal` 默认聚焦 `取消` 按钮，勾选删除本地文件时图标与说明文字切换为红色危险态
  - `command-palette` 预留固定 `26px` 清空槽位，激活项常驻 `Theme.soft-blue` + `Theme.border-soft-blue` + 左侧 `3px` `Theme.accent-blue` 竖条（鼠标悬停不覆盖选中态）
  - 危险型轻量操作（删除、移除、重置、清空）统一使用 `ButtonVariant.ghost-danger`
- **双栏严格等宽规则**：在 Slint `HorizontalLayout` 中承载复杂子卡片（如 `tasks.slint` 2×2 任务网格）时，使用显式 `two-col-width: max(300px, (content-max-width - 10px) / 2)` 计算列宽（`< 960px` 自动切换单列堆叠），避免子行 `min-width` 失衡。
- **异步成功 Toast 约束 (`crates/bgi-ui`)**：写操作提示仅在后台指令返回 `Ok(())` 后触发（`send_cmd_with_ok_toast`），严禁在异步发送前提前弹成功 Toast；失败路径须经 `format_command_error` 保留日志并向用户输出首行可读摘要与指引。
- **原生 `LineEdit` 主题填充色说明**：Slint 标准 `std-widgets.slint` 的 `LineEdit` 由配色方案控制内部填充，因此 `BgiInputRow` 与 `BgiSearchInput` 在禁用态下使用语义化 `bg-input-disabled` / `border-disabled` / `text-disabled` 呈现，启用态依赖全局 `Palette` 与外框聚焦环保持协调。
- **扩展系统 Token**：`bg-seg-track` / `bg-seg-thumb` / `border-seg-thumb` / `shadow-seg-thumb`、`bg-chrome-pill*`、`bg-subtle-btn*`、`border-switch-thumb`、`bg-nav-badge*`、`bg-input-disabled` / `border-disabled` / `text-disabled`、`font-micro` / `font-heading`、`radius-sm` 均由 `theme.slint` 统一维护。
