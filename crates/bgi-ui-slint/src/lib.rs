//! 独立 Slint 界面代码生成层。
//!
//! 将 `slint-build` 生成的界面 Rust 代码隔离到单独 crate，
//! 使修改 `bgi-ui` 的 Rust 控制器/状态同步代码时无需重新编译庞大的 Slint 生成文件。

slint::include_modules!();

pub use slint;
