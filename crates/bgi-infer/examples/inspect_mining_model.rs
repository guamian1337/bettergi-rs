use std::path::{Path, PathBuf};

use ort::session::Session;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let ort_dll = std::env::var_os("BGI_ORT_DLL")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root.join("vendor").join("ort").join("onnxruntime.dll"));
    let model_path = std::env::var_os("BGI_MINE_MODEL")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            repo_root
                .join("assets")
                .join("Model")
                .join("Mine")
                .join("bgi_mine.onnx")
        });
    let env = ort::init_from(&ort_dll)
        .map_err(|e| format!("加载 ORT ({}) 失败: {e}", ort_dll.display()))?
        .with_name("inspect-mining")
        .build()?;
    let session = Session::builder(&env)?
        .commit_from_file(&model_path)
        .map_err(|e| format!("加载模型 ({}) 失败: {e}", model_path.display()))?;
    for input in session.inputs() {
        println!("input {:?}", input);
    }
    for output in session.outputs() {
        println!("output {:?}", output);
    }
    Ok(())
}
