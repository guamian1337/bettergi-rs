# BetterGI-RS Slint UI 设计规范

本文档记录 `crates/bgi-ui-slint/ui/` 的视觉层级、双主题对比度标准、去重原则与响应式布局约束，作为后续新增页面或设置项的统一准绳。

## 1. 表面层级与双主题对比度 (`theme.slint`)

采用 4 层灰阶表面体系，严禁在页面 `.slint` 中硬编码色值，所有前景/背景均须引用 `Theme.*` 语义 token：

- **Layer 0 (`bg-canvas`)**：应用画布底色（深 `#0c1017` / 浅 `#e8eef5`）
- **Layer 1 (`bg-sidebar`, `bg-topbar`)**：导航与顶栏底色（深 `#111620` / 浅 `#f8fafc`）
- **Layer 2 (`bg-card`)**：主卡片容器（深 `#161d2b` / 浅 `#ffffff`），浅色模式带轻阴影
- **Layer 3 (`bg-card-alt`, `bg-input`)**：嵌套子面板、从属参数区（如基米传送延时微调）及输入框；**卡片内嵌套折叠卡时必须设置 `alt: true`** 以避免浅色模式双重阴影

**WCAG AA 对比度红线（正文 ≥ 4.5:1）**：
- 浅色模式语义文字色：`text-sky: #075985`、`text-green: #166534`、`text-amber: #92400e`、`text-red: #b91c1c`
- `soft-blue` 按钮悬停态统一引用 `Theme.soft-blue-hover`（浅色透明度 `0.16`，避免压低 `text-sky` 对比度）
- 激活行（底色 `Theme.soft-green`）内部状态徽标使用 `bg-color: Theme.bg-card; bordered: true;`，禁止双层 `soft-green` 叠加
- 非悬停拖拽手柄与行内轮廓图标不透明度不低于 `0.65 ~ 0.70`

**语义禁用态 Token（v21/v22，禁止整块 `opacity` 降低对比度）**：
- `bg-input-disabled`（深 `#0e1420` / 浅 `#f1f5f9`）、`border-disabled`（深 `rgba(255, 255, 255, 0.08)` / 浅 `#cbd5e1`）、`text-disabled`（深 `#8193ab` / 浅 `#526074`）
- 实测 WCAG AA 对比度（均 ≥ 4.5:1）：
  - 深色 `text-disabled` 在 `bg-input-disabled` 上为 **5.87:1**，在 `bg-card` 上为 **5.38:1**
  - 浅色 `text-disabled` 在 `bg-input-disabled` 上为 **5.84:1**，在 `bg-card` 上为 **6.39:1**
- `BgiButton`、`BgiSwitchTrack`、`BgiToggleRow` 与 `BgiInputRow` 禁用态统一使用上述语义 token，不再对整块容器或轨道叠加粗糙的 `opacity: 0.55 / 0.6`

**导航徽标浅色加深规范（v21/v22）**：
- `bg-nav-badge`：深 `rgba(255, 255, 255, 0.06)` / 浅 `rgba(15, 23, 42, 0.10)`（浅色加深以保持侧栏计数角标边界清晰）
- `bg-nav-badge-active`：深 `rgba(59, 130, 246, 0.18)` / 浅 `rgba(37, 99, 235, 0.14)`

## 2. 按钮去重与单一控制入口原则

同一视图内禁止对同一动作并排出现多个高权重按钮或重复徽标：

- **监听开关**：统一常驻于顶栏右侧（`开始监听 / 停止监听`），首页卡片不再重复放置
- **窗口退出**：依赖系统窗口原生关闭按钮，顶栏不放置冗余「退出」按钮
- **全局急停**：空闲无任务时首页不再展示冗余急停按钮；任务运行态由顶栏下方 `34px` 全局进度条统一承载单颗红色 `急停 (快捷键)` 按钮，全屏任意时刻仅保留 1 处急停入口
- **运行中任务停止**：
  - 任务合集页仅在右侧工具栏保留单一红色「停止并保留断点」切换按钮，进度横幅内不再重复
  - 脚本管理页在 JS 列表子页仅保留运行中行内的红色「停止」按钮；顶栏「停止脚本」仅在切至键鼠子页时显示
  - 键鼠录制状态徽标仅在非键鼠子页显示于顶栏，避免与录制卡片内「正在录制」重复
