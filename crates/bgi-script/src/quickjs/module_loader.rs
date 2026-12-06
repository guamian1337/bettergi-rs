use std::path::{Component, Path, PathBuf};

use rquickjs::{
    Ctx, Module,
    loader::{ImportAttributes, Loader, Resolver},
    module::Declared,
};

pub(super) struct ProjectModuleResolver {
    project_dir: PathBuf,
}

impl ProjectModuleResolver {
    pub(super) fn new(project_dir: PathBuf) -> Self {
        Self { project_dir }
    }
}

impl Resolver for ProjectModuleResolver {
    fn resolve<'js>(
        &mut self,
        _ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        resolve_js_module(&self.project_dir, base, name)
            .map(|(_, rel_posix)| rel_posix)
            .ok_or_else(|| {
                rquickjs::Error::new_resolving_message(
                    base,
                    name,
                    format!("无法解析模块导入路径: '{name}' (来自 '{base}')"),
                )
            })
    }
}

pub(super) struct ProjectModuleLoader {
    project_dir: PathBuf,
}

impl ProjectModuleLoader {
    pub(super) fn new(project_dir: PathBuf) -> Self {
        Self { project_dir }
    }
}

impl Loader for ProjectModuleLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js, Declared>> {
        let rel = crate::safe_relative(name).ok_or_else(|| {
            rquickjs::Error::new_loading_message(name, format!("模块路径越界: '{name}'"))
        })?;
        let full_path = self.project_dir.join(&rel);
        let is_js = full_path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("js"));
        if !is_js || !full_path.is_file() {
            return Err(rquickjs::Error::new_loading_message(
                name,
                format!("不支持或不存在的模块文件: '{name}'"),
            ));
        }
        let raw = std::fs::read_to_string(&full_path).map_err(|e| {
            rquickjs::Error::new_loading_message(name, format!("读取模块失败 '{name}': {e}"))
        })?;
        let processed = rewrite_resource_imports(
            raw.strip_prefix('\u{feff}').unwrap_or(&raw),
            name,
            &self.project_dir,
        );
        Module::declare(ctx.clone(), name, processed)
    }
}

fn strip_packages_prefix(specifier: &str) -> String {
    let mut normalized = specifier.replace('\\', "/");
    while let Some(rest) = normalized.strip_prefix("../") {
        if rest.starts_with("packages/") {
            normalized = rest.to_string();
            break;
        }
        normalized = rest.to_string();
        if !normalized.starts_with("../") {
            return specifier.replace('\\', "/");
        }
    }
    if let Some(rest) = normalized.strip_prefix("./packages/") {
        return format!("packages/{rest}");
    }
    normalized
}

fn normalize_rel_posix(base_dir: &Path, candidate: &str) -> Option<PathBuf> {
    let mut parts: Vec<String> = Vec::new();
    for comp in base_dir.components() {
        if let Component::Normal(seg) = comp {
            parts.push(seg.to_string_lossy().into_owned());
        }
    }
    for raw_seg in candidate.replace('\\', "/").split('/') {
        match raw_seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            seg => parts.push(seg.to_string()),
        }
    }
    let mut out = PathBuf::new();
    for seg in parts {
        out.push(seg);
    }
    Some(out)
}

fn resolve_asset_path(
    project_dir: &Path,
    current_rel: &str,
    specifier: &str,
) -> Option<(PathBuf, String)> {
    let spec = strip_packages_prefix(specifier);
    let base_dir = if spec.starts_with("./") || spec.starts_with("../") {
        Path::new(current_rel).parent().unwrap_or(Path::new(""))
    } else {
        Path::new("")
    };
    let rel = normalize_rel_posix(base_dir, &spec)?;
    let full = project_dir.join(&rel);
    if full.is_file() {
        return Some((full, rel.to_string_lossy().replace('\\', "/")));
    }
    // 兜底：从脚本根目录剥离前导 ./ 或 ../ 再试（对齐 C# PackageDocumentLoader.cs:26-38）
    let stripped = spec.trim_start_matches("./").trim_start_matches("../");
    let root_rel = crate::safe_relative(stripped)?;
    let root_full = project_dir.join(&root_rel);
    root_full
        .is_file()
        .then(|| (root_full, root_rel.to_string_lossy().replace('\\', "/")))
}

fn probe_js_candidate(project_dir: &Path, rel: PathBuf) -> Option<(PathBuf, String)> {
    let full = project_dir.join(&rel);
    if full.is_file() {
        return Some((full, rel.to_string_lossy().replace('\\', "/")));
    }
    if full.extension().is_none() {
        let mut with_ext = rel.clone();
        with_ext.set_extension("js");
        let full_ext = project_dir.join(&with_ext);
        if full_ext.is_file() {
            return Some((full_ext, with_ext.to_string_lossy().replace('\\', "/")));
        }
        let index_rel = rel.join("index.js");
        let full_index = project_dir.join(&index_rel);
        if full_index.is_file() {
            return Some((full_index, index_rel.to_string_lossy().replace('\\', "/")));
        }
    }
    None
}

fn resolve_js_module(
    project_dir: &Path,
    base: &str,
    specifier: &str,
) -> Option<(PathBuf, String)> {
    let spec = strip_packages_prefix(specifier);
    let base_dir = if spec.starts_with("./") || spec.starts_with("../") {
        Path::new(base).parent().unwrap_or(Path::new(""))
    } else {
        Path::new("")
    };
    if let Some(rel) = normalize_rel_posix(base_dir, &spec)
        && let Some(hit) = probe_js_candidate(project_dir, rel)
    {
        return Some(hit);
    }
    // 兜底：按脚本根目录再探测一次（对齐 C# PackageDocumentLoader.cs:26-38）
    let mut stripped = spec.as_str();
    while let Some(rest) = stripped
        .strip_prefix("./")
        .or_else(|| stripped.strip_prefix("../"))
    {
        stripped = rest;
    }
    let root_rel = crate::safe_relative(stripped)?;
    probe_js_candidate(project_dir, root_rel)
}

