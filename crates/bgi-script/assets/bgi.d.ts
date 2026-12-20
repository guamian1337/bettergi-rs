/**
 * BetterGI Native JS v2 (`api_version: 2`) 类型声明文件。
 *
 * 使用方式（支持 `// @ts-check` 与 VS Code / TypeScript 智能提示）：
 * ```js
 * // @ts-check
 * import { game, cv, input, pathing, fs, tasks, log, settings, sleep, signal } from "bgi";
 *
 * const frame = await cv.capture();
 * try {
 *   const hits = await frame.ocr({ region: { x: 0, y: 0, width: 640, height: 120 } });
 *   log.info("OCR 识别完成", { count: hits.length });
 * } finally {
 *   frame.dispose();
 * }
 * ```
 *
 * 约定：
 * - 所有命名采用 camelCase（类型名采用 PascalCase）。
 * - 除纯本地工具（`log.*`、`signal` 状态查询、`frame.dispose()`、`settings`）外，
 *   所有宿主调用均为异步 `Promise<...>`。
 * - 所有可选参数与多参数调用均采用统一选项对象（options object），不提供多态重载签名。
 * - 图像帧必须通过 `try { ... } finally { frame.dispose(); }` 显式释放（不假设 QuickJS 支持 `using` 语法）；
 *   即使漏写或中途异常，宿主仍会在运行结束/取消时兜底回收全部句柄。
 * - `api_version: 2` 走原生 ESM `"bgi"` 模块，不加载兼容层 `compat-shim.js`。
 */

declare module "bgi" {
  // ---------------------------------------------------------------------------
  // 基础与通用类型
  // ---------------------------------------------------------------------------

  /** 任意可 JSON 序列化的值。 */
  export type JsonValue =
    | string
    | number
    | boolean
    | null
    | JsonValue[]
    | { [key: string]: JsonValue };

  /** 宿主错误类别，与 Rust 侧 `bgi_script::error::HostError` 一一对应。 */
  export type HostErrorKind =
    | "Unimplemented"
    | "InvalidArgs"
    | "Cancelled"
    | "Runtime"
    | "Io"
    | "Timeout";

  /**
   * 宿主侧以纯数据编码的错误载荷（Rust 侧绝不直接构造 QuickJS 异常对象）。
   * 原生模块桥接层在 JS 侧识别 `$hostError` 后解码并抛出 {@link BgiError}。
   */
  export interface HostErrorPayload {
    readonly $hostError: HostErrorKind;
    readonly message: string;
  }

  /** JS 侧捕获到的 BetterGI 宿主错误对象。 */
  export interface BgiError extends Error {
    readonly name: "BgiError";
    readonly kind: HostErrorKind;
    readonly message: string;
  }

  /** 二维坐标点（游戏客户区像素坐标或地图坐标，视具体 API 说明而定）。 */
  export interface Point2D {
    x: number;
    y: number;
  }

  /** 矩形区域（左上角坐标 + 宽高，单位：像素）。 */
  export interface Rect {
    x: number;
    y: number;
    width: number;
    height: number;
  }

  /** 鼠标按键枚举。 */
  export type MouseButton = "left" | "right" | "middle";

  /** 常见取消信号选项。 */
  export interface CancellableOptions {
    /** 可选的外部取消信号；未传入时默认联动运行期 {@link signal}。 */
    signal?: CancelSignal;
  }

  // ---------------------------------------------------------------------------
  // 取消信号与延时
  // ---------------------------------------------------------------------------

  /**
   * 精简取消信号（不提供 `addEventListener` / `removeEventListener`，避免 Rust→JS
   * 异步取消回调重入风险）。
   * 当宿主触发 `ScriptRun.cancel` 时，`aborted` 变为 `true`，阻塞中的宿主调用将及时以
   * `Cancelled` 错误拒绝。
   */
  export interface CancelSignal {
    /** 当前运行是否已被请求取消。 */
    readonly aborted: boolean;
    /** 取消原因；未取消时为 `undefined`。 */
    readonly reason: HostErrorKind | undefined;
    /** 若当前已取消，则同步抛出 `kind === "Cancelled"` 的 {@link BgiError}。 */
    throwIfAborted(): void;
  }

