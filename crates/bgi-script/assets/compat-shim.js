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
      set(t, key, value) {
        if (typeof key !== "string" || key in t) {
          return Reflect.set(t, key, value);
        }
        const c = canonical(key);
        if (c !== key && c in t) {
          return Reflect.set(t, c, value);
        }
        for (const k of Object.keys(t)) {
          if (k.toLowerCase() === key.toLowerCase()) {
            return Reflect.set(t, k, value);
          }
        }
        return Reflect.set(t, key, value);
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
  function formatLogArg(v) {
    if (v === null) return "null";
    if (v === undefined) return "undefined";
    if (typeof v === "object") {
      try { return JSON.stringify(v); } catch (_) { return String(v); }
    }
    return String(v);
  }
  function formatLog(msg, args) {
    const template = String(msg ?? "");
    if (!args || args.length === 0) return template;
    let idx = 0;
    const formatted = template.replace(/\{[^}]+\}/g, (match) => {
      if (idx < args.length) return formatLogArg(args[idx++]);
      return match;
    });
    if (idx < args.length) {
      return formatted + " " + args.slice(idx).map(formatLogArg).join(" ");
    }
    return formatted;
  }
  const log = ci({
    info: (msg, ...args) => { countLog(); return sync("log.info", [formatLog(msg, args)]); },
    warn: (msg, ...args) => { countLog(); return sync("log.warn", [formatLog(msg, args)]); },
    error: (msg, ...args) => { countLog(); return sync("log.error", [formatLog(msg, args)]); },
    debug: (msg, ...args) => { countLog(); return sync("log.debug", [formatLog(msg, args)]); },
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
    get width() { return sync("getGameMetrics", []).width ?? 1920; },
    get height() { return sync("getGameMetrics", []).height ?? 1080; },
    get screenDpiScale() { return sync("getGameMetrics", []).dpi ?? 1.0; },
    uid: () => asyncCall("genshin.uid", []),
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
    setBigMapZoomLevel: (level) => asyncCall("genshin.setBigMapZoomLevel", [level]),
    clickMapPoint: (x, y, country) =>
      asyncCall("genshin.clickMapPoint", [x, y, country ?? null]),
    claimEncounterPointsRewards: () =>
      asyncCall("genshin.claimEncounterPointsRewards", []),
  });

  // ---- dispatcher ----
  const dispatcher = ci({
    addTimer: (...args) => sync("dispatcher.addTimer", args),
    addTrigger: (name, options) => sync("dispatcher.addTrigger", [name, options]),
    clearAllTriggers: () => sync("dispatcher.clearAllTriggers", []),
    runTask: (...args) => asyncCall("dispatcher.runTask", args),
    runCombatScript: (...args) => asyncCall("dispatcher.runCombatScript", args),
    runAutoFightTask: (param, _ct) =>
      asyncCall("dispatcher.runAutoFightTask", [param ?? {}]),
    getLinkedCancellationToken: () => ({
      get isCancellationRequested() {
        return Boolean(sync("dispatcher.getLinkedCancellationToken", [])?.isCancellationRequested);
      },
      onCancelled: (callback) => asyncCall("dispatcher.waitCancelled", []).then(() => callback()),
      register: (callback) => asyncCall("dispatcher.waitCancelled", []).then(() => callback()),
    }),
    getLinkedCancellationTokenSource: () =>
      ci({
        get token() {
          return dispatcher.getLinkedCancellationToken();
        },
        cancel: () => undefined,
        dispose: () => undefined,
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

  const recognitionTarget = {
    TemplateMatch: (...args) =>
      wrapHandle(sync("RecognitionObject.TemplateMatch", args)),
    ocr: (...args) =>
      wrapHandle(sync("RecognitionObject.ocr", args)),
    InitTemplate: initTemplateNoop,
    initTemplate: initTemplateNoop,
  };
  Object.defineProperty(recognitionTarget, "ocrThis", {
    get: () => wrapHandle(sync("RecognitionObject.ocr", [])),
    enumerable: false,
  });
  const recognition = ci(recognitionTarget);

  // RecognitionObject 是 new 出来的类；这里提供一个可构造的包装。
  function RecognitionObject(options) {
    return recognition;
  }
  // C# 里 RecognitionObject 是静态类，脚本用 RecognitionObject.TemplateMatch(...)；
  // 把识别方法挂到构造函数上支持这种静态调用形式。
  Object.assign(RecognitionObject, recognitionTarget);
  Object.defineProperty(RecognitionObject, "ocrThis", {
    get: () => wrapHandle(sync("RecognitionObject.ocr", [])),
    enumerable: false,
  });
  Object.defineProperty(RecognitionObject, "OcrThis", {
    get: () => wrapHandle(sync("RecognitionObject.ocr", [])),
    enumerable: false,
  });

  // ---- OpenCvSharp 轻量几何类型（支持 OpenCvSharp.OpenCvSharp.Rect 等） ----
  function makeRect(x, y, width, height) {
    const rx = Number(x || 0);
    const ry = Number(y || 0);
    const rw = Number(width || 0);
    const rh = Number(height || 0);
    return ci({
      x: rx,
      y: ry,
      width: rw,
      height: rh,
      left: rx,
      top: ry,
      right: rx + rw,
      bottom: ry + rh,
    });
  }
  function CvRect(x, y, w, h) {
    return makeRect(x, y, w, h);
  }
  function CvPoint(x, y) {
    return ci({ x: Number(x || 0), y: Number(y || 0) });
  }
  function CvSize(w, h) {
    return ci({ width: Number(w || 0), height: Number(h || 0) });
  }
  function CvScalar(v0, v1, v2, v3) {
    return ci({
      val0: Number(v0 || 0),
      val1: Number(v1 || 0),
      val2: Number(v2 || 0),
      val3: Number(v3 || 0),
    });
  }
  const openCvNs = ci({
    Rect: CvRect,
    Point: CvPoint,
    Point2f: CvPoint,
    Size: CvSize,
    Scalar: CvScalar,
  });
  const OpenCvSharp = ci({
    OpenCvSharp: openCvNs,
    Rect: CvRect,
    Point: CvPoint,
    Point2f: CvPoint,
    Size: CvSize,
    Scalar: CvScalar,
  });

  // ---- BvPage（对齐 BetterGenshinImpact BvPage/Locator） ----
  function makeBvLocator(target, rect, anyTexts) {
    let roiOverride = rect || null;
    let timeoutMs = 10000;
    let retryIntervalMs = 250;
    let retryAction = null;
    const candidateTexts = Array.isArray(anyTexts) ? anyTexts.slice() : null;

    const attachCount = (arr) => {
      Object.defineProperty(arr, "count", {
        get: () => arr.length,
        enumerable: false,
        configurable: true,
      });
      return arr;
    };

    const probe = (multi) => {
      const cap = globals.captureGameRegion();
      let tempRo = null;
      try {
        if (candidateTexts && candidateTexts.length > 0) {
          tempRo = roiOverride ? RecognitionObject.ocr(roiOverride) : RecognitionObject.ocrThis;
          const items = cap.findMulti(tempRo);
          const matched = items.filter(
            (r) => typeof r.text === "string" && candidateTexts.some((t) => r.text.includes(t))
          );
          if (multi) {
            for (const item of items) {
              if (!matched.includes(item) && item.dispose) item.dispose();
            }
            return attachCount(matched);
          }
          const hit = matched[0] || null;
          for (const item of items) {
            if (item !== hit && item.dispose) item.dispose();
          }
          return hit;
        }
        if (typeof target === "string") {
          tempRo = roiOverride ? RecognitionObject.ocr(roiOverride) : RecognitionObject.ocrThis;
          const items = cap.findMulti(tempRo);
          const matched = target.length === 0
            ? items
            : items.filter((r) => typeof r.text === "string" && r.text.includes(target));
          if (multi) {
            for (const item of items) {
              if (!matched.includes(item) && item.dispose) item.dispose();
            }
            return attachCount(matched);
          }
          const hit = matched[0] || null;
          for (const item of items) {
            if (item !== hit && item.dispose) item.dispose();
          }
          return hit;
        }
        let ro = target;
        if (roiOverride && target && typeof target === "object") {
          ro = typeof target.clone === "function" ? target.clone() : Object.assign({}, target);
          ro.regionOfInterest = roiOverride;
          if (ro !== target) tempRo = ro;
        }
        if (multi) {
          const items = cap.findMulti(ro);
          return attachCount(Array.isArray(items) ? items : []);
        }
        return cap.find(ro);
      } finally {
        if (tempRo && tempRo.dispose) tempRo.dispose();
        if (cap && cap.dispose) cap.dispose();
      }
    };

    const disposeList = (list) => {
      if (!Array.isArray(list)) return;
      for (const item of list) {
        if (item && item.dispose) item.dispose();
      }
    };

    const waitForImpl = async (timeout) => {
      const actualTimeout = timeout != null ? Number(timeout) : timeoutMs;
      const interval = Math.max(1, retryIntervalMs);
      const retryCount = Math.max(1, Math.floor(actualTimeout / interval));
      for (let i = 0; i < retryCount; i++) {
        const results = probe(true);
        if (results.length > 0) {
          return results;
        }
        if (retryAction) {
          await retryAction(results);
        }
        disposeList(results);
        await globals.sleep(interval);
      }
      const label = candidateTexts
        ? `识别任意文字[${candidateTexts.join("|")}]`
        : typeof target === "string"
          ? `识别文字[${target}]`
          : "识别元素";
      throw new Error(`${label}在 ${actualTimeout}ms 后超时未出现！`);
    };

    const waitForDisappearImpl = async (timeout) => {
      const actualTimeout = timeout != null ? Number(timeout) : timeoutMs;
      const interval = Math.max(1, retryIntervalMs);
      const retryCount = Math.max(1, Math.floor(actualTimeout / interval));
      for (let i = 0; i < retryCount; i++) {
        const results = probe(true);
        if (results.length === 0) {
          return;
        }
        if (retryAction) {
          await retryAction(results);
        }
        disposeList(results);
        await globals.sleep(interval);
      }
      throw new Error(`识别元素在 ${actualTimeout}ms 后超时未消失！`);
    };

    const locator = ci({
      isExist: () => {
        const res = probe(false);
        if (!res) return false;
        const ok = typeof res.isExist === "function" ? res.isExist() : Boolean(res.exists);
        if (res.dispose) res.dispose();
        return ok;
      },
      isEmpty: () => {
        const res = probe(false);
        if (!res) return true;
        const empty = typeof res.isEmpty === "function" ? res.isEmpty() : !res.exists;
        if (res.dispose) res.dispose();
        return empty;
      },
      find: () => probe(false),
      findAll: () => probe(true),
      withRoi: (rectOrFn) => {
        if (typeof rectOrFn === "function") {
          const metrics = typeof globals.getGameMetrics === "function" ? globals.getGameMetrics() : [1920, 1080, 1];
          roiOverride = rectOrFn({ x: 0, y: 0, width: metrics[0] || 1920, height: metrics[1] || 1080 });
        } else {
          roiOverride = rectOrFn || null;
        }
        return locator;
      },
      withTimeout: (ms) => {
        const n = Number(ms);
        if (!(n > 0)) throw new RangeError("timeout 必须大于 0");
        timeoutMs = n;
        return locator;
      },
      withRetryInterval: (ms) => {
        const n = Number(ms);
        if (!(n > 0)) throw new RangeError("retryInterval 必须大于 0");
        retryIntervalMs = n;
        return locator;
      },
      withRetryAction: (action) => {
        retryAction = typeof action === "function" ? action : null;
        return locator;
      },
      waitFor: (timeout) => waitForImpl(timeout),
      tryWaitFor: async (timeout) => {
        try {
          return await waitForImpl(timeout);
        } catch (_e) {
          return attachCount([]);
        }
      },
      waitForDisappear: (timeout) => waitForDisappearImpl(timeout),
      tryWaitForDisappear: async (timeout) => {
        try {
          await waitForDisappearImpl(timeout);
        } catch (_e) {
          // ignored
        }
      },
      click: (timeout) => {
        const first = probe(false);
        if (first && (typeof first.isExist !== "function" || first.isExist())) {
          try {
            if (typeof first.click === "function") first.click();
          } finally {
            if (first.dispose) first.dispose();
          }
          return Promise.resolve(first);
        }
        if (first && first.dispose) first.dispose();
        return waitForImpl(timeout).then((list) => {
          const hit = list[0];
          if (hit && typeof hit.click === "function") hit.click();
          return hit;
        });
      },
      doubleClick: async (timeout) => {
        const list = await waitForImpl(timeout);
        const hit = list[0];
        if (hit && typeof hit.doubleClick === "function") {
          hit.doubleClick();
        } else if (hit && typeof hit.click === "function") {
          hit.click();
          hit.click();
        }
        return hit;
      },
      clickUntilDisappears: async (timeout) => {
        const list = await waitForImpl(timeout);
        const hit = list[0];
        if (hit && typeof hit.click === "function") hit.click();
        const savedRetry = retryAction;
        retryAction = (resList) => {
          if (resList && resList[0] && typeof resList[0].click === "function") {
            resList[0].click();
          }
        };
        try {
          await waitForDisappearImpl(timeout);
        } finally {
          retryAction = savedRetry;
        }
        return hit;
      },
    });
    return locator;
  }

  function BvPage() {
    const page = ci({
      locator: (target, rect) => makeBvLocator(target, rect, null),
      getByText: (text, rect) => makeBvLocator(text == null ? "" : String(text), rect, null),
      getByAnyText: (texts, rect) => makeBvLocator("", rect, Array.isArray(texts) ? texts : []),
      ocr: (rect) => makeBvLocator("", rect, null).findAll(),
      screenshot: () => globals.captureGameRegion(),
      wait: async (ms) => {
        await globals.sleep(ms);
        return page;
      },
      click: (x, y) => globals.click(x, y),
    });
    return page;
  }

  function AutoFightParam(strategyPath) {
    return ci({
      strategyPath: strategyPath || "",
      timeout: 120,
      fightFinishDetectEnabled: true,
    });
  }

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

  const mask = ci({
    addText: (group, x, y, text, fontSize) =>
      sync("mask.addText", [
        String(group || "default"),
        Number(x || 0),
        Number(y || 0),
        String(text || ""),
        Number(fontSize || 16),
      ]),
    addRect: (group, x, y, w, h) =>
      sync("mask.addRect", [
        String(group || "default"),
        Number(x || 0),
        Number(y || 0),
        Number(w || 0),
        Number(h || 0),
      ]),
    addCircle: (group, x, y, r) =>
      sync("mask.addCircle", [
        String(group || "default"),
        Number(x || 0),
        Number(y || 0),
        Number(r || 6),
      ]),
    addLine: (group, x1, y1, x2, y2) =>
      sync("mask.addLine", [
        String(group || "default"),
        Number(x1 || 0),
        Number(y1 || 0),
        Number(x2 || 0),
        Number(y2 || 0),
      ]),
    setHtml: (group, html) =>
      sync("mask.setHtml", [String(group || "default"), String(html || "")]),
    clear: (group) =>
      sync("mask.clear", [String(group || "default")]),
  });

  const toJsonStr = (v) => (typeof v === "string" ? v : JSON.stringify(v ?? {}));

  const htmlMask = ci({
    show: (urlOrPath, windowId) =>
      sync("htmlMask.show", [
        String(urlOrPath ?? ""),
        windowId == null ? null : String(windowId),
      ]),
    close: (windowId) => sync("htmlMask.close", [String(windowId ?? "")]),
    closeAll: () => sync("htmlMask.closeAll", []),
    getWindowIds: () => sync("htmlMask.getWindowIds", []),
    exists: (windowId) => sync("htmlMask.exists", [String(windowId ?? "")]),
    setClickThrough: (windowId, enabled) =>
      sync("htmlMask.setClickThrough", [String(windowId ?? ""), Boolean(enabled)]),
    getClickThrough: (windowId) =>
      sync("htmlMask.getClickThrough", [String(windowId ?? "")]),
    toggleClickThrough: (windowId) =>
      sync("htmlMask.toggleClickThrough", [String(windowId ?? "")]),
    send: (windowId, url, jsonData) =>
      sync("htmlMask.send", [
        String(windowId ?? ""),
        String(url ?? ""),
        toJsonStr(jsonData),
      ]),
    respond: (windowId, requestId, jsonData) =>
      sync("htmlMask.respond", [
        String(windowId ?? ""),
        String(requestId ?? ""),
        toJsonStr(jsonData),
      ]),
    poll: (windowId) => sync("htmlMask.poll", [String(windowId ?? "")]),
    pollAll: (windowId) => sync("htmlMask.pollAll", [String(windowId ?? "")]),
    receive: (windowId, timeoutMs = 0) =>
      asyncCall("htmlMask.receive", [String(windowId ?? ""), Number(timeoutMs ?? 0)]),
    request: (windowId, url, jsonData, timeoutMs = 30000) =>
      asyncCall("htmlMask.request", [
        String(windowId ?? ""),
        String(url ?? ""),
        toJsonStr(jsonData),
        Number(timeoutMs ?? 30000),
      ]),
  });

  function KeyMouseHook() {
    let disposed = false;
    let polling = false;
    const downHandlers = [];
    const upHandlers = [];

    const startLoop = () => {
      if (polling || disposed) return;
      polling = true;
      (async () => {
        let lastMask = 0;
        while (!disposed) {
          const res = await asyncCall("keyMouseHook.waitKey", [lastMask]);
          if (!res || disposed) break;
          if (typeof res.mask === "number") lastMask = res.mask;
          if (Array.isArray(res.down)) {
            for (const k of res.down) {
              for (const h of downHandlers.slice()) {
                try { h(k); } catch (_) {}
              }
            }
          }
          if (Array.isArray(res.up)) {
            for (const k of res.up) {
              for (const h of upHandlers.slice()) {
                try { h(k); } catch (_) {}
              }
            }
          }
        }
      })().catch(() => {});
    };

    return ci({
      onKeyDown: (cb) => {
        if (typeof cb === "function") {
          downHandlers.push(cb);
          startLoop();
        }
      },
      onKeyUp: (cb) => {
        if (typeof cb === "function") {
          upHandlers.push(cb);
          startLoop();
        }
      },
      dispose: () => {
        disposed = true;
        downHandlers.length = 0;
        upHandlers.length = 0;
      },
    });
  }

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
    htmlMask,
    KeyMouseHook,
    pathingScript,
    keyMouseScript,
    RecognitionObject,
    OpenCvSharp,
    BvPage,
    AutoFightParam,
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
  for (const name of ["genshin", "dispatcher", "file", "notification", "http", "serverTime", "mask", "htmlMask", "pathingScript", "keyMouseScript", "log"]) {
    globalThis[name] = strictProxy(exported[name], name);
  }
  globalThis.ServerTime = globalThis.serverTime;

  // 清理注入用的临时全局，避免脚本看到内部实现细节
  delete globalThis.__host;
  delete globalThis.__settings;
  delete globalThis.__settingsJson;
})();
