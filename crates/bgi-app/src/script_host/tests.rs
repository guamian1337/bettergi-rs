use super::*;
use bgi_control::create_control_bus;

fn kernel(dir: &Path) -> (CoreHostKernel, Arc<AtomicBool>) {
    let (_, _, endpoint) = create_control_bus(bgi_control::UiSnapshot::default());
    let cancel = Arc::new(AtomicBool::new(false));
    let k = CoreHostKernel::new(endpoint.log_publisher(), dir.to_path_buf(), cancel.clone());
    (k, cancel)
}

#[test]
fn file_paths_are_confined_to_project_dir() {
    let dir = std::env::temp_dir().join(format!("bgi-script-host-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let (k, _) = kernel(&dir);
    assert!(k.resolve_path("C:/Windows/win.ini").is_err());
    assert!(k.resolve_path("../../evil.txt").is_err());
    assert!(k.resolve_path("records/a.txt").is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn read_path_returns_root_relative_child_paths() {
    let dir = std::env::temp_dir().join(format!("bgi-script-read-path-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("targets/nested")).unwrap();
    std::fs::write(dir.join("targets/a.png"), b"x").unwrap();
    let (k, _) = kernel(&dir);
    let result = k
        .sync_call("file.readPathSync", vec![json!("targets")])
        .unwrap();
    let paths: Vec<&str> = result
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    // 对齐 C# LimitedFile.ReadPathSync：返回根目录相对的反斜杠路径。
    assert!(paths.contains(&"targets\\a.png"), "{paths:?}");
    assert!(paths.contains(&"targets\\nested"), "{paths:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unimplemented_methods_report_clear_errors() {
    let dir = std::env::temp_dir();
    let (k, _) = kernel(&dir);
    let err = k.sync_call("genshin.nonExistentApi", vec![]).unwrap_err();
    assert!(matches!(err, HostError::Unimplemented(_)), "{err:?}");
}

#[test]
fn parses_csharp_script_key_names() {
    assert_eq!(parse_vk(&json!("F2")).unwrap(), 0x71);
    assert_eq!(parse_vk(&json!("VK_ESCAPE")).unwrap(), 0x1B);
    assert_eq!(parse_vk(&json!("Escape")).unwrap(), 0x1B);
    assert_eq!(parse_vk(&json!("B")).unwrap(), 0x42);
    assert_eq!(parse_vk(&json!(0x59)).unwrap(), 0x59);
    assert!(parse_vk(&json!("not-a-key")).is_err());
}

#[test]
fn template_matching_finds_expected_regions() {
    let mut source =
        Mat::new_rows_cols_with_default(100, 120, opencv::core::CV_8UC3, Scalar::all(0.0))
            .unwrap();
    for rect in [Rect::new(20, 30, 10, 12), Rect::new(70, 50, 10, 12)] {
        imgproc::rectangle(
            &mut source,
            rect,
            Scalar::all(255.0),
            -1,
            imgproc::LINE_8,
            0,
        )
        .unwrap();
        imgproc::rectangle(
            &mut source,
            Rect::new(rect.x + 2, rect.y + 2, rect.width - 4, rect.height - 4),
            Scalar::all(0.0),
            -1,
            imgproc::LINE_8,
            0,
        )
        .unwrap();
    }
    let template = Mat::roi(&source, Rect::new(20, 30, 10, 12))
        .unwrap()
        .try_clone()
        .unwrap();
    let recognition = json!({"threshold": 0.9});
    let one = template_find_one(&source, &template, None, &recognition).unwrap();
    assert!(one.exists, "{one:?}");
    assert!((one.x - 20.0).abs() <= 1.0, "{one:?}");
    assert!((one.y - 30.0).abs() <= 1.0, "{one:?}");
    let many = template_find_multi(&source, &template, None, &recognition).unwrap();
    assert_eq!(many.len(), 2, "{many:?}");
    assert!(
        many.iter()
            .any(|r| (r.x - 70.0).abs() <= 1.0 && (r.y - 50.0).abs() <= 1.0)
    );
}

#[test]
fn notification_without_title_is_still_accepted() {
    let dir = std::env::temp_dir();
    let (k, _) = kernel(&dir);
    let result = k.sync_call("notification.send", vec![json!("hello"), Value::Null]);
    assert!(result.is_ok());
}

#[tokio::test]
async fn sleep_can_be_cancelled() {
    let (k, cancel) = kernel(&std::env::temp_dir());
    cancel.store(true, Ordering::Release);
    let result = k.async_call("sleep", vec![json!(5000)]).await;
    assert!(matches!(result, Err(HostError::Cancelled)), "{result:?}");
}

#[tokio::test]
async fn async_file_read_write_round_trip() {
    let dir =
        std::env::temp_dir().join(format!("bgi-script-async-file-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (k, _) = kernel(&dir);
    let written = k
        .async_call("file.writeText", vec![json!("data/a.txt"), json!("hello")])
        .await
        .unwrap();
    assert_eq!(written, Value::Bool(true));
    let text = k
        .async_call("file.readText", vec![json!("data/a.txt")])
        .await
        .unwrap();
    assert_eq!(text, Value::String("hello".into()));
    let _ = std::fs::remove_dir_all(&dir);
}