  /** {@link sleep} 选项。 */
  export interface SleepOptions extends CancellableOptions {
    /** 是否在等待边界跳过游戏窗口焦点检查（默认 `false`）。 */
    ignoreFocusCheck?: boolean;
  }

  /**
   * 当前脚本运行绑定的全局取消信号。
   * 会在用户停止任务或任务组切换时置为 `aborted === true`。
   */
  export const signal: CancelSignal;

  /**
   * 异步等待指定毫秒数（可被 {@link signal} 或 `options.signal` 立即中断）。
   * 默认在等待边界遵守宿主窗口焦点策略（失焦时软暂停或按配置尝试恢复焦点）。
   */
  export function sleep(ms: number, options?: SleepOptions): Promise<void>;

  // ---------------------------------------------------------------------------
  // 设置（只读）
  // ---------------------------------------------------------------------------

  /**
   * 宿主注入的只读脚本设置对象。
   * 由项目 `settings.json` 的默认值与用户保存值合并生成。
   */
  export const settings: Readonly<Record<string, JsonValue>>;

  // ---------------------------------------------------------------------------
  // 日志（log）
  // ---------------------------------------------------------------------------

  /** 结构化日志附加字段。 */
  export type LogFields = Record<string, JsonValue>;

  /** 纯本地日志输出命名空间（非阻塞同步调用）。 */
  export interface LogApi {
    /** 输出调试级日志。 */
    debug(message: string, fields?: LogFields): void;
    /** 输出信息级日志。 */
    info(message: string, fields?: LogFields): void;
    /** 输出警告级日志。 */
    warn(message: string, fields?: LogFields): void;
    /** 输出错误级日志。 */
    error(message: string, fields?: LogFields): void;
  }

  export const log: LogApi;

  // ---------------------------------------------------------------------------
  // 游戏状态与控制（game）
  // ---------------------------------------------------------------------------

  /** 游戏分辨率与 DPI 缩放信息。 */
  export interface GameMetrics {
    width: number;
    height: number;
    dpiScale: number;
  }

  /** {@link GameApi.setMetrics} 参数。 */
  export interface GameMetricsOptions {
    width: number;
    height: number;
    dpiScale?: number;
  }

  /** {@link GameApi.teleport} 参数。 */
  export interface TeleportOptions extends CancellableOptions {
    /** 目标传送点地图 X 坐标。 */
    x: number;
    /** 目标传送点地图 Y 坐标。 */
    y: number;
    /** 地图名称，默认 `"Teyvat"`。 */
    mapName?: string;
  }

  /** 游戏状态查询与高层操作命名空间。 */
  export interface GameApi {
    /** 获取当前游戏客户区宽高与 DPI 缩放比。 */
    getMetrics(): Promise<GameMetrics>;
    /** 设置脚本坐标系对应的游戏基准分辨率与 DPI 缩放比。 */
    setMetrics(options: GameMetricsOptions): Promise<void>;
    /** 读取当前账号 UID；无法识别时返回 `null`。 */
    getUid(): Promise<string | null>;
    /** 识别并返回当前队伍角色名称列表。 */
    getAvatars(): Promise<string[]>;
    /** 获取当前小地图视角朝向角度（度）。 */
    getCameraOrientation(): Promise<number>;
    /** 返回游戏主界面。 */
    returnMainUi(options?: CancellableOptions): Promise<void>;
    /** 传送到指定地图坐标附近的锚点或神像。 */
    teleport(options: TeleportOptions): Promise<void>;
    /** 传送到七天神像。 */
    teleportToStatue(options?: CancellableOptions): Promise<void>;
    /** 切换到指定名称的队伍，返回是否切换成功。 */
    switchParty(name: string, options?: CancellableOptions): Promise<boolean>;
    /** 切换到指定编号的角色（1..4）。 */
    switchCharacter(index: number, options?: CancellableOptions): Promise<void>;
    /** 设置大地图缩放级别。 */
    setBigMapZoomLevel(level: number, options?: CancellableOptions): Promise<void>;
    /** 点击大地图上的指定坐标点。 */
    clickMapPoint(point: Point2D, options?: CancellableOptions): Promise<void>;
    /** 重新登录游戏。 */
    relogin(options?: CancellableOptions): Promise<void>;
    /** 获取游戏服务器当前时间（ISO 8601 字符串）。 */
    getServerTime(): Promise<string>;
  }

