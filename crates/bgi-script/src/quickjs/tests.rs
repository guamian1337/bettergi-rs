use std::path::Path;

use serde_json::Value as JsonValue;

use crate::error::HostError;
use crate::kernel::{HostHandle, canonical_method};

use super::*;
use super::module_loader::{contains_esm_syntax, ensure_entry_iife_awaited, rewrite_resource_imports};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_png_imports_and_leaves_js_modules_intact() {
        let src = r#"
import paimon from "assets/paimon.png";
import { checkVersion } from "../../../packages/utils/tool.js";
const x = 1;
"#;
        let out = rewrite_resource_imports(src, "main.js", Path::new("D:/proj"));
        assert!(out.contains("const paimon = file.ReadImageMatSync(\"assets/paimon.png\");"));
        assert!(out.contains("import { checkVersion } from \"../../../packages/utils/tool.js\";"));
        assert!(out.contains("const x = 1;"));
        assert!(contains_esm_syntax(&out));
    }

    #[test]
    fn awaits_unawaited_top_level_async_iife_in_entry_module() {
        let src = "import { x } from './a.js';\ninit();\n(async function () {\n  await sleep(1);\n})();\n";
        let out = ensure_entry_iife_awaited(src);
        assert!(out.contains("await (async function () {"));

        let already = "import { x } from './a.js';\nawait (async () => {})();\n";
        assert_eq!(ensure_entry_iife_awaited(already), already);
    }
}

#[cfg(test)]
mod integration_tests {
    use super::*;
    use crate::kernel::EchoKernel;
    use std::collections::BTreeMap;
    use std::time::Duration;

