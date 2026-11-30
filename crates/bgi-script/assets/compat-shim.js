/*
 * BetterGI Rust 脚本兼容层。
 *
 * 职责：把 C# 原版脚本使用的宿主 API 名，映射到 `__host` 提供的三个原语。
 * 这一层只做名字折叠与参数转换，不实现业务逻辑；业务能力全在 Rust HostKernel。
 *
 * C# ClearScript 开了 UseCaseInsensitiveMemberBinding，脚本里
 * `file.readTextSync` 与 `file.ReadTextSync`、`dispatcher.addTimer` 与
 * `dispatcher.AddTrigger` 混用，因此这里所有对象都必须大小写折叠。
 */
(function () {
  "use strict";

  const HOOK = globalThis.__host;
  if (!HOOK || typeof HOOK.sync !== "function" || typeof HOOK.async !== "function") {
    throw new Error("宿主未注入 __host 原语");
  }

  /** Rust 侧返回的是 JSON 字符串，统一解包成 JS 值；宿主错误转成 JS Error。 */
  function unwrap(result) {
    if (typeof result === "string") {
      try { result = JSON.parse(result); } catch (_) { return result; }
    }
    if (result !== null && typeof result === "object" && typeof result.$hostError === "string") {
      const e = new Error(result.message || result.$hostError);
      e.hostKind = result.$hostError;
      throw e;
    }
    return result;
  }

  /** 把方法名首字母小写，对齐 Rust 侧的 canonical_method。 */
  function canonical(name) {
    if (typeof name !== "string" || name.length === 0) return name;
    return name[0].toLowerCase() + name.slice(1);
  }

  /**
   * 大小写不敏感的对象代理：读取任意属性时先尝试规范名，
   * 再尝试原样；两者都不存在返回 undefined（而不是抛错，保持 JS 常规语义）。
   */
  function ci(target) {
    return new Proxy(target, {
      get(t, key) {
        if (typeof key !== "string") return Reflect.get(t, key);
        if (key in t) return Reflect.get(t, key);
        const c = canonical(key);
        if (c !== key && c in t) return Reflect.get(t, c);
        // 找出仅大小写不同的键（C# 侧方法名既有 PascalCase 也有 camelCase）
        for (const k of Object.keys(t)) {
          if (k.toLowerCase() === key.toLowerCase()) return Reflect.get(t, k);
        }
        return undefined;
      },
      has(t, key) {
        if (typeof key !== "string") return Reflect.has(t, key);
        return (
          Reflect.has(t, key) ||
          Object.keys(t).some((k) => k.toLowerCase() === key.toLowerCase())
        );
      },
    });
  }

  // Rust 原语签名是 (method: String, argsJson: String) —— 必须传 JSON 字符串，
  // 直接传 JS 数组会让 rquickjs 的参数转换失败。
  const sync = (method, args) => unwrap(HOOK.sync(method, JSON.stringify(args || [])));
  const asyncCall = (method, args) => {
    const p = HOOK.async(method, JSON.stringify(args || []));
    return Promise.resolve(p).then(unwrap);
  };
  const release = (value) => {
    if (value && typeof value === "object" && typeof value.$handle === "number") {
      HOOK.release(JSON.stringify(value));
    }
  };

  // ---- 全局函数（大小写折叠靠 globals 上同时挂两种写法） ----
  const globals = {
    keyDown: (vk) => sync("keyDown", [vk]),
    keyUp: (vk) => sync("keyUp", [vk]),
    keyPress: (vk) => sync("keyPress", [vk]),
    click: (x, y) => sync("click", [x, y]),
    leftButtonClick: () => sync("leftButtonClick", []),
    leftButtonDown: () => sync("leftButtonDown", []),
    leftButtonUp: () => sync("leftButtonUp", []),
    rightButtonClick: () => sync("rightButtonClick", []),
    rightButtonDown: () => sync("rightButtonDown", []),
    rightButtonUp: () => sync("rightButtonUp", []),
    middleButtonClick: () => sync("middleButtonClick", []),
    verticalScroll: (delta) => sync("verticalScroll", [delta]),
    moveMouseBy: (dx, dy) => sync("moveMouseBy", [dx, dy]),
    moveMouseTo: (x, y) => sync("moveMouseTo", [x, y]),
    captureGameRegion: () => wrapHandle(sync("captureGameRegion", [])),
    getAvatars: () => sync("getAvatars", []),
    setGameMetrics: (width, height, dpi) => sync("setGameMetrics", [width, height, dpi]),
    getGameMetrics: () => sync("getGameMetrics", []),
    inputText: (text) => sync("inputText", [text]),
    sleep: (ms) => asyncCall("sleep", [ms]),
  };
  for (const [name, fn] of Object.entries(globals)) {
    globalThis[name] = fn;
  }

  // ---- log ----
  const countLog = () => {
    if (HOOK.__countLog) HOOK.__countLog();
  };
  const log = ci({
    info: (msg) => { countLog(); return sync("log.info", [String(msg)]); },
    warn: (msg) => { countLog(); return sync("log.warn", [String(msg)]); },
    error: (msg) => { countLog(); return sync("log.error", [String(msg)]); },
    debug: (msg) => { countLog(); return sync("log.debug", [String(msg)]); },
  });

  // ---- file ----
  const file = ci({
    readText: (path) => asyncCall("file.readText", [path]),
    writeText: (path, text) => asyncCall("file.writeText", [path, text]),
    readTextSync: (path) => sync("file.readTextSync", [path]),
    readTextAsync: (path) => asyncCall("file.readText", [path]),
    writeTextSync: (path, text) => sync("file.writeTextSync", [path, text]),
    readPathSync: (path) => sync("file.readPathSync", [path]),
    readImageMatSync: (path) => wrapHandle(sync("file.readImageMatSync", [path])),
    readImageMatWithResizeSync: (path, w, h) =>
      wrapHandle(sync("file.readImageMatWithResizeSync", [path, w, h])),
    writeImageSync: (path, image) => sync("file.writeImageSync", [path, image]),
    createDirectory: (path) => sync("file.createDirectory", [path]),
    isFolder: (path) => sync("file.isFolder", [path]),
    isFile: (path) => sync("file.isFile", [path]),
    isExists: (path) => sync("file.isExists", [path]),
    renamePathSync: (from, to) => sync("file.renamePathSync", [from, to]),
    deletePathSync: (path) => sync("file.deletePathSync", [path]),
  });

  // ---- genshin：只映射真实脚本用到的成员（见 API 盘点） ----
  const genshin = ci({
    returnMainUi: () => asyncCall("genshin.returnMainUi", []),
    tp: (...args) => asyncCall("genshin.tp", args),
    tpToStatueOfTheSeven: () => asyncCall("genshin.tpToStatueOfTheSeven", []),
    switchParty: (name) => asyncCall("genshin.switchParty", [name]),
    switchCharacter: (index) => asyncCall("genshin.switchCharacter", [index]),
    relogin: () => asyncCall("genshin.relogin", []),
    wonderlandCycle: () => asyncCall("genshin.wonderlandCycle", []),
    getPositionFromMap: () => sync("genshin.getPositionFromMap", []),
    getPositionFromMapWithMatchingMethod: (method) =>
      sync("genshin.getPositionFromMapWithMatchingMethod", [method]),
    getPositionFromBigMap: () => sync("genshin.getPositionFromBigMap", []),
    getCameraOrientation: () => sync("genshin.getCameraOrientation", []),
    getBigMapZoomLevel: () => sync("genshin.getBigMapZoomLevel", []),
  });

  // ---- dispatcher ----
  const dispatcher = ci({
    addTimer: (...args) => sync("dispatcher.addTimer", args),
    addTrigger: (name, options) => sync("dispatcher.addTrigger", [name, options]),
    clearAllTriggers: () => sync("dispatcher.clearAllTriggers", []),
    runTask: (...args) => asyncCall("dispatcher.runTask", args),
    runCombatScript: (...args) => asyncCall("dispatcher.runCombatScript", args),
    getLinkedCancellationToken: () => ({
      get isCancellationRequested() {
        return sync("dispatcher.getLinkedCancellationToken", []).isCancellationRequested;
      },
      onCancelled: (callback) => asyncCall("dispatcher.waitCancelled", []).then(() => callback()),
      register: (callback) => asyncCall("dispatcher.waitCancelled", []).then(() => callback()),
    }),
  });

  // ---- 其余对象 ----
  const notification = ci({
    send: (title, message) => sync("notification.send", [title, message]),
    error: (title, message) => sync("notification.error", [title, message]),
  });

  const http = ci({
    request: (method, url, body, headersJson) =>
      asyncCall("http.request", [method, url, body ?? null, headersJson ?? null]),
    get: (url, headersJson) =>
      asyncCall("http.request", ["GET", url, null, headersJson ?? null]),
    post: (url, body, headersJson) =>
      asyncCall("http.request", ["POST", url, body ?? null, headersJson ?? null]),
    put: (url, body, headersJson) =>
      asyncCall("http.request", ["PUT", url, body ?? null, headersJson ?? null]),
    del: (url, body, headersJson) =>
      asyncCall("http.request", ["DELETE", url, body ?? null, headersJson ?? null]),
  });

  const serverTime = ci({
    getServerTimeZoneOffset: () => sync("serverTime.getServerTimeZoneOffset", []),
  });

  const pathingScript = ci({
    run: (json) => asyncCall("pathingScript.run", [json]),
    // C# AutoPathingScript.RunFile 返回 void Task（EnableTaskPromiseConversion 下
    // await 得 undefined），脚本据此走旧版坐标校验兜底分支；Rust kernel 成功返回
    // null，null 会让 `pathRes.success` 抛 TypeError，这里对齐成 undefined。
    // 失败路径 kernel 抛 HostError → unwrap throw，交脚本 try/catch。
    runFile: (path) =>
      asyncCall("pathingScript.runFile", [path]).then((r) => (r === null ? undefined : r)),
    runFileFromUser: (path) =>
      asyncCall("pathingScript.runFileFromUser", [path]).then((r) => (r === null ? undefined : r)),
  });

  const keyMouseScript = ci({
    run: (json) => asyncCall("keyMouseScript.run", [json]),
    runFile: (path) => asyncCall("keyMouseScript.runFile", [path]),
  });

  /** 资源对象：截图区域 / 识别对象 / Mat。全部带 dispose。 */
  function wrapValue(value) {
    if (!Array.isArray(value)) return wrapHandle(value);
    const arr = value.map(wrapHandle);
    // C# FindMulti 返回 List<Region>，ClearScript 大小写不敏感绑定下 res.count → Count；
    // 脚本（如 numberTemplateMatch）按 count 迭代，这里补上等价 getter。
    Object.defineProperty(arr, "count", { get: () => arr.length, enumerable: false });
    return arr;
  }

  /**
   * 把 JS 侧设置的 ro.Threshold 注入 RO 参数 JSON：
   * Rust kernel 的 recognition_threshold 只从 region.find/findMulti 的第二个参数
   * （RO 句柄 JSON）里读 threshold 字段，JS 包装对象上的属性不会自动跨过宿主边界。
   */
  function withRecognitionThreshold(args) {
    return args.map((a) => {
      if (a && typeof a === "object" && a.$kind === "RecognitionObject") {
        const t =
          typeof a.Threshold === "number"
            ? a.Threshold
            : typeof a.threshold === "number"
              ? a.threshold
              : undefined;
        if (t !== undefined) return Object.assign({}, a, { threshold: t });
      }
      return a;
    });
  }

  function wrapHandle(value) {
    if (!value || typeof value !== "object" || typeof value.$handle !== "number") {
      return value;
    }
    const methods = ["find", "findMulti", "click", "isExist", "isEmpty", "ocr", "Ocr", "TemplateMatch"];
    // 保留 x/y/width/height/text/threshold 等数据属性，识别结果可直接读取。
    const base = Object.assign({}, value);
    base.dispose = () => release(value);
    // C# RecognitionObject.InitTemplate 在 Rust 宿主侧由 find 隐式完成，脚本调它必须是
    // no-op；不能路由到宿主（kernel 无对应方法臂会抛「未实现」）。
    base.InitTemplate = initTemplateNoop;
    base.initTemplate = initTemplateNoop;
    for (const m of methods) {
      base[m] = (...args) =>
        wrapValue(sync("region." + canonical(m), [
          { $handle: value.$handle, $kind: value.$kind },
          ...withRecognitionThreshold(args),
        ]));
    }
    return ci(base);
  }

  // C# 的 InitTemplate 在 Rust 宿主侧由 find 隐式完成，脚本侧一律 no-op。
  const initTemplateNoop = () => undefined;

  const recognition = ci({
    TemplateMatch: (...args) =>
      wrapHandle(sync("RecognitionObject.TemplateMatch", args)),
    ocr: (...args) =>
      wrapHandle(sync("RecognitionObject.ocr", args)),
  });
  recognition.InitTemplate = initTemplateNoop;
  recognition.initTemplate = initTemplateNoop;

  // RecognitionObject 是 new 出来的类；这里提供一个可构造的包装。
  function RecognitionObject(options) {
    return recognition;
  }
  // C# 里 RecognitionObject 是静态类，脚本用 RecognitionObject.TemplateMatch(...)；
  // 把识别方法挂到构造函数上支持这种静态调用形式。
  Object.assign(RecognitionObject, recognition);

  // Rust 以 JSON 字符串注入，避免 rquickjs 值生命周期跨出回调。
  function parseSettings() {
    if (globalThis.__settingsJson === undefined) return {};
    if (typeof globalThis.__settingsJson !== "string") {
      throw new Error("宿主注入的 settings 不是 JSON 字符串");
    }
    try {
      const parsed = JSON.parse(globalThis.__settingsJson);
      if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) {
        throw new Error("settings 必须是对象");
      }
      return parsed;
    } catch (error) {
      throw new Error("宿主注入的 settings 无效: " + error.message);
    }
  }

  // quickjs 的 Intl 未覆盖 zh-CN 数字日期时，toLocaleDateString 会忽略 locale/options
  // 输出 "11/27/2026"；脚本生态假设 zh-CN 输出 "2026/11/27"（用于解析 y/m/d）。
  // 仅在 zh 系 locale + 年/月/日数字选项时接管，按东八区换算，不依赖机器时区。
  const _nativeToLocaleDateString = Date.prototype.toLocaleDateString;
  Date.prototype.toLocaleDateString = function (locale, options) {
    const zhCnDigits =
      (locale === undefined ||
        locale === null ||
        String(locale).toLowerCase().startsWith("zh")) &&
      options &&
      options.year === "numeric" &&
      options.month === "2-digit" &&
      options.day === "2-digit";
    if (!zhCnDigits) {
      return _nativeToLocaleDateString.call(this, locale, options);
    }
    const shifted = new Date(this.getTime() + 8 * 60 * 60 * 1000);
    const y = shifted.getUTCFullYear();
    const m = String(shifted.getUTCMonth() + 1).padStart(2, "0");
    const d = String(shifted.getUTCDate()).padStart(2, "0");
    return `${y}/${m}/${d}`;
  };

  const mask = {
    addText: (group, x, y, text, fontSize) =>
      callSync(
        "mask.addText",
        String(group || "default"),
        Number(x || 0),
        Number(y || 0),
        String(text || ""),
        Number(fontSize || 16)
      ),
    addRect: (group, x, y, w, h) =>
      callSync(
        "mask.addRect",
        String(group || "default"),
        Number(x || 0),
        Number(y || 0),
        Number(w || 0),
        Number(h || 0)
      ),
    addCircle: (group, x, y, r) =>
      callSync(
        "mask.addCircle",
        String(group || "default"),
        Number(x || 0),
        Number(y || 0),
        Number(r || 6)
      ),
    addLine: (group, x1, y1, x2, y2) =>
      callSync(
        "mask.addLine",
        String(group || "default"),
        Number(x1 || 0),
        Number(y1 || 0),
        Number(x2 || 0),
        Number(y2 || 0)
      ),
    setHtml: (group, html) =>
      callSync("mask.setHtml", String(group || "default"), String(html || "")),
    clear: (group) =>
      callSync("mask.clear", String(group || "default")),
  };

  // 与 C# RealtimeTimer 字段保持一致；宿主只接收纯 JSON 配置。
  function RealtimeTimer(name, config) {
    this.name = name;
    this.interval = 50;
    this.config = config;
  }

  function SoloTask(name, config) {
    this.name = name;
    this.config = config || {};
  }

  function AutoSkipConfig() {
    this.enabled = true;
    this.quicklySkipConversationsEnabled = true;
    this.clickChatOption = "优先选择第一个选项";
    this.afterChooseOptionSleepDelay = 0;
    this.beforeClickConfirmDelay = 0;
    this.autoWaitDialogueOptionVoiceEnabled = false;
    this.dialogueOptionVoiceMaxWaitSeconds = 30;
    this.customPriorityOptionsEnabled = false;
    this.customPriorityOptions = "";
    this.skipBuiltInClickOptions = false;
    this.autoGetDailyRewardsEnabled = true;
    this.autoReExploreEnabled = true;
    this.closePopupPagedEnabled = true;
    this.submitGoodsEnabled = true;
    this.autoHangoutEventEnabled = false;
    this.autoHangoutPressSkipEnabled = true;
    this.runBackgroundEnabled = false;
  }

  // 挂到全局（同样大小写折叠：脚本用 ocr/Ocr 都命中）
  const exported = {
    log,
    file,
    genshin,
    dispatcher,
    notification,
    http,
    serverTime,
    ServerTime: serverTime,
    mask,
    htmlMask: mask,
    pathingScript,
    keyMouseScript,
    RecognitionObject,
    RealtimeTimer,
    SoloTask,
    AutoSkipConfig,
    dispose: release,
    settings: parseSettings(),
  };
  for (const [name, value] of Object.entries(exported)) {
    globalThis[name] = value;
  }

  // 未映射 API 的兜底：访问已知宿主对象上不存在的成员时，返回一个会抛错的函数，
  // 而不是 undefined —— 避免脚本静默继续、最后报出无关的 TypeError。
  function strictProxy(target, objectName) {
    return new Proxy(target, {
      get(t, key) {
        const v = ci(t)[key];
        if (v !== undefined) return v;
        if (typeof key === "string") {
          return () => {
            throw new Error("宿主方法 " + objectName + "." + key + " 未实现");
          };
        }
        return v;
      },
    });
  }
  for (const name of ["genshin", "dispatcher", "file", "notification", "http", "serverTime", "mask", "pathingScript", "keyMouseScript", "log"]) {
    globalThis[name] = strictProxy(exported[name], name);
  }
  globalThis.ServerTime = globalThis.serverTime;
  globalThis.htmlMask = globalThis.mask;

  // 清理注入用的临时全局，避免脚本看到内部实现细节
  delete globalThis.__host;
  delete globalThis.__settings;
  delete globalThis.__settingsJson;
})();