  export const game: GameApi;

  // ---------------------------------------------------------------------------
  // 视觉识别与托管帧句柄（cv）
  // ---------------------------------------------------------------------------

  /** {@link CvApi.capture} 参数。 */
  export interface CaptureOptions {
    /** 可选：截取后立即裁剪的目标区域（未指定时截取完整客户区）。 */
    region?: Rect;
  }

  /** OCR 单条识别结果。 */
  export interface OcrResult {
    /** 识别出的文本内容。 */
    text: string;
    /** 识别置信度（0.0 ~ 1.0）。 */
    confidence: number;
    /** 文本框在来源帧或游戏客户区中的位置矩形。 */
    bounds: Rect;
  }

  /** 模板匹配结果。 */
  export interface TemplateMatch {
    /** 匹配到的矩形区域（左上角坐标 + 模板宽高）。 */
    bounds: Rect;
    /** 匹配中心点坐标（方便直接传给 `input.click`）。 */
    center: Point2D;
    /** 匹配得分（0.0 ~ 1.0）。 */
    score: number;
  }

  /** {@link Frame.ocr} 参数。 */
  export interface FrameOcrOptions {
    /** 限定在帧内的 OCR 区域；不传时识别整帧。 */
    region?: Rect;
    /** 可选：仅保留包含该子串的结果。 */
    contains?: string;
    /** 可选：最低置信度过滤阈值（0.0 ~ 1.0）。 */
    minConfidence?: number;
  }

  /** {@link Frame.findTemplate} 参数。 */
  export interface FrameTemplateOptions {
    /** 模板图片路径（相对脚本项目根目录或宿主资源目录）。 */
    templatePath: string;
    /** 限定在帧内的搜索区域；不传时搜索整帧。 */
    region?: Rect;
    /** 匹配得分阈值，默认 `0.8`。 */
    threshold?: number;
    /** 是否使用灰度匹配加速，默认 `false`。 */
    grayscale?: boolean;
  }

  /**
   * 托管图像帧句柄（内部持有宿主图像资源，句柄标识不向脚本公开）。
   *
   * 生命周期与安全回收说明：
   * - 必须在 `try { ... } finally { frame.dispose(); }` 中显式释放（不假设 QuickJS 支持 `using` 语法）。
   * - 即使脚本漏写释放或中途抛出异常，引擎也会在运行结束/取消时统一回收全部未释放句柄，
   *   保证宿主侧 `leaked_handles === 0`。
   * - 重复调用 `dispose()` 安全且幂等（不会抛错）；对已释放帧调用 `crop` / `ocr` /
   *   `findTemplate` 将抛出 `kind === "Runtime"` 的 {@link BgiError}。
   */
  export interface Frame {
    /** 帧宽度（像素）。 */
    readonly width: number;
    /** 帧高度（像素）。 */
    readonly height: number;
    /** 该帧左上角相对于原始游戏客户区的 X 偏移。 */
    readonly originX: number;
    /** 该帧左上角相对于原始游戏客户区的 Y 偏移。 */
    readonly originY: number;
    /** 是否已释放。 */
    readonly disposed: boolean;

    /** 裁剪出新的托管子帧；返回的新 {@link Frame} 拥有独立资源并需显式 `dispose()`。 */
    crop(region: Rect): Promise<Frame>;
    /** 在当前帧上执行 OCR 文本识别。 */
    ocr(options?: FrameOcrOptions): Promise<OcrResult[]>;
    /** 在当前帧上执行模板匹配；未达到阈值时返回 `null`。 */
    findTemplate(options: FrameTemplateOptions): Promise<TemplateMatch | null>;
    /** 显式释放底层宿主图像资源（幂等）。 */
    dispose(): void;
  }

  /** {@link CvApi.ocr} 参数。 */
  export interface OcrOptions extends FrameOcrOptions {}