- **快捷键捕获取消**：行内按钮已切换为红色「取消」，卡片头部不再额外放置「取消捕获」
- **筛选清空**：`BgiSearchInput` 右侧预留固定 `26px` 清除槽位（避免显隐 `×` 时输入框宽度跳变），与列表工具栏「清空筛选」明确分工：框内 `×` 仅清空搜索词，工具栏「清空筛选」一键重置搜索词与全部过滤条件

## 3. 响应式断点与布局约束

- **窗口最小尺寸 (`app.slint`)**：常规窗口 `min-width: 720px`（悬浮小窗 `pip-active` 时允许收缩至 `300px`）
- **顶栏断点（`compact-topbar: root.width < 920px`，`ultra-compact-topbar: root.width < 820px`）**：自动隐藏搜索框文字与 `Ctrl+K` 键帽仅保留搜索图标，状态胶囊分别限宽 `160px` / `140px` 避免帧率文案裁切
- **侧栏断点 (`sidebar-compact: root.width < 1020px`)**：自动收窄为 `58px` 紧凑模式
- **进度条与弹窗**：全局任务进度条固定 `height: 34px` 以完整容纳 `28px` 紧凑按钮；Toast 内部必须放置 `TouchArea {}` 吸收点击防穿透
- **同行基线对齐**：`compact` `BgiButton`（`28px`）与 `ComboBox` / `BgiInputRow`（`30px`）同行时，须显式设置 `y: (parent.height - self.height) / 2;`
- **表单与窄窗防溢出**：
  - 禁止给 `ComboBox` 或长输入框写死不可收缩的大宽度；常规表单行使用 `horizontal-stretch: 1; min-width: 140px; max-width: 340px;`（整行 `BgiInputRow` 上限 `480px`），并统一加 `padding-left: 8px; padding-right: 8px;` 与 `BgiToggleRow` 左侧对齐
  - 超过 4 个控件的横向工具/选项行（如寻路选项、自动首领讨伐、6 项画面识别探测）须拆分为 2 行或 2×3 网格
  - `ScrollView` 内承载多张卡片的 `VerticalLayout` 必须设置 `alignment: start;`，防止卡片被纵向拉伸产生大片空白
- **空状态与文本截断**：
  - 所有列表页须区分「无数据空态」与「搜索/筛选无匹配空态」（后者提供一键「清除筛选 / 清空搜索」）
  - 长文件名、长路径及状态徽标必须配置 `overflow: elide` 或 `max-width`，防止挤出右侧操作按钮
  - 日志列表时间戳与等级列使用等宽字体（`Consolas`），底部详情面板使用固定高度 `ScrollView` 防止撑爆视口

## 4. 设置页信息架构与控件视觉规范 (`settings.slint`)

常规设置拆分为 3 张职责清晰的主卡片 + 1 张默认折叠的开发者卡片，避免底层开关堆砌与原生下拉框泛滥：

**控件选型阶梯（告别大面积原生 `ComboBox`）**：
- **核心模式 / 场景预设（2～3 项且需直观说明）**：使用可选中卡片 `PresetCard`（带标题、1 行说明、选中态 `Theme.soft-blue` 浅蓝底 + `Theme.accent-blue` 描边 + 右上角蓝色状态圆点），替代隐藏在下拉菜单里的模式选择
- **2～3 选 1 策略项**：使用 `SettingSegmentRow`（左侧「标题 + 生效徽标 + 随选项实时切换的说明」，右侧 `BgiSubTabBar` 分段胶囊切换器，带 `Theme.bg-row-hover` 行悬停反馈）
- **4 项以上精细数值档位**（如倍率微调）：仅在此类多档位精细调节处保留紧凑 `ComboBox`，并在上方提供 4 档分段预设胶囊（`极速 0.6×` / `默认 1.0×` / `稳健 1.4×` / `低帧 2.0×`）

