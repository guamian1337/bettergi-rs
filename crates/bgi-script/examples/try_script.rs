//! 试跑真实 JS 脚本：加载 User/JsScript/<项目>，执行 main.js，
//! 打印运行期间调用的宿主方法和首个失败点。
//!
//! 用法：cargo run -p bgi-script --example try_script -- <脚本项目目录> [超时秒数]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;

use bgi_script::error::HostError;
use bgi_script::kernel::{HostFuture, HostHandle, HostKernel, HostValue, canonical_method};
use bgi_script::{Engine, QuickJsEngine, ScriptRun};
use serde_json::{Value, json};

#[derive(Debug, Default)]
struct TraceKernel {
    calls: Mutex<Vec<String>>,
    cancel: AtomicBool,
}

impl HostKernel for TraceKernel {
    fn sync_call(&self, method: &str, args: Vec<HostValue>) -> Result<HostValue, HostError> {
        let name = canonical_method(method);
        self.calls
            .lock()
            .unwrap()
            .push(format!("sync {name}({})", args.len()));
        match name.as_str() {
            "log.info" | "log.warn" | "log.error" | "log.debug" => Ok(Value::Null),
            "captureGameRegion" => Ok(serde_json::json!({"$handle": 1, "$kind": "ImageRegion"})),
            "genshin.getPositionFromMap" | "genshin.getPositionFromBigMap" => {
                Ok(json!({"x":0.0,"y":0.0}))
            }
            "genshin.getCameraOrientation" => Ok(json!(0.0)),
            "file.isExists" | "file.isFile" | "file.isFolder" => Ok(Value::Bool(true)),
            "file.readTextSync" | "file.readText" => Ok(Value::String(String::new())),
            "file.readPathSync" => Ok(Value::Array(vec![])),
            "getAvatars" => Ok(Value::Array(vec![])),
            _ => Err(HostError::Unimplemented(name)),
        }
    }

    fn async_call(&self, method: &str, args: Vec<HostValue>) -> HostFuture {
        let name = canonical_method(method);
        self.calls
            .lock()
            .unwrap()
            .push(format!("async {name}({})", args.len()));
        Box::pin(async move {
            match name.as_str() {
                "sleep" => {
                    // 真实脚本里 sleep 可能长达几十秒，试跑时缩短到 1ms
                    let _ = args;
                    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                    Ok(Value::Null)
                }
                _ => Err(HostError::Unimplemented(name)),
            }
        })
    }

    fn drop_handle(&self, _handle: HostHandle) {}
    fn is_cancelled(&self) -> bool {
        self.cancel.load(std::sync::atomic::Ordering::Acquire)
    }
}

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let mut args = std::env::args().skip(1);
    let project = PathBuf::from(
        args.next()
            .expect("用法: try_script <脚本项目目录> [超时秒数]"),
    );
    let timeout_secs: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(20);
    if !project.is_dir() {
        eprintln!("目录不存在: {}", project.display());
        std::process::exit(2);
    }
    let manifest_path = project.join("manifest.json");
    let manifest_text = std::fs::read_to_string(&manifest_path).expect("读取 manifest.json 失败");
    let manifest: bgi_script::Manifest =
        bgi_script::Manifest::parse(&manifest_text).expect("解析 manifest 失败");

    // 用 settings.json 的默认值填充 settings
    let mut settings = BTreeMap::new();
    if let Some(ui) = &manifest.settings_ui {
        if let Ok(text) = std::fs::read_to_string(project.join(ui)) {
            if let Ok(controls) = bgi_script::parse_settings_ui(&text) {
                settings = bgi_script::settings_defaults(&controls);
            }
        }
    }

    let run = ScriptRun {
        project_dir: project.clone(),
        main: manifest.main.clone(),
        settings,
        cancel: Arc::new(AtomicBool::new(false)),
        allowed_methods: vec![],
    };
    let kernel = Arc::new(TraceKernel::default());

    println!(
        "=== 试跑 {} (main={}) ===",
        project.display(),
        manifest.main
    );
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(timeout_secs),
        QuickJsEngine.run(&run, kernel.clone()),
    )
    .await;

    match result {
        Ok(Ok(outcome)) => {
            println!("耗时 {:?}", started.elapsed());
            println!(
                "completed={} error={:?} log_calls={}",
                outcome.completed, outcome.error, outcome.log_calls
            );
        }
        Ok(Err(e)) => println!("引擎错误 ({:?}): {e}", started.elapsed()),
        Err(_) => println!("超时 {}s（脚本可能有长等待或死循环）", timeout_secs),
    }

    let calls = kernel.calls.lock().unwrap();
    println!("--- 宿主调用 {} 次，按频次 ---", calls.len());
    let mut counts: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    for c in calls.iter() {
        *counts.entry(c.as_str()).or_default() += 1;
    }
    let mut list: Vec<_> = counts.into_iter().collect();
    list.sort_by(|a, b| b.1.cmp(&a.1));
    for (name, count) in list.iter().take(25) {
        println!("  {count:4}  {name}");
    }
    let unimplemented: Vec<_> = calls
        .iter()
        .filter(|c| {
            c.contains("Unimplemented")
                || c.starts_with("sync genshin.")
                || c.starts_with("async genshin.")
        })
        .collect();
    if !unimplemented.is_empty() {
        println!("--- 首个可能失败的高层调用 ---");
        for c in calls.iter().take(40) {
            if c.contains("genshin")
                || c.contains("region")
                || c.contains("pathing")
                || c.contains("dispatcher")
            {
                println!("  {c}");
                break;
            }
        }
        let _ = unimplemented;
    }
}