  /** {@link CvApi.findText} 参数。 */
  export interface FindTextOptions {
    /** 目标文本（子串匹配；当 `exact: true` 时做精确匹配）。 */
    text: string;
    /** 限定搜索区域。 */
    region?: Rect;
    /** 是否要求精确相等，默认 `false`。 */
    exact?: boolean;
    /** 最低置信度过滤阈值（0.0 ~ 1.0）。 */
    minConfidence?: number;
  }

  /** {@link CvApi.findTemplate} 参数。 */
  export interface FindTemplateOptions extends FrameTemplateOptions {}

  /** {@link CvApi.waitText} 复合轮询参数。 */
  export interface WaitTextOptions
    extends Omit<FindTextOptions, "region">,
      CancellableOptions {
    /** 限定识别区域（ROI）。 */
    roi?: Rect;
    /** 最长等待时间（毫秒），默认 `10000`。 */
    timeoutMs?: number;
    /** 每次截图识别之间的轮询间隔（毫秒），默认 `200`。 */
    intervalMs?: number;
    /** 可选：轮询期间定期按下的重试按键（如 `"F"`、`"Space"`）。 */
    retryKey?: string;
    /** 可选：触发 `retryKey` 的最小间隔（毫秒）。 */
    retryIntervalMs?: number;
  }

  /** {@link CvApi.waitTemplate} 复合轮询参数。 */
  export interface WaitTemplateOptions
    extends Omit<FrameTemplateOptions, "region">,
      CancellableOptions {
    /** 限定搜索区域（ROI）。 */
    roi?: Rect;
    /** 最长等待时间（毫秒），默认 `10000`。 */
    timeoutMs?: number;
    /** 每次截图匹配之间的轮询间隔（毫秒），默认 `200`。 */
    intervalMs?: number;
    /** 可选：轮询期间定期按下的重试按键（如 `"F"`、`"Space"`）。 */
    retryKey?: string;
    /** 可选：触发 `retryKey` 的最小间隔（毫秒）。 */
    retryIntervalMs?: number;
  }

  /** 计算机视觉与 OCR 命名空间。 */
  export interface CvApi {
    /** 捕获当前游戏画面并返回托管 {@link Frame} 句柄。 */
    capture(options?: CaptureOptions): Promise<Frame>;
    /** 单次截帧并执行 OCR（宿主内部自动释放临时帧）。 */
    ocr(options?: OcrOptions): Promise<OcrResult[]>;
    /** 单次截帧并查找匹配文本（宿主内部自动释放临时帧）。 */
    findText(options: FindTextOptions): Promise<OcrResult[]>;
    /** 单次截帧并执行模板匹配（宿主内部自动释放临时帧）；未命中返回 `null`。 */
    findTemplate(options: FindTemplateOptions): Promise<TemplateMatch | null>;
    /**
     * 高频复合原语：循环截帧并执行 OCR，直到匹配到目标文本或超时/取消。
     * 超时抛出 `kind === "Timeout"` 的 {@link BgiError}；取消抛出 `kind === "Cancelled"`。
     */
    waitText(options: WaitTextOptions): Promise<OcrResult>;
    /**
     * 高频复合原语：循环截帧并执行模板匹配，直到命中或超时/取消。
     * 超时抛出 `kind === "Timeout"` 的 {@link BgiError}；取消抛出 `kind === "Cancelled"`。
     */
    waitTemplate(options: WaitTemplateOptions): Promise<TemplateMatch>;
  }

  export const cv: CvApi;

  // ---------------------------------------------------------------------------
  // 键鼠输入（input）
  // ---------------------------------------------------------------------------

  /** {@link InputApi.keyPress} 参数。 */
  export interface KeyPressOptions {
    /** 按住时长（毫秒）；未指定时使用宿主默认点击时长。 */
    durationMs?: number;
  }

  /** {@link InputApi.moveMouseBy} 参数。 */
  export interface MoveMouseByOptions {
    /** 相对 X 偏移量（像素）。 */
    dx: number;
    /** 相对 Y 偏移量（像素）。 */
    dy: number;
  }

  /** {@link InputApi.mouseDown} / {@link InputApi.mouseUp} 参数。 */
  export interface MouseButtonOptions {
    /** 鼠标按键，默认 `"left"`。 */
    button?: MouseButton;
  }