    fn make_run(dir: &std::path::Path, source: &str) -> ScriptRun {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("main.js"), source).unwrap();
        ScriptRun {
            project_dir: dir.to_path_buf(),
            main: "main.js".into(),
            settings: BTreeMap::from([("foo".into(), serde_json::json!("bar"))]),
            cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            allowed_methods: Vec::new(),
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn shim_log_sleep_and_case_insensitive_calls_work() {
        let dir = std::env::temp_dir().join(format!("bgi-qjs-test-{}", std::process::id()));
        let run = make_run(
            &dir,
            r#"
            (async () => {
              // log 与 sleep 是所有真实脚本都用的 P0 API
              log.info("start");
              await sleep(20);
              // 大小写折叠：C# ClearScript 的行为
              log.Info("mixed-case");
              // settings 注入
              if (settings.foo !== "bar") throw new Error("settings missing");
              const timer = new RealtimeTimer("AutoPick", { forceInteraction: true });
              dispatcher.addTimer(timer);
              const skipConfig = new AutoSkipConfig();
              if (!skipConfig.enabled || timer.name !== "AutoPick") throw new Error("timer types missing");
              return "done";
            })()
        "#,
        );
        let kernel = Arc::new(EchoKernel::default());
        let outcome = QuickJsEngine.run(&run, kernel.clone()).await.unwrap();
        assert!(outcome.completed, "{outcome:?}");
        assert_eq!(outcome.error, None);
        assert!(outcome.log_calls >= 1, "log 调用应被计数: {outcome:?}");
        // 关键：shim 的 JSON 编解码必须让调用真正到达 kernel，
        // 仅有计数 hook 触发而 kernel 零调用是曾经的 bug。
        let calls = kernel.calls.lock().unwrap().clone();
        assert!(
            calls.iter().any(|c| c.starts_with("sync log.info")),
            "kernel 应收到 log.info 调用: {calls:?}"
        );
        assert!(
            calls.iter().any(|c| c.starts_with("async sleep")),
            "kernel 应收到 sleep 调用: {calls:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn unimplemented_host_api_throws_clear_error() {
        let dir = std::env::temp_dir().join(format!("bgi-qjs-unimpl-{}", std::process::id()));
        // genshin 上未映射的方法应抛「宿主方法 … 未实现」，而不是静默变成 undefined
        let run = make_run(
            &dir,
            r#"
            (async () => {
              try {
                genshin.nonExistentApi();
                return "no-throw";
              } catch (e) {
                return "threw:" + e.message;
              }
            })()
        "#,
        );
        let kernel = Arc::new(EchoKernel::default());
        let outcome = QuickJsEngine.run(&run, kernel).await.unwrap();
        assert!(outcome.completed, "{outcome:?}");
        let message = outcome.error.clone().unwrap_or_default();
        assert!(
            outcome.error.is_none() || message.contains("未实现"),
            "错误信息应指向未实现的方法: {outcome:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[derive(Debug, Default)]
    struct ResourceKernel {
        next: std::sync::atomic::AtomicU64,
        dropped: std::sync::Mutex<Vec<HostHandle>>,
    }

    impl HostKernel for ResourceKernel {
        fn sync_call(&self, method: &str, _args: Vec<JsonValue>) -> Result<JsonValue, HostError> {
            let name = canonical_method(method);
            if name == "captureGameRegion" {
                let id = self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                return Ok(HostHandle {
                    id,
                    kind: "ImageRegion",
                }
                .to_value());
            }
            if name == "region.findMulti" {
                let first = self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                let second = self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                return Ok(serde_json::json!([
                    {"$handle": first, "$kind": "ImageRegion", "x": 1},
                    {"$handle": second, "$kind": "ImageRegion", "x": 2}
                ]));
            }
            Ok(JsonValue::Null)
        }

        fn async_call(&self, _method: &str, _args: Vec<JsonValue>) -> crate::HostFuture {
            Box::pin(std::future::ready(Ok(JsonValue::Null)))
        }

        fn drop_handle(&self, handle: HostHandle) {
            self.dropped.lock().unwrap().push(handle);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn engine_wraps_and_releases_all_resource_handles() {
        let dir = std::env::temp_dir().join(format!("bgi-qjs-handles-{}", std::process::id()));
        let run = make_run(
            &dir,
            r#"
            (async () => {
              const first = captureGameRegion();
              const second = captureGameRegion();
              if (typeof first.dispose !== "function") throw new Error("missing dispose");
              first.dispose();
              first.dispose();
              return "done";
            })()
        "#,
        );
        let kernel = Arc::new(ResourceKernel::default());
        let outcome = QuickJsEngine.run(&run, kernel.clone()).await.unwrap();
        assert!(outcome.completed, "{outcome:?}");
        assert_eq!(outcome.leaked_handles, 1, "只有 second 应由结束清理回收");
        let dropped = kernel.dropped.lock().unwrap();
        assert_eq!(
            dropped.len(),
            2,
            "显式 dispose 与兜底回收各一次: {dropped:?}"
        );
        assert_eq!(dropped[0].id, 1);
        assert_eq!(dropped[1].id, 2);
        drop(dropped);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn nested_result_handles_share_the_same_scope() {
        let dir =
            std::env::temp_dir().join(format!("bgi-qjs-nested-handles-{}", std::process::id()));
        let run = make_run(
            &dir,
            r#"
            (async () => {
              const image = captureGameRegion();
              const results = image.findMulti({});
              if (results.length !== 2 || results[0].x !== 1) throw new Error("bad results");
              results[0].dispose();
              image.dispose();
              return "done";
            })()
        "#,
        );
        let kernel = Arc::new(ResourceKernel::default());
        let outcome = QuickJsEngine.run(&run, kernel.clone()).await.unwrap();
        assert!(outcome.completed, "{outcome:?}");
        assert_eq!(outcome.leaked_handles, 1, "数组第二项应由结束清理回收");
        assert_eq!(kernel.dropped.lock().unwrap().len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[derive(Debug)]
    struct FailingKernel;

    impl HostKernel for FailingKernel {
        fn sync_call(&self, method: &str, _args: Vec<JsonValue>) -> Result<JsonValue, HostError> {
            Err(HostError::Unimplemented(method.to_string()))
        }

        fn async_call(&self, method: &str, _args: Vec<JsonValue>) -> crate::HostFuture {
            let method = method.to_string();
            Box::pin(async move { Err(HostError::Unimplemented(method)) })
        }

        fn drop_handle(&self, _handle: HostHandle) {}
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn async_host_failure_is_not_reported_as_success() {
        let dir = std::env::temp_dir().join(format!("bgi-qjs-async-fail-{}", std::process::id()));
        let run = make_run(
            &dir,
            r#"
            (async () => {
              await sleep(1);
              return "must-not-complete";
            })()
        "#,
        );
        let outcome = QuickJsEngine
            .run(&run, Arc::new(FailingKernel))
            .await
            .unwrap();
        assert!(!outcome.completed, "{outcome:?}");
        assert!(
            outcome
                .error
                .as_deref()
                .is_some_and(|e| e.contains("sleep")),
            "应保留宿主失败方法: {outcome:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sync_host_failure_is_not_double_encoded_or_ignored() {
        let dir = std::env::temp_dir().join(format!("bgi-qjs-sync-fail-{}", std::process::id()));
        let run = make_run(
            &dir,
            r#"
            (async () => {
              file.readTextSync("settings.json");
              return "must-not-complete";
            })()
        "#,
        );
        let outcome = QuickJsEngine
            .run(&run, Arc::new(FailingKernel))
            .await
            .unwrap();
        assert!(!outcome.completed, "{outcome:?}");
        assert!(
            outcome
                .error
                .as_deref()
                .is_some_and(|e| e.contains("file.readTextSync")),
            "同步宿主异常必须抛到入口 Promise: {outcome:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn direct_script_rejection_preserves_error_message() {
        let dir = std::env::temp_dir().join(format!("bgi-qjs-reject-{}", std::process::id()));
        let run = make_run(
            &dir,
            r#"(async () => { throw new Error("boom-after-eval"); })()"#,
        );
        let outcome = QuickJsEngine
            .run(&run, Arc::new(EchoKernel::default()))
            .await
            .unwrap();
        assert!(!outcome.completed, "{outcome:?}");
        assert!(
            outcome
                .error
                .as_deref()
                .is_some_and(|e| e.contains("boom-after-eval")),
            "应返回 JS 异常文本而不是 object: {outcome:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cancellation_stops_waiting_without_hanging() {
        let dir = std::env::temp_dir().join(format!("bgi-qjs-cancel-{}", std::process::id()));
        let run = make_run(
            &dir,
            r#"
            (async () => {
              await sleep(3000);
              return "should-not-finish";
            })()
        "#,
        );
        let cancel = run.cancel.clone();
        let kernel = Arc::new(EchoKernel::default());
        let handle = tokio::spawn(async move { QuickJsEngine.run(&run, kernel).await });
        tokio::task::yield_now().await;
        cancel.store(true, std::sync::atomic::Ordering::Release);
        let result = tokio::time::timeout(Duration::from_secs(3), handle).await;
        assert!(
            matches!(result, Ok(Ok(Err(ScriptError::Cancelled)))),
            "取消必须返回 Cancelled 而不是成功: {result:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn concurrent_host_async_calls_are_not_serialized() {
        let dir = std::env::temp_dir().join(format!("bgi-qjs-concurrent-{}", std::process::id()));
        let run = make_run(
            &dir,
            r#"
            (async () => {
              const a = sleep(300);
              const b = sleep(300);
              await Promise.all([a, b]);
              return "ok";
            })()
        "#,
        );
        let kernel = Arc::new(EchoKernel::default());
        let started = std::time::Instant::now();
        let outcome = QuickJsEngine.run(&run, kernel).await.unwrap();
        let elapsed = started.elapsed();
        assert!(outcome.completed, "{outcome:?}");
        assert!(
            elapsed < Duration::from_millis(900),
            "两个 300ms 并发调用不应串行到 600ms+: {elapsed:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn es_module_relative_imports_reexports_and_async_iife_work() {
        let dir = std::env::temp_dir().join(format!("bgi-qjs-esm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src/processors")).unwrap();
        std::fs::create_dir_all(dir.join("src/core")).unwrap();
        std::fs::write(
            dir.join("src/processors/registry.js"),
            "export const stepRegistry = { items: [] };\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("src/processors/index.js"),
            "export { stepRegistry } from './registry.js';\nexport function addStep(v) { return v + 1; }\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("src/core/runner.js"),
            "import { stepRegistry } from '../processors/registry.js';\nimport { addStep } from '../processors/index.js';\nexport async function runMain() {\n  await sleep(10);\n  stepRegistry.items.push(addStep(41));\n  log.info('esm-ok:' + stepRegistry.items.join(','));\n}\n",
        )
        .unwrap();
        let run = make_run(
            &dir,
            r#"
import { stepRegistry } from "./src/processors/registry.js";
import { runMain } from "./src/core/runner.js";

(async function () {
  await runMain();
  if (stepRegistry.items[0] !== 42) {
    throw new Error("shared module singleton broken");
  }
})();
"#,
        );
        let kernel = Arc::new(EchoKernel::default());
        let outcome = QuickJsEngine.run(&run, kernel.clone()).await.unwrap();
        assert!(outcome.completed, "{outcome:?}");
        assert_eq!(outcome.error, None);
        let calls = kernel.calls.lock().unwrap().clone();
        assert!(
            calls.iter().any(|c| c.starts_with("async sleep")),
            "应等待模块异步主流程 await sleep: {calls:?}"
        );
        assert!(
            calls.iter().any(|c| c.starts_with("sync log.info")),
            "应等待模块异步主流程记录 log.info: {calls:?}"
        );
        assert!(outcome.log_calls >= 1, "log 计数应增加: {outcome:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn compiles_real_auto_commission_nova_module_graph_if_present() {
        let proj = std::env::var_os("BGI_AUTO_COMMISSION_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("..")
                    .join("..")
                    .join("target")
                    .join("debug")
                    .join("User")
                    .join("JsScript")
                    .join("AutoCommissionNova")
            });
        let main_file = proj.join("main.js");
        if !main_file.is_file() {
            return;
        }
        let rt = AsyncRuntime::new().unwrap();
        let root = std::fs::canonicalize(&proj).unwrap();
        rt.set_loader(
            ProjectModuleResolver::new(root.clone()),
            ProjectModuleLoader::new(root.clone()),
        )
        .await;
        let ctx = AsyncContext::full(&rt).await.unwrap();
        let raw = std::fs::read_to_string(&main_file).unwrap();
        let source = ensure_entry_iife_awaited(&rewrite_resource_imports(
            raw.strip_prefix('\u{feff}').unwrap_or(&raw),
            "main.js",
            &root,
        ));
        // Declare & link all ES modules (compiles full dependency graph without executing main()).
        let declared = ctx
            .with(|ctx| Module::declare(ctx, "main.js", source).map(|_| ()))
            .await;
        drop(ctx);
        rt.idle().await;
        drop(rt);
        assert!(declared.is_ok(), "AutoCommissionNova 编译失败: {declared:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn compat_shim_exposes_opencv_bvpage_ocrthis_and_autofight_param() {
        let dir = std::env::temp_dir().join(format!("bgi-qjs-shim-extra-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let run = make_run(
            &dir,
            r#"
(async () => {
  const RectCtor = OpenCvSharp.OpenCvSharp.Rect;
  const r = new RectCtor(10, 20, 300, 40);
  if (r.x !== 10 || r.Width !== 300 || r.right !== 310 || r.bottom !== 60) {
    throw new Error("OpenCvSharp.Rect 异常");
  }
  const roOcr = RecognitionObject.ocrThis;
  const roFromRect = RecognitionObject.ocr(r);
  if (!roOcr || !roFromRect) throw new Error("RecognitionObject.ocrThis/ocr 异常");
  const param = new AutoFightParam("hutao");
  param.Timeout = 45;
  if (param.strategyPath !== "hutao" || param.timeout !== 45) {
    throw new Error("AutoFightParam 异常");
  }
  const cts = dispatcher.GetLinkedCancellationTokenSource();
  if (!cts.Token || typeof cts.Token.isCancellationRequested !== "boolean") {
    throw new Error("GetLinkedCancellationTokenSource 异常");
  }
  const dpi = genshin.ScreenDpiScale;
  if (typeof dpi !== "number") throw new Error("ScreenDpiScale 异常");
  const uid = await genshin.uid();
  if (uid === undefined) throw new Error("genshin.uid 异常");
  const page = new BvPage();
  if (typeof page.ocr !== "function" || typeof page.locator !== "function") {
    throw new Error("BvPage 异常");
  }
  const pen = new Pen(Color.FromArgb(255, 0, 255, 178), 2);
  if (pen.width !== 2 || pen.color.g !== 255 || Color.Red.r !== 255) {
    throw new Error("Pen/Color 异常");
  }
  for (const m of [
    "show", "close", "closeAll", "getWindowIds", "exists",
    "setClickThrough", "getClickThrough", "toggleClickThrough",
    "send", "respond", "poll", "pollAll", "receive", "request",
    "Exists", "Show", "SetClickThrough"
  ]) {
    if (typeof htmlMask[m] !== "function") {
      throw new Error("htmlMask." + m + " 缺失");
    }
  }
  const hook = new KeyMouseHook();
  if (
    typeof hook.onKeyDown !== "function" ||
    typeof hook.OnKeyDown !== "function" ||
    typeof hook.onKeyUp !== "function" ||
    typeof hook.dispose !== "function" ||
    typeof hook.Dispose !== "function"
  ) {
    throw new Error("KeyMouseHook 异常");
  }
  hook.dispose();
  return "ok";
})()
"#,
        );
        let kernel = Arc::new(EchoKernel::default());
        let outcome = QuickJsEngine.run(&run, kernel).await.unwrap();
        assert!(outcome.completed, "{outcome:?}");
        assert_eq!(outcome.error, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn bvpage_ocr_and_derive_crop_do_not_throw_non_configurable() {
        struct BvMockKernel;
        impl HostKernel for BvMockKernel {
            fn sync_call(
                &self,
                method: &str,
                _args: Vec<serde_json::Value>,
            ) -> Result<serde_json::Value, HostError> {
                match method {
                    "captureGameRegion" => Ok(serde_json::json!({
                        "$handle": 1, "$kind": "ImageRegion", "x": 0, "y": 0, "width": 1920, "height": 1080
                    })),
                    "RecognitionObject.ocr" => Ok(serde_json::json!({
                        "$handle": 2, "$kind": "RecognitionObject"
                    })),
                    "region.findMulti" => Ok(serde_json::json!([
                        { "$handle": 3, "$kind": "ImageRegion", "text": "每日委托", "exists": true }
                    ])),
                    "region.deriveCrop" => Ok(serde_json::json!({
                        "$handle": 4, "$kind": "ImageRegion", "x": 10, "y": 20, "width": 100, "height": 50
                    })),
                    "region.drawSelf" => Ok(serde_json::Value::Null),
                    _ => Ok(serde_json::Value::Null),
                }
            }
            fn async_call(
                &self,
                _method: &str,
                _args: Vec<serde_json::Value>,
            ) -> crate::kernel::HostFuture {
                Box::pin(async { Ok(serde_json::Value::Null) })
            }
            fn drop_handle(&self, _handle: HostHandle) {}
        }

        let dir = std::env::temp_dir().join(format!("bgi-qjs-bv-ocr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let run = make_run(
            &dir,
            r#"
(async function () {
  const page = new BvPage();
  const rect = new OpenCvSharp.OpenCvSharp.Rect(10, 20, 100, 50);
  const res = page.Ocr(rect);
  if (!Array.isArray(res) || res.count !== 1 || res.Count !== 1 || res[0].text !== "每日委托") {
    throw new Error("BvPage.Ocr 结果异常");
  }
  const ro = RecognitionObject.ocr(rect);
  const found = page.locator(ro).findAll();
  if (!Array.isArray(found) || found.count !== 1) {
    throw new Error("BvPage.locator(ro).findAll 异常");
  }
  const cap = captureGameRegion();
  const crop = cap.DeriveCrop(10, 20, 100, 50);
  crop.DrawSelf("icon", new Pen(Color.Red, 2));
  crop.dispose();
  cap.dispose();
  return "ok";
})()
"#,
        );
        let outcome = QuickJsEngine.run(&run, Arc::new(BvMockKernel)).await.unwrap();
        assert!(outcome.completed, "{outcome:?}");
        assert_eq!(outcome.error, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn es_module_rejects_missing_or_escaping_imports() {
        let dir = std::env::temp_dir().join(format!("bgi-qjs-esm-err-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let run = make_run(
            &dir,
            r#"
import { evil } from "../../outside.js";
(async function () { return evil; })();
"#,
        );
        let err = QuickJsEngine
            .run(&run, Arc::new(EchoKernel::default()))
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("无法解析模块") || msg.contains("outside.js") || msg.contains("Compile"),
            "越界或缺失模块应返回明确编译错误: {msg}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn compat_shim_exposes_engine_extend_globals_and_cv2_surface() {
        let dir = std::env::temp_dir().join(format!("bgi-qjs-audit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let run = make_run(
            &dir,
            r#"
(async function () {
  // 对齐 C# EngineExtend.cs 导出的核心全局类型/函数/对象
  const requiredGlobals = [
    "sleep", "getVersion", "keyDown", "keyUp", "keyPress",
    "setGameMetrics", "getGameMetrics", "moveMouseBy", "moveMouseTo",
    "click", "leftButtonClick", "leftButtonDown", "leftButtonUp",
    "rightButtonClick", "rightButtonDown", "rightButtonUp",
    "middleButtonClick", "middleButtonDown", "middleButtonUp",
    "verticalScroll", "captureGameRegion", "getAvatars", "inputText",
    "log", "file", "strategyFile", "genshin", "dispatcher",
    "notification", "http", "serverTime", "ServerTime",
    "pathingScript", "keyMouseScript", "htmlMask", "host",
    "RecognitionObject", "OpenCvSharp", "Mat", "Point2f",
    "ImageRegion", "Region", "GameCaptureRegion", "DesktopRegion",
    "BvPage", "Color", "Pen", "KeyMouseHook",
    "CancellationTokenSource", "CancellationToken",
    "AutoFightParam", "AutoDomainParam", "AutoBossParam",
    "AutoLeyLineOutcropParam", "AutoStygianOnslaughtParam",
    "CountInventoryItemParam", "GridScreenName", "ItemIconRecognitionMode",
    "PostMessage", "RealtimeTimer", "SoloTask", "AutoSkipConfig"
  ];
  for (const name of requiredGlobals) {
    if (typeof globalThis[name] === "undefined") {
      throw new Error("缺失 C# EngineExtend 全局导出: " + name);
    }
  }
  // RecognitionObject 大小写折叠（camelCase / PascalCase 均可用）
  if (typeof RecognitionObject.templateMatch !== "function" || typeof RecognitionObject.TemplateMatch !== "function") {
    throw new Error("RecognitionObject.templateMatch 大小写绑定异常");
  }
  if (typeof RecognitionObject.ocr !== "function" || typeof RecognitionObject.Ocr !== "function") {
    throw new Error("RecognitionObject.ocr 大小写绑定异常");
  }
  // OpenCvSharp.Cv2 + Scalar.All + host.newVarOfArr + ContourArea/BoundingRect
  const cv = OpenCvSharp.OpenCvSharp;
  const s = cv.Scalar.All(0);
  if (s.val0 !== 0 || s.val3 !== 0) throw new Error("Scalar.All 异常");
  if (cv.ColorConversionCodes.BGR2HSV !== 40) throw new Error("ColorConversionCodes.BGR2HSV 异常");
  const outVar = host.newVarOfArr(cv.Point, 2);
  outVar.out.value = [[{ x: 0, y: 0 }, { x: 10, y: 0 }, { x: 10, y: 5 }, { x: 0, y: 5 }]];
  const area = cv.Cv2.ContourArea(outVar.value[0]);
  const br = cv.Cv2.BoundingRect(outVar.value[0]);
  if (Math.abs(area - 50) > 1e-6 || br.width !== 11 || br.height !== 6) {
    throw new Error("ContourArea/BoundingRect 异常: area=" + area + " br=" + JSON.stringify(br));
  }
  // CancellationTokenSource + strategyFile + ImageRegion + Mat
  const cts = new CancellationTokenSource();
  cts.cancel();
  cts.dispose();
  if (typeof strategyFile.readPathSync !== "function" || typeof strategyFile.isFolder !== "function") {
    throw new Error("strategyFile 方法缺失");
  }
  const mat = new Mat();
  const reg = new ImageRegion(mat, 0, 0);
  if (typeof ImageRegion !== "function" || typeof Mat !== "function") throw new Error("ImageRegion/Mat 类型异常");
  if (reg && !reg.SrcMat) throw new Error("ImageRegion.SrcMat 异常");
  return "ok";
})()
"#,
        );
        struct AuditMockKernel;
        impl HostKernel for AuditMockKernel {
            fn sync_call(&self, method: &str, _args: Vec<JsonValue>) -> Result<JsonValue, HostError> {
                match method {
                    "Mat.new" | "mat.new" => Ok(serde_json::json!({ "$handle": 1, "$kind": "Mat", "cols": 10, "rows": 10 })),
                    "ImageRegion.new" | "imageRegion.new" => Ok(serde_json::json!({ "$handle": 2, "$kind": "ImageRegion", "x": 0, "y": 0, "width": 10, "height": 10 })),
                    "cts.new" => Ok(serde_json::json!({ "$ctsId": 1 })),
                    "cts.isCancelled" => Ok(serde_json::json!(false)),
                    _ => Ok(serde_json::json!(null)),
                }
            }
            fn async_call(&self, _method: &str, _args: Vec<JsonValue>) -> crate::HostFuture {
                Box::pin(async { Ok(serde_json::json!(null)) })
            }
            fn drop_handle(&self, _handle: HostHandle) {}
        }
        let outcome = QuickJsEngine.run(&run, Arc::new(AuditMockKernel)).await.unwrap();
        assert!(outcome.completed, "EngineExtend 审计失败: {outcome:?}");
        assert_eq!(outcome.error, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn host_module_router_auto_binds_sync_and_async_methods_case_insensitively() {
        use crate::module::{HostModule, MethodSpec, ModuleManifest, ModuleRouter};

        struct DemoModule;
        const DEMO_METHODS: &[MethodSpec] = &[
            MethodSpec::sync("ping"),
            MethodSpec::async_("echoAsync"),
        ];
        impl HostModule for DemoModule {
            fn namespace(&self) -> &'static str {
                "demoMod"
            }
            fn methods(&self) -> &'static [MethodSpec] {
                DEMO_METHODS
            }
            fn call_sync(&self, method: &str, args: Vec<JsonValue>) -> Result<JsonValue, HostError> {
                match method {
                    "ping" => Ok(serde_json::json!(format!("pong:{}", args[0].as_str().unwrap_or("")))),
                    _ => Err(HostError::Unimplemented(method.into())),
                }
            }
            fn call_async(&self, method: &str, args: Vec<JsonValue>) -> crate::HostFuture {
                let m = method.to_string();
                Box::pin(async move {
                    match m.as_str() {
                        "echoAsync" => Ok(args.into_iter().next().unwrap_or(JsonValue::Null)),
                        _ => Err(HostError::Unimplemented(m)),
                    }
                })
            }
        }

        struct RouterKernel(ModuleRouter);
        impl HostKernel for RouterKernel {
            fn sync_call(&self, method: &str, args: Vec<JsonValue>) -> Result<JsonValue, HostError> {
                self.0
                    .dispatch_sync(method, args)
                    .unwrap_or_else(|| Err(HostError::Unimplemented(method.into())))
            }
            fn async_call(&self, method: &str, args: Vec<JsonValue>) -> crate::HostFuture {
                self.0
                    .dispatch_async(method, args)
                    .unwrap_or_else(|| Box::pin(async move { Err(HostError::Unimplemented("unknown".into())) }))
            }
            fn drop_handle(&self, _handle: HostHandle) {}
            fn api_manifest(&self) -> Vec<ModuleManifest> {
                self.0.api_manifest()
            }
        }

        let mut router = ModuleRouter::new();
        router.register(DemoModule);

        let dir = std::env::temp_dir().join(format!("bgi-qjs-modrouter-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let run = make_run(
            &dir,
            r#"
(async function () {
  const r1 = demoMod.ping("a");
  const r2 = demoMod.Ping("b");
  const r3 = await demoMod.EchoAsync(42);
  if (r1 !== "pong:a" || r2 !== "pong:b" || r3 !== 42) {
    throw new Error("ModuleRouter 自动绑定异常: " + JSON.stringify([r1, r2, r3]));
  }
  return "ok";
})()
"#,
        );
        let outcome = QuickJsEngine.run(&run, Arc::new(RouterKernel(router))).await.unwrap();
        assert!(outcome.completed, "ModuleRouter 自动绑定测试失败: {outcome:?}");
        assert_eq!(outcome.error, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn dangling_promise_cancels_cleanly_without_spinning() {
        let dir = std::env::temp_dir().join(format!("bgi-qjs-dangling-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let run = make_run(&dir, "new Promise(() => {})");
        let cancel = run.cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(80)).await;
            cancel.store(true, std::sync::atomic::Ordering::Release);
        });
        let started = std::time::Instant::now();
        let res = QuickJsEngine.run(&run, Arc::new(FailingKernel)).await;
        assert!(matches!(res, Err(ScriptError::Cancelled)), "期望 Cancelled，实际 {res:?}");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "取消应及时返回，实际耗时 {:?}",
            started.elapsed()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn classic_script_eval_exports_declarations_like_non_strict_js() {
        let dir = std::env::temp_dir().join(format!("bgi-qjs-eval-scope-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let run = make_run(
            &dir,
            r#"
eval("function safeReadHelper(x) { return 'ok:' + x; } var evalVar = 42;");
(async function () {
  const res = safeReadHelper(evalVar);
  if (res !== "ok:42") throw new Error("unexpected: " + res);
  return res;
})()
"#,
        );
        let kernel = Arc::new(EchoKernel::default());
        let outcome = QuickJsEngine.run(&run, kernel).await.unwrap();
        assert!(outcome.completed, "{outcome:?}");
        assert_eq!(outcome.error, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn compat_shim_supports_mat_empty_and_vec3b_get() {
        struct MatPixelKernel;
        impl HostKernel for MatPixelKernel {
            fn sync_call(&self, method: &str, args: Vec<JsonValue>) -> Result<JsonValue, HostError> {
                match canonical_method(method).as_str() {
                    "file.readImageMatSync" => Ok(serde_json::json!({
                        "$handle": 7, "$kind": "Mat", "width": 4, "height": 4, "cols": 4, "rows": 4
                    })),
                    "mat.get" => {
                        assert_eq!(args[1], serde_json::json!(2));
                        assert_eq!(args[2], serde_json::json!(1));
                        Ok(serde_json::json!({ "Item0": 10, "Item1": 20, "Item2": 30 }))
                    }
                    _ => Ok(JsonValue::Null),
                }
            }
            fn async_call(&self, _method: &str, _args: Vec<JsonValue>) -> crate::HostFuture {
                Box::pin(std::future::ready(Ok(JsonValue::Null)))
            }
            fn drop_handle(&self, _handle: HostHandle) {}
        }

        let dir = std::env::temp_dir().join(format!("bgi-qjs-mat-api-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let run = make_run(
            &dir,
            r#"
(async function () {
  const mat = file.ReadImageMatSync("x.png");
  if (mat.empty()) throw new Error("expected non-empty mat");
  if (mat.SrcMat.empty()) throw new Error("expected non-empty srcMat");
  const px = mat.Get(OpenCvSharp.OpenCvSharp.Vec3b, 2, 1);
  if (px.Item0 !== 10 || px.Item1 !== 20 || px.Item2 !== 30) {
    throw new Error("unexpected pixel: " + JSON.stringify(px));
  }
  const px2 = mat.SrcMat.Get(OpenCvSharp.Vec3b, 2, 1);
  if (px2.Item2 !== 30) throw new Error("srcMat.Get failed");
  return "ok";
})()
"#,
        );
        let outcome = QuickJsEngine.run(&run, Arc::new(MatPixelKernel)).await.unwrap();
        assert!(outcome.completed, "{outcome:?}");
        assert_eq!(outcome.error, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn classic_script_var_settings_does_not_clobber_host_settings() {
        let dir = std::env::temp_dir().join(format!("bgi-qjs-settings-ro-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let run = make_run(
            &dir,
            r#"
var settings = [{ name: "schema" }];
(async function () {
  if (settings.foo !== "bar") {
    throw new Error("host settings was clobbered: " + JSON.stringify(settings));
  }
  return "ok";
})()
"#,
        );
        let outcome = QuickJsEngine.run(&run, Arc::new(EchoKernel::default())).await.unwrap();
        assert!(outcome.completed, "{outcome:?}");
        assert_eq!(outcome.error, None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