fn is_image_ext(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [".png", ".jpg", ".jpeg", ".bmp", ".tiff", ".webp"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

fn is_js_ext(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".js") || lower.ends_with(".mjs")
}

/// 把 `import x from "*.png"` 等图片/非 JS 资源导入改写为 `file.ReadImageMatSync(...)` /
/// `file.ReadTextSync(...)`，对齐 C# `PackageDocumentLoader.cs:73-103`；
/// 保留 `.js` / `.mjs` / 无后缀模块 import 交由 QuickJS 原生 ES Module Loader 解析。
pub(super) fn rewrite_resource_imports(source: &str, current_rel: &str, project_dir: &Path) -> String {
    let mut out = String::with_capacity(source.len());
    for line in source.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("import ")
            && let Some(from_pos) = trimmed.find(" from ")
        {
            let binding = trimmed[6..from_pos].trim();
            let rest = &trimmed[from_pos + 6..];
            let quote = rest.find('"').or_else(|| rest.find('\''));
            if let Some(q) = quote {
                let qc = rest.as_bytes()[q] as char;
                let after = &rest[q + 1..];
                let end = after.find(qc).unwrap_or(after.len());
                let path = &after[..end];
                let is_default_binding = !binding.is_empty()
                    && !binding.starts_with('{')
                    && !binding.starts_with('*');
                if is_default_binding && is_image_ext(path) {
                    if let Some((_, rel_posix)) = resolve_asset_path(project_dir, current_rel, path)
                        .or_else(|| {
                            crate::safe_relative(path)
                                .map(|r| (project_dir.join(&r), r.to_string_lossy().replace('\\', "/")))
                        })
                    {
                        out.push_str(&format!(
                            "const {binding} = file.ReadImageMatSync(\"{}\");\n",
                            rel_posix.replace('"', "\\\"")
                        ));
                    } else {
                        out.push_str(&format!(
                            "throw new Error(\"图片 import 路径越界: {path}\");\n"
                        ));
                    }
                    continue;
                }
                if is_default_binding
                    && !is_js_ext(path)
                    && let Some((_, rel_posix)) = resolve_asset_path(project_dir, current_rel, path)
                {
                    out.push_str(&format!(
                        "const {binding} = file.ReadTextSync(\"{}\");\n",
                        rel_posix.replace('"', "\\\"")
                    ));
                    continue;
                }
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

pub(super) fn contains_esm_syntax(source: &str) -> bool {
    let mut in_block_comment = false;
    for raw_line in source.lines() {
        let mut s = raw_line.trim_start();
        if in_block_comment {
            if let Some(end) = s.find("*/") {
                s = s[end + 2..].trim_start();
                in_block_comment = false;
            } else {
                continue;
            }
        }
        while s.starts_with("/*") {
            if let Some(end) = s[2..].find("*/") {
                s = s[end + 4..].trim_start();
            } else {
                in_block_comment = true;
                break;
            }
        }
        if in_block_comment || s.is_empty() || s.starts_with("//") {
            continue;
        }
        if s.starts_with("import ")
            || s.starts_with("import{")
            || s.starts_with("import*")
            || s.starts_with("export ")
            || s.starts_with("export{")
            || s.starts_with("export*")
        {
            return true;
        }
    }
    false
}

/// ES Module 模式下，`Module::evaluate` 仅等待顶层 `await` 表达式；
/// BetterGI 入口脚本常见写法是顶层语句 `(async function () { ... })();`（无 `await`），
/// 若不加 `await`，入口 Promise 会在异步主循环完成前立刻 resolve(undefined)。
pub(super) fn ensure_entry_iife_awaited(source: &str) -> String {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut depth = 0i32;
    let mut prev_non_ws_is_stmt_boundary = true;
    let mut insert_at: Option<usize> = None;

    while i < len {
        let b = bytes[i];
        // 跳过行注释
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // 跳过块注释
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        // 跳过字符串与模板字面量（保留基本嵌套扫描安全）
        if b == b'\'' || b == b'"' || b == b'`' {
            let quote = b;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(len);
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            prev_non_ws_is_stmt_boundary = false;
            continue;
        }
        if b == b'{' {
            depth += 1;
            prev_non_ws_is_stmt_boundary = true;
            i += 1;
            continue;
        }
        if b == b'}' {
            depth = (depth - 1).max(0);
            prev_non_ws_is_stmt_boundary = depth == 0;
            i += 1;
            continue;
        }
        if b == b';' {
            prev_non_ws_is_stmt_boundary = depth == 0;
            i += 1;
            continue;
        }
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }

        if depth == 0 && prev_non_ws_is_stmt_boundary && b == b'(' {
            let after_paren = source[i + 1..].trim_start();
            if let Some(after_async) = after_paren.strip_prefix("async") {
                let first_next = after_async.chars().next();
                if first_next.is_some_and(|c| c.is_whitespace() || c == '(' || c == '*') {
                    insert_at = Some(i);
                }
            }
        }
        prev_non_ws_is_stmt_boundary = false;
        i += 1;
    }

    if let Some(pos) = insert_at {
        let mut out = String::with_capacity(source.len() + 6);
        out.push_str(&source[..pos]);
        out.push_str("await ");
        out.push_str(&source[pos..]);
        out
    } else {
        source.to_string()
    }
}