  /** {@link InputApi.click} 参数。 */
  export interface MouseClickOptions extends MouseButtonOptions {
    /** 可选：点击前移动到的客户区 X 坐标。 */
    x?: number;
    /** 可选：点击前移动到的客户区 Y 坐标。 */
    y?: number;
    /** 按住时长（毫秒）。 */
    durationMs?: number;
  }

  /** {@link InputApi.scroll} 参数。 */
  export interface ScrollOptions {
    /** 滚轮增量（正值向上，负值向下）。 */
    delta: number;
  }

  /** 键鼠模拟输入命名空间。 */
  export interface InputApi {
    /** 按下指定按键（如 `"W"`、`"E"`、`"Space"`、`"VK_F"`）。 */
    keyDown(key: string): Promise<void>;
    /** 松开指定按键。 */
    keyUp(key: string): Promise<void>;
    /** 点击（按下后松开）指定按键。 */
    keyPress(key: string, options?: KeyPressOptions): Promise<void>;
    /** 输入文本字符串。 */
    inputText(text: string): Promise<void>;
    /** 将鼠标移动到游戏客户区绝对坐标。 */
    moveMouseTo(point: Point2D): Promise<void>;
    /** 按相对偏移量移动鼠标（适用于视角转动等场景）。 */
    moveMouseBy(options: MoveMouseByOptions): Promise<void>;
    /** 点击鼠标按键（可同时指定目标坐标）。 */
    click(options?: MouseClickOptions): Promise<void>;
    /** 按下鼠标按键。 */
    mouseDown(options?: MouseButtonOptions): Promise<void>;
    /** 松开鼠标按键。 */
    mouseUp(options?: MouseButtonOptions): Promise<void>;
    /** 滚动鼠标滚轮。 */
    scroll(options: ScrollOptions): Promise<void>;
    /** 紧急释放所有当前按住的键盘按键。 */
    releaseAllKeys(): Promise<void>;
  }

  export const input: InputApi;

  // ---------------------------------------------------------------------------
  // 地图寻路与路径追踪 JSON（pathing）
  // ---------------------------------------------------------------------------

  /** BetterGI 社区路径追踪 JSON 的 `info` 元数据片段。 */
  export interface PathingTaskInfo {
    name?: string;
    type?: string;
    author?: string;
    description?: string;
    bgi_version?: string;
    map_name?: string;
    [key: string]: JsonValue | undefined;
  }

  /** BetterGI 社区路径追踪 JSON 的单个路径点。 */
  export interface PathingPosition {
    id?: number;
    x: number;
    y: number;
    type?: string;
    move_mode?: string;
    action?: string;
    action_params?: string;
    point_ext_params?: JsonValue;
    [key: string]: JsonValue | undefined;
  }

  /** 与 BetterGI 社区脚本完全兼容的路径追踪任务 JSON 结构。 */
  export interface PathingTaskData {
    info: PathingTaskInfo;
    positions: PathingPosition[];
  }

  /** 执行路径追踪任务的可选参数。 */
  export interface PathingRunOptions extends CancellableOptions {
    /** 起始路径点索引（默认 `0`）。 */
    startIndex?: number;
    /** 任务超时时间（毫秒）。 */
    timeoutMs?: number;
    /** 覆盖地图名称（如 `"Teyvat"`、`"Enkanomiya"`）。 */
    mapName?: string;
  }

  /** 路径追踪执行结果。 */
  export interface PathingRunResult {
    /** 是否顺利到达终点并完成全部动作。 */
    completed: boolean;
    /** 实际到达的最后路径点索引。 */
    reachedIndex: number;
    /** 路径点总数。 */
    totalPositions: number;
    /** 若未完成，宿主给出的失败原因说明。 */
    message?: string;
  }

  /** 地图寻路与社区 BetterGI Pathing JSON 执行命名空间。 */
  export interface PathingApi {
    /**
     * 直接执行 BetterGI 社区 Pathing JSON 文件。
     * `path` 为相对脚本项目目录的安全路径（禁止路径穿越）。
     */
    runFile(path: string, options?: PathingRunOptions): Promise<PathingRunResult>;
    /** 直接执行内存中的 BetterGI Pathing JSON 任务对象。 */
    runData(task: PathingTaskData, options?: PathingRunOptions): Promise<PathingRunResult>;
  }