**卡片分区**：
1. **外观与基础配置**：界面主题（`深色 / 浅色` 分段胶囊）、失焦自动激活窗口、首选游戏进程名（输入框旁置 `国服 / 国际服` 分段快选）、资源目录（非空时提供 `恢复默认`）
2. **传送设置**：`默认传送（推荐）` 与 `高速传送（低延迟）` 双列可选卡片；选择基米传送时，在缩进 `bg-card-alt` 子容器内提供 4 档延时预设胶囊与双列倍率微调
3. **渲染、抓屏与识别引擎**：顶部提供 `日常推荐` / `多开 / 远程桌面` / `本地高性能` 三列场景预设卡；下方 4 项引擎策略均采用 `SettingSegmentRow` 分段胶囊，配生效徽标（`重启生效` / `即时生效`）与随选中项实时切换的白话说明
4. **高级与诊断选项（开发者，默认折叠）**：E 技能状态分类器、全量诊断日志录制、打开诊断目录

**文案原则**：面向普通玩家使用结果导向中文（如「自动」「显卡加速」「纯 CPU」「低延迟同步」「OpenCV 轻量」），不在选项中暴露开发过程标记（如「已修复」）或无说明的底层引擎缩写。

## 5. 公共组件复用与特殊模式约束

- **公共开关 (`BgiSwitch`)**：列表行内独立开关统一复用 `components.slint` 导出的 `BgiSwitch`（含浅色模式滑块描边），禁止在业务页手写简配圆角开关。
- **双栏严格等宽规则**：在 Slint `HorizontalLayout` 中承载复杂子卡片（如 `tasks.slint` 一条龙与地脉花双栏）时，使用显式 `width: max(300px, (root.width - 44px) / 2);`（精确扣除内边距 `14px×2 + 6px` 与栏间距 `10px`），避免右侧多按钮行向上聚合 `min-width` 导致失衡。
- **悬浮小窗 (PiP) 口径**：`pip-active` 独立小窗模式允许收缩至 `300px`，`< 360px` 时自动隐藏快捷键徽标保证状态文案可读；无画面帧时按 `preview-enabled` 区分「等待画面帧...」与「未开启画面预览」。

- **统一弹窗壳 (`BgiModal`) 与焦点陷阱**：所有模态弹窗（确认弹窗、分享链接导入、参数编辑、命令面板）统一复用 `BgiModal` 承载 `Theme.modal-backdrop`、投影与防穿透；主界面外层 `FocusScope` 绑定 `enabled: !root.any-modal-open` 防止 `Tab` 穿透到背景层。弹窗主体容器配置 `accessible-role: groupbox;` 与 `accessible-label: root.title;`（Slint 1.x `AccessibleRole` 无 `dialog` 枚举值）。危险型轻量操作（删除、移除、重置、清空）统一使用 `ButtonVariant.ghost-danger`。禁止硬编码 `rgba(...)` / `#ffffff`，统一使用语义 Token。
- **宽卡片开关行收敛与垂直对齐（v21/v22）**：宽屏卡片内的 `BgiToggleRow` 建议收敛至 `max-width: 560px`，避免开关滑块与左侧标题相距过远导致视线断裂；行内开关轨道统一通过 `y: (parent.height - self.height) / 2;` 与左侧单行/双行标题保持垂直居中对齐。注意避免在 `HorizontalLayout` 中同时给 `BgiToggleRow` 与右侧占位 `Rectangle` 设置 `horizontal-stretch: 1`，以免多卡开关因文案长度（`preferred-width`）产生 X 轴漂移；多卡需锁齐时应使用相同计算宽度公式（如 `width: min(520px, max(220px, root.width - 210px));`），仅由右侧占位 `Rectangle` 独占剩余弹性空间。
- **原生 `LineEdit` 主题填充色说明（v21/v22）**：Slint 标准 `std-widgets.slint` 的 `LineEdit` 由系统/配色方案控制内部填充与边框，无法直接通过 `Theme.bg-input` 逐像素覆盖；因此 `BgiInputRow` 在禁用态（`!root.enabled`）下改为渲染语义化 `Rectangle`（`bg-input-disabled` / `border-disabled` / `text-disabled`），启用态依赖全局主题 `Palette` 与 `Theme.bg-input` 保持视觉协调。
- **扩展系统 Token**：`bg-seg-track` / `bg-seg-thumb`、`bg-chrome-pill*`、`bg-subtle-btn*`、`border-switch-thumb`、`bg-nav-badge*`、`bg-input-disabled` / `border-disabled` / `text-disabled`、`font-micro` / `font-heading`、`radius-sm` 均由 `theme.slint` 统一维护（零引用旧令牌已清理）。