  export const pathing: PathingApi;

  // ---------------------------------------------------------------------------
  // 沙箱文件系统（fs）
  // ---------------------------------------------------------------------------

  /** {@link FsApi.writeJson} 参数。 */
  export interface WriteJsonOptions {
    /** 是否美化缩进输出，默认 `true`。 */
    pretty?: boolean;
  }

  /** 目录项信息。 */
  export interface DirEntry {
    /** 文件或目录名称。 */
    name: string;
    /** 相对于脚本项目根目录的 POSIX 风格路径。 */
    path: string;
    /** 是否为目录。 */
    isDir: boolean;
    /** 是否为普通文件。 */
    isFile: boolean;
  }

  /**
   * 沙箱文件系统命名空间。
   *
   * 所有路径均被宿主严格限制在当前脚本项目根目录内（经 `safe_relative` / `resolve_under` 校验），
   * 拒绝绝对路径、盘符、UNC 路径与 `..` 穿越。越界访问抛出 `kind === "Io"` 的 {@link BgiError}。
   */
  export interface FsApi {
    /** 读取项目内 UTF-8 文本文件。 */
    readText(path: string): Promise<string>;
    /** 写入项目内 UTF-8 文本文件（自动创建缺失父目录）。 */
    writeText(path: string, content: string): Promise<void>;
    /** 读取并解析项目内 JSON 文件。 */
    readJson<T = JsonValue>(path: string): Promise<T>;
    /** 将 JSON 数据序列化写入项目内文件（自动创建缺失父目录）。 */
    writeJson(path: string, data: JsonValue, options?: WriteJsonOptions): Promise<void>;
    /** 判断项目内路径是否存在。 */
    exists(path: string): Promise<boolean>;
    /** 列出项目内目录的直接子项；不传 `path` 时列出项目根目录。 */
    listDir(path?: string): Promise<DirEntry[]>;
    /** 删除项目内文件，返回是否实际删除。 */
    remove(path: string): Promise<boolean>;
    /** 在项目内创建目录（递归创建缺失父目录）。 */
    mkdir(path: string): Promise<void>;
  }

  export const fs: FsApi;

  // ---------------------------------------------------------------------------
  // 任务与实时触发器（tasks）
  // ---------------------------------------------------------------------------

  /** 已知独立任务名称（保留 `(string & {})` 以兼容后续新增任务）。 */
  export type TaskName =
    | "autoFight"
    | "autoDomain"
    | "autoGeniusInvokation"
    | "autoWood"
    | "autoMusicGame"
    | (string & {});

  /** 已知实时触发器名称（保留 `(string & {})` 以兼容后续新增触发器）。 */
  export type TriggerName =
    | "autoPick"
    | "autoSkip"
    | "autoFishing"
    | "quickTeleport"
    | (string & {});

  /** {@link TasksApi.run} 参数。 */
  export interface TaskRunOptions extends CancellableOptions {
    /** 透传给目标任务的参数对象（具体字段取决于 `TaskName`）。 */
    params?: Record<string, JsonValue>;
    /** 可选超时时间（毫秒）。 */
    timeoutMs?: number;
  }

  /** 独立任务执行结果。 */
  export interface TaskRunResult {
    /** 是否执行成功。 */
    completed: boolean;
    /** 宿主返回的结果说明或错误信息。 */
    message?: string;
    /** 可选的任务附加输出数据。 */
    data?: JsonValue;
  }

  /** 独立任务调度与实时触发器控制命名空间。 */
  export interface TasksApi {
    /** 运行指定独立任务（如自动战斗、自动秘境、自动伐木等）。 */
    run(name: TaskName, options?: TaskRunOptions): Promise<TaskRunResult>;
    /** 启用或禁用指定实时触发器（如自动拾取、自动对话跳过等）。 */
    setTrigger(name: TriggerName, enabled: boolean): Promise<void>;
    /** 清除当前脚本注册/覆盖的全部实时触发器状态。 */
    clearTriggers(): Promise<void>;
  }

  export const tasks: TasksApi;
}
